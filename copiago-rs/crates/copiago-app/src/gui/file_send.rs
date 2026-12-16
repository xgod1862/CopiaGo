//! PC file history is metadata only. Read the files off the UI thread after Send.
mod archive;
#[cfg(test)]
mod tests;
mod upload;
use crate::file_task::{Mode, Request, SourceStamp};
#[cfg(test)]
use crate::file_task::{Retry, Task};
#[cfg(test)]
use copiago_core::clip::FileWrite;

use super::Host;
use crate::window::WindowWaker;
use copiago_core::{
    clip::{Clip, FileDelivery, MAX_OUTBOUND_BYTES},
    diagnostic,
    files::human_size,
    i18n::{Message, message},
};
use copiago_ui::history::{FileHint, HistoryRowId, StatusTone};
use std::{
    collections::HashSet,
    fs,
    io::{self, Cursor, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Instant,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    GetDriveTypeW,
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use copiago_device::{DeviceCommand, Upload, UploadError, UploadProgress};
use tokio::sync::oneshot;

enum Payload {
    Inline(Vec<u8>, FileDelivery),
    Stream {
        file: fs::File,
        name: String,
        size: u64,
        bundle: bool,
    },
}
type Prepared = Result<Payload, PrepareError>;

struct ActiveUpload {
    row: HistoryRowId,
    id: u64,
    size: u64,
    started: Instant,
    bundle: bool,
    progress: Option<UploadProgress>,
    cancel: oneshot::Sender<()>,
}

#[derive(Debug, PartialEq, Eq)]
enum PrepareError {
    Io(io::ErrorKind, Option<i32>),
    WorkerExited,
    Empty,
    NonLocalDrive,
    Directory,
    ReparsePoint,
    Offline,
    Unsupported,
    NeedsShortcut,
    Cancelled,
    Storage,
    NoSpace(u64),
    Changed,
    Archive,
}

impl PrepareError {
    fn notice(&self) -> Message {
        match self {
            Self::Io(io::ErrorKind::NotFound, _) => {
                message!("找不到原文件，请重新选择文件")
            }
            Self::Io(io::ErrorKind::PermissionDenied, _) => {
                message!("无法读取文件，请检查电脑上的文件权限")
            }
            Self::Io(..) | Self::WorkerExited => message!("无法读取文件，请重新选择文件"),
            Self::Directory => message!("不能直接发送文件夹，请先在电脑上压缩为 ZIP"),
            Self::Offline => message!("请先把云端文件下载到电脑，再选择发送"),
            Self::NonLocalDrive | Self::ReparsePoint | Self::Unsupported => {
                message!("请先将文件另存到本机，再选择发送")
            }
            Self::NeedsShortcut => {
                message!("大文件需要「CopiaGo传文件」。添加快捷指令后，请重新发送")
            }
            Self::Cancelled => message!("已取消发送"),
            Self::NoSpace(bytes) => message!(
                "电脑临时目录空间不足，打包需要约 {size}",
                size = human_size(*bytes)
            ),
            Self::Storage => message!("无法创建临时 ZIP，请检查电脑临时目录的空间和权限"),
            Self::Empty => message!("发送空文件前，请在设置中开启「单文件打包为 ZIP」"),
            Self::Changed => message!("文件已更改，请重新选择文件"),
            Self::Archive => message!("打包失败，请重新选择文件"),
        }
    }
}
impl From<io::Error> for PrepareError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.kind(), err.raw_os_error())
    }
}

enum JobMessage {
    Packing(u64, u64),
    Ready(Prepared),
}

struct Job {
    row: HistoryRowId,
    id: u64,
    started: Instant,
    rx: mpsc::Receiver<JobMessage>,
    packing: Option<(u64, u64)>,
}

pub(super) struct FileSender {
    wake: WindowWaker,
    job: Option<Job>,
    upload: Option<ActiveUpload>,
    pub(super) first: bool,
    pub(super) target_epoch: u64,
}

impl FileSender {
    pub(super) fn new(wake: WindowWaker) -> Self {
        Self {
            wake,
            job: None,
            upload: None,
            first: false,
            target_epoch: 0,
        }
    }
    pub(super) fn cancel_row(&mut self, row: HistoryRowId) {
        if self.job.as_ref().is_some_and(|j| j.row == row)
            || self.upload.as_ref().is_some_and(|j| j.row == row)
        {
            self.cancel("row_deleted");
        }
    }

