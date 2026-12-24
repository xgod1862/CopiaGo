//! The in-app update: release check, verified download, installer hand-off for installed
//! copies, and a user-chosen save location for portable copies. Every step waits for a
//! button in the update card; nothing installs on its own.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

use copiago_core::{
    diagnostic,
    i18n::{Language, Message, message, tr},
};
use copiago_ui::settings_page::{UpdatePackage, UpdateStage, UpdateState};
use copiago_win::{
    dialog::{self, SaveRequest},
    update::{self, Asset, DownloadError, Release, ShortcutCheck, UpdateCheck, UpdateDownload},
};

use crate::{VERSION, window::WindowWaker};

/// Setup programs wait here, under the account's data directory, until they are run.
const DOWNLOAD_DIR: &str = "updates";

/// How this copy takes a new version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Channel {
    Installer,
    Portable,
    /// Isolated test instances only link to the release page.
    PageOnly,
}

enum Step {
    Available,
    Choosing(Receiver<Option<PathBuf>>),
    Downloading { job: UpdateDownload, path: PathBuf },
    Ready(PathBuf),
    Confirming(PathBuf),
    Installing,
    Saved(PathBuf),
    Failed(Message),
}

/// Something the host should react to beyond redrawing.
pub(super) enum UpdateEvent {
    /// The Save As dialog closed; the popup dismissed itself when the dialog took focus.
    DialogClosed,
    /// A download ended; worth a notification when the popup is hidden.
    Finished(Message),
}

pub(super) struct Updater {
    check: UpdateCheck,
    pub(super) shortcut: ShortcutCheck,
    channel: Channel,
    dir: PathBuf,
    waker: WindowWaker,
    release: Option<Release>,
    step: Step,
}

impl Updater {
    pub(super) fn start(
        data_dir: &Path,
        channel: Channel,
        enabled: bool,
        waker: WindowWaker,
    ) -> Self {
        let dir = data_dir.join(DOWNLOAD_DIR);
        // A setup program for a version that is now installed has done its job. Keep a newer
        // one: the user may have postponed installing it.
        prune(&dir, |name| {
            name.split('-').nth(2).is_some_and(|version| {
                !name.ends_with(".part") && update::is_newer(version, VERSION)
            })
        });
        Self {
            check: UpdateCheck::start(VERSION, enabled, move || waker.update()),
            shortcut: ShortcutCheck::start(data_dir, enabled, move || waker.update()),
            channel,
            dir,
            waker,
            release: None,
            step: Step::Available,
        }
    }

    pub(super) fn set_enabled(&mut self, enabled: bool) {
        self.check.set_enabled(enabled);
        self.shortcut.set_enabled(enabled);
        if !enabled {
            self.release = None;
            self.step = Step::Available;
        }
    }

    /// Call when the update waker fires: a check, a dialog or a download made progress.
    pub(super) fn poll(&mut self) -> Option<UpdateEvent> {
        self.shortcut.poll();
        let latest = self.check.release().cloned();
        if latest.as_ref().map(Release::version) != self.release.as_ref().map(Release::version) {
            self.release = latest;
            self.step = self.first_step();
        }
        match std::mem::replace(&mut self.step, Step::Available) {
            Step::Choosing(chosen) => match chosen.try_recv() {
                Ok(Some(path)) => {
                    self.begin_download(path);
                    Some(UpdateEvent::DialogClosed)
                }
                Ok(None) | Err(TryRecvError::Disconnected) => Some(UpdateEvent::DialogClosed),
                Err(TryRecvError::Empty) => {
                    self.step = Step::Choosing(chosen);
                    None
                }
            },
            Step::Downloading { mut job, path } => match job.poll() {
                None => {
                    self.step = Step::Downloading { job, path };
                    None
                }
                Some(outcome) => self.finish_download(outcome, path),
            },
            step => {
                self.step = step;
                None
            }
        }
    }

    pub(super) fn state(&self) -> Option<UpdateState> {
        let release = self.release.as_ref()?;
        let (package, size) = match (self.channel, self.asset()) {
            (Channel::Installer, Some(asset)) => (UpdatePackage::Installer, asset.size()),
            (Channel::Portable, Some(asset)) => (UpdatePackage::Portable, asset.size()),
            _ => (UpdatePackage::Page, 0),
        };
        let stage = match &self.step {
            Step::Available => UpdateStage::Available,
            Step::Choosing(_) => UpdateStage::Choosing,
            Step::Downloading { job, .. } => UpdateStage::Downloading {
                received: job.received(),
            },
            Step::Ready(_) => UpdateStage::Ready,
            Step::Confirming(_) => UpdateStage::Confirming,
            Step::Installing => UpdateStage::Installing,
            Step::Saved(path) => UpdateStage::Saved {
                path: path.display().to_string(),
            },
            Step::Failed(reason) => UpdateStage::Failed(reason.clone()),
        };
        Some(UpdateState {
            version: release.version().to_owned(),
            size,
            package,
            stage,
        })
    }

