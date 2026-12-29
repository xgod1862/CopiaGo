//! Explicit, in-memory sends from Explorer or a disconnected local file picker.
//! Windows hands off a selection, never permission to send it.
use super::{Host, Screen, file_send};
use crate::{
    file_task::{Mode, Request},
    window::WindowWaker,
};
use copiago_core::{
    files::human_size,
    i18n::{Language, Message, message, tr},
};
use copiago_ui::history::HistoryRowId;
use copiago_win::explorer::{self, Selection, Server};
use std::{io, path::PathBuf, sync::mpsc, thread, time::Instant};
use windows::{
    Win32::UI::{
        Controls::{
            TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TDCBF_CANCEL_BUTTON,
            TDF_ALLOW_DIALOG_CANCELLATION, TDF_USE_COMMAND_LINKS, TaskDialogIndirect,
        },
        WindowsAndMessaging::{IDCANCEL, MB_ICONWARNING, MB_OK, MessageBoxW},
    },
    core::{HSTRING, PCWSTR, w},
};

type Files = Request<HistoryRowId>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    key: i64,
    epoch: u64,
    mode: Mode,
    save_photos: bool,
}

enum Action {
    Send(Target),
    Connect,
    Share,
}

type Answer = Result<Option<Action>, Message>;

/// Only a direct choice from the matching dialog can authorize the next step.
enum Pending {
    Ready(Files),
    Confirming(Files, mpsc::Receiver<Answer>),
}

#[derive(Default)]
pub(super) struct Explorer {
    server: Option<(Server, mpsc::Receiver<Selection>)>,
    available: bool,
    pending: Option<Pending>,
    // Independent of the current dialog: cancelling or rejecting a newer
    // selection must not discard the user's explicit reconnect request.
    waiting: Option<Files>,
}

fn listen(wake: WindowWaker) -> io::Result<(Server, mpsc::Receiver<Selection>)> {
    let (tx, rx) = mpsc::sync_channel(1);
    let server = Server::start(move |list| {
        let accepted = tx.try_send(list).is_ok();
        if accepted {
            wake.wake();
        }
        accepted
    })
    .map_err(io::Error::other)?;
    Ok((server, rx))
}

impl Explorer {
    pub(super) fn new(isolated: bool, wake: WindowWaker) -> Self {
        let mut state = Self::default();
        if !isolated && let Some(enabled) = super::register("explorer_read", explorer::enabled()) {
            state.available = true;
            if enabled {
                state.server = super::register("explorer_server", listen(wake));
            }
        }
        state
    }

    /// Dropping the matching answer channel makes an already open dialog
    /// harmless. Keep unrelated Explorer selections and reconnects intact.
    pub(super) fn remove_history(&mut self, row: Option<HistoryRowId>) -> bool {
        let removed = |files: &Files| files.origin.as_ref().is_some_and(|o| o.affected(row));
        let waiting = self.waiting.take_if(|files| removed(files)).is_some();
        let pending = self
            .pending
            .take_if(|pending| match pending {
                Pending::Ready(files) | Pending::Confirming(files, _) => removed(files),
            })
            .is_some();
        waiting || pending
    }

    fn resume_waiting(&mut self) -> bool {
        if self.pending.is_none()
            && let Some(files) = self.waiting.take()
        {
            self.pending = Some(Pending::Ready(files));
            return true;
        }
        false
    }

    pub(super) fn enabled(&self) -> Option<bool> {
        self.available.then_some(self.server.is_some())
    }

