//! Destination choice for explicit sends and in-memory copies of clipboard PNGs.
use super::*;
use copiago_core::i18n::Language;
use std::sync::Arc;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDNO, IDYES, MB_ICONQUESTION, MB_TASKMODAL, MB_YESNOCANCEL, MessageBoxW,
};

pub(super) fn display_name(name: &str, photos: bool, language: Language) -> String {
    if photos {
        message!("相册 · {name}", name = name)
            .render(language)
            .into_owned()
    } else {
        name.to_owned()
    }
}

/// Keep a one-shot Files override for formats that Photos may refuse, without
/// changing a phone's ongoing preference. Cancellation never creates a task.
fn choose_destination(
    photos: usize,
    files: usize,
    language: Language,
    phone: &str,
) -> Option<bool> {
    let question = message!(
        "{photos} 项存入「照片」，其余 {files} 项存入「文件」。按此方式发送吗？选「否」可将本次全部内容存入「文件」。",
        photos = photos,
        files = files
    );
    let text: Vec<u16> = format!("{phone}\n\n{}", question.render(language))
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: The text is NUL-terminated and lives through the modal call.
    let choice = unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            windows_sys::w!("CopiaGo"),
            MB_YESNOCANCEL | MB_ICONQUESTION | MB_TASKMODAL,
        )
    };
    match choice {
        IDYES => Some(true),
        IDNO => Some(false),
        _ => None,
    }
}

pub(super) struct Choice {
    origin: Option<HistoryOrigin<HistoryRowId>>,
    epoch: u64,
    session: u64,
    start: SendStart,
    rx: mpsc::Receiver<Result<Option<Request<HistoryRowId>>, PrepareError>>,
}

#[derive(PartialEq, Eq)]
enum Route {
    Send,
    Reconfirm,
    Reject,
}

impl Choice {
    fn route(&self, sender: &FileSender, online: bool, photos_enabled: bool) -> Route {
        if self.epoch != sender.target_epoch || !photos_enabled {
            Route::Reject
        } else if online && self.session == sender.connection_serial {
            Route::Send
        } else if self.start == SendStart::Local {
            Route::Reconfirm
        } else {
            // A received file may refer to private temporary storage, never
            // offer it through the LAN fallback for local selections.
            Route::Reject
        }
    }
}

impl FileSender {
    /// Disconnect the answer channel even if the native prompt is still open.
    pub(super) fn revoke_destination(&mut self, row: Option<HistoryRowId>) -> bool {
        self.destination
            .take_if(|d| d.origin.as_ref().is_some_and(|o| o.affected(row)))
            .is_some()
    }
}

impl Host<'_> {
    /// Prompt for mixed sends and before the first verified media send. Keep
    /// the UI free while the worker pins sources and asks where they should go.
    pub(super) fn ask_photo_destination(
        &mut self,
        request: &mut Request<HistoryRowId>,
        start: SendStart,
    ) -> bool {
        let photos = request
            .paths
            .iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(copiago_device::is_media)
            })
            .count();
        if photos == 0 {
            return false;
        }
        request.save_photos = true;
        let files = request.paths.len() - photos;
        if files == 0 && self.phone.settings.settings().shortcut_revision >= Some([1, 2, 0]) {
            return false;
        }
        if !self.can_start_file() {
            return true;
        }
        let language = self.phone.settings.language();
        let title = self
            .views()
            .into_iter()
            .find(|view| view.key == self.phone.key)
            .map_or_else(|| "iPhone".to_owned(), |view| view.title);
        let (tx, rx) = mpsc::channel();
        let choice = Choice {
            origin: request.origin.clone(),
            epoch: self.phone.sender.target_epoch,
            session: self.phone.sender.connection_serial,
            start,
            rx,
        };
        let wake = self.phone.sender.wake;
        let mut request = request.clone();
        let spawned = thread::Builder::new()
            .name("photos-destination".into())
            .spawn(move || {
                let check = || -> Result<(), PrepareError> {
                    let mut checked = request.clone();
                    resolve_saved(&mut checked)?;
                    let batch = Self::plan_batch(&checked).ok_or(PrepareError::Unsupported)?;
                    // Discard the handles before showing the dialog. The real
                    // transfer re-opens and compares those same source stamps.
                    batch::prepare(&checked, &batch, || false)?;
                    Ok(())
                };
                let result = check().map(|()| {
                    choose_destination(photos, files, language, &title).map(|save| {
                        request.save_photos = save;
                        request
                    })
                });
                if tx.send(result).is_ok() {
                    wake.file_answer();
                }
            });
        if spawned.is_ok() {
            self.phone.sender.destination = Some(choice);
        } else {
            self.report_send(message!("无法准备文件，请重试"));
        }
        true
    }

    pub(super) fn poll_photo_destination(&mut self) {
        let Some(choice) = &self.phone.sender.destination else {
            return;
        };
        let route = choice.route(
            &self.phone.sender,
            self.phone.online(),
            self.phone.settings.settings().save_photos,
        );
        if route == Route::Reconfirm && self.explorer.confirming() {
            // Another interrupted recipient may be asking first. Keep this
            // answer queued instead of dropping either selection.
            return;
        }
        let result = match choice.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(PrepareError::WorkerExited),
        };
        let start = choice.start;
        // start_file rechecks every history row, including standalone cards.
        self.phone.sender.destination = None;
        match result {
            Ok(Some(request)) => match route {
                Route::Send => self.start_file(request, None, start),
                Route::Reconfirm => self.reconfirm_local_send(request),
                Route::Reject => self.report_send(message!("连接或发送方式已变化，请重新选择文件")),
            },
            Ok(None) => {}
            Err(error) => self.report_send(error.notice()),
        }
    }

    /// Pause only the automatic follow-up. Do not touch explicit sends or
    /// claim an already delivered image can be withdrawn.
    pub(in crate::gui) fn stop_synced_photos(&mut self, groups_only: bool) {
        if groups_only {
            self.phone.pushes.stop_synced_groups();
        } else {
            self.phone.pushes.stop_photos(true);
        }
        if let Task::Active { id, request, .. } = &self.phone.sender.task
            && request.auto_photos
            && (!groups_only || request.paths.len() > 1)
        {
            self.cancel_upload(*id);
        }
    }

    /// Reuse V2 transfer, progress and receipt handling without staging any
    /// unencrypted image files or replacing the just-synced clipboard.
    pub(in crate::gui) fn save_clip_photos(
        &mut self,
        images: Arc<[Arc<[u8]>]>,
        origin: Option<HistoryOrigin<HistoryRowId>>,
    ) {
        let automatic = origin.is_none();
        let settings = self.phone.settings.settings();
        if !settings.save_photos
            || (automatic
                && (!settings.save_synced_photos
                    || (images.len() > 1 && !settings.push_image_files)
                    || !settings.push
                    || !settings
                        .push_types
                        .contains(&copiago_core::settings::SyncKind::Image)
                    || self.pause.control.current().paused()))
        {
            return;
        }
        if self.phone.file_busy()
            || self.picker.is_some()
            || (automatic
                && matches!(
                    self.phone.sender.task,
                    Task::Finished { retry: Some(_), .. }
                ))
        {
            self.report_send(message!("图片已同步。文件传输忙，本次未存入相册。"));
            return;
        }
        let names = (1..=images.len())
            .map(|i| PathBuf::from(format!("CopiaGo-{i}.png")))
            .collect();
        let mut request = Request::new(None, names, Mode::Unified);
        request.auto_photos = automatic;
        request.origin = origin;
        request.images = Some(images);
        request.save_photos = true;
        self.start_file(request, None, SendStart::Private);
    }
}

