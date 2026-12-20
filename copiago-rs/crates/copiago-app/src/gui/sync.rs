use std::{collections::HashMap, io, time::Instant};

use copiago_core::{
    clip::{Clip, FileDelivery, FileOffer, FileWrite, PasteboardChange},
    diagnostic,
    files::{self, Confirmation, OfferDecision, ReceivedFile, human_size, short_name},
    history::{self, Source, StoredClip},
    i18n::{Language, Message, message},
    settings::SyncKind,
};
use copiago_device::{DeviceCommand, FileProgress, FileTransferError, ImageTrace, PasteboardError};
use copiago_ui::history::{FileHint, HistoryList, HistoryOffer, HistoryRowId, StatusTone};
use copiago_win::{
    clipboard::{ClipboardCopy, ClipboardError, ClipboardRead, PreparedImage},
    image::{ImageError, decode_preview, decode_scaled, encode_png, png_for_device},
    tray::NotificationKind,
};

use crate::clipboard::{PhoneClip, PushQueueError, clip_kind, superseded};

use super::{Host, images::Operation};

enum ImageTarget {
    Phone { stale: bool },
    Latest,
    History(HistoryRowId),
}

pub(super) enum HistoryCopy {
    Published,
    Preparing,
}

fn image_for_phone(bytes: Vec<u8>) -> Result<Clip, Message> {
    png_for_device(bytes)
        .map(|bytes| Clip::Image {bytes, uti: "public.png".into()})
        .map_err(|error| match error {
            ImageError::ImageTooLarge => message!(
                "图片过大（超过 64 MB），无法发送到 iPhone。请缩小或裁剪图片后重新复制"
            ),
            ImageError::InvalidImage | ImageError::Codec(_) => message!(
                "这张图片无法转换为 PNG，未发送到 iPhone。请用「画图」等程序另存为 PNG 或 JPG 后重新复制"
            ),
        })
}

type Thumbnail = io::Result<Vec<u8>>;

pub(super) fn prepare_thumbnail(bytes: &[u8], record: bool) -> Thumbnail {
    if !record || bytes.len() > history::MAX_ITEM_BYTES {
        return Ok(Vec::new());
    }
    history_preview(bytes, history::THUMBNAIL_WIDTH, history::THUMBNAIL_HEIGHT)
}

#[derive(Default)]
pub(super) struct FileUi {
    next_id: u64,
    waiting: Option<Offered>,
    active: Option<Transfer>,
}

struct Offered {
    id: u64,
    offer: FileOffer,
    reason: Message,
    auto: bool,
}

struct Transfer {
    id: u64,
    name: String,
    change: Option<PasteboardChange>,
    replaced: bool,
    progress: Option<TransferProgress>,
    /// Windows clipboard sequence when the download began. Reads run beside
    /// downloads, so a newer copy can reach the clipboard first; a changed
    /// sequence means the finished file must not replace it.
    sequence: u32,
}

struct TransferProgress {
    received: u64,
    total: Option<u64>,
}

impl TransferProgress {
    fn percent(&self) -> Option<u8> {
        self.total.map(|total| {
            self.received
                .saturating_mul(100)
                .checked_div(total)
                .unwrap_or(100)
                .min(100) as u8
        })
    }

    fn message(&self) -> Message {
        if let Some(total) = self.total {
            message!(
                "{received} / {total} · {percent}%",
                received = human_size(self.received),
                total = human_size(total),
                percent = self.percent().unwrap()
            )
        } else {
            message!(
                "已传 {received} · 总大小未知",
                received = human_size(self.received)
            )
        }
    }

    fn status(&self, name: &str) -> Message {
        message!(
            "正在同步「{name}」 · {progress}",
            name = short_name(name),
            progress = self.message()
        )
    }
}

impl FileUi {
    // Compare the phone's copy identity, never a filename or size. A user can
    // intentionally copy a different file with the same name and length.
    fn observe_offer(&mut self, change: Option<&PasteboardChange>) -> bool {
        if let Some(change) = change
            && (self.active.as_ref().and_then(|entry| entry.change.as_ref()) == Some(change)
                || self
                    .waiting
                    .as_ref()
                    .and_then(|entry| entry.offer.change.as_ref())
                    == Some(change))
        {
            return false;
        }
        if let Some(active) = &mut self.active {
            active.replaced = true;
        }
        true
    }

    pub fn presentation(&self, language: Language) -> Option<HistoryOffer> {
        if let Some(active) = &self.active
            && !active.replaced
            && let Some(progress) = &active.progress
        {
            return Some(HistoryOffer {
                id: active.id,
                name: active.name.clone(),
                metadata: active
                    .name
                    .rsplit_once('.')
                    .map_or(String::new(), |(_, suffix)| suffix.to_uppercase()),
                reason: progress.message(),
                busy: true,
                percent: progress.percent(),
            });
        }

        let waiting = self.waiting.as_ref()?;
        let size = size_message(waiting.offer.size).render(language);
        let extension = waiting
            .offer
            .name
            .rsplit_once('.')
            .map_or(String::new(), |(_, suffix)| suffix.to_uppercase());
        let metadata = if extension.is_empty() {
            size.into_owned()
        } else {
            format!("{extension} · {size}")
        };
        Some(HistoryOffer {
            id: waiting.id,
            name: waiting.offer.name.clone(),
            metadata,
            reason: waiting.reason.clone(),
            busy: false,
            percent: None,
        })
    }

    fn allocate_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn update_progress(&mut self, id: u64, report: FileProgress) -> Option<Message> {
        let active = self
            .active
            .as_mut()
            .filter(|active| active.id == id && !active.replaced)?;
        let progress = active.progress.as_mut()?;
        progress.received = report.received_bytes;
        progress.total = Some(report.total_bytes);
        Some(progress.status(&active.name))
    }

    pub fn clear(&mut self) {
        self.waiting = None;
        self.active = None;
    }
}