    pub(super) fn cancel(&mut self, reason: &'static str) -> Option<HistoryRowId> {
        if let Some(task) = self.upload.take() {
            diagnostic::event(format_args!(
                "event=file_upload id={} stage=cancel reason={reason} bundle={} queue_to_cancel_ms={} acknowledged={}",
                task.id,
                task.bundle,
                task.started.elapsed().as_millis(),
                task.progress.map_or(0, |p| p.acknowledged)
            ));
            let _ = task.cancel.send(());
            return Some(task.row);
        }
        let job = self.job.take()?;
        diagnostic::event(format_args!(
            "event=file_push id={} stage=prepare result=cancelled reason={reason} duration_ms={}",
            job.id,
            job.started.elapsed().as_millis()
        ));
        Some(job.row)
    }
}

impl Host<'_> {
    pub(super) fn record_files(&mut self, paths: &[PathBuf], now: Instant) {
        // Never auto-send file references, even if text/image push is enabled.
        if !self.settings.settings().pc_history {
            diagnostic::event(format_args!(
                "event=pc_files_recorded result=history_disabled"
            ));
            return;
        }
        let count = paths.len();
        let result = if !paths.iter().all(|p| normal_path(p)) {
            "unsupported_path"
        } else {
            match self.history.add_pc_files(paths) {
                Ok(true) => "inserted",
                Ok(false) => "duplicate",
                Err(e) => {
                    diagnostic::event(format_args!(
                        "event=history_write_failed kind=file error={:?} os_code={:?}",
                        e.kind(),
                        e.raw_os_error()
                    ));
                    "write_failed"
                }
            }
        };
        diagnostic::event(format_args!(
            "event=pc_files_recorded count={count} result={result}"
        ));
        if !matches!(result, "inserted" | "duplicate") {
            self.set_status(
                message!("无法记录文件，请复制本机文件"),
                StatusTone::Warning,
            );
        }
        if self.popup.visible() {
            self.refresh_entries();
            self.redraw(now);
        }
    }

    pub(super) fn prepare_files(
        &mut self,
        row: HistoryRowId,
        paths: Vec<PathBuf>,
        retry_zip: bool,
    ) {
        if self.sender.job.is_some() || self.sender.upload.is_some() || self.pushes.file_pending() {
            diagnostic::event(format_args!("event=file_push stage=prepare result=busy"));
            self.set_status(message!("文件正在发送，请稍候"), StatusTone::Muted);
            return;
        }
        let shortcut = !retry_zip && self.settings.settings().file_shortcut;
        let zip_single = retry_zip || self.settings.settings().zip_single_file;
        let (tx, rx) = mpsc::channel();
        let wake = self.sender.wake;
        let started = Instant::now();
        let id = self.pushes.allocate();
        diagnostic::event(format_args!(
            "event=file_push id={id} stage=prepare count={} shortcut={shortcut} zip_single={zip_single} retry_zip={retry_zip}",
            paths.len()
        ));
        let thread = thread::Builder::new()
            .name("file-send".into())
            .spawn(move || {
                let mut last = None;
                let request = Request::new(Some(row), paths, Mode::new(shortcut, zip_single));
                let result = archive::prepare_payload(
                    &request,
                    id,
                    || false,
                    |done, total| {
                        if last.is_none_or(|t: Instant| t.elapsed().as_millis() >= 200) {
                            tx.send(JobMessage::Packing(done, total))
                                .map_err(|_| PrepareError::Cancelled)?;
                            last = Some(Instant::now());
                            wake.file_answer();
                        }
                        Ok(())
                    },
                );
                if tx.send(JobMessage::Ready(result)).is_ok() && !wake.file_answer() {
                    diagnostic::event(format_args!(
                        "event=file_push id={id} stage=prepare result=wake_failed"
                    ));
                }
            });
        if let Err(err) = thread {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=prepare result=thread_failed error={:?} os_code={:?}",
                err.kind(),
                err.raw_os_error()
            ));
            self.set_status(message!("无法准备文件，请重试"), StatusTone::Warning);
            return;
        }
        self.sender.job = Some(Job {
            row,
            id,
            started,
            packing: None,
            rx,
        });
        self.history_page.sending(row);
        self.history_notice = None;
    }

    pub(super) fn preparation_pending(&self) -> bool {
        self.sender.job.is_some()
    }

    pub(super) fn file_prepared(&mut self, now: Instant) {
        let Some(mut job) = self.sender.job.take() else {
            return;
        };
        let mut changed = false;
        let result = loop {
            match job.rx.try_recv() {
                Ok(JobMessage::Ready(result)) => break result,
                Ok(JobMessage::Packing(done, total)) => {
                    job.packing = Some((done, total));
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.sender.job = Some(job);
                    if changed {
                        self.redraw(now);
                    }
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => break Err(PrepareError::WorkerExited),
            }
        };
        let Job {
            row, id, started, ..
        } = job;
        let ms = started.elapsed().as_millis();
        let phase = self.settings.connection().phase;
        let transport = match phase {
            copiago_ui::settings_page::ConnectionPhase::Connected { wireless }
                if !self.settings.forgetting() =>
            {
                if wireless {
                    "wifi"
                } else {
                    "usb"
                }
            }
            _ => {
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=enqueue result=disconnected duration_ms={ms}"
                ));
                self.history_page.send_failed(row);
                self.redraw(now);
                return;
            }
        };
        match result {
            Ok(Payload::Stream {
                file,
                name,
                size,
                bundle,
            }) => {
                let (cancel, rx) = oneshot::channel();
                let upload = Upload {
                    target_epoch: self.sender.target_epoch,
                    source: copiago_device::UploadSource::Single {
                        file,
                        name,
                        size,
                        receipt: None,
                    },
                    cancel: rx,
                };
                match self
                    .worker
                    .commands
                    .try_send(DeviceCommand::Upload(upload, id))
                {
                    Ok(()) => {
                        diagnostic::event(format_args!(
                            "event=file_upload id={id} stage=queued transport={transport} bundle={bundle} total={size} prepare_ms={ms}"
                        ));
                        self.sender.upload = Some(ActiveUpload {
                            row,
                            id,
                            size,
                            started: Instant::now(),
                            bundle,
                            progress: None,
                            cancel,
                        });
                    }
                    Err(error) => {
                        use tokio::sync::mpsc::error::TrySendError;
                        let reason = match error {
                            TrySendError::Full(_) => "full",
                            TrySendError::Closed(_) => "closed",
                        };
                        diagnostic::event(format_args!(
                            "event=file_upload id={id} stage=queue result=failed reason={reason} transport={transport} bundle={bundle} total={size} prepare_ms={ms}"
                        ));
                        self.history_page.send_failed(row);
                        self.report_send(message!("无法准备文件，请重试"));
                    }
                }
            }
            Ok(Payload::Inline(bytes, delivery)) => {
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=prepared mode={} bytes={} duration_ms={ms}",
                    delivery.label(),
                    bytes.len()
                ));
                self.enqueue(
                    id,
                    Clip::OutboundFile {
                        bytes,
                        delivery,
                        write: copiago_core::clip::FileWrite::for_target(self.sender.target_epoch),
                    },
                    copiago_core::settings::SyncKind::File,
                    Some(row),
                );
            }
            Err(err) => {
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=prepare result={err:?} duration_ms={ms}"
                ));
                if err == PrepareError::NeedsShortcut {
                    self.history_page.cancel_sending();
                    self.history_page.show_file_hint(row, FileHint::Setup);
                } else {
                    self.history_page.send_failed(row);
                }
                self.report_send(err.notice());
            }
        }
        self.redraw(now);
    }

    pub(super) fn sent_file(&mut self, id: u64, row: HistoryRowId, delivery: FileDelivery) {
        let (hint, notice) = match delivery {
            FileDelivery::Direct(_) => (
                FileHint::Paste,
                message!(
                    "在 iPhone 的「文件」里长按空白处粘贴。没有「粘贴」时，回电脑点「改发 ZIP」。"
                ),
            ),
            FileDelivery::Zip => (
                FileHint::Unzip,
                message!("在 iPhone 的「文件」里长按空白处粘贴，再轻点 ZIP 解压"),
            ),
            FileDelivery::Shortcut if std::mem::take(&mut self.sender.first) => (
                FileHint::FirstSave,
                message!(
                    "若 iPhone 询问能否保存文件，点「允许一次」或「始终允许」。缺少「CopiaGo传文件」时，可在电脑设置中重新添加快捷指令。"
                ),
            ),
            FileDelivery::Shortcut => (
                FileHint::Sent,
                message!(
                    "请在 iPhone 的「文件」中查看「我的 iPhone → 下载 → CopiaGo」。未找到文件时，可在 CopiaGo 设置中重新添加快捷指令。"
                ),
            ),
        };
        diagnostic::event(format_args!(
            "event=file_hint id={id} hint={hint:?} popup={} selected={} save=unconfirmed",
            self.popup.visible(),
            self.history_page.selected() == Some(row)
        ));
        if delivery == FileDelivery::Shortcut {
            self.history_page.shortcut_requested(row);
        } else {
            self.history_page.sent(row);
        }
        self.history_page.show_file_hint(row, hint);
        self.history_notice = None;
        if !self.popup.visible() {
            self.notify(
                &notice,
                false,
                copiago_win::tray::NotificationKind::Standard,
            );
        }
    }
}

