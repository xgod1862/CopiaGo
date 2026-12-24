//! Desktop-wide folder selection. Neither the Shell dialog nor removable
//! storage should block the tray loop or depend on a particular phone.
use super::*;
use copiago_core::i18n::message;
use copiago_ui::settings_page::{SettingsAction, SettingsEffect};
use copiago_win::dialog;

pub(super) struct FolderTask {
    choosing: bool,
    result: mpsc::Receiver<Result<Option<PathBuf>, Message>>,
}

fn unavailable() -> Message {
    message!("无法打开接收文件夹，请检查磁盘连接或更改文件夹")
}

impl Host<'_> {
    pub(super) fn receive_folder(&mut self, choosing: bool) {
        if self.folder_task.is_some() || self.picker.is_some() {
            self.show_feedback(&message!("请先完成文件选择"));
            return;
        }
        let root = self.data_dir.clone();
        let folder = self.phone.settings.settings().receive_folder.clone();
        let last = self.last_saved.clone();
        let language = self.phone.settings.language();
        let work = move || {
            if choosing {
                let path = dialog::choose_folder(&tr!(language, "选择接收文件夹"))
                    .map_err(|_| message!("无法打开文件选择窗口，请重试"))?;
                if let Some(path) = &path {
                    files::save::check_folder(&root, path).map_err(|_| {
                        message!("此位置不可用，请选择可写的本机文件夹，避开应用数据目录和链接")
                    })?;
                }
                Ok(path)
            } else {
                let folder = folder.ok_or_else(unavailable)?;
                files::save::with_folder(&root, &folder, |path| {
                    // When history is disabled, Open Folder still selects the
                    // latest receipt this session, but never a replacement.
                    if let Some(file) = last.and_then(|file| file.pin().ok())
                        && file.path().parent() == Some(path)
                        && dialog::reveal_files(&[file]).is_ok()
                    {
                        return Ok(());
                    }
                    dialog::with_shell(|| open_file::shell_open(path)).map_err(io::Error::other)?
                })
                .map_err(|_| unavailable())?;
                Ok(None)
            }
        };
        let (tx, result) = mpsc::channel();
        let wake = self.waker;
        if std::thread::Builder::new()
            .name("receive-folder".into())
            .spawn(move || {
                if tx.send(work()).is_ok() {
                    wake.file_answer();
                }
            })
            .is_err()
        {
            self.show_feedback(&unavailable());
            return;
        }
        self.folder_task = Some(FolderTask { choosing, result });
        if choosing {
            self.popup.hold_open(true);
        }
    }

    pub(super) fn poll_receive_folder(&mut self, now: Instant) {
        let Some(task) = &self.folder_task else {
            return;
        };
        let result = match task.result.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(unavailable()),
            Ok(result) => result,
        };
        let choosing = task.choosing;
        self.folder_task = None;
        if !choosing && result.is_ok() {
            return;
        }
        match result {
            Ok(Some(path)) => {
                if let Some(SettingsEffect::SettingChanged(change)) =
                    self.phone.settings.complete_receive_folder(path)
                {
                    self.setting_changed(change, now);
                }
            }
            Ok(None) => {}
            Err(notice) => self.phone.settings.set_notice(Some(notice)),
        }
        self.show(Screen::Settings, now, "receive_folder");
        self.popup.hold_open(false);
        if let Some(notice) = self.phone.settings.notice().cloned() {
            self.show_feedback(&notice);
        } else {
            let action = if self.phone.settings.settings().receive_folder.is_some() {
                SettingsAction::OpenReceiveFolder
            } else {
                SettingsAction::ChooseReceiveFolder
            };
            let _ = self.popup.reveal(
                Target::Settings(action),
                Models {
                    history: &self.history_page,
                    settings: &self.phone.settings,
                },
                now,
            );
        }
    }
}