#[derive(Default)]
pub(super) struct PushTracker {
    next_id: u64,
    pending: HashMap<u64, PendingPush>,
}
struct PendingPush {
    kind: SyncKind,
    row: Option<HistoryRowId>,
    delivery: Option<(FileDelivery, FileWrite)>,
    started: Instant,
}
impl PushTracker {
    pub(super) fn interrupt(&mut self, reason: &'static str) {
        for (id, pending) in self.pending.drain() {
            diagnostic::event(format_args!(
                "event=push_interrupted id={id} kind={} reason={reason} duration_ms={} outcome=unknown",
                pending.kind.as_str(),
                pending.started.elapsed().as_millis()
            ));
        }
    }
    pub(super) fn allocate(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
    pub(super) fn file_pending(&self) -> bool {
        self.pending.values().any(|p| {
            p.delivery
                .as_ref()
                .is_some_and(|(_, write)| !write.cancelled())
        })
    }
}

impl Host<'_> {
    pub(super) fn refresh_entries(&mut self) {
        let settings = self.settings.settings();
        let (phone, pc) = match self
            .history
            .entries(Source::Phone)
            .and_then(|phone| self.history.entries(Source::Pc).map(|pc| (phone, pc)))
        {
            Ok(entries) => entries,
            Err(err) => {
                diagnostic::event(format_args!(
                    "event=history_read_failed stage=list error={:?} os_code={:?}",
                    err.kind(),
                    err.raw_os_error()
                ));
                self.history_notice = Some((message!("无法读取历史"), StatusTone::Warning));
                (Vec::new(), Vec::new())
            }
        };
        self.history_page.set_entries(
            HistoryList {
                enabled: settings.history,
                entries: phone,
            },
            HistoryList {
                enabled: settings.pc_history,
                entries: pc,
            },
        );
    }

    pub(super) fn on_windows_copy(&mut self, now: Instant) {
        let record = self.settings.settings().pc_history;
        let sequence = self.clipboard.sequence_number();
        if !self.clipboard_sync.should_read_windows(sequence, record) {
            return;
        }
        self.images.cancel(Operation::ReadWindows);
        if let Some(reader) = self.clipboard.image_reader() {
            let revision = self.images.history_revision(Source::Pc);
            self.images.submit(
                Operation::ReadWindows,
                move || {
                    let read = reader.read();
                    let thumbnail = match &read {
                        Ok(ClipboardCopy {
                            content: ClipboardRead::Png(bytes),
                            marked: false,
                        }) => prepare_thumbnail(bytes, record),
                        _ => Ok(Vec::new()),
                    };
                    (read, thumbnail)
                },
                move |host, (read, thumbnail), now| {
                    if !superseded(sequence, host.clipboard.sequence_number()) {
                        let record = record && host.images.history_revision(Source::Pc) == revision;
                        host.finish_windows_copy(read, record, thumbnail, now);
                    }
                },
            );
            return;
        }
        self.finish_windows_copy(self.clipboard.read(), record, Ok(Vec::new()), now);
    }

    fn finish_windows_copy(
        &mut self,
        read: Result<ClipboardCopy, ClipboardError>,
        record: bool,
        thumbnail: Thumbnail,
        now: Instant,
    ) {
        let read = match read {
            Ok(read) => read,
            Err(error) => {
                diagnostic::event(format_args!(
                    "event=pc_read_failed {}",
                    error.diagnostic_fields()
                ));
                if self.clipboard_sync.auto_push() {
                    self.set_status(clipboard_read_error(&error), StatusTone::Warning);
                }
                return;
            }
        };
        if let copiago_win::clipboard::ClipboardRead::Files(paths) = &read.content {
            if record && !read.marked {
                self.record_files(paths, now);
            }
            return;
        }
        if let Some(kind) = self.clipboard_sync.push_filtered(&read) {
            diagnostic::event(format_args!("event=push_filtered kind={}", kind.as_str()));
            self.explain(message!(
                "电脑上复制了{kind}，但设置中未开启「{kind}」同步到 iPhone。如需同步，请在设置的「自动同步到 iPhone」中勾选「{kind}」",
                kind = kind_name(kind)
            ));
        }
        let Some(action) = self.clipboard_sync.classify_windows(read, record) else {
            return;
        };
        // A password manager asked that its copies not be kept; send them only.
        if action.record {
            self.record_clip(Source::Pc, &action.clip, thumbnail);
            if self.popup.visible() {
                self.refresh_entries();
                self.redraw(now);
            }
        }
        if action.push {
            self.push_clip(action.clip, action.kind, None);
        }
    }

    fn push_clip(&mut self, clip: Clip, kind: SyncKind, row: Option<HistoryRowId>) {
        let id = self.pushes.allocate();
        self.enqueue(id, clip, kind, row);
    }

    pub(super) fn enqueue(
        &mut self,
        id: u64,
        clip: Clip,
        kind: SyncKind,
        row: Option<HistoryRowId>,
    ) {
        let delivery = match &clip {
            Clip::OutboundFile {
                delivery, write, ..
            } => Some((*delivery, write.clone())),
            _ => None,
        };
        let manual = row.is_some() || delivery.is_some();
        match self
            .clipboard_sync
            .queue_push(clip, Some(id), manual, &self.worker.commands)
        {
            Ok(true) => {
                self.pushes.pending.insert(
                    id,
                    PendingPush {
                        kind,
                        row,
                        delivery,
                        started: Instant::now(),
                    },
                );
                diagnostic::event(format_args!(
                    "event=push_queued id={id} kind={} manual={}",
                    kind.as_str(),
                    manual
                ));
                if let Some(row) = row {
                    self.history_page.sending(row);
                }
                // Text arrives at once; announce only what the user may wait for.
                if kind != SyncKind::File && (row.is_some() || kind != SyncKind::Text) {
                    let notice = message!("正在发送{kind}到 iPhone…", kind = kind_name(kind));
                    self.preview_send_feedback(row, &notice);
                    self.set_status(notice, StatusTone::Muted);
                }
            }
            Ok(false) => {}
            Err(error) => {
                let reason = match error {
                    PushQueueError::Full => "queue_full",
                    PushQueueError::Closed => "queue_closed",
                };
                diagnostic::event(format_args!(
                    "event=push_failed id={id} reason={reason} kind={}",
                    kind.as_str()
                ));
                if row.is_some() || delivery.is_some() {
                    let notice = match error {
                        PushQueueError::Full if delivery.is_some() => {
                            message!("发送队列已满，请稍后重试")
                        }
                        PushQueueError::Full => {
                            message!("前面还有内容在发送，暂时无法加入。请稍后再点「发送」")
                        }
                        PushQueueError::Closed => message!("iPhone 未连接，无法发送"),
                    };
                    if delivery.is_some() {
                        self.fail_file(id, notice, Some(crate::file_task::Retry::Same));
                    } else if let Some(row) = row {
                        self.history_page.send_failed(row);
                        self.preview_send_feedback(Some(row), &notice);
                        self.report_send(notice);
                    }
                }
            }
        }
    }