    /// Installed copies download into the data directory; portable copies first ask where
    /// to save the ZIP.
    pub(super) fn download(&mut self, language: Language) {
        let Some(asset) = self.asset() else {
            return;
        };
        match self.channel {
            Channel::Installer => {
                let path = self.dir.join(asset.name());
                if let Err(error) = fs::create_dir_all(&self.dir) {
                    super::report_error("update_dir", &error);
                    self.step = Step::Failed(message!("无法保存下载的文件"));
                    return;
                }
                self.begin_download(path);
            }
            Channel::Portable => {
                let (send, chosen) = mpsc::channel();
                let waker = self.waker;
                let request = SaveRequest {
                    title: tr!(language, "保存 CopiaGo 新版本").into_owned(),
                    file_name: asset.name().to_owned(),
                    type_name: tr!(language, "ZIP 压缩包").into_owned(),
                    extension: "zip".to_owned(),
                };
                let shown = dialog::save_file(request, move |path| {
                    if send.send(path).is_ok() {
                        waker.update();
                    }
                });
                self.step = match shown {
                    Ok(()) => Step::Choosing(chosen),
                    Err(error) => {
                        super::report_error("update_dialog", &error);
                        Step::Failed(message!("无法保存下载的文件"))
                    }
                };
            }
            Channel::PageOnly => {}
        }
    }

    pub(super) fn cancel(&mut self) {
        self.step = match std::mem::replace(&mut self.step, Step::Available) {
            Step::Downloading { .. } => {
                diagnostic::event(format_args!("event=update_download_canceled"));
                Step::Available
            }
            Step::Confirming(path) => Step::Ready(path),
            step => step,
        };
    }

    pub(super) fn request_install(&mut self) {
        if let Step::Ready(path) = std::mem::replace(&mut self.step, Step::Available) {
            self.step = Step::Confirming(path);
        }
    }

    /// Verifies the setup program again and starts it. On success the host must exit so
    /// the installer can replace this executable.
    pub(super) fn confirm_install(&mut self) -> bool {
        let Step::Confirming(path) = std::mem::replace(&mut self.step, Step::Available) else {
            return false;
        };
        let verified = self
            .asset()
            .is_some_and(|asset| update::verify(asset, &path).unwrap_or(false));
        if !verified {
            let _ = fs::remove_file(&path);
            self.step = Step::Failed(message!("安装包校验失败，请重新下载"));
            return false;
        }
        match update::launch_installer(&path) {
            Ok(()) => {
                diagnostic::event(format_args!("event=update_installer_started"));
                self.step = Step::Installing;
                true
            }
            Err(error) => {
                super::report_error("update_install", &error);
                self.step = Step::Failed(message!("无法启动安装程序"));
                false
            }
        }
    }

    pub(super) fn reveal(&self) -> Result<(), Message> {
        match &self.step {
            Step::Saved(path) => update::reveal_in_folder(path).map_err(|error| {
                super::report_error("update_reveal", &error);
                message!("无法打开文件夹")
            }),
            _ => Ok(()),
        }
    }

    pub(super) fn open_page(&mut self) -> io::Result<()> {
        self.release.as_ref().map_or(Ok(()), Release::open)
    }

    fn asset(&self) -> Option<&Asset> {
        let release = self.release.as_ref()?;
        match self.channel {
            Channel::Installer => release.installer(),
            Channel::Portable => release.portable(),
            Channel::PageOnly => None,
        }
    }

    /// A setup program kept from an earlier session is offered for installation again; it is
    /// verified before it runs. Anything else in the download folder is stale.
    fn first_step(&self) -> Step {
        let keep = match (self.channel, self.asset()) {
            (Channel::Installer, Some(asset)) => Some((asset.name().to_owned(), asset.size())),
            _ => None,
        };
        prune(&self.dir, |name| {
            keep.as_ref().is_some_and(|(kept, _)| kept == name)
        });
        if let Some((name, size)) = keep {
            let path = self.dir.join(name);
            if fs::metadata(&path).is_ok_and(|metadata| metadata.len() == size) {
                return Step::Ready(path);
            }
        }
        Step::Available
    }

    fn begin_download(&mut self, path: PathBuf) {
        let Some(asset) = self.asset() else {
            return;
        };
        let waker = self.waker;
        self.step = match UpdateDownload::start(asset, path.clone(), move || waker.update()) {
            Ok(job) => {
                diagnostic::event(format_args!(
                    "event=update_download_started channel={:?} bytes={}",
                    self.channel,
                    asset.size()
                ));
                Step::Downloading { job, path }
            }
            Err(error) => {
                super::report_error("update_download", &error);
                Step::Failed(message!("下载失败，请检查网络后重试"))
            }
        };
    }

    fn finish_download(
        &mut self,
        outcome: Result<(), DownloadError>,
        path: PathBuf,
    ) -> Option<UpdateEvent> {
        let version = self.release.as_ref()?.version().to_owned();
        diagnostic::event(format_args!(
            "event=update_download_finished result={outcome:?}"
        ));
        if outcome == Err(DownloadError::Canceled) {
            return None;
        }
        let (step, notice) = match outcome {
            Ok(()) if self.channel == Channel::Portable => (
                Step::Saved(path),
                message!(
                    "CopiaGo {version} 已保存，打开设置查看下一步",
                    version = version
                ),
            ),
            Ok(()) => (
                Step::Ready(path),
                message!(
                    "CopiaGo {version} 已下载，打开设置即可安装",
                    version = version
                ),
            ),
            Err(error) => (
                Step::Failed(match error {
                    DownloadError::Verification => message!("下载的文件校验失败，请重试"),
                    DownloadError::Storage => message!("无法保存下载的文件"),
                    _ => message!("下载失败，请检查网络后重试"),
                }),
                message!("CopiaGo 新版本下载失败"),
            ),
        };
        self.step = step;
        Some(UpdateEvent::Finished(notice))
    }
}

/// Removes files in the download folder for which `keep` is false. Errors are harmless: the
/// next start tries again.
fn prune(dir: &Path, keep: impl Fn(&str) -> bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if entry.file_type().is_ok_and(|kind| kind.is_file()) && !name.to_str().is_some_and(&keep) {
            let _ = fs::remove_file(entry.path());
        }
    }
}