    fn set(&mut self, enabled: bool, language: Language, wake: WindowWaker) -> io::Result<()> {
        if !self.available {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let server = (enabled && self.server.is_none())
            .then(|| listen(wake))
            .transpose()?;
        explorer::set_enabled(enabled, &tr!(language, "发送到手机"))?;
        if explorer::enabled()? != enabled {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if !enabled {
            self.server = None;
        } else if server.is_some() {
            self.server = server;
        }
        Ok(())
    }
}

impl Host<'_> {
    /// "Send files" also allows the user to revisit, share or cancel the
    /// retained selection without having to connect a phone first.
    pub(super) fn resume_selection(&mut self) -> bool {
        if self.explorer.resume_waiting() {
            self.waker.wake();
            return true;
        }
        false
    }

    pub(super) fn change_explorer_menu(&mut self, enabled: bool) {
        if let Err(error) = self
            .explorer
            .set(enabled, self.phone.settings.language(), self.waker)
        {
            super::report_error("explorer_menu", &error);
            self.phone
                .settings
                .set_notice(Some(message!("无法更改资源管理器右键菜单")));
        }
        self.phone
            .settings
            .set_explorer_menu(self.explorer.enabled());
    }

    // Invalid Explorer selections must still be visible with notifications disabled
    // or when the initial pairing screen is covering the history banner.
    pub(super) fn reject_selection(&mut self, notice: Message) {
        let text = notice.render(self.phone.settings.language()).into_owned();
        if thread::Builder::new()
            .name("file-selection-error".into())
            .spawn(move || {
                // SAFETY: The message box owns no GUI thread resources. Both strings live through the call.
                unsafe {
                    let _ = MessageBoxW(
                        None,
                        &HSTRING::from(text),
                        w!("CopiaGo"),
                        MB_OK | MB_ICONWARNING,
                    );
                }
            })
            .is_err()
        {
            self.report_send(notice);
        }
    }

    /// Local history and tray selections can enter the same reconnect and confirmation flow.
    pub(super) fn confirm_local_files(&mut self, paths: Vec<PathBuf>) {
        self.confirm_local_request(Request::new(None, paths, Mode::Manual));
    }

    /// Preserve stamps captured from a history row through reconnect and authorization.
    pub(super) fn confirm_local_request(&mut self, files: Files) {
        if self.explorer.pending.is_some() {
            self.reject_selection(message!("请先完成文件选择"));
            return;
        }
        self.explorer.pending = Some(Pending::Ready(files));
        self.waker.wake();
    }

    fn send_targets(&self) -> Vec<(String, Target)> {
        self.views()
            .into_iter()
            .filter(|view| view.online && !view.file_busy)
            .filter_map(|view| {
                let phone = self.phones().find(|phone| phone.key == view.key)?;
                Some((
                    view.title,
                    Target {
                        key: view.key,
                        epoch: phone.sender.target_epoch,
                        mode: Self::delivery_mode(phone),
                        save_photos: phone.settings.settings().save_photos,
                    },
                ))
            })
            .collect()
    }

    pub(super) fn poll_explorer(&mut self, now: Instant) {
        if let Some(selection) = self
            .explorer
            .server
            .as_ref()
            .and_then(|(_, rx)| rx.try_recv().ok())
        {
            match selection {
                Selection::Files(paths) => self.confirm_local_files(paths),
                Selection::Count => self.reject_selection(message!("一次请选择 1 到 128 个文件")),
                Selection::Unavailable => {
                    self.reject_selection(message!("无法读取完整选区，请重新选择文件"))
                }
            }
        }
        if self.explorer.waiting.is_some() && !self.send_targets().is_empty() {
            self.explorer.resume_waiting();
        }
        let Some(pending) = self.explorer.pending.take() else {
            return;
        };
        let files = match pending {
            Pending::Ready(files) => {
                if !self.check_file_history(&files) {
                    return;
                }
                files
            }
            Pending::Confirming(files, rx) => {
                match rx.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => {
                        self.explorer.pending = Some(Pending::Confirming(files, rx));
                        return;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.report_send(message!("无法打开文件发送确认窗口"));
                        return;
                    }
                    Ok(Err(notice)) => {
                        self.reject_selection(notice);
                        return;
                    }
                    Ok(Ok(None)) => return,
                    Ok(Ok(Some(_))) if !self.check_file_history(&files) => return,
                    Ok(Ok(Some(Action::Connect))) => {
                        self.explorer.waiting = Some(files);
                        let screen = if self.phone.settings.connection().device.is_some() {
                            Screen::Settings
                        } else {
                            Screen::Guide
                        };
                        self.show(screen, now, "explorer_connect");
                        return;
                    }
                    Ok(Ok(Some(Action::Share))) => {
                        self.start_lan_share(files);
                        return;
                    }
                    Ok(Ok(Some(Action::Send(target)))) => {
                        // A changed phone, reconnect or file mode needs a new confirmation.
                        if self
                            .send_targets()
                            .iter()
                            .any(|(_, current)| *current == target)
                        {
                            self.show(Screen::History, now, "explorer_send");
                            self.with_phone(target.key, |host| host.send_request(files));
                            self.redraw(now);
                            return;
                        }
                        files
                    }
                }
            }
        };

        let choices = self.send_targets();
        let language = self.phone.settings.language();
        let allow_share = !self.any_online();
        let replacing = self.explorer.waiting.is_some();
        let (tx, rx) = mpsc::channel();
        let wake = self.waker;
        let request = files.clone();
        match thread::Builder::new()
            .name("file-confirm".into())
            .spawn(move || {
                let result = confirm(&request, language, choices, allow_share, replacing);
                let _ = tx.send(result);
                wake.wake();
            }) {
            Ok(_) => self.explorer.pending = Some(Pending::Confirming(files, rx)),
            Err(_) => self.report_send(message!("无法打开文件发送确认窗口")),
        }
    }
}