    pub(super) fn send_from_history(&mut self, row: HistoryRowId) {
        self.images.cancel(Operation::SendHistory);
        if !matches!(
            self.settings.connection().phase,
            copiago_ui::settings_page::ConnectionPhase::Connected { .. }
        ) {
            diagnostic::event(format_args!(
                "event=history_send_failed stage=preflight reason=disconnected"
            ));
            let notice = message!("iPhone 未连接，无法发送");
            self.preview_send_feedback(Some(row), &notice);
            self.report_send(notice);
            return;
        }
        let clip = match self.history.get(row.id) {
            Err(err) => {
                diagnostic::event(format_args!(
                    "event=history_read_failed stage=send error={:?} os_code={:?}",
                    err.kind(),
                    err.raw_os_error()
                ));
                Err(message!("无法读取这条历史"))
            }
            Ok(Some(StoredClip::PcFiles(paths))) if row.source == Source::Pc => {
                self.prepare_files(Some(row), paths);
                return;
            }
            Ok(Some(StoredClip::Text(text))) => Ok(Clip::Text(text)),
            Ok(Some(StoredClip::Image(bytes))) => {
                self.images.submit(
                    Operation::SendHistory,
                    move || image_for_phone(bytes),
                    move |host, clip, _| host.send_history_clip(row, clip),
                );
                return;
            }
            _ => Err(message!("无法读取这条历史")),
        };
        self.send_history_clip(row, clip);
    }

    fn send_history_clip(&mut self, row: HistoryRowId, clip: Result<Clip, Message>) {
        match clip {
            Ok(clip) => {
                let kind = clip_kind(&clip);
                self.push_clip(clip, kind, Some(row));
            }
            Err(notice) => {
                diagnostic::event(format_args!(
                    "event=history_send_failed stage=load_or_convert"
                ));
                self.preview_send_feedback(Some(row), &notice);
                self.report_send(notice);
            }
        }
    }

    fn preview_send_feedback(&mut self, row: Option<HistoryRowId>, notice: &Message) {
        if row.is_some() && self.popup.preview_row() == row {
            self.show_feedback(notice);
        }
    }

    pub(super) fn report_send(&mut self, message: Message) {
        if !self.popup.visible() {
            self.notify(&message, false, NotificationKind::Standard);
        }
        self.set_status(message, StatusTone::Warning);
    }

    pub(super) fn on_push_result(&mut self, id: Option<u64>, result: Result<(), PasteboardError>) {
        let Some(id) = id else {
            diagnostic::event(format_args!("event=push_result_unmatched reason=no_id"));
            return;
        };
        let Some(PendingPush {
            kind,
            row,
            delivery,
            started,
        }) = self.pushes.pending.remove(&id)
        else {
            diagnostic::event(format_args!(
                "event=push_result_unmatched id={id} result={result:?}"
            ));
            return;
        };
        // A withdrawn command still receives its one terminal response in FIFO
        // order. It must not change a newer task or its clipboard deduplication.
        if delivery
            .as_ref()
            .is_some_and(|(_, write)| write.cancelled())
        {
            diagnostic::event(format_args!(
                "event=file_push id={id} stage=queue result=cancelled"
            ));
            return;
        }
        let delivery = delivery.map(|(mode, _)| mode);
        match result {
            Ok(()) => {
                if delivery == Some(FileDelivery::Shortcut) {
                    diagnostic::event(format_args!(
                        "event=shortcut_requested id={id} duration_ms={} installed=unknown save=unconfirmed",
                        started.elapsed().as_millis()
                    ));
                } else if let Some(mode) = delivery {
                    diagnostic::event(format_args!(
                        "event=phone_clipboard_written id={id} mode={} duration_ms={} paste=unconfirmed",
                        mode.label(),
                        started.elapsed().as_millis()
                    ));
                } else {
                    diagnostic::health::synced();
                    diagnostic::event(format_args!(
                        "event=push_complete id={id} duration_ms={} kind={} manual={}",
                        started.elapsed().as_millis(),
                        kind.as_str(),
                        row.is_some()
                    ));
                }
                if let Some(mode) = delivery {
                    self.sent_file(id, mode);
                    return;
                }
                self.invalidate_paste();
                let notice = message!("已发送{kind}到 iPhone", kind = kind_name(kind));
                self.preview_send_feedback(row, &notice);
                if let Some(id) = row {
                    self.history_page.sent(id);
                    if !self.popup.visible() {
                        self.notify(&notice, false, NotificationKind::Standard);
                    }
                }
                self.set_status(notice, StatusTone::Success);
            }
            Err(error) => {
                if error == PasteboardError::PushBusy {
                    self.clipboard_sync.allow_resend();
                }
                diagnostic::event(format_args!(
                    "event=push_failed id={id} duration_ms={} reason={error:?} kind={}",
                    started.elapsed().as_millis(),
                    kind.as_str()
                ));
                if delivery.is_some() {
                    let notice = match error {
                        PasteboardError::Disconnected => {
                            message!("文件发送中断，请在 iPhone 连接后重新发送")
                        }
                        PasteboardError::ServiceMissing
                        | PasteboardError::NotificationsUnavailable
                        | PasteboardError::NotificationsClosed
                        | PasteboardError::MetadataUnresponsive => {
                            message!("iPhone 剪贴板服务没有响应，请在重新连接后重试")
                        }
                        _ => push_error(error, kind),
                    };
                    let retry = (error != PasteboardError::UnsupportedPush)
                        .then_some(crate::file_task::Retry::Same);
                    if let Some(row) = self.fail_file(id, notice, retry)
                        && matches!(
                            error,
                            PasteboardError::ShortcutUnavailable
                                | PasteboardError::ShortcutRejected
                        )
                    {
                        self.history_page.show_file_hint(row, FileHint::Failed);
                    }
                    return;
                }
                if let Some(id) = row {
                    self.history_page.send_failed(id);
                }
                let notice = push_error(error, kind);
                self.preview_send_feedback(row, &notice);
                self.notify(&notice, true, NotificationKind::Standard);
                self.set_status(notice, StatusTone::Warning);
            }
        }
    }

