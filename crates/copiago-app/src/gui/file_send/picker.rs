//! Shell dialogs pump their own messages. Keep the tray and sync loop responsive.
use super::*;
use copiago_core::i18n::tr;

enum Picked {
    Cancelled,
    Checked(Request<HistoryRowId>),
    Invalid(Message),
}

/// Pin paths on the dialog thread before the recipient sheet is shown.
/// A replacement during a disconnect must never become the new selection.
fn check_paths(paths: Vec<PathBuf>) -> Picked {
    if paths.is_empty() {
        return Picked::Cancelled;
    }
    let request = Request::new(None, paths, Mode::Manual);
    match inspect_selection(&request) {
        Ok(_) => Picked::Checked(request),
        Err(error) => Picked::Invalid(error),
    }
}

pub(in crate::gui) struct Picker {
    rx: mpsc::Receiver<Result<Picked, i32>>,
    started: Instant,
    invalidated: bool,
    targets: Vec<i64>,
    share_only: bool,
    /// An unchanged online list alone cannot prove the original task is still valid.
    reselect: Option<u64>,
}

impl Picker {
    fn poll(&self) -> Option<Result<Picked, Option<i32>>> {
        match self.rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(None)),
            Ok(answer) => Some(answer.map_err(Some)),
        }
    }
}