fn confirm(
    files: &Files,
    language: Language,
    targets: Vec<(String, Target)>,
    allow_share: bool,
    replacing: bool,
) -> Answer {
    let total = file_send::inspect_selection(files)?;
    let count = files.paths.len();
    let title = HSTRING::from(
        tr!(
            language,
            "发送 {count} 个文件 · {size}",
            count = count,
            size = human_size(total)
        )
        .as_ref(),
    );
    let names = files
        .paths
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n");
    let content = HSTRING::from(if count == 1 {
        files.paths[0].to_string_lossy().into_owned()
    } else {
        names.lines().take(3).collect::<Vec<_>>().join("\n")
    });
    let details = HSTRING::from(names);
    let mut choices = Vec::new();
    let media = files
        .paths
        .iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(copiago_device::is_media)
        })
        .count();
    for (name, target) in targets {
        let mode = match target.mode {
            Mode::Unified if target.save_photos && media > 0 => tr!(
                language,
                "存入相册 {media} 项 · 存入文件 {docs} 项",
                media = media,
                docs = count - media
            ),
            Mode::Shortcut | Mode::Unified => tr!(language, "通过快捷指令自动保存"),
            Mode::Zip => tr!(language, "在 iPhone 上手动粘贴 ZIP"),
            Mode::Manual if count > 1 => tr!(language, "在 iPhone 上手动粘贴 ZIP"),
            Mode::Manual => tr!(language, "手动粘贴"),
        };
        let name = name.replace(['\n', '\r', '\0'], " ").replace('&', "&&");
        let label = tr!(language, "发送给 {name}", name = name);
        choices.push((
            Action::Send(target),
            HSTRING::from(format!("{label}\n{mode}")),
        ));
    }
    if choices.is_empty() {
        choices.push((
            Action::Connect,
            HSTRING::from(
                tr!(
                    language,
                    if replacing {
                        "替换上次保留的选择，连接后再确认"
                    } else {
                        "保留选择，连接后再确认"
                    }
                )
                .as_ref(),
            ),
        ));
        if allow_share {
            choices.push((
                Action::Share,
                HSTRING::from(tr!(language, "改用扫码下载").as_ref()),
            ));
        }
    }
    let buttons: Vec<_> = choices
        .iter()
        .enumerate()
        .map(|(i, (_, label))| TASKDIALOG_BUTTON {
            nButtonID: 100 + i as i32,
            pszButtonText: PCWSTR(label.as_ptr()),
        })
        .collect();
    let dialog = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_USE_COMMAND_LINKS,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        nDefaultButton: IDCANCEL.0,
        pszWindowTitle: w!("CopiaGo"),
        pszMainInstruction: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(content.as_ptr()),
        pszExpandedInformation: if count > 3 {
            PCWSTR(details.as_ptr())
        } else {
            PCWSTR::null()
        },
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        ..Default::default()
    };
    let mut button = 0;
    // SAFETY: The dialog runs synchronously on this worker; buffers and all labels outlive it.
    unsafe { TaskDialogIndirect(&dialog, Some(&mut button), None, None) }
        .map_err(|_| message!("无法打开文件发送确认窗口"))?;
    Ok(selected(choices, button))
}