    pub(super) fn on_phone_copy(&mut self, clip: Clip, stale: bool, mut trace: ImageTrace) {
        self.images.phone_changed();
        self.invalidate_paste();
        self.clear_waiting_offer();
        let sequence = self.clipboard.sequence_number();
        let outcome = self.clipboard_sync.receive_phone(clip, stale, sequence);
        match outcome {
            PhoneClip::Ignore => (),
            PhoneClip::Filtered(kind) => {
                diagnostic::event(format_args!(
                    "event=pull_filtered kind={}{trace}",
                    kind.as_str()
                ));
                self.explain(filtered_to_pc(kind));
            }
            PhoneClip::Hold(kind) => {
                let held = self.clipboard_sync.pending().unwrap();
                if let Clip::Image { bytes, uti } = held
                    && self.settings.settings().history
                    && bytes.len() <= history::MAX_ITEM_BYTES
                {
                    // The tray can consume the pending copy before its thumbnail is ready.
                    // Return the worker's copy so recording never depends on that slot.
                    let (bytes, uti) = (bytes.clone(), uti.clone());
                    self.images.submit(
                        Operation::HeldHistory,
                        move || {
                            let thumbnail = prepare_thumbnail(&bytes, true);
                            (Clip::Image { bytes, uti }, thumbnail)
                        },
                        move |host, (clip, thumbnail), _| {
                            let note = host.record_clip(Source::Phone, &clip, thumbnail);
                            host.finish_hold(kind, stale, note, trace);
                        },
                    );
                } else {
                    let note = self.record_clip(Source::Phone, held, Ok(Vec::new()));
                    self.finish_hold(kind, stale, note, trace);
                }
            }
            PhoneClip::Write(clip @ Clip::Image { .. }, _) => {
                trace.queued();
                self.queue_image(clip, sequence, ImageTarget::Phone { stale }, trace);
            }
            PhoneClip::Write(clip, _) => {
                let result = self.write_clip(&clip);
                self.finish_pull(&clip, stale, result, Some(Ok(Vec::new())), trace);
            }
        }
    }

    fn queue_image(
        &mut self,
        clip: Clip,
        sequence: u32,
        target: ImageTarget,
        mut trace: ImageTrace,
    ) {
        let op = if matches!(target, ImageTarget::History(_)) {
            Operation::CopyHistory
        } else {
            Operation::Phone
        };
        let record = op == Operation::Phone && self.settings.settings().history;
        let revision = self.images.history_revision(Source::Phone);
        let started = Instant::now();
        self.images.cancel(Operation::Phone);
        self.images.cancel(Operation::CopyHistory);
        self.images.submit(
            op,
            move || {
                let Clip::Image { bytes, .. } = &clip else {
                    unreachable!()
                };
                diagnostic::context::mark(diagnostic::context::Step::Prepare);
                let preparing = Instant::now();
                let staged = PreparedImage::new(bytes);
                let prepare_time = preparing.elapsed();
                let thumbnail = if staged.is_ok() || matches!(staged, Err(ClipboardError::Win32(_)))
                {
                    prepare_thumbnail(bytes, record)
                } else {
                    Ok(Vec::new())
                };
                (clip, staged, thumbnail, prepare_time)
            },
            move |host, (clip, staged, thumbnail, prepare_time), now| {
                trace.prepared(prepare_time);
                if !matches!(target, ImageTarget::Phone { .. }) || diagnostic::verbose() {
                    let elapsed = started.elapsed().as_millis();
                    diagnostic::event(format_args!(
                        "event=image_prepared ok={} duration_ms={elapsed}",
                        staged.is_ok()
                    ));
                }
                let result = if superseded(sequence, host.clipboard.sequence_number()) {
                    Ok(false)
                } else {
                    staged.and_then(|image| {
                        let start = Instant::now();
                        diagnostic::context::mark(diagnostic::context::Step::Publish);
                        let result = host.clipboard.publish_image(image, sequence);
                        trace.published(start.elapsed());
                        result
                    })
                };
                let result = match result {
                    Ok(false) => {
                        diagnostic::event(format_args!(
                            "event=image_discarded reason=clipboard_changed{trace}"
                        ));
                        return;
                    }
                    Ok(true) => {
                        host.clipboard_sync
                            .mark_written(host.clipboard.sequence_number());
                        Ok(())
                    }
                    Err(error) => Err(error),
                };
                let thumbnail = (record && host.images.history_revision(Source::Phone) == revision)
                    .then_some(thumbnail);
                match target {
                    ImageTarget::Phone { stale } => {
                        host.finish_pull(&clip, stale, result, thumbnail, trace)
                    }
                    ImageTarget::Latest => host.finish_latest(&clip, result, thumbnail),
                    ImageTarget::History(id) => {
                        let hide = host.hide_after_image.take() == Some(id);
                        host.finish_history_copy(id, result.is_ok(), hide, now);
                    }
                }
            },
        );
    }