#[test]
fn disconnect_reuses_only_explicit_local_sources_and_never_the_old_consent() {
    let mut sender = FileSender::new(WindowWaker::default());
    let (tx, rx) = mpsc::channel();
    sender.destination = Some(Choice {
        epoch: 0,
        session: 0,
        start: SendStart::Local,
        origin: None,
        rx,
    });
    assert!(
        sender
            .destination
            .as_ref()
            .unwrap()
            .route(&sender, true, true)
            == Route::Send
    );
    assert!(sender.disconnected().is_none());
    sender.cancel_task("history_removed");
    let mut choice = sender.destination.take().unwrap();
    assert!(choice.route(&sender, false, true) == Route::Reconfirm);
    assert!(choice.route(&sender, true, true) == Route::Reconfirm);
    assert!(choice.route(&sender, true, false) == Route::Reject);
    let request = Request::new(None, vec!["a.jpg".into(), "b.pdf".into()], Mode::Unified);
    tx.send(Ok(Some(request.clone()))).unwrap();
    assert_eq!(
        choice.rx.try_recv().unwrap().unwrap().unwrap().paths,
        request.paths
    );
    choice.start = SendStart::Private;
    assert!(choice.route(&sender, false, true) == Route::Reject);
    choice.start = SendStart::Local;
    sender.switch_target(1);
    assert!(choice.route(&sender, true, true) == Route::Reject);
}

#[test]
fn deleting_a_sibling_revokes_an_open_destination_even_without_a_status_row() {
    use copiago_core::history::{Entry, Source};
    use copiago_ui::history::{HistoryList, HistoryPage};
    let fixture = super::tests::Fixture::new();
    let pins = ["a.png", "b.png"].map(|name| {
        let path = fixture.sample(name, b"image");
        copiago_core::files::local::LocalFile::capture(&path)
            .unwrap()
            .pin()
            .unwrap()
    });
    let row = |id| HistoryRowId {
        source: Source::Pc,
        id,
    };
    let pictures = |ids: &[i64]| HistoryList {
        enabled: true,
        entries: ids
            .iter()
            .map(|&id| Entry {
                id,
                kind: "image".into(),
                image_group: 11,
                ..Default::default()
            })
            .collect(),
    };
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_entries(HistoryList::default(), pictures(&[2, 1]));
    let origin =
        HistoryOrigin::capture([row(1), row(2)], |r| page.file_source_revision(r)).unwrap();
    let request = pinned_files(pins.into(), origin).unwrap();
    assert!(request.row.is_none());
    let mut sender = FileSender::new(WindowWaker::default());
    let (tx, rx) = mpsc::channel();
    sender.destination = Some(Choice {
        epoch: 0,
        session: 0,
        start: SendStart::Local,
        origin: request.origin.clone(),
        rx,
    });
    assert!(!sender.revoke_destination(Some(row(3))));
    assert!(sender.revoke_destination(Some(row(1))));
    assert!(tx.send(Ok(Some(request.clone()))).is_err());
    // Even without explicit cancellation, prune and ID reuse invalidate the selection.
    let origin = request.origin.unwrap();
    page.set_entries(HistoryList::default(), pictures(&[2]));
    assert!(!origin.current(|r| page.file_source_revision(r)));
    page.set_entries(HistoryList::default(), pictures(&[2, 1]));
    assert!(!origin.current(|r| page.file_source_revision(r)));
}