impl Host<'_> {
    pub(in crate::gui) fn invalidate_picker(&mut self) {
        // Keep the receiver alive until the dialog closes, even after its
        // original target has been forgotten and its worker has exited.
        if let Some(picker) = &mut self.picker {
            picker.invalidated = true;
        }
    }

    /// Resolve the task again when the dialog returns. A retired task or a
    /// disconnected owner must never fall back to another online phone.
    fn with_reselect_owner(&mut self, task: u64, run: impl FnOnce(&mut Self)) {
        let owner = self
            .phones()
            .find(|p| p.sender.owns(task) && p.online())
            .map(|p| p.key);
        if let Some(key) = owner {
            self.with_phone(key, run);
        } else {
            self.report_send(message!("无法向原 iPhone 发送，请检查连接后重新发起"));
        }
    }

    pub(in crate::gui) fn choose_files(&mut self, reselect: Option<u64>) {
        if self.picker.is_some() || self.folder_task.is_some() {
            self.report_send(message!("请先完成文件选择"));
            return;
        }
        if let Some(task) = reselect {
            self.with_reselect_owner(task, |h| h.open_picker(reselect));
            return;
        }
        if self.resume_selection() {
            return;
        }
        // Only a new send is free to choose among all online phones.
        let key = self
            .phones()
            .filter(|p| p.online())
            .min_by_key(|p| p.file_busy())
            .map(|p| p.key);
        if let Some(key) = key {
            self.with_phone(key, |h| h.open_picker(None));
        } else {
            self.begin_picker(None, false);
        }
    }

    pub(in crate::gui) fn choose_share_files(&mut self) {
        if self.picker.is_some() || self.folder_task.is_some() {
            self.share_notice(message!("请先完成文件选择"));
            return;
        }
        if self.explorer.confirming() {
            self.share_notice(message!("请先完成文件选择"));
            return;
        }
        if let Some(request) = self.explorer.take_for_share() {
            if self.check_file_history(&request) {
                self.start_lan_share(request);
            }
            return;
        }
        self.begin_picker(None, true);
    }

    fn open_picker(&mut self, reselect: Option<u64>) {
        if !self.can_start_file() {
            return;
        }
        self.begin_picker(reselect, false);
    }

    fn begin_picker(&mut self, reselect: Option<u64>, share_only: bool) {
        let confirm_selection = share_only || !self.any_online();
        let language = self.phone.settings.language();
        let wake = self.waker;
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let worker = thread::Builder::new()
            .name("file-picker".into())
            .spawn(move || {
                let result = copiago_win::dialog::choose_files(
                    &tr!(language, "选择要发送到 iPhone 的文件"),
                    &tr!(
                        language,
                        if confirm_selection {
                            "选择文件"
                        } else {
                            "发送到 iPhone"
                        }
                    ),
                )
                .map(check_paths)
                .map_err(|err| err.code().0);
                if tx.send(result).is_ok() {
                    wake.file_answer();
                }
            });
        if let Err(err) = worker {
            diagnostic::event(format_args!(
                "event=file_picker result=thread_failed error={:?}",
                err.kind()
            ));
            self.report_send(message!("无法打开文件选择窗口，请重试"));
            return;
        }
        self.picker = Some(Picker {
            rx,
            started,
            invalidated: false,
            targets: self.online_keys(),
            share_only,
            reselect,
        });
        self.popup.hold_open(true);
        diagnostic::event(format_args!("event=file_picker stage=open"));
    }

    pub(in crate::gui) fn poll_picker(&mut self, now: Instant) {
        let Some(picker) = &self.picker else {
            return;
        };
        let Some(answer) = picker.poll() else {
            return;
        };
        let ms = picker.started.elapsed().as_millis();
        let invalidated = picker.invalidated || picker.targets != self.online_keys();
        let reselect = picker.reselect;
        let share_only = picker.share_only;
        let disconnected = picker.targets.is_empty() || !self.any_online();
        self.picker = None;
        if self
            .history_notice
            .as_ref()
            .is_some_and(|(notice, _)| *notice == message!("请先完成文件选择"))
        {
            self.history_notice = None;
        }
        // The panel stayed open behind the dialog. Take focus back before
        // focus loss may dismiss it again; reopen it if it was closed meanwhile.
        if !share_only {
            self.show(crate::gui::Screen::History, now, "file_dialog");
        }
        self.popup.hold_open(false);
        match answer {
            Ok(Picked::Cancelled) => {
                diagnostic::event(format_args!(
                    "event=file_picker result=cancelled duration_ms={ms}"
                ));
                return;
            }
            Ok(Picked::Invalid(notice)) => self.reject_selection(notice),
            Ok(Picked::Checked(request)) => {
                let count = request.paths.len();
                diagnostic::event(format_args!(
                    "event=file_picker result=confirmed count={count} invalidated={invalidated} duration_ms={ms}"
                ));
                if share_only {
                    self.start_lan_share(request);
                } else if reselect.is_none() && (disconnected || invalidated) {
                    // Never silently redirect a prepared selection to a new phone or network.
                    self.confirm_local_request(request);
                } else if invalidated {
                    self.report_send(message!("连接或发送方式已变化，请重新选择文件"));
                } else if let Some(task) = reselect {
                    self.with_reselect_owner(task, |h| h.send_request(request));
                } else {
                    self.prepare_files(request);
                }
            }
            Err(code) => {
                diagnostic::event(format_args!(
                    "event=file_picker result=failed code={code:?} duration_ms={ms}"
                ));
                self.report_send(message!("无法选择文件，请重试"));
            }
        }
        self.redraw(now);
    }
}

#[test]
fn picker_pins_files_before_recipient_choice_and_reconnect() {
    let dir = super::tests::Fixture::new();
    let a = dir.sample("a.jpg", b"test");
    let b = dir.sample("b.pdf", b"old");
    let Picked::Checked(request) = check_paths(vec![a, b.clone()]) else {
        panic!()
    };
    let kept = request.clone();
    fs::rename(&b, b.with_extension("old")).unwrap();
    fs::write(b, b"new").unwrap();
    assert_eq!(
        inspect_selection(&kept),
        Err(PrepareError::Changed.notice())
    );
}

#[test]
fn invalidated_dialog_still_reports_completion_or_thread_exit() {
    for closed in [false, true] {
        let (tx, rx) = mpsc::channel();
        let picker = Picker {
            rx,
            started: Instant::now(),
            invalidated: true,
            targets: vec![1, 2],
            share_only: false,
            reselect: None,
        };
        assert!(picker.poll().is_none());
        if !closed {
            tx.send(Ok(Picked::Cancelled)).unwrap();
        }
        drop(tx);
        assert_eq!(picker.poll().unwrap().is_err(), closed);
    }
}