    fn finish_hold(&mut self, kind: SyncKind, stale: bool, note: Message, trace: ImageTrace) {
        if self.popup.visible() {
            self.refresh_entries();
        }
        // "Use latest" has already taken the copy. Do not advertise it again.
        let Some(pending) = self.clipboard_sync.pending() else {
            return;
        };
        let bytes = payload_bytes(pending);
        diagnostic::event(format_args!(
            "event=pull_held kind={} bytes={bytes} while_disconnected={stale}{trace}",
            kind.as_str()
        ));
        let notice = if self.settings.settings().pull {
            let notice = message!(
                "iPhone 断线期间复制的{kind}未覆盖电脑剪贴板，可从托盘菜单使用{note}",
                kind = kind_name(kind),
                note = note
            );
            self.last_alert = None;
            if !self.popup.visible() {
                self.notify(&notice, false, NotificationKind::Standard);
            }
            notice
        } else {
            message!(
                "iPhone 上复制了新的{kind} · 未自动写入电脑，可在面板或托盘菜单中使用{note}",
                kind = kind_name(kind),
                note = note
            )
        };
        self.set_status(notice, StatusTone::Success);
    }

    fn finish_pull(
        &mut self,
        clip: &Clip,
        stale: bool,
        result: Result<(), ClipboardError>,
        thumbnail: Option<Thumbnail>,
        trace: ImageTrace,
    ) {
        let kind = clip_kind(clip);
        let bytes = payload_bytes(clip);
        if let Err(error) = result {
            diagnostic::event(format_args!(
                "event=pull_failed kind={} bytes={bytes} {}{trace}",
                kind.as_str(),
                error.diagnostic_fields()
            ));
            let saved_to_history = self.save_failed_copy(clip, &error, thumbnail);
            if saved_to_history && self.popup.visible() {
                self.refresh_entries();
            }
            let notice = clipboard_error(error, saved_to_history);
            self.notify(&notice, true, NotificationKind::Standard);
            self.set_status(notice, StatusTone::Warning);
            return;
        }
        let note = thumbnail.map_or_else(
            || Message::new(""),
            |thumbnail| self.record_clip(Source::Phone, clip, thumbnail),
        );
        diagnostic::health::synced();
        diagnostic::event(format_args!(
            "event=pull_complete kind={} bytes={bytes} while_disconnected={stale}{trace}",
            kind.as_str()
        ));
        let notice = message!(
            "已同步{kind} · 可直接粘贴{note}",
            kind = kind_name(kind),
            note = note
        );
        self.last_alert = None;
        if !self.popup.visible() {
            self.notify(&notice, false, NotificationKind::Standard);
        }

        self.set_status(notice, StatusTone::Success);
        if self.popup.visible() {
            self.refresh_entries();
        }
    }

    pub(super) fn use_latest(&mut self) {
        let Some(clip) = self.clipboard_sync.take_pending() else {
            return;
        };
        if matches!(&clip, Clip::Image { .. }) {
            self.queue_image(
                clip,
                self.clipboard.sequence_number(),
                ImageTarget::Latest,
                ImageTrace::default(),
            );
            return;
        }
        let result = self.write_clip(&clip);
        self.finish_latest(&clip, result, Some(Ok(Vec::new())));
    }

    fn save_failed_copy(
        &self,
        clip: &Clip,
        error: &ClipboardError,
        thumbnail: Option<Thumbnail>,
    ) -> bool {
        matches!(error, ClipboardError::Win32(_))
            && self.settings.settings().history
            && thumbnail.is_some_and(|thumbnail| {
                matches!(
                    self.history.add(Source::Phone, clip, |_, _, _| thumbnail),
                    Ok(true)
                )
            })
    }

    fn finish_latest(
        &mut self,
        clip: &Clip,
        result: Result<(), ClipboardError>,
        thumbnail: Option<Thumbnail>,
    ) {
        let kind = clip_kind(clip);
        match result {
            Ok(()) => {
                diagnostic::health::synced();
                self.set_status(
                    message!(
                        "已使用 iPhone 上的{kind} · 可直接粘贴",
                        kind = kind_name(kind)
                    ),
                    StatusTone::Success,
                );
            }
            Err(error) => {
                let saved_to_history = self.save_failed_copy(clip, &error, thumbnail);
                self.set_status(
                    clipboard_error(error, saved_to_history),
                    StatusTone::Warning,
                );
            }
        }
    }

    pub(super) fn copy_from_history(&mut self, id: HistoryRowId) -> io::Result<HistoryCopy> {
        self.images.cancel(Operation::CopyHistory);
        let clip = self.history.get(id.id)?.ok_or(io::ErrorKind::NotFound)?;
        match clip {
            StoredClip::Text(text) => self.write_clip(&Clip::Text(text)).map_err(io::Error::other),
            StoredClip::Image(bytes) => {
                self.queue_image(
                    Clip::Image {
                        bytes,
                        uti: String::new(),
                    },
                    self.clipboard.sequence_number(),
                    ImageTarget::History(id),
                    ImageTrace::default(),
                );
                return Ok(HistoryCopy::Preparing);
            }
            StoredClip::PcFiles(paths) => {
                self.clipboard
                    .write_files(&paths)
                    .map_err(io::Error::other)?;
                self.clipboard_sync
                    .mark_written(self.clipboard.sequence_number());
                Ok(())
            }
            StoredClip::File { name, bytes } => {
                let received = files::restore_received(&self.data_dir, &name, &bytes)?;
                self.publish_file(&received).map_err(io::Error::other)?;
                received.keep();
                Ok(())
            }
            StoredClip::Received { location } => {
                let received = files::open_received(&self.data_dir, &location)?;
                self.publish_file(&received).map_err(io::Error::other)
            }
        }?;
        Ok(HistoryCopy::Published)
    }

    fn record_clip(&self, source: Source, clip: &Clip, thumbnail: Thumbnail) -> Message {
        let settings = self.settings.settings();
        let record = match source {
            Source::Phone => settings.history,
            Source::Pc => settings.pc_history,
        };
        if record {
            history_note(self.history.add(source, clip, |_, _, _| thumbnail))
        } else {
            Message::new("")
        }
    }

    /// Writes text such as a diagnostic report. Marked as our own write, so it is
    /// neither synced to the iPhone nor recorded in the PC history.
    pub(super) fn write_local_text(&mut self, text: String) -> Result<(), ClipboardError> {
        self.write_clip(&Clip::Text(text))
    }

