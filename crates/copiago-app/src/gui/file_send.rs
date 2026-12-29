//! Both the tray picker and PC history submit explicit, in-memory send requests.
mod album;
mod archive;
mod batch;
mod card;
mod picker;
mod share;
pub(super) use picker::Picker;
pub(super) use share::Share;
#[cfg(test)]
mod tests;
mod upload;

use super::Host;
use crate::file_task::{HistoryOrigin, Mode, Request, Retry, SourceStamp, Task};
use crate::window::WindowWaker;
use copiago_core::{
    clip::{Clip, FileDelivery, FileWrite, MAX_OUTBOUND_BYTES},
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

use copiago_device::{
    Batch, BatchFile, DeviceCommand, ItemResult, SaveReceipt, SaveResult, Upload, UploadError,
    UploadProgress, UploadSource,
};
use tokio::sync::{
    mpsc::{UnboundedReceiver, error::TryRecvError, unbounded_channel},
    oneshot,
};

enum Payload {
    Batch(Vec<BatchFile>),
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
    size: u64,
    started: Instant,
    bundle: bool,
    receipt: Option<SaveReceipt>,
    progress: Option<UploadProgress>,
    cancel: Option<oneshot::Sender<()>>,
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
    InvalidShortcutName,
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
            Self::InvalidShortcutName => message!("快捷指令不支持此文件名，请重命名后重新选择"),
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

/// Only the first preparation of a local selection may return to the
/// reconnect / QR choice. A retry can already have successful siblings.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SendStart {
    Local,
    Private,
    Retry(u64),
}

struct Job {
    start: SendStart,
    started: Instant,
    rx: UnboundedReceiver<JobMessage>,
    packing: Option<(u64, u64)>,
}

enum Phase {
    Preparing(Job),
    Upload(ActiveUpload),
    Inline(InlineWrite),
}

struct InlineWrite {
    started: Instant,
    write: FileWrite,
}

impl Drop for InlineWrite {
    fn drop(&mut self) {
        // Also invalidate a queued command on disconnect or retirement.
        self.write.cancel();
    }
}

pub(super) struct FileSender {
    wake: WindowWaker,
    batch: Option<Batch>,
    destination: Option<album::Choice>,
    interrupted: Option<Request<HistoryRowId>>,
    task: Task<HistoryRowId, Phase, (Message, StatusTone)>,
    pub(super) first: bool,
    show_busy: bool,
    paste_result: Option<u64>,
    pub(super) target_epoch: u64,
    /// Even a quick reconnect to the same paired device invalidates open prompts.
    pub(super) connection_serial: u64,
    track: card::CardTrack,
}

impl FileSender {
    pub(super) fn new(wake: WindowWaker) -> Self {
        Self {
            wake,
            batch: None,
            destination: None,
            interrupted: None,
            task: Task::Idle,
            first: false,
            show_busy: false,
            paste_result: None,
            target_epoch: 0,
            connection_serial: 0,
            track: card::CardTrack::default(),
        }
    }

    pub(super) fn result_for_row(&self, row: HistoryRowId) -> Option<u64> {
        match self.task {
            Task::Finished {
                id,
                row: Some(source),
                ..
            } if row == source => Some(id),
            _ => None,
        }
    }

    pub(super) fn detach_source(&mut self) -> Option<HistoryRowId> {
        let Task::Active { request, .. } = &self.task else {
            return None;
        };
        let row = request.row;
        self.task.detach_source();
        row
    }

    pub(super) fn switch_target(&mut self, epoch: u64) {
        self.target_epoch = epoch;
        self.cancel("target_changed");
        self.paste_result = None;
        diagnostic::event(format_args!("event=file_target_changed"));
    }

    /// Decide before displaying a cancellation notice. The worker can claim
    /// the file between the last panel redraw and the button release.
    pub(super) fn cancel_before_write(&self) -> bool {
        match &self.task {
            Task::Active {
                phase: Phase::Inline(inline),
                ..
            } => inline.write.cancel(),
            Task::Active {
                phase: Phase::Upload(upload),
                ..
            } => upload
                .receipt
                .as_ref()
                .is_none_or(SaveReceipt::prevent_final_write),
            _ => true,
        }
    }

    pub(super) fn cancel(&mut self, reason: &'static str) -> Option<HistoryRowId> {
        self.destination = None;
        self.interrupted = None;
        self.cancel_task(reason)
    }

    /// Disconnecting invalidates consent, even if the same iPhone reconnects
    /// immediately. Keep an open destination channel or an unsent disk selection.
    fn disconnected(&mut self) -> Option<HistoryRowId> {
        self.connection_serial = self.connection_serial.wrapping_add(1);
        let Task::Active {
            phase: Phase::Preparing(job),
            request,
            ..
        } = &self.task
        else {
            return None;
        };
        if job.start != SendStart::Local {
            return None;
        }
        self.interrupted = Some(request.clone());
        self.cancel_task("disconnected")
    }

    fn cancel_task(&mut self, reason: &'static str) -> Option<HistoryRowId> {
        if let Some(batch) = self.batch.take() {
            if let Task::Active {
                phase: Phase::Upload(upload),
                ..
            } = &mut self.task
                && let Some(stop) = upload.cancel.take()
            {
                let _ = stop.send(());
            }
            batch.cancel();
        }
        // Dropping a Job closes the packing channel. Dropping an Upload closes
        // its oneshot, which also cancels an upload still in the device queue.
        let Task::Active { id, request, phase } = self.task.retire() else {
            return None;
        };
        if let Phase::Upload(task) = &phase
            && let Some(receipt) = &task.receipt
        {
            receipt.cancel();
        }
        match phase {
            Phase::Upload(task) => diagnostic::event(format_args!(
                "event=file_upload id={id} stage=cancel reason={reason} bundle={} queue_to_cancel_ms={} acknowledged={} total={}",
                task.bundle,
                task.started.elapsed().as_millis(),
                task.progress.map_or(0, |p| p.acknowledged),
                task.size
            )),
            Phase::Preparing(job) => diagnostic::event(format_args!(
                "event=file_push id={id} stage=prepare result=cancelled reason={reason} duration_ms={}",
                job.started.elapsed().as_millis()
            )),
            Phase::Inline(inline) => {
                let outcome = if inline.write.cancel() {
                    "cancelled"
                } else {
                    "committed"
                };
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=inline result={outcome} reason={reason} duration_ms={}",
                    inline.started.elapsed().as_millis()
                ));
            }
        }
        request.row
    }
}