// Only custom command links are consent. Cancel and Esc use IDCANCEL.
fn selected(choices: Vec<(Action, HSTRING)>, button: i32) -> Option<Action> {
    let index = usize::try_from(button).ok()?.checked_sub(100)?;
    choices.into_iter().nth(index).map(|(action, _)| action)
}

#[test]
fn closing_the_dialog_never_selects_the_first_phone_or_local_share() {
    let options = || {
        vec![
            (
                Action::Send(Target {
                    key: 11,
                    epoch: 1,
                    mode: Mode::Manual,
                    save_photos: false,
                }),
                HSTRING::new(),
            ),
            (Action::Share, HSTRING::new()),
        ]
    };
    for id in [-1, 0, 1, IDCANCEL.0, 99, 102] {
        assert!(selected(options(), id).is_none());
    }
    assert!(matches!(selected(options(), 100), Some(Action::Send(_))));
    assert!(matches!(selected(options(), 101), Some(Action::Share)));
}

#[test]
fn reconnect_keeps_a_when_a_second_dialog_is_cancelled_or_rejected() {
    let mut explorer = Explorer {
        waiting: Some(Request::new(None, vec!["A".into()], Mode::Manual)),
        ..Explorer::default()
    };
    let (_tx, rx) = mpsc::channel();
    explorer.pending = Some(Pending::Confirming(
        Request::new(None, vec!["B".into()], Mode::Manual),
        rx,
    ));
    assert!(!explorer.resume_waiting());
    explorer.pending = None;
    assert!(explorer.resume_waiting());
    assert!(
        matches!(explorer.pending,Some(Pending::Ready(ref f)) if f.paths[0]==std::path::Path::new("A"))
    );
    assert!(explorer.waiting.is_none());
}

#[test]
fn removing_pc_history_revokes_waiting_ready_and_confirming_selections_only() {
    use crate::file_task::HistoryOrigin;
    use copiago_core::history::Source;
    let row = |id| HistoryRowId {
        source: Source::Pc,
        id,
    };
    let local = || Request::new(None, vec!["manual".into()], Mode::Manual);
    let mut pc_files = local();
    pc_files.origin = HistoryOrigin::capture([row(5)], |_| Some(12));
    let mut explorer = Explorer {
        waiting: Some(pc_files.clone()),
        pending: Some(Pending::Ready(local())),
        ..Explorer::default()
    };
    assert!(!explorer.remove_history(Some(row(4))));
    assert!(explorer.remove_history(Some(row(5))));
    assert!(explorer.waiting.is_none());
    assert!(explorer.pending.take().is_some());
    explorer.waiting = Some(pc_files.clone());
    assert!(explorer.resume_waiting());
    assert!(explorer.remove_history(None));
    assert!(explorer.pending.is_none());
    let (tx, rx) = mpsc::channel();
    explorer.waiting = Some(local());
    explorer.pending = Some(Pending::Confirming(pc_files, rx));
    assert!(explorer.remove_history(None));
    assert!(tx.send(Ok(Some(Action::Share))).is_err());
    assert!(explorer.resume_waiting());
}