    fn write_clip(&mut self, clip: &Clip) -> Result<(), ClipboardError> {
        match clip {
            Clip::Text(text) => self.clipboard.write_text(text),
            Clip::Image { .. } => unreachable!("images are prepared on the image worker"),
            Clip::File(_) | Clip::OutboundFile { .. } => unreachable!("files use publish_file"),
        }?;
        self.clipboard_sync
            .mark_written(self.clipboard.sequence_number());
        Ok(())
    }

    fn publish_file(&mut self, received: &ReceivedFile) -> Result<(), ClipboardError> {
        self.clipboard
            .write_files(&[received.path().to_path_buf()])?;
        self.clipboard_sync
            .mark_written(self.clipboard.sequence_number());
        Ok(())
    }

    pub(super) fn on_file_offer(&mut self, offer: FileOffer) {
        if !self.offer.observe_offer(offer.change.as_ref()) {
            return;
        }
        self.clear_waiting_offer();
        let bytes = offer.size;
        let decision = self.clipboard_sync.decide_offer(bytes);
        let reason = match decision {
            OfferDecision::Ignore => {
                diagnostic::event(format_args!("event=pull_filtered kind=file"));
                self.explain(filtered_to_pc(SyncKind::File));
                return;
            }
            OfferDecision::TooLarge => {
                diagnostic::event(format_args!(
                    "event=file_failed reason=too_large bytes={bytes}"
                ));
                self.set_status(
                    message!(
                        "「{name}」{size}，超过 {limit} 上限，未同步",
                        name = short_name(&offer.name),
                        size = size_message(bytes),
                        limit = human_size(files::MAX_FILE_BYTES)
                    ),
                    StatusTone::Warning,
                );
                return;
            }
            OfferDecision::Receive => {
                if self.offer.active.is_none() {
                    self.fetch_file(offer, None);
                    return;
                }
                message!("同步中…")
            }
            OfferDecision::Confirm(Confirmation::AutoSyncOff) => {
                message!("已关闭自动同步，需要时点「同步到电脑」")
            }
            OfferDecision::Confirm(Confirmation::OverThreshold) => {
                message!(
                    "超过 {limit} MB，要同步到电脑吗？",
                    limit = self.settings.settings().file_ask_mb
                )
            }
            OfferDecision::Confirm(Confirmation::UnknownSize) => {
                message!("大小未知，要同步到电脑吗？")
            }
        };
        let name = short_name(&offer.name);
        let size = size_message(bytes);
        if !self.popup.visible() && self.settings.settings().pull {
            self.notify(
                &message!(
                    "iPhone 上复制了「{name}」（{size}）。打开剪贴板面板选择是否同步",
                    name = &name,
                    size = size.clone()
                ),
                false,
                NotificationKind::Standard,
            );
        }
        diagnostic::event(format_args!("event=file_waiting bytes={bytes}"));
        self.set_status(
            message!(
                "收到文件「{name}」{size}，等你选择是否同步",
                name = name,
                size = size
            ),
            StatusTone::Muted,
        );
        self.offer.waiting = Some(Offered {
            id: self.offer.allocate_id(),
            offer,
            reason,
            auto: decision == OfferDecision::Receive,
        });
    }

    pub(super) fn answer_file_offer(&mut self, id: u64, accept: bool) {
        if self
            .offer
            .waiting
            .as_ref()
            .is_none_or(|waiting| waiting.id != id)
        {
            return;
        }
        if accept && self.offer.active.is_some() {
            self.explain(message!("还有一个文件正在同步，请等它完成后再试"));
            return;
        }
        let waiting = self.offer.waiting.take().unwrap();
        if accept {
            self.fetch_file(waiting.offer, Some(waiting.id));
        } else {
            self.set_status(
                message!("已忽略「{name}」", name = short_name(&waiting.offer.name)),
                StatusTone::Muted,
            );
            diagnostic::event(format_args!("event=file_ignored"));
        }
    }

    pub(super) fn clear_waiting_offer(&mut self) {
        self.offer.waiting = None;
    }

    fn fetch_file(&mut self, offer: FileOffer, id: Option<u64>) {
        let id = id.unwrap_or_else(|| self.offer.allocate_id());
        let name = offer.name.clone();
        let short = short_name(&name);
        let bytes = offer.size;
        let change = offer.change.clone();
        let count = change.as_ref().map(|change| change.count);
        let progress = offer.data.is_none().then_some(TransferProgress {
            received: 0,
            total: (bytes != 0).then_some(bytes),
        });
        if self
            .worker
            .commands
            .try_send(DeviceCommand::FetchOffer(
                offer,
                id,
                self.sender.target_epoch,
            ))
            .is_err()
        {
            let notice = message!("iPhone 未连接，无法同步文件");
            self.notify(&notice, true, NotificationKind::Standard);
            self.set_status(notice, StatusTone::Warning);
            diagnostic::event(format_args!("event=file_failed reason=queue"));
            return;
        }
        let notice = if let Some(progress) = &progress {
            progress.status(&name)
        } else if bytes == 0 {
            message!("正在同步「{name}」…", name = short)
        } else {
            message!(
                "正在同步「{name}」{size}…",
                name = short,
                size = human_size(bytes)
            )
        };
        let sequence = self.clipboard.sequence_number();
        self.offer.active = Some(Transfer {
            id,
            name,
            change,
            replaced: false,
            progress,
            sequence,
        });
        self.set_status(notice, StatusTone::Muted);
        diagnostic::event(format_args!(
            "event=file_requested bytes={bytes} id={id} change_count={count:?}"
        ));
    }

    pub(super) fn on_file_progress(&mut self, id: u64, report: FileProgress) {
        if let Some(notice) = self.offer.update_progress(id, report) {
            self.set_status(notice, StatusTone::Muted);
        }
    }

