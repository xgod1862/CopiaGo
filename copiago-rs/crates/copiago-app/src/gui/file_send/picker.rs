//! Shell dialogs pump their own messages. Keep the tray and sync loop responsive.
use super::*;
use copiago_core::i18n::tr;

pub(super) struct Picker {
    rx: mpsc::Receiver<Result<Vec<PathBuf>, i32>>,
    started: Instant,
    invalidated: bool,
    targets: Vec<i64>,
}

impl Picker {
    pub(super) fn invalidate(&mut self) {
        // A dialog that outlives a device or mode change must not submit to a new target.
        self.invalidated = true;
    }
}

impl Host<'_> {
    pub(in crate::gui) fn choose_files(&mut self) {
        if self.phones().any(|p| p.sender.picker.is_some()) {
            self.report_send(message!("请先完成文件选择"));
            return;
        }
        // The Windows dialog belongs to the desktop, not a preferred phone.
        let key = self
            .phones()
            .filter(|p| p.online())
            .min_by_key(|p| p.file_busy())
            .map(|p| p.key);
        if let Some(key) = key {
            self.with_phone(key, |h| h.open_picker());
        } else {
            self.report_send(message!("iPhone 未连接，无法发送"));
        }
    }

    fn open_picker(&mut self) {
        if !self.can_start_file() {
            return;
        }
        let language = self.phone.settings.language();
        let wake = self.phone.sender.wake;
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let worker = thread::Builder::new()
            .name("file-picker".into())
            .spawn(move || {
                let result = copiago_win::dialog::choose_files(
                    &tr!(language, "选择要发送到 iPhone 的文件"),
                    &tr!(language, "发送到 iPhone"),
                )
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
        self.phone.sender.picker = Some(Picker {
            rx,
            started,
            invalidated: false,
            targets: self.online_keys(),
        });
        self.popup.hold_open(true);
        diagnostic::event(format_args!("event=file_picker stage=open"));
    }

    pub(super) fn poll_picker(&mut self, now: Instant) {
        let Some(picker) = &self.phone.sender.picker else {
            return;
        };
        let answer = match picker.rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(None),
            Ok(answer) => answer.map_err(Some),
        };
        let ms = picker.started.elapsed().as_millis();
        let invalidated = picker.invalidated || picker.targets != self.online_keys();
        self.phone.sender.picker = None;
        if self
            .history_notice
            .as_ref()
            .is_some_and(|(notice, _)| *notice == message!("请先完成文件选择"))
        {
            self.history_notice = None;
        }
        // The panel stayed open behind the dialog. Take focus back before
        // focus loss may dismiss it again; reopen it if it was closed meanwhile.
        self.show(crate::gui::Screen::History, now, "file_dialog");
        self.popup.hold_open(false);
        match answer {
            Ok(paths) if paths.is_empty() => {
                diagnostic::event(format_args!(
                    "event=file_picker result=cancelled duration_ms={ms}"
                ));
                return;
            }
            Ok(paths) => {
                let count = paths.len();
                diagnostic::event(format_args!(
                    "event=file_picker result=confirmed count={count} invalidated={invalidated} duration_ms={ms}"
                ));
                if invalidated {
                    self.report_send(message!("连接或发送方式已变化，请重新选择文件"));
                } else {
                    self.prepare_files(None, paths);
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
