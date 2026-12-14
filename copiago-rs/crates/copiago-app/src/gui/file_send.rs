//! PC file history is metadata only. Read the files off the UI thread after Send.
#[cfg(test)]
mod tests;

use super::Host;
use crate::window::WindowWaker;
use copiago_core::{
    clip::{Clip, FileDelivery, MAX_OUTBOUND_BYTES},
    diagnostic,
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

type Prepared = Result<(Vec<u8>, FileDelivery), PrepareError>;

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
    TooLarge {
        bytes: u64,
        packed: bool,
        multiple: bool,
    },
    Changed,
    Archive,
}

impl PrepareError {
    fn notice(&self) -> Message {
        match self {
            Self::Io(io::ErrorKind::NotFound, _) => {
                message!("找不到原文件，请在电脑上重新复制文件")
            }
            Self::Io(io::ErrorKind::PermissionDenied, _) => {
                message!("无法读取文件，请检查电脑上的文件权限")
            }
            Self::Io(..) | Self::WorkerExited => message!("无法读取文件，请在电脑上重新复制"),
            Self::Directory => message!("不能直接发送文件夹，请先在电脑上压缩为 ZIP"),
            Self::Offline => message!("请先把云端文件下载到电脑，再复制发送"),
            Self::NonLocalDrive | Self::ReparsePoint | Self::Unsupported => {
                message!("请先将文件另存到本机，再复制发送")
            }
            Self::TooLarge { bytes, .. } => message!(
                "文件过大：{size}，上限 32 MiB",
                size = format!("{:.1} MiB", *bytes as f64 / 1048576.0)
            ),
            Self::Empty => message!("发送空文件前，请在设置中开启「单文件打包为 ZIP」"),
            Self::Changed => message!("文件已更改，请重新复制"),
            Self::Archive => message!("打包失败，请重新复制"),
        }
    }
}
impl From<io::Error> for PrepareError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.kind(), err.raw_os_error())
    }
}

struct Job {
    row: HistoryRowId,
    id: u64,
    started: Instant,
    rx: mpsc::Receiver<Prepared>,
}

pub(super) struct FileSender {
    wake: WindowWaker,
    job: Option<Job>,
    pub(super) first: bool,
}

impl FileSender {
    pub(super) fn new(wake: WindowWaker) -> Self {
        Self {
            wake,
            job: None,
            first: false,
        }
    }
    pub(super) fn cancel_row(&mut self, row: HistoryRowId) {
        if self.job.as_ref().is_some_and(|j| j.row == row) {
            self.cancel("row_deleted");
        }
    }

    pub(super) fn cancel(&mut self, reason: &'static str) -> Option<HistoryRowId> {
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
        if self.sender.job.is_some() || self.pushes.file_pending() {
            diagnostic::event(format_args!("event=file_push stage=prepare result=busy"));
            self.set_status(message!("文件正在发送，请稍候"), StatusTone::Muted);
            return;
        }
        let shortcut = !retry_zip && self.settings.settings().file_shortcut;
        let zip_single = retry_zip || self.settings.settings().zip_single_file;
        let (tx, rx) = mpsc::sync_channel(1);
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
                let result = prepare(&paths, shortcut, zip_single, id);
                if tx.send(result).is_ok() && !wake.file_answer() {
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
            rx,
        });
        self.history_page.sending(row);
        self.history_notice = None;
    }

    pub(super) fn preparation_pending(&self) -> bool {
        self.sender.job.is_some()
    }

    pub(super) fn file_prepared(&mut self, now: Instant) {
        let Some(job) = self.sender.job.take() else {
            return;
        };
        let result = match job.rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => {
                self.sender.job = Some(job);
                return;
            }
            Err(mpsc::TryRecvError::Disconnected) => Err(PrepareError::WorkerExited),
        };
        let Job {
            row, id, started, ..
        } = job;
        let ms = started.elapsed().as_millis();
        if self.settings.forgetting()
            || !matches!(
                self.settings.connection().phase,
                copiago_ui::settings_page::ConnectionPhase::Connected { .. }
            )
        {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=enqueue result=disconnected duration_ms={ms}"
            ));
            self.history_page.send_failed(row);
            self.redraw(now);
            return;
        }
        match result {
            Ok((bytes, delivery)) => {
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=prepared mode={} bytes={} duration_ms={ms}",
                    delivery.label(),
                    bytes.len()
                ));
                self.enqueue(
                    id,
                    Clip::OutboundFile { bytes, delivery },
                    copiago_core::settings::SyncKind::File,
                    Some(row),
                );
            }
            Err(err) => {
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=prepare result={err:?} duration_ms={ms}"
                ));
                self.history_page.send_failed(row);
                if let PrepareError::TooLarge {
                    bytes,
                    packed,
                    multiple,
                } = err
                {
                    diagnostic::event(format_args!(
                        "event=file_limit id={id} bytes={bytes} limit_bytes={MAX_OUTBOUND_BYTES} packed={packed} multiple={multiple}"
                    ));
                    self.history_page.show_file_hint(
                        row,
                        FileHint::TooLarge {
                            bytes,
                            packed,
                            multiple,
                        },
                    );
                    if self.popup.visible()
                        && self.popup.screen() == super::Screen::History
                        && self.history_page.selected() == Some(row)
                    {
                        self.history_notice = None;
                    } else {
                        self.report_send(err.notice());
                    }
                } else {
                    self.report_send(err.notice());
                }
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
                    "若 iPhone 询问能否保存文件，点「允许一次」或「始终允许」。缺少「CopiaGo收文件」时，可在电脑设置中重新添加快捷指令。"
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