    pub(super) fn on_file_result(
        &mut self,
        id: u64,
        result: Result<ReceivedFile, FileTransferError>,
    ) {
        let Some(active) = self.offer.active.take_if(|active| active.id == id) else {
            return;
        };
        if active.replaced {
            // The new file is still waiting and has not written to the Windows
            // clipboard. Its sequence number cannot detect this replacement.
            drop(result);
            diagnostic::event(format_args!("event=file_superseded id={id} source=phone"));
            self.resume_auto_offer();
            return;
        }
        let name = short_name(&active.name);
        let result = match result {
            Ok(received) if superseded(active.sequence, self.clipboard.sequence_number()) => {
                diagnostic::event(format_args!(
                    "event=file_superseded bytes={}",
                    received.bytes()
                ));
                let settings = self.settings.settings();
                let notice = if settings.history
                    && settings.pull_types.contains(&SyncKind::File)
                    && matches!(self.history.add_received(active.name, &received), Ok(true))
                {
                    received.keep();
                    if self.popup.visible() {
                        self.refresh_entries();
                    }
                    message!(
                        "「{name}」已下载，但电脑剪贴板里已有更新的内容，为避免覆盖未放入剪贴板。需要时可在历史中复制它",
                        name = &name
                    )
                } else {
                    message!(
                        "「{name}」已下载，但电脑剪贴板里已有更新的内容，为避免覆盖未放入剪贴板。如仍需要，请在手机上重新复制该文件",
                        name = &name
                    )
                };
                if !self.popup.visible() {
                    self.notify(&notice, false, NotificationKind::Standard);
                }
                self.explain(notice);
                Ok(())
            }
            Ok(received) => {
                let bytes = received.bytes();
                if self.publish_file(&received).is_ok() {
                    let settings = self.settings.settings();
                    let note = if settings.history && settings.pull_types.contains(&SyncKind::File)
                    {
                        history_note(self.history.add_received(active.name, &received))
                    } else {
                        Message::new("")
                    };
                    received.keep();
                    let notice = message!(
                        "已同步「{name}」· 可直接粘贴{note}",
                        name = &name,
                        note = note
                    );
                    if !self.popup.visible() {
                        self.notify(&notice, false, NotificationKind::Standard);
                    }
                    self.set_status(notice, StatusTone::Success);
                    if self.popup.visible() {
                        self.refresh_entries();
                    }
                    diagnostic::event(format_args!("event=file_complete bytes={bytes} id={id}"));
                    Ok(())
                } else {
                    let settings = self.settings.settings();
                    if settings.history
                        && settings.pull_types.contains(&SyncKind::File)
                        && matches!(self.history.add_received(active.name, &received), Ok(true))
                    {
                        received.keep();
                        if self.popup.visible() {
                            self.refresh_entries();
                        }
                        Err(message!(
                            "已收到「{name}」，但无法放进电脑剪贴板：剪贴板可能被其他程序占用，请稍后在历史中重新复制",
                            name = &name
                        ))
                    } else {
                        Err(message!(
                            "已收到「{name}」，但无法放进电脑剪贴板：剪贴板可能被其他程序占用，请稍后在手机上重新复制该文件",
                            name = &name
                        ))
                    }
                }
            }
            Err(error) => {
                diagnostic::event(format_args!("event=file_failed reason={error} id={id}"));
                Err(match error {
                    FileTransferError::OfferExpired => {
                        message!("手机上已复制了别的内容，这个文件不再可用")
                    }
                    FileTransferError::TooLarge => {
                        message!("「{name}」太大，未能同步", name = &name)
                    }
                    FileTransferError::Disconnected => message!("iPhone 未连接，无法同步文件"),
                    FileTransferError::TimedOut => message!(
                        "同步「{name}」超时：手机长时间没有传来数据。请保持手机解锁后重新复制",
                        name = &name
                    ),
                    FileTransferError::DataUnavailable => message!(
                        "iPhone 没有提供「{name}」的内容。若文件在 iCloud 中，请先在「文件」App 下载到本机",
                        name = &name
                    ),
                    FileTransferError::Busy => {
                        message!("还有一个文件正在同步，请等它完成后再试")
                    }
                    FileTransferError::Destination => message!(
                        "无法把「{name}」保存到电脑，请检查磁盘空间和临时文件夹权限",
                        name = &name
                    ),
                    FileTransferError::SizeMismatch
                    | FileTransferError::Truncated
                    | FileTransferError::InvalidReply => {
                        message!("「{name}」传输不完整，已丢弃。请重新复制一次", name = &name)
                    }
                    FileTransferError::UnsupportedPayload => {
                        message!(
                            "「{name}」的格式无法同步。可在 iPhone「文件」App 中长按它选择「压缩」，再复制生成的 zip 文件",
                            name = &name
                        )
                    }
                    FileTransferError::Request => {
                        message!("向 iPhone 请求「{name}」失败，请重新复制一次", name = &name)
                    }
                })
            }
        };
        if let Err(notice) = result {
            self.notify(&notice, true, NotificationKind::Standard);
            self.set_status(notice, StatusTone::Warning);
        }
        self.resume_auto_offer();
    }

    fn resume_auto_offer(&mut self) {
        if self
            .offer
            .waiting
            .as_ref()
            .is_some_and(|waiting| waiting.auto)
        {
            let offer = self.offer.waiting.take().unwrap().offer;
            // Re-evaluate the live settings before handling a deferred copy.
            self.on_file_offer(offer);
        }
    }
}

/// Forget interrupts the former session even when removing a record fails.
pub(super) fn retire_forgotten_session(
    clipboard: &mut crate::clipboard::ClipboardSync,
    offer: &mut FileUi,
    pushes: &mut PushTracker,
    success: bool,
) {
    offer.clear();
    pushes.interrupt("forget");
    clipboard.allow_resend();
    if success {
        clipboard.forget();
    }
}

fn payload_bytes(clip: &Clip) -> usize {
    match clip {
        Clip::Text(text) => text.len(),
        Clip::Image { bytes, .. } => bytes.len(),
        Clip::File(_) => 0,
        Clip::OutboundFile { bytes, .. } => bytes.len(),
    }
}

fn kind_name(kind: SyncKind) -> Message {
    Message::new(match kind {
        SyncKind::Text => "文本",
        SyncKind::Image => "图片",
        SyncKind::File => "文件",
    })
}