impl Host<'_> {
    pub(super) fn file_origin(
        &self,
        rows: impl IntoIterator<Item = HistoryRowId>,
    ) -> Option<HistoryOrigin<HistoryRowId>> {
        HistoryOrigin::capture(rows, |row| self.history_page.file_source_revision(row))
    }

    /// History may have been pruned while a native confirmation was open.
    /// Never silently narrow a previously confirmed selection.
    pub(super) fn check_file_history(&mut self, request: &Request<HistoryRowId>) -> bool {
        let Some(origin) = &request.origin else {
            return true;
        };
        if !self.popup.visible() {
            self.refresh_entries();
        }
        if origin.current(|row| self.history_page.file_source_revision(row)) {
            return true;
        }
        self.report_send(message!("历史记录已变化，请重新选择文件"));
        false
    }

    pub(super) fn remove_file_history(&mut self, row: Option<HistoryRowId>) {
        self.phone.outgoing.revoke_history_image(row);
        let interrupted = self.phone.sender.interrupted.take_if(|files| {
            files
                .origin
                .as_ref()
                .is_some_and(|origin| origin.affected(row))
        });
        if self.phone.sender.revoke_destination(row) || interrupted.is_some() {
            self.report_send(message!("历史记录已变化，请重新选择文件"));
        }
        if !self.phone.sender.task.belongs_to_history(row) {
            return;
        }
        if self.phone.sender.batch.is_some()
            && let Task::Active { id, .. } = self.phone.sender.task
        {
            // Freeze partial results before retiring the selected paths.
            self.finish_batch(id, None, "history_removed");
            self.phone.sender.batch = None;
            if let Task::Finished { row, retry, .. } = &mut self.phone.sender.task {
                *row = None;
                *retry = None;
            }
        } else if !self.phone.sender.cancel_before_write() {
            self.phone.sender.task.detach_source();
        } else {
            // A finished retry and an unrelated destination dialog can coexist.
            let other_choice = self.phone.sender.destination.take();
            // The next send may already have an unrelated destination prompt.
            // revoke_destination above handles its own history dependencies.
            self.phone.sender.cancel_task("history_removed");
            self.phone.sender.destination = other_choice;
        }
    }

    pub(super) fn record_files(&mut self, paths: &[PathBuf], now: Instant) {
        // Never auto-send file references, even if text/image push is enabled.
        if !self.phone.settings.settings().pc_history {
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

    fn can_start_file(&mut self) -> bool {
        let (reason, notice) = if self.picker.is_some() {
            ("picker", message!("请先完成文件选择"))
        } else if self.phone.file_busy() {
            ("busy", message!("文件正在发送，请稍候"))
        } else if self.phone.settings.forgetting()
            || !matches!(
                self.phone.settings.connection().phase,
                copiago_ui::settings_page::ConnectionPhase::Connected { .. }
            )
        {
            ("disconnected", message!("iPhone 未连接，无法发送"))
        } else {
            return true;
        };
        diagnostic::event(format_args!(
            "event=file_push stage=preflight result={reason}"
        ));
        if self.phone.sender.task.busy() {
            self.phone.sender.show_busy = true;
        } else {
            self.report_send(notice);
        }
        false
    }

    pub(super) fn delivery_mode(phone: &super::Phone) -> Mode {
        let settings = phone.settings.settings();
        if settings.file_shortcut && settings.unified_file_shortcut {
            Mode::Unified
        } else {
            Mode::new(settings.file_shortcut, settings.zip_single_file)
        }
    }

    pub(super) fn send_request(&mut self, request: Request<HistoryRowId>) {
        self.send_selected(request, SendStart::Local);
    }

    pub(super) fn forward_received(&mut self, request: Request<HistoryRowId>) {
        self.send_selected(request, SendStart::Private);
    }

    fn send_selected(&mut self, mut request: Request<HistoryRowId>, start: SendStart) {
        request.mode = Self::delivery_mode(&self.phone);
        if self.phone.settings.settings().save_photos
            && request.mode == Mode::Unified
            && self.ask_photo_destination(&mut request, start)
        {
            return;
        }
        self.start_file(request, None, start);
    }

    fn plan_batch(request: &Request<HistoryRowId>) -> Option<Batch> {
        let batch = crate::file_task::batch_names(
            &request.paths,
            request.mode,
            request.row.is_none(),
            std::env::var("COPIAGO_BATCH").as_deref() == Ok("1"),
        );
        let batch = Batch::new(batch?)?;
        Some(if request.save_photos {
            batch.with_photos()
        } else {
            batch
        })
    }

    pub(super) fn retry_file(&mut self, id: u64) {
        if self.phone.sender.batch.is_none()
            && let Some(request) = self.phone.sender.task.retry(id)
        {
            self.start_file(request, None, SendStart::Retry(id));
        }
    }

    pub(super) fn dismiss_file(&mut self, id: u64) {
        if self.phone.sender.task.dismiss(id) {
            self.phone.sender.batch = None;
            self.history_page.clear_file_hint();
            diagnostic::event(format_args!("event=file_push id={id} stage=dismiss"));
        }
    }

    fn start_file(
        &mut self,
        request: Request<HistoryRowId>,
        batch: Option<Batch>,
        start: SendStart,
    ) {
        // All paths, including an album confirmation and both retry actions,
        // pass this point before opening the files or allocating an upload.
        if !self.check_file_history(&request) || !self.can_start_file() {
            return;
        }
        let previous = match start {
            SendStart::Retry(id) => Some(id),
            SendStart::Local | SendStart::Private => None,
        };
        let batch = batch.or_else(|| Self::plan_batch(&request));
        // Even one Photos item needs a per-item destination and a retained
        // receipt on retry. Ordinary single files keep their existing UI.
        self.phone.sender.batch = batch
            .clone()
            .filter(|b| request.save_photos || b.results().len() > 1);
        let (tx, rx) = unbounded_channel();
        let wake = self.phone.sender.wake;
        let started = Instant::now();
        let id = self.phone.pushes.allocate();
        self.phone.sender.track.history_revision = request
            .row
            .and_then(|row| self.history_page.file_revision(row));
        if request.save_photos && !request.auto_photos {
            // Explicit history sends should expose receipts and recovery even
            // when opened under Images. Background sync keeps the user's filter.
            self.history_page.show_file_tasks();
        }
        self.phone.sender.track.start(
            id,
            &request,
            batch.as_ref(),
            previous,
            self.phone.settings.language(),
        );
        if let Some(previous) = previous {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=retry previous_id={previous} mode={:?}",
                request.mode
            ));
        }
        diagnostic::event(format_args!(
            "event=file_push id={id} stage=prepare count={} mode={:?} history={}",
            batch
                .as_ref()
                .map_or(request.paths.len(), |b| b.indices().len()),
            request.mode,
            request.row.is_some()
        ));
        self.invalidate_paste();
        self.history_page.clear_file_hint();
        if let Some(row) = request.row {
            self.history_page.sending(row);
        }
        self.history_notice = None;
        self.phone.sender.paste_result = None;
        self.phone.sender.show_busy = false;
        self.phone.sender.task = Task::Active {
            id,
            request: request.clone(),
            phase: Phase::Preparing(Job {
                start,
                started,
                rx,
                packing: None,
            }),
        };
        if !(1..=128).contains(&request.paths.len()) {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=prepare result=invalid_count"
            ));
            self.fail_file(id, message!("一次请选择 1 到 128 个文件"), None);
            return;
        }
        let thread = thread::Builder::new()
            .name("file-send".into())
            .spawn(move || {
                let mut last = None;
                let mut request = request;
                let result = if request.images.is_some()
                    && (batch.is_none() || !request.save_photos || request.mode != Mode::Unified)
                {
                    Err(PrepareError::Unsupported)
                } else if let Err(error) = resolve_saved(&mut request) {
                    Err(error)
                } else if let Some(batch) = batch {
                    batch::prepare(&request, &batch, || tx.is_closed())
                } else if request.mode == Mode::Unified {
                    Err(PrepareError::Unsupported)
                } else {
                    archive::prepare_payload(
                        &request,
                        id,
                        || tx.is_closed(),
                        |done, total| {
                            if last.is_none_or(|t: Instant| t.elapsed().as_millis() >= 200) {
                                tx.send(JobMessage::Packing(done, total))
                                    .map_err(|_| PrepareError::Cancelled)?;
                                last = Some(Instant::now());
                                wake.file_answer();
                            }
                            Ok(())
                        },
                    )
                };
                drop(request);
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
            self.fail_file(id, message!("无法准备文件，请重试"), Some(Retry::Same));
        }
    }
}
impl super::phones::Phone {
    pub(super) fn file_busy(&self) -> bool {
        self.sender.destination.is_some()
            || self.sender.interrupted.is_some()
            || self.sender.task.busy()
            || self.pushes.file_pending()
    }
}