fn normal_path(path: &Path) -> bool {
    let Some(s) = path.to_str() else { return false };
    let b = s.as_bytes();
    b.len() > 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b[2] == b'\\'
        && !s[3..].contains([':', '/', '\0', '\r', '\n'])
        && s[3..]
            .split('\\')
            .all(|part| !part.is_empty() && !part.ends_with([' ', '.']))
}

fn check_local_drive(path: &Path) -> Result<(), PrepareError> {
    if !normal_path(path) {
        return Err(PrepareError::Unsupported);
    }
    let drive = [path.to_str().unwrap().as_bytes()[0] as u16, 58, 92, 0];
    // SAFETY: drive is a NUL-terminated drive root. Reject remote drives and UNC.
    if !matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3) {
        return Err(PrepareError::NonLocalDrive);
    }
    Ok(())
}

/// Decide sharing before opening. A forced download must hold the same
/// write/delete protection even when the source has no bytes.
fn open_local(
    path: &Path,
    inline_limit: u64,
    force_stream: bool,
) -> Result<(fs::File, SourceStamp), PrepareError> {
    check_local_drive(path)?;
    let mut stream = force_stream;
    for component in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let meta = fs::symlink_metadata(component)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_OFFLINE != 0 {
            return Err(PrepareError::Offline);
        }
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(PrepareError::ReparsePoint);
        }
        if component == path && meta.len() > inline_limit {
            stream = true;
        }
        if component == path && meta.is_dir() {
            return Err(PrepareError::Directory);
        }
        if component == path && !meta.is_file() {
            return Err(PrepareError::Unsupported);
        }
    }
    let mut options = fs::OpenOptions::new();
    if stream {
        // No writes or replacements for the lifetime of a streaming download.
        options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
    }
    let file = options
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(PrepareError::Unsupported);
    }
    // Fail closed if a small source grew across the stream boundary before open.
    if !stream && meta.len() > inline_limit {
        return Err(PrepareError::Changed);
    }
    use std::{mem::MaybeUninit, os::windows::io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: the validated handle remains open and info is a writable output buffer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: the call succeeded and initialized the structure.
    let info = unsafe { info.assume_init() };
    // NTFS also records metadata changes, including restoration of a previous
    // write timestamp. Do not pre-read multi-GiB sources just to permit retry.
    let mut basic = MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // SAFETY: the file stays open, and the buffer size matches FileBasicInfo.
    let changed = if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            basic.as_mut_ptr().cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    } != 0
    {
        // SAFETY: the query succeeded.
        Some(unsafe { basic.assume_init() }.ChangeTime)
    } else {
        None
    };
    let stamp = SourceStamp {
        volume: info.dwVolumeSerialNumber,
        index: u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        created: meta.creation_time(),
        modified: meta.last_write_time(),
        changed,
        size: meta.len(),
    };
    Ok((file, stamp))
}