fn size_message(bytes: u64) -> Message {
    if bytes == 0 {
        message!("大小未知")
    } else {
        message!("{size}", size = human_size(bytes))
    }
}

fn history_note(result: io::Result<bool>) -> Message {
    Message::new(match result {
        Ok(true) => "",
        Ok(false) => " · 项目过大，未加入历史",
        Err(_) => " · 历史保存失败",
    })
}

/// Writing a phone copy to Windows failed. Each cause names its own remedy; the
/// HRESULT or Win32 error is recorded in the `pull_failed` diagnostic event.
fn clipboard_error(error: ClipboardError, saved_to_history: bool) -> Message {
    Message::new(match error {
        ClipboardError::ImageTooLarge => "图片过大，未同步到电脑",
        _ if error.is_missing_codec() => {
            "这台电脑缺少 HEIC 照片解码组件，未能写入。请在 Microsoft Store 安装「HEIF 图像扩展」和「HEVC 视频扩展」，或在 iPhone「设置 → 相机 → 格式」选「兼容性最佳」"
        }
        ClipboardError::ImageCodec(_) | ClipboardError::InvalidImage => {
            "图片格式无法在电脑上解码，未同步。可在 iPhone 上截图后复制截图，或在「照片」中将图片导出为 JPEG 后再复制"
        }
        ClipboardError::Win32(_) if saved_to_history => {
            "Windows 剪贴板被其他程序占用，未能写入。请稍后在历史中重新复制"
        }
        ClipboardError::Win32(_) => {
            "Windows 剪贴板被其他程序占用，未能写入。请稍后在手机上重新复制一次"
        }
        ClipboardError::InvalidText | ClipboardError::InvalidFileList => {
            "内容格式无效，未能写入 Windows 剪贴板。请在手机上重新复制一次"
        }
    })
}

/// Reading a Windows copy for automatic sending failed.
fn clipboard_read_error(error: &ClipboardError) -> Message {
    Message::new(match error {
        ClipboardError::ImageTooLarge => {
            "电脑上复制的图片过大，未发送到 iPhone。请缩小或裁剪图片后重新复制"
        }
        ClipboardError::Win32(_) => {
            "电脑剪贴板被其他程序占用，未能读取，本次未发送。请稍后重新复制一次"
        }
        _ => {
            "电脑上复制的内容无法读取，本次未发送。请重新复制一次；图片可先另存为 PNG 或 JPG 再复制"
        }
    })
}

/// A push the phone did not accept, named by cause so a screenshot shows which.
fn push_error(error: PasteboardError, kind: SyncKind) -> Message {
    match error {
        PasteboardError::RequestTimeout => message!(
            "发送{kind}超时：iPhone 在 20 秒内没有确认。请保持手机解锁后重试",
            kind = kind_name(kind)
        ),
        PasteboardError::RequestFailed => message!(
            "iPhone 拒绝了这次{kind}写入。请解锁手机后重试",
            kind = kind_name(kind)
        ),
        PasteboardError::Disconnected => message!(
            "发送{kind}时 iPhone 断开了连接，未发送。重新连接后请在历史中再点「发送」",
            kind = kind_name(kind)
        ),
        PasteboardError::PushBusy => message!("待发送的内容过多，已暂停发送。请稍后再试"),
        PasteboardError::FileCancelled => message!("已取消发送"),
        PasteboardError::FileSuperseded => message!("手机剪贴板已变化，请重新发送"),
        PasteboardError::FileVerificationFailed => {
            message!("无法核对 iPhone 剪贴板里的文件，请重新发送")
        }
        PasteboardError::ShortcutRejected | PasteboardError::ShortcutUnavailable => {
            message!("无法启动「CopiaGo传文件」，请在 CopiaGo 设置中重新添加快捷指令")
        }
        PasteboardError::ShortcutUnconfirmed => {
            message!("发送结果未确认，请先在 iPhone 上核对，重发可能产生副本")
        }
        PasteboardError::UnsupportedPush => {
            message!("暂不支持发送这种内容")
        }
        PasteboardError::ServiceMissing
        | PasteboardError::NotificationsUnavailable
        | PasteboardError::NotificationsClosed
        | PasteboardError::MetadataUnresponsive => message!(
            "iPhone 剪贴板服务没有响应，未发送{kind}。正在重新连接，连上后请在历史中再点「发送」",
            kind = kind_name(kind)
        ),
    }
}

fn filtered_to_pc(kind: SyncKind) -> Message {
    message!(
        "iPhone 上复制了{kind}，但设置中未开启「{kind}」同步到电脑。如需同步，请在设置的「自动同步到电脑」中勾选「{kind}」",
        kind = kind_name(kind)
    )
}

/// PNG thumbnail for a history entry. An image too large to shrink within the
/// memory budget (e.g. a big progressive JPEG without an embedded preview) is
/// still saved, with an empty preview: the popup shows the generic image icon
/// (as does Python 1.2.0, which reads the same database), and the picture can
/// still be copied again from history.
fn history_preview(bytes: &[u8], width: u32, height: u32) -> io::Result<Vec<u8>> {
    // The viewer's PNG path can stream non-interlaced rows within the existing
    // memory budget. Other formats can benefit from embedded thumbnails.
    let decode = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_preview
    } else {
        decode_scaled
    };
    match decode(bytes, width, height) {
        Ok(picture) => encode_png(&picture).map_err(io::Error::other),
        Err(ImageError::ImageTooLarge) => Ok(Vec::new()),
        Err(other) => Err(io::Error::other(other)),
    }
}

#[test]
fn cancelled_file_does_not_block_another_while_its_fifo_reply_is_pending() {
    let mut pushes = PushTracker::default();
    let write = FileWrite::default();
    pushes.pending.insert(
        1,
        PendingPush {
            kind: SyncKind::File,
            row: None,
            delivery: Some((FileDelivery::Zip, write.clone())),
            started: Instant::now(),
        },
    );
    assert!(pushes.file_pending());
    assert!(write.cancel());
    assert!(!pushes.file_pending());
    assert!(pushes.pending.contains_key(&1));
}