impl FileSender {
    pub(super) fn has_photos(&self) -> bool {
        self.destination.is_some()
            || match &self.task {
                Task::Active { request, .. }
                | Task::Finished {
                    retry: Some((_, request)),
                    ..
                } => request.save_photos,
                _ => false,
            }
    }

    pub(super) fn owns(&self, task: u64) -> bool {
        matches!(self.task, Task::Active{id,..}|Task::Finished{id,..} if id==task)
    }
    pub(super) fn preparing(&self) -> bool {
        self.interrupted.is_some()
            || self.destination.is_some()
            || matches!(
                self.task,
                Task::Active {
                    phase: Phase::Preparing(_),
                    ..
                }
            )
    }
}
impl Host<'_> {
    pub(super) fn file_prepared(&mut self, now: Instant) {
        if !self.explorer.confirming()
            && let Some(files) = self.phone.sender.interrupted.take()
        {
            self.reconfirm_local_send(files);
            return;
        }
        if self.phone.sender.destination.is_some() {
            self.poll_photo_destination();
            return;
        }
        let Task::Active {
            id,
            phase: Phase::Preparing(job),
            request,
        } = &mut self.phone.sender.task
        else {
            return;
        };
        let id = *id;
        let unified = request.mode == Mode::Unified;
        let mut changed = false;
        let result = loop {
            match job.rx.try_recv() {
                Ok(JobMessage::Ready(result)) => break result,
                Ok(JobMessage::Packing(done, total)) => {
                    job.packing = Some((done, total));
                    changed = true;
                }
                Err(TryRecvError::Empty) => {
                    if changed {
                        self.redraw(now);
                    }
                    return;
                }
                Err(TryRecvError::Disconnected) => break Err(PrepareError::WorkerExited),
            }
        };
        let ms = job.started.elapsed().as_millis();
        let phase = self.phone.settings.connection().phase;
        let transport = match phase {
            copiago_ui::settings_page::ConnectionPhase::Connected { wireless }
                if !self.phone.settings.forgetting() =>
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
                self.fail_file(
                    id,
                    upload::upload_error(UploadError::Disconnected),
                    Some(Retry::Same),
                );
                self.redraw(now);
                return;
            }
        };
        match result {
            Ok(payload @ (Payload::Stream { .. } | Payload::Batch(_))) => {
                let (cancel, rx) = oneshot::channel();
                let (source, size, bundle, receipt) = match payload {
                    Payload::Stream {
                        file,
                        name,
                        size,
                        bundle,
                    } => {
                        let receipt = Some(SaveReceipt::from_env());
                        (
                            UploadSource::Single {
                                file,
                                name,
                                size,
                                receipt: receipt.clone(),
                            },
                            size,
                            bundle,
                            receipt,
                        )
                    }
                    Payload::Batch(files) => {
                        let total = files
                            .iter()
                            .map(BatchFile::size)
                            .fold(0, u64::saturating_add);
                        let receipt = self
                            .phone
                            .sender
                            .batch
                            .is_none()
                            .then(|| files[0].receipt());
                        let source = if unified {
                            UploadSource::Manifest(files)
                        } else {
                            UploadSource::Batch(files)
                        };
                        (source, total, false, receipt)
                    }
                    Payload::Inline(..) => unreachable!(),
                };
                let upload = Upload {
                    target_epoch: self.phone.sender.target_epoch,
                    source,
                    cancel: rx,
                };
                match self
                    .phone
                    .worker
                    .commands
                    .try_send(DeviceCommand::Upload(upload, id))
                {
                    Ok(()) => {
                        diagnostic::event(format_args!(
                            "event=file_upload id={id} stage=queued transport={transport} bundle={bundle} total={size} prepare_ms={ms}"
                        ));
                        let Task::Active { phase, .. } = &mut self.phone.sender.task else {
                            return;
                        };
                        *phase = Phase::Upload(ActiveUpload {
                            size,
                            started: Instant::now(),
                            bundle,
                            receipt,
                            progress: None,
                            cancel: Some(cancel),
                        });
                    }
                    Err(error) => {
                        use tokio::sync::mpsc::error::TrySendError;
                        let (reason, notice) = match error {
                            TrySendError::Full(_) => ("full", message!("发送队列已满，请稍后重试")),
                            TrySendError::Closed(_) => {
                                ("closed", message!("iPhone 未连接，无法发送"))
                            }
                        };
                        diagnostic::event(format_args!(
                            "event=file_upload id={id} stage=queue result=failed reason={reason} transport={transport} bundle={bundle} total={size} prepare_ms={ms}"
                        ));
                        self.fail_file(id, notice, Some(Retry::Same));
                    }
                }
            }
            Ok(Payload::Inline(bytes, delivery)) => {
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=prepared mode={} bytes={} duration_ms={ms} transport={transport}",
                    delivery.label(),
                    bytes.len()
                ));
                let Task::Active { phase, .. } = &mut self.phone.sender.task else {
                    return;
                };
                let write = FileWrite::for_target(self.phone.sender.target_epoch);
                *phase = Phase::Inline(InlineWrite {
                    started: Instant::now(),
                    write: write.clone(),
                });
                self.enqueue(
                    id,
                    Clip::OutboundFile {
                        bytes,
                        delivery,
                        write,
                    },
                    copiago_core::settings::SyncKind::File,
                    None,
                    None,
                );
            }
            Err(err) => {
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=prepare result={err:?} duration_ms={ms}"
                ));
                let retry = matches!(
                    err,
                    PrepareError::Storage | PrepareError::NoSpace(_) | PrepareError::WorkerExited
                )
                .then_some(Retry::Same);
                if err == PrepareError::InvalidShortcutName && self.phone.sender.batch.is_none() {
                    self.phone.sender.track.outcome =
                        Some(copiago_ui::stream::batch::RowState::Rejected);
                }
                if let Some(row) = self.fail_file(id, err.notice(), retry)
                    && err == PrepareError::NeedsShortcut
                {
                    self.history_page.show_file_hint(row, FileHint::Setup);
                }
            }
        }
        self.redraw(now);
    }

    pub(super) fn file_disconnected(&mut self) {
        if let Some(row) = self.phone.sender.disconnected() {
            self.history_page.cancel_send(row);
        }
        self.invalidate_picker();
        if let Task::Active { id, .. } = self.phone.sender.task {
            diagnostic::event(format_args!("event=file_push id={id} result=disconnected"));
            // Use the same receipt and ACK boundary as a worker-reported loss.
            if matches!(
                self.phone.sender.task,
                Task::Active {
                    phase: Phase::Upload(_),
                    ..
                }
            ) {
                self.upload_finished(id, Err(UploadError::Disconnected));
                return;
            }
            self.fail_file(
                id,
                upload::upload_error(UploadError::Disconnected),
                Some(Retry::Same),
            );
        }
    }

    pub(super) fn fail_file(
        &mut self,
        id: u64,
        notice: Message,
        retry: Option<Retry>,
    ) -> Option<HistoryRowId> {
        let Task::Active {
            id: active,
            request,
            phase,
        } = &self.phone.sender.task
        else {
            return None;
        };
        if *active != id {
            return None;
        };
        let row = request.row;
        if matches!(phase, Phase::Inline(inline) if inline.write.shortcut_may_have_run()) {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=finished result=launch_unknown save=unconfirmed"
            ));
            // The legacy shortcut launches only after iPhone clipboard verification.
            // Its launch response cannot confirm that Files saved the payload.
            let notice = upload::unconfirmed(true);
            self.phone.sender.track.outcome =
                Some(copiago_ui::stream::batch::RowState::SaveUnconfirmed);
            self.phone
                .sender
                .task
                .finish(id, None, (notice.clone(), StatusTone::Warning));
            if let Some(row) = row {
                self.history_page.file_warning(
                    row,
                    copiago_ui::history::SendMark::SaveUnconfirmed,
                    notice.clone(),
                );
            }
            if !self.popup.visible() {
                self.notify(
                    &notice,
                    false,
                    copiago_win::tray::NotificationKind::Standard,
                );
            }
            return None;
        }
        if self.phone.sender.batch.is_some() {
            self.finish_batch(id, Some(notice), "failed");
            return None;
        }
        if !self
            .phone
            .sender
            .task
            .finish(id, retry, (notice.clone(), StatusTone::Warning))
        {
            return None;
        }
        if let Some(row) = row {
            let mark = copiago_ui::history::SendMark::Failed;
            if self.phone.sender.track.follows(id) {
                self.history_page.mark_send(row, mark);
            } else {
                self.history_page.file_warning(row, mark, notice.clone());
            }
        }
        if !self.popup.visible() {
            self.notify(
                &notice,
                false,
                copiago_win::tray::NotificationKind::Standard,
            );
        }
        row
    }

    /// A newer copy invalidates paste instructions, but an explicitly requested
    /// ZIP retry can still reopen and verify its original source.
    pub(super) fn invalidate_paste(&mut self) {
        let Some(previous) = self.phone.sender.paste_result.take() else {
            return;
        };
        if let Task::Finished {
            id,
            row,
            retry,
            notice,
            ..
        } = &mut self.phone.sender.task
            && *id == previous
        {
            self.history_page.invalidate_paste(*row);
            if retry.is_some() {
                *notice = (message!("iPhone 剪贴板内容已变化"), StatusTone::Muted);
            } else {
                self.phone.sender.task.dismiss(previous);
            }
        }
    }

    fn complete_file(&mut self, id: u64, hint: FileHint, notice: Message, shortcut: bool) {
        let Task::Active { request, .. } = &self.phone.sender.task else {
            return;
        };
        let row = request.row;
        let retry = (hint == FileHint::Paste && request.zip_fits(MAX_OUTBOUND_BYTES as u64))
            .then_some(Retry::Zip);
        let oversized_zip = hint == FileHint::Paste && retry.is_none();
        let notice = if hint == FileHint::Paste && request.paths.is_empty() {
            message!("已写入 iPhone 剪贴板，请在「文件」中粘贴")
        } else if oversized_zip {
            message!(
                "已写入 iPhone 剪贴板，请在「文件」中粘贴。打包为 ZIP 会超出限制，如需保留原名请开启自动保存。"
            )
        } else {
            notice
        };
        if !self
            .phone
            .sender
            .task
            .finish(id, retry, (notice.clone(), StatusTone::Success))
        {
            return;
        }
        if matches!(hint, FileHint::Paste | FileHint::Unzip) {
            self.phone.sender.paste_result = Some(id);
        }
        diagnostic::event(format_args!(
            "event=file_hint id={id} hint={hint:?} popup={} history={} save=unconfirmed",
            self.popup.visible(),
            row.is_some()
        ));
        if let Some(row) = row {
            if shortcut || matches!(hint, FileHint::Sent | FileHint::BundleSent) {
                self.history_page
                    .mark_send(row, copiago_ui::history::SendMark::SaveUnconfirmed);
            } else {
                self.history_page.sent(row);
            }
            if !oversized_zip {
                self.history_page.show_file_hint(row, hint);
            } else {
                self.explain(notice.clone());
            }
        }
        if !self.popup.visible() {
            self.notify(
                &notice,
                false,
                copiago_win::tray::NotificationKind::Standard,
            );
        }
    }

    pub(super) fn sent_file(&mut self, id: u64, delivery: FileDelivery) {
        if !matches!(self.phone.sender.task, Task::Active { id: active, phase: Phase::Inline(_), .. } if active == id)
        {
            return;
        }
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
            FileDelivery::Shortcut if std::mem::take(&mut self.phone.sender.first) => (
                FileHint::FirstSave,
                message!(
                    "若 iPhone 询问能否保存，请点「允许」。先核对「我的 iPhone → 下载 → CopiaGo」，仅重试缺失项。"
                ),
            ),
            FileDelivery::Shortcut => (
                FileHint::Sent,
                copiago_ui::stream::batch::check_before_retry(),
            ),
        };
        let shortcut = delivery == FileDelivery::Shortcut;
        let notice = if shortcut {
            self.phone.sender.track.outcome =
                Some(copiago_ui::stream::batch::RowState::SaveUnconfirmed);
            message!("{a} · {b}", a = message!("已发送，保存未确认"), b = notice)
        } else {
            message!(
                "已发送到 iPhone 剪贴板。{instructions}",
                instructions = notice
            )
        };
        self.complete_file(id, hint, notice, shortcut);
    }
}