fn local_file(path: &Path) -> Result<fs::File, PrepareError> {
    if !normal_path(path) {
        return Err(PrepareError::Unsupported);
    }
    let drive = [path.to_str().unwrap().as_bytes()[0] as u16, 58, 92, 0];
    // SAFETY: drive is a NUL-terminated drive root. Reject remote drives and UNC.
    if !matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3) {
        return Err(PrepareError::NonLocalDrive);
    }
    for component in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let meta = fs::symlink_metadata(component)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_OFFLINE != 0 {
            return Err(PrepareError::Offline);
        }
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(PrepareError::ReparsePoint);
        }
        if component == path && meta.is_dir() {
            return Err(PrepareError::Directory);
        }
        if component == path && !meta.is_file() {
            return Err(PrepareError::Unsupported);
        }
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(PrepareError::Unsupported);
    }
    Ok(file)
}

fn read_local(path: &Path, remaining: usize) -> Result<Vec<u8>, PrepareError> {
    let mut file = local_file(path)?;
    let before = file.metadata()?;
    if before.len() > remaining as u64 {
        let multiple = before.len() <= MAX_OUTBOUND_BYTES as u64;
        let bytes = if multiple {
            (MAX_OUTBOUND_BYTES - remaining) as u64 + before.len()
        } else {
            before.len()
        };
        return Err(PrepareError::TooLarge {
            bytes,
            packed: false,
            multiple,
        });
    }
    let mut bytes = Vec::with_capacity(before.len() as usize);
    (&mut file).take(before.len() + 1).read_to_end(&mut bytes)?;
    if before.len() != bytes.len() as u64
        || before.last_write_time() != file.metadata()?.last_write_time()
    {
        return Err(PrepareError::Changed);
    }
    Ok(bytes)
}

fn prepare(paths: &[PathBuf], shortcut: bool, zip_single: bool, id: u64) -> Prepared {
    if !(1..=128).contains(&paths.len()) {
        return Err(PrepareError::Unsupported);
    }
    let mut names = HashSet::new();
    let mut renamed = 0;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut remaining = MAX_OUTBOUND_BYTES;
    for (index, path) in paths.iter().enumerate() {
        let name = path
            .file_name()
            .and_then(|x| x.to_str())
            .ok_or(PrepareError::Unsupported)?;
        let data = read_local(path, remaining).inspect_err(|_| {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=read result=failed item={} bytes_before_failure={}",
                index + 1,
                MAX_OUTBOUND_BYTES - remaining
            ))
        })?;
        if !shortcut && !zip_single && paths.len() == 1 {
            if data.is_empty() {
                return Err(PrepareError::Empty);
            }
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let uti = copiago_core::clip::FILE_TYPES
                .iter()
                .find_map(|&(suffix, ty)| ext.eq_ignore_ascii_case(suffix).then_some(ty))
                .unwrap_or("public.data");
            return Ok((data, FileDelivery::Direct(uti)));
        }
        remaining -= data.len();
        // ZIP entries never contain paths. Keep both files on case-insensitive volumes.
        let mut unique = name.to_owned();
        let mut n = 2;
        while !names.insert(unique.to_lowercase()) {
            unique = match name.rsplit_once('.') {
                Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
                _ => format!("{name} ({n})"),
            };
            n += 1;
        }
        if n > 2 {
            renamed += 1;
        }
        zip.start_file(unique, opts)
            .map_err(|_| PrepareError::Archive)?;
        zip.write_all(&data).map_err(|_| PrepareError::Archive)?;
    }
    diagnostic::event(format_args!(
        "event=file_push id={id} stage=archive input_bytes={} renamed={}",
        MAX_OUTBOUND_BYTES - remaining,
        renamed
    ));
    let mut data = zip
        .finish()
        .map_err(|_| PrepareError::Archive)?
        .into_inner();
    if data.len() > MAX_OUTBOUND_BYTES {
        return Err(PrepareError::TooLarge {
            bytes: data.len() as u64,
            packed: true,
            multiple: paths.len() > 1,
        });
    }
    data.shrink_to_fit();
    Ok((
        data,
        if shortcut {
            FileDelivery::Shortcut
        } else {
            FileDelivery::Zip
        },
    ))
}