/// Pin the complete selection before asking the user. Preparation reopens every
/// path and compares against these stamps, including after a disconnect.
pub(super) fn inspect_selection(request: &Request<HistoryRowId>) -> Result<u64, Message> {
    if !(1..=128).contains(&request.paths.len()) {
        return Err(message!("一次请选择 1 到 128 个文件"));
    }
    let mut stamps = Vec::with_capacity(request.paths.len());
    let mut total = 0u64;
    for path in request.paths.iter() {
        let (_, stamp) = open_local(path, u64::MAX, false).map_err(|err| err.notice())?;
        total = total
            .checked_add(stamp.size)
            .ok_or_else(|| message!("无法读取文件，请重新选择文件"))?;
        stamps.push(stamp);
    }
    if !request.verify_sources(stamps) {
        return Err(message!("文件已更改，请重新选择文件"));
    }
    Ok(total)
}

/// Resolve an explicitly requested group of originals under the identities
/// captured by history. Rechecking stamps in the normal send worker protects
/// the gap between preparation, recipient selection and a later retry.
pub(super) fn pinned_files(
    pins: Vec<copiago_core::files::local::PinnedPath>,
    origin: HistoryOrigin<HistoryRowId>,
) -> io::Result<Request<HistoryRowId>> {
    let mut stamps = Vec::with_capacity(pins.len());
    let mut paths = Vec::with_capacity(pins.len());
    for pin in &pins {
        let (_, stamp) =
            open_local(pin.path(), u64::MAX, false).map_err(|_| io::ErrorKind::NotFound)?;
        stamps.push(stamp);
        paths.push(pin.path().to_owned());
    }
    let mut request = Request::new(None, paths, Mode::Manual);
    request.origin = Some(origin);
    if !request.verify_sources(stamps) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(request)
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

/// Resolve only the worker's copy. Capture the version under the original
/// identity pin; all recipients, preparation modes and retries recheck it.
fn resolve_saved(request: &mut Request<HistoryRowId>) -> Result<(), PrepareError> {
    let Some(file) = &request.saved else {
        return Ok(());
    };
    let pin = file.clone().pin()?;
    let (_, stamp) = open_local(pin.path(), u64::MAX, false)?;
    if !request.verify_sources(vec![stamp]) {
        return Err(PrepareError::Changed);
    }
    request.paths = [pin.path().to_owned()].into();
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
