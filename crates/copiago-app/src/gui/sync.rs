use std::{collections::HashMap, io, path::Path, time::Instant};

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
    clipboard::{ClipboardCopy, ClipboardError, ClipboardRead, PreparedFiles, PreparedImage},
    image::{ImageError, decode_preview, decode_scaled, encode_png, png_for_device},
    tray::NotificationKind,
};

use crate::clipboard::{PhoneClip, PushQueueError, PushSource, clip_kind, superseded};
use crate::file_task::HistoryOrigin;

use super::{
    Host,
    images::{Operation, PendingCopy},
};

mod broadcast;
mod groups;
mod saved;
pub(super) use broadcast::Broadcasts;

enum ImageTarget {
    Phone { observed_at: Instant },
    Latest,
    History(HistoryRowId),
}

pub(super) enum HistoryCopy {
    Published,
    Preparing,
}

enum HistoryFiles {
    Files(PreparedFiles, Option<ReceivedFile>),
    Image(PreparedImage),
}

impl HistoryFiles {
    /// A small received file has a full snapshot. If restoring its original
    /// name fails, a decodable image can still supply pixels without a path.
    fn restore(data_dir: &Path, name: &str, bytes: &[u8]) -> io::Result<Self> {
        match files::restore_received(data_dir, name, bytes) {
            Ok(received) => Ok(Self::Files(
                PreparedFiles::new(vec![received.path().to_owned()]),
                Some(received),
            )),
            Err(error) if PreparedFiles::is_image_path(name.as_ref()) => PreparedImage::new(bytes)
                .map(Self::Image)
                .map_err(|_| error),
            Err(error) => Err(error),
        }
    }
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
    waiting: Option<Offered>,
    active: Option<Transfer>,
    /// A confirmed download is local now. New phone copies and disconnects
    /// invalidate the remote offer, not this explicit clipboard retry.
    downloaded: Vec<Downloaded>,
}

struct Downloaded {
    id: u64,
    name: String,
    location: String,
    bytes: u64,
}

struct Offered {
    id: u64,
    offer: FileOffer,
    reason: Message,
    auto: Option<FileCopy>,
}

#[derive(Clone, Copy)]
struct FileCopy {
    pending: PendingCopy,
    history: Option<(u64, u64)>,
}

impl FileCopy {
    /// Clearing history while a file waits, downloads or decodes must not
    /// resurrect the old entry or block publishing to the clipboard.
    fn record(&self, current: Option<(u64, u64)>) -> bool {
        current.is_some() && self.history == current
    }
}

struct Transfer {
    id: u64,
    automatic: bool,
    epoch: copiago_device::SyncEpoch,
    name: String,
    change: Option<PasteboardChange>,
    replaced: bool,
    save_requested: bool,
    /// Published before optional clipboard preparation. A worker failure is
    /// not a failed save, and a newer copy can supersede only the clipboard.
    saved: Option<ReceivedFile>,
    progress: Option<TransferProgress>,
    /// Automatic downloads keep the copy order from the original offer,
    /// including time spent waiting for a previous transfer to finish.
    copy: FileCopy,
}

impl Transfer {
    /// A confirmed download may outlive its automatic history permission,
    /// including when the user has already resumed by the time it completes.
    fn needs_local_retry(&self, current: copiago_device::SyncEpoch) -> bool {
        !self.automatic && !current.accepts(self.epoch)
    }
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

    /// A retained file is independent of later remote offers, even from the same phone.
    pub fn presentations(&self, language: Language) -> impl Iterator<Item = HistoryOffer> + '_ {
        self.remote_offer(language)
            .into_iter()
            .chain(self.downloaded.iter().map(|file| HistoryOffer {
                id: file.id,
                name: file.name.clone(),
                metadata: human_size(file.bytes),
                reason: message!("文件已下载，未放入剪贴板。点「复制」即可使用"),
                busy: false,
                downloaded: true,
                percent: None,
            }))
    }

    fn remote_offer(&self, language: Language) -> Option<HistoryOffer> {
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
                downloaded: false,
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
            downloaded: false,
            percent: None,
        })
    }

    /// Keep the file under normal transfer retention, without a phone history
    /// row. A new ID prevents a second click on the original offer from copying.
    fn retain_download(&mut self, name: String, file: ReceivedFile) -> Message {
        let notice = message!(
            "「{name}」已下载，未放入剪贴板。需要时可在面板中点「复制」",
            name = short_name(&name)
        );
        let id = self.allocate_id();
        self.downloaded.push(Downloaded {
            id,
            name,
            location: file
                .location()
                .expect("generated transfer directory and UTF-8 filename"),
            bytes: file.bytes(),
        });
        file.keep();
        notice
    }

    fn allocate_id(&mut self) -> u64 {
        super::phones::next_task()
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

    /// Drop unconfirmed offers and invalidate automatic results, including a
    /// file already being decoded. A confirmed transfer retains its owner.
    pub(super) fn stop_automatic(&mut self) -> Option<u64> {
        self.waiting = None;
        self.active.take_if(|t| t.automatic).map(|t| t.id)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Default)]
pub(super) struct PushTracker {
    photo_revision: u64,
    manual_photo_revision: u64,
    last_observation: Option<Instant>,
    pending: HashMap<u64, PendingPush>,
}
/// Snapshot recipients and automatic Photos consent at observation time,
/// before the clipboard read or a potentially slow HEIC conversion starts.
#[derive(Default)]
struct CopyTargets {
    group_revision: u64,
    keys: Vec<i64>,
    photos: Vec<(i64, u64)>,
}

/// Share the extra immutable PNG storage between phones. Only confirmed
/// clipboard pushes may start an independent Photos task.
type AlbumImages = std::sync::Arc<[std::sync::Arc<[u8]>]>;

/// A clipboard ACK can arrive after the source entry was deleted. Pin every
/// selected history revision through the follow-up save and its retries.
#[derive(Clone)]
struct PendingAlbum {
    images: AlbumImages,
    origin: Option<HistoryOrigin<HistoryRowId>>,
}

/// Capture all original members even when the optional Photos save is off.
fn history_image_origin(
    page: &copiago_ui::history::HistoryPage,
    row: HistoryRowId,
    count: usize,
) -> Option<HistoryOrigin<HistoryRowId>> {
    let rows = if count == 1 {
        vec![row]
    } else {
        let ids = page.image_group(row);
        if ids.len() != count {
            return None;
        }
        ids.into_iter()
            .map(|id| HistoryRowId { id, ..row })
            .collect()
    };
    HistoryOrigin::capture(rows, |id| page.file_source_revision(id))
}

impl PendingAlbum {
    fn capture(
        page: &copiago_ui::history::HistoryPage,
        row: Option<HistoryRowId>,
        clip: &Clip,
    ) -> Option<Self> {
        let images = album_pngs(clip)?;
        let origin = if let Some(row) = row {
            Some(history_image_origin(page, row, images.len())?)
        } else {
            None
        };
        Some(Self { images, origin })
    }
}

fn album_pngs(clip: &Clip) -> Option<AlbumImages> {
    match clip {
        Clip::Image { bytes, uti } if uti == "public.png" => {
            Some([std::sync::Arc::from(bytes.as_slice())].into())
        }
        Clip::Images(items)
            if !items.is_empty() && items.iter().all(|item| item.uti == "public.png") =>
        {
            Some(
                items
                    .iter()
                    .map(|item| std::sync::Arc::<[u8]>::from(item.bytes.as_slice()))
                    .collect(),
            )
        }
        _ => None,
    }
}

struct PendingPush {
    album: Option<PendingAlbum>,
    kind: SyncKind,
    images: usize,
    row: Option<HistoryRowId>,
    delivery: Option<(FileDelivery, FileWrite)>,
    started: Instant,
}
impl PushTracker {
    /// An offer or unsupported copy may not change the local clipboard,
    /// but it still supersedes images being prepared for that phone.
    pub(super) fn invalidate_images(&mut self) {
        self.last_observation = Some(Instant::now());
    }

    fn manual_photos_allowed(&self, key: i64, photos: &[(i64, u64)]) -> bool {
        photos.contains(&(key, self.manual_photo_revision))
    }

    fn accepts_images(&self, at: Instant) -> bool {
        self.last_observation.is_none_or(|last| last <= at)
    }

    /// Disabling Photos also invalidates follow-ups awaiting a clipboard ACK.
    pub(super) fn stop_synced_groups(&mut self) {
        for pending in self.pending.values_mut() {
            if pending.row.is_none() && pending.images > 1 {
                pending.album = None;
            }
        }
    }

    pub(super) fn stop_photos(&mut self, only_auto: bool) {
        self.photo_revision = self.photo_revision.wrapping_add(1);
        if !only_auto {
            self.manual_photo_revision = self.manual_photo_revision.wrapping_add(1);
        }
        for pending in self.pending.values_mut() {
            if !only_auto || pending.row.is_none() {
                pending.album = None;
            }
        }
    }

    pub(super) fn stop_automatic(&mut self) {
        self.pending
            .retain(|_, push| push.row.is_some() || push.delivery.is_some());
    }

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
        super::phones::next_task()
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
        let settings = self.phone.settings.settings();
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

    /// Capture per-phone consent before an asynchronous history conversion.
    /// Enabling Photos later cannot grant storage permission retroactively.
    fn history_photo_targets(&self) -> Vec<(i64, u64)> {
        self.phones()
            .filter(|p| p.online() && p.settings.settings().save_photos)
            .map(|p| (p.key, p.pushes.manual_photo_revision))
            .collect()
    }

    fn retain_image_targets(&self, keys: &mut Vec<i64>, at: Instant) {
        keys.retain(|key| {
            self.phones()
                .any(|phone| phone.key == *key && phone.online() && phone.pushes.accepts_images(at))
        });
    }

    pub(super) fn on_windows_copy(&mut self, now: Instant) {
        self.observe_windows_copy(self.clipboard.sequence_number(), now);
    }

    pub(super) fn observe_windows_copy(&mut self, sequence: u32, now: Instant) {
        self.clipboard.clipboard_changed();
        let record = self.phone.settings.settings().pc_history;
        if self.clipboard_sync.local_copy_waiting(sequence) {
            for phone in std::iter::once(&mut self.phone).chain(self.peers.values_mut()) {
                phone.outgoing.cancel_queued_image();
            }
        }
        if !self
            .clipboard_sync
            .should_read_windows(sequence, record, now)
        {
            return;
        }
        self.images.cancel(Operation::ReadWindows);
        let targets = CopyTargets {
            group_revision: self.images.group_revision(),
            keys: self.online_keys(),
            photos: self
                .phones()
                .filter_map(|phone| {
                    let settings = phone.settings.settings();
                    (phone.online() && settings.save_photos && settings.save_synced_photos)
                        .then_some((phone.key, phone.pushes.photo_revision))
                })
                .collect(),
        };
        let observed_at = now;
        let reading = self.clipboard_sync.begin_windows_read();
        if let Some(reader) = self.clipboard.image_reader() {
            let epoch = self.pause.control.current();
            let op = if epoch.paused() {
                Operation::PausedHistory
            } else {
                Operation::ReadWindows
            };
            let revision = self.images.history_revision(Source::Pc);
            self.images.submit(
                op,
                move || {
                    let read = reader.read_if_current(&reading);
                    let thumbnail = match &read {
                        Ok(ClipboardCopy {
                            content: ClipboardRead::Png(bytes),
                            marked: false,
                        }) => prepare_thumbnail(bytes, record),
                        _ => Ok(Vec::new()),
                    };
                    (read, thumbnail, reading)
                },
                move |host, (read, thumbnail, reading), now| {
                    // An obsolete queued read returns Empty under the clipboard
                    // lock. A completed paused read can still enter local history.
                    if epoch.paused() || reading.matches(host.clipboard.sequence_number()) {
                        let record = record && host.images.history_revision(Source::Pc) == revision;
                        let targets = if host.pause.control.current().accepts(epoch) {
                            targets
                        } else {
                            CopyTargets::default()
                        };
                        host.finish_windows_copy(
                            read,
                            record,
                            thumbnail,
                            now,
                            targets,
                            observed_at,
                        );
                    }
                },
            );
            return;
        }
        let read = self.clipboard.read_if_current(&reading);
        self.finish_windows_copy(read, record, Ok(Vec::new()), now, targets, observed_at);
    }

    fn finish_windows_copy(
        &mut self,
        read: Result<ClipboardCopy, ClipboardError>,
        record: bool,
        thumbnail: Thumbnail,
        now: Instant,
        mut targets: CopyTargets,
        observed_at: Instant,
    ) {
        let read = match read {
            Ok(read) => read,
            Err(error) => {
                diagnostic::event(format_args!(
                    "event=pc_read_failed {}",
                    error.diagnostic_fields()
                ));
                if !targets.keys.is_empty() && self.clipboard_sync.auto_push() {
                    self.set_status(clipboard_read_error(&error), StatusTone::Warning);
                }
                return;
            }
        };
        if let ClipboardRead::ImageFiles(paths) = read.content {
            if !read.marked {
                self.queue_pc_group(paths, record, observed_at, targets);
            }
            return;
        }
        if let copiago_win::clipboard::ClipboardRead::Files(paths) = &read.content {
            if record && !read.marked {
                self.record_files(paths, now);
            }
            return;
        }
        if !targets.keys.is_empty()
            && let Some(kind) = self.clipboard_sync.push_filtered(&read)
        {
            diagnostic::event(format_args!("event=push_filtered kind={}", kind.as_str()));
            self.explain(message!(
                "电脑上复制了{kind}，但设置中未开启「{kind}」同步到 iPhone。如需同步，请在设置的「自动同步到 iPhone」中勾选「{kind}」",
                kind = kind_name(kind)
            ));
        }
        let photos = if read.marked {
            &[][..]
        } else {
            targets.photos.as_slice()
        };
        let Some(action) = self.clipboard_sync.classify_windows(read, record) else {
            return;
        };
        // A password manager asked that its copies not be kept; send them only.
        if action.record {
            self.record_clip(Source::Pc, &action.clip, thumbnail, observed_at);
            if self.popup.visible() {
                self.refresh_entries();
                self.redraw(now);
            }
        }
        if action.kind == SyncKind::Image {
            self.retain_image_targets(&mut targets.keys, observed_at);
        }
        if action.push && !targets.keys.is_empty() {
            self.broadcast_to_with_album(
                action.clip,
                action.kind,
                None,
                None,
                targets.keys,
                photos,
            );
        }
    }

    /// Only local automatic image copies enter here. Manual history sends
    /// and copies relayed between iPhones have separate consent and targets.
    fn broadcast_pc_images(&mut self, clip: Clip, targets: CopyTargets) {
        self.broadcast_to_with_album(
            clip,
            SyncKind::Image,
            None,
            None,
            targets.keys,
            &targets.photos,
        );
    }

    fn broadcast_to(
        &mut self,
        clip: Clip,
        kind: SyncKind,
        row: Option<HistoryRowId>,
        source: Option<i64>,
        targets: Vec<i64>,
    ) {
        self.broadcast_to_with_album(clip, kind, row, source, targets, &[]);
    }

    fn broadcast_to_with_album(
        &mut self,
        clip: Clip,
        kind: SyncKind,
        row: Option<HistoryRowId>,
        source: Option<i64>,
        targets: Vec<i64>,
        photos: &[(i64, u64)],
    ) {
        let mut album = None;
        let manual = row.map(|row| {
            self.history_page.sending(row);
            self.broadcasts
                .begin(row, kind, image_count(&clip), &targets)
        });
        crate::clipboard::fan_out(clip, targets, source, |key, copy| {
            let mut online = false;
            self.with_phone(key, |host| {
                if host.phone.online() {
                    online = true;
                    let id = manual.unwrap_or_else(|| host.phone.pushes.allocate());
                    let prefs = host.phone.settings.settings();
                    let save = kind == SyncKind::Image
                        && source.is_none()
                        && prefs.save_photos
                        && if row.is_some() {
                            host.phone.pushes.manual_photos_allowed(key, photos)
                        } else {
                            prefs.save_synced_photos
                                && photos.contains(&(key, host.phone.pushes.photo_revision))
                        };
                    if save && album.is_none() {
                        album = PendingAlbum::capture(&host.history_page, row, &copy);
                    }
                    host.enqueue(id, copy, kind, row, source);
                    if save && let Some(push) = host.phone.pushes.pending.get_mut(&id) {
                        push.album = album.clone();
                    }
                }
            });
            if !online && let Some(id) = manual {
                self.recipient_result(id, key, Some(message!("iPhone 未连接，无法发送")));
            }
        });
    }

    pub(super) fn enqueue(
        &mut self,
        id: u64,
        clip: Clip,
        kind: SyncKind,
        row: Option<HistoryRowId>,
        from_phone: Option<i64>,
    ) {
        let delivery = match &clip {
            Clip::OutboundFile {
                delivery, write, ..
            } => Some((*delivery, write.clone())),
            _ => None,
        };
        let images = image_count(&clip);
        let manual = row.is_some() || delivery.is_some();
        let source = if let Some(row) = row
            && kind == SyncKind::Image
        {
            let Some(origin) = history_image_origin(&self.history_page, row, images.max(1)) else {
                self.recipient_result(
                    id,
                    self.phone.key,
                    Some(message!("历史记录已变化，请重新选择文件")),
                );
                return;
            };
            PushSource::Manual(Some(origin))
        } else if manual {
            PushSource::Manual(None)
        } else if from_phone.is_some() {
            PushSource::Relay
        } else {
            PushSource::Windows
        };
        match self
            .phone
            .outgoing
            .queue_push(clip, Some(id), source, &self.phone.worker.commands)
        {
            Ok(true) => {
                self.phone.pushes.pending.insert(
                    id,
                    PendingPush {
                        album: None,
                        kind,
                        images,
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
                if images > 1 && !manual {
                    self.report_send(match error {
                        PushQueueError::Full => message!("发送队列已满，请稍后重试"),
                        PushQueueError::Closed => message!("iPhone 未连接，无法发送"),
                    });
                }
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
                    } else if row.is_some() {
                        self.recipient_result(id, self.phone.key, Some(notice));
                    }
                }
            }
        }
    }

    pub(super) fn send_from_history(&mut self, row: HistoryRowId) {
        if self.broadcasts.busy(row) {
            return;
        }
        self.images.cancel(Operation::SendHistory);
        self.images.cancel(Operation::SelectFiles);
        if row.source == Source::Pc
            && let Some(entry) = self.history_page.entry(row)
            && entry.kind == "pc_files"
        {
            // Use the history identities even when a phone is still online.
            // Otherwise a replaced path could be pinned only after disconnect.
            let files = entry
                .files
                .iter()
                .map(|item| item.local.clone())
                .collect::<Option<Vec<_>>>();
            let Some(files) = files.filter(|files| !files.is_empty()) else {
                self.report_send(message!("找不到原文件，请重新选择文件"));
                return;
            };
            let Some(origin) = self.file_origin([row]) else {
                return;
            };
            let targets = self.file_targets();
            self.images.submit(
                Operation::SelectFiles,
                move || {
                    files
                        .into_iter()
                        .map(|f| f.pin())
                        .collect::<io::Result<_>>()
                        .and_then(|pins| crate::gui::file_send::pinned_files(pins, origin))
                },
                move |host, request, _| match request {
                    Ok(mut request) if host.check_file_history(&request) => {
                        if targets.is_empty() || targets != host.file_targets() {
                            host.confirm_local_request(request);
                        } else {
                            request.row = host.peers.is_empty().then_some(row);
                            host.prepare_files(request);
                        }
                    }
                    Ok(_) => {}
                    Err(_) => host.report_send(message!("文件已更改，请重新选择文件")),
                },
            );
            return;
        }
        if !self.any_online() {
            diagnostic::event(format_args!(
                "event=history_send_failed stage=preflight reason=disconnected"
            ));
            let notice = message!("iPhone 未连接，无法发送");
            self.preview_send_feedback(Some(row), &notice);
            self.report_send(notice);
            return;
        }
        if row.source == Source::Phone {
            self.prepare_received_file(row);
            return;
        }
        let targets = self.online_keys();
        let requested = Instant::now();
        let sequence = self.clipboard.sequence_number();
        let revision = self
            .history_page
            .file_revision(row)
            .or_else(|| self.history_page.image_revision(row));
        let mut image_targets = targets.clone();
        let photos = self.history_photo_targets();
        let send_image = move |host: &mut Host<'_>, clip, _| {
            if revision.is_none()
                || host
                    .history_page
                    .file_revision(row)
                    .or_else(|| host.history_page.image_revision(row))
                    != revision
            {
                return;
            }
            host.retain_image_targets(&mut image_targets, requested);
            if image_targets.is_empty()
                || superseded(sequence, host.clipboard.sequence_number())
                || host.clipboard_sync.newer_copy(requested)
            {
                host.report_send(message!("已有更新的复制内容，图片未发送"));
                return;
            }
            host.send_history_clip(row, clip, image_targets, &photos);
        };
        let clip = match self.history.get(row.id) {
            Err(err) => {
                diagnostic::event(format_args!(
                    "event=history_read_failed stage=send error={:?} os_code={:?}",
                    err.kind(),
                    err.raw_os_error()
                ));
                Err(message!("无法读取这条历史"))
            }
            Ok(Some(StoredClip::Saved(file))) if row.source == Source::Pc => {
                self.images.submit(
                    Operation::SendHistory,
                    move || {
                        let pin = file.pin().map_err(|_| message!("文件不可用或无法访问"))?;
                        let bytes = crate::clipboard::read_local_image(
                            &pin,
                            copiago_core::clip::MAX_IMAGE_BATCH_BYTES,
                        )
                        .map_err(|_| message!("文件不可用或无法访问"))?;
                        image_for_phone(bytes)
                    },
                    send_image,
                );
                return;
            }
            Ok(Some(StoredClip::Text(text))) => Ok(Clip::Text(text)),
            Ok(Some(StoredClip::Image(bytes))) => {
                self.images.submit(
                    Operation::SendHistory,
                    move || image_for_phone(bytes),
                    send_image,
                );
                return;
            }
            _ => Err(message!("无法读取这条历史")),
        };
        self.send_history_clip(row, clip, targets, &[]);
    }

    fn send_history_clip(
        &mut self,
        row: HistoryRowId,
        clip: Result<Clip, Message>,
        targets: Vec<i64>,
        photos: &[(i64, u64)],
    ) {
        match clip {
            Ok(clip) => {
                let kind = clip_kind(&clip);
                self.broadcast_to_with_album(clip, kind, Some(row), None, targets, photos);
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
            album,
            kind,
            images,
            row,
            delivery,
            started,
        }) = self.phone.pushes.pending.remove(&id)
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
                if row.is_some() {
                    self.recipient_result(id, self.phone.key, None);
                } else {
                    let notice = message!("已发送{kind}到 iPhone", kind = push_name(kind, images));
                    self.set_status(notice, StatusTone::Success);
                }
                if let Some(album) = album {
                    self.save_clip_photos(album.images, album.origin);
                }
            }
            Err(error) => {
                self.phone.outgoing.allow_resend();
                diagnostic::event(format_args!(
                    "event=push_failed id={id} duration_ms={} reason={error:?} kind={}",
                    started.elapsed().as_millis(),
                    kind.as_str()
                ));
                if delivery.is_some() {
                    let notice = match error {
                        PasteboardError::Disconnected => {
                            message!("传输中断。请检查无线连接或数据线，重新连接后重试未发送项。")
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
                let notice = push_error(error, kind);
                if row.is_some() {
                    self.recipient_result(id, self.phone.key, Some(notice));
                    return;
                }
                self.notify(&notice, true, NotificationKind::Standard);
                self.set_status(notice, StatusTone::Warning);
            }
        }
    }

    pub(super) fn on_phone_copy(
        &mut self,
        clip: Clip,
        disconnected: bool,
        observed_at: Instant,
        mut trace: ImageTrace,
    ) {
        self.invalidate_paste();
        self.clear_waiting_offer();
        let sequence = self.clipboard.sequence_number();
        let image = matches!(clip, Clip::Image { .. } | Clip::Images(_));
        let (stale, outgoing) = self.clipboard_sync.plan_phone_copy(
            &clip,
            disconnected,
            observed_at,
            !image && !self.peers.is_empty(),
            || sequence,
        );
        if !stale {
            self.images.phone_changed(self.phone.key);
            if image
                && self.clipboard_sync.may_relay(SyncKind::Image)
                && !self.clipboard_sync.share_image_write()
            {
                self.queue_relay(&clip, observed_at, sequence);
            }
        }
        if let Some(outgoing) = outgoing {
            self.broadcast_to(
                outgoing,
                clip_kind(&clip),
                None,
                Some(self.phone.key),
                self.online_keys(),
            );
        }
        let outcome = self.clipboard_sync.receive_phone(clip, stale);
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
                if let Clip::Images(items) = held
                    && self.phone.settings.settings().history
                {
                    self.hold_group(items.clone(), observed_at, stale, trace);
                } else if let Clip::Image { bytes, uti } = held
                    && self.phone.settings.settings().history
                    && bytes.len() <= history::MAX_ITEM_BYTES
                {
                    // The tray can consume the pending copy before its thumbnail is ready.
                    // Return the worker's copy so recording never depends on that slot.
                    let (bytes, uti) = (bytes.clone(), uti.clone());
                    let key = self.phone.key;
                    self.images.submit(
                        Operation::HeldHistory(key),
                        move || {
                            let thumbnail = prepare_thumbnail(&bytes, true);
                            (Clip::Image { bytes, uti }, thumbnail)
                        },
                        move |host, (clip, thumbnail), _| {
                            host.with_phone(key, |owner| {
                                let note =
                                    owner.record_clip(Source::Phone, &clip, thumbnail, observed_at);
                                owner.finish_hold(kind, stale, note, trace);
                            });
                        },
                    );
                } else {
                    let note = self.record_clip(Source::Phone, held, Ok(Vec::new()), observed_at);
                    self.finish_hold(kind, stale, note, trace);
                }
            }
            PhoneClip::Write(Clip::Images(items), _) => {
                let pending = self.images.begin_copy(sequence);
                self.queue_phone_group(items, pending, Some(observed_at), trace);
            }
            PhoneClip::Write(clip @ Clip::Image { .. }, _) => {
                trace.queued();
                let pending = self.images.begin_copy(sequence);
                self.queue_image(clip, pending, ImageTarget::Phone { observed_at }, trace);
            }
            PhoneClip::Write(clip, _) => {
                let result = self.write_clip(&clip, sequence);
                self.finish_pull(&clip, observed_at, result, Some(Ok(Vec::new())), trace);
            }
        }
    }

    // Convert only once for all recipients and never add a newly connected
    // phone to a copy observed before it was online.
    fn queue_relay(&mut self, clip: &Clip, observed_at: Instant, sequence: u32) {
        let key = self.phone.key;
        let mut targets = self.online_keys();
        targets.retain(|other| *other != key);
        if targets.is_empty() {
            return;
        }
        let clip = clip.clone();
        self.images.submit(
            Operation::Relay(key),
            move || match clip {
                Clip::Image { bytes, .. } => image_for_phone(bytes),
                Clip::Images(items) => crate::clipboard::normalized_images(&items)
                    .map(Clip::Images)
                    .map_err(groups::group_error),
                _ => unreachable!(),
            },
            move |host, result, _| {
                host.retain_image_targets(&mut targets, observed_at);
                if targets.is_empty()
                    || !host.clipboard_sync.is_latest(observed_at)
                    || !host.clipboard_sync.may_relay(SyncKind::Image)
                    || superseded(sequence, host.clipboard.sequence_number())
                {
                    return;
                }
                match result {
                    Ok(copy) => host.broadcast_to(copy, SyncKind::Image, None, Some(key), targets),
                    Err(notice) => host.report_send(notice),
                }
            },
        );
    }

    fn queue_image(
        &mut self,
        clip: Clip,
        pending: PendingCopy,
        target: ImageTarget,
        mut trace: ImageTrace,
    ) {
        let key = self.phone.key;
        let epoch = self.phone.history_epoch;
        // HeldHistory already owns recording a tray copy. Its manual Windows
        // publication must survive a pause without re-recording the image.
        let op = match target {
            ImageTarget::History(_) => Operation::CopyHistory,
            ImageTarget::Latest => Operation::UseLatest(key),
            ImageTarget::Phone { .. } => Operation::Phone(key),
        };
        let record = op == Operation::Phone(key) && self.phone.settings.settings().history;
        let revision = self.images.history_revision(Source::Phone);
        let started = Instant::now();
        if !matches!(target, ImageTarget::Phone { .. }) {
            self.images
                .cancel_matching(|op| matches!(op, Operation::Phone(_)));
        }
        // Snapshot recipients now, excluding the origin and any later connections.
        let mut targets = if matches!(target, ImageTarget::Phone { .. })
            && self.clipboard_sync.share_image_write()
        {
            self.online_keys()
        } else {
            Vec::new()
        };
        targets.retain(|other| *other != key);
        let relay_image = !targets.is_empty();
        let sequence = pending.sequence;
        let pull_revision = self.images.pull_revision();
        let relay_revision = self.images.relay_revision();
        self.images.submit(
            op,
            move || {
                let Clip::Image { bytes, uti } = &clip else {
                    unreachable!()
                };
                diagnostic::context::mark(diagnostic::context::Step::Prepare);
                let preparing = Instant::now();
                let (mut staged, relay) = crate::clipboard::prepare_phone_image(bytes, relay_image);
                let prepare_time = preparing.elapsed();
                let thumbnail = match &mut staged {
                    Ok(image) if record && uti == "public.heic" && bytes.len() <= history::MAX_ITEM_BYTES => {
                        match image.thumbnail_png(history::THUMBNAIL_WIDTH, history::THUMBNAIL_HEIGHT) {
                            Err(ClipboardError::ImageTooLarge) => Ok(Vec::new()),
                            result => result.map_err(io::Error::other),
                        }
                    }
                    Ok(_) | Err(ClipboardError::Win32(_)) => prepare_thumbnail(bytes, record),
                    _ => Ok(Vec::new()),
                };
                (clip, staged, thumbnail, prepare_time, relay)
            },
            move |host, (clip, staged, thumbnail, prepare_time, relay), now| {
                trace.prepared(prepare_time);
                if !matches!(target, ImageTarget::Phone { .. }) || diagnostic::verbose() {
                    let elapsed = started.elapsed().as_millis();
                    diagnostic::event(format_args!(
                        "event=image_prepared ok={} duration_ms={elapsed}",
                        staged.is_ok()
                    ));
                }
                let outdated = matches!(target, ImageTarget::Phone { observed_at } if !host.clipboard_sync.is_latest(observed_at));
                let thumbnail = (record && host.images.history_revision(Source::Phone) == revision)
                    .then_some(thumbnail);
                let current = !outdated
                    && host.images.current_copy(pending, host.clipboard.sequence_number());
                if current && let Some(copy) = relay
                    && relay_revision==host.images.relay_revision()
                    && host.clipboard_sync.may_relay(SyncKind::Image)
                {
                    host.retain_image_targets(&mut targets,started);
                    host.broadcast_to(copy, SyncKind::Image, None, Some(key), targets);
                }
                // Disabling automatic pull withdraws only the Windows write, not
                // the relay above or a manual copy from the tray or history.
                if matches!(target, ImageTarget::Phone { .. })
                    && pull_revision != host.images.pull_revision()
                {
                    return;
                }
                let result = if !current {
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
                        // An independent phone may already have won the system
                        // clipboard. Keep this source in the merged history.
                        if let ImageTarget::Phone { observed_at } = target
                            && let Some(thumbnail) = thumbnail {
                            host.with_phone(key, |owner| {
                                if owner.phone.history_epoch == epoch {
                                    owner.record_clip(Source::Phone, &clip, thumbnail, observed_at);
                                    if owner.popup.visible() { owner.refresh_entries(); }
                                }
                            });
                        }
                        return;
                    }
                    Ok(true) => {
                        host.clipboard_sync
                            .mark_written(host.clipboard.sequence_number());
                        Ok(())
                    }
                    Err(error) => Err(error),
                };
                match target {
                    ImageTarget::Phone { .. } | ImageTarget::Latest => {
                        host.with_phone(key, |owner| {
                            let thumbnail = thumbnail.filter(|_| owner.phone.history_epoch == epoch);
                            if let ImageTarget::Phone { observed_at } = target {
                                owner.finish_pull(&clip, observed_at, result, thumbnail, trace);
                            } else {
                                owner.finish_latest(&clip, result, thumbnail);
                            }
                        });
                    }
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
        if self.pending_source != Some(self.phone.key) {
            return;
        }
        let Some(pending) = self.clipboard_sync.pending() else {
            return;
        };
        let bytes = payload_bytes(pending);
        diagnostic::event(format_args!(
            "event=pull_held kind={} bytes={bytes} while_disconnected={stale}{trace}",
            kind.as_str()
        ));
        let notice = if self.phone.settings.settings().pull {
            let notice = message!(
                "已保留 iPhone 的{kind}，未覆盖电脑剪贴板。可从托盘菜单使用{note}",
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
        observed_at: Instant,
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
            let saved_to_history = self.save_failed_copy(clip, &error, thumbnail, observed_at);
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
            |thumbnail| self.record_clip(Source::Phone, clip, thumbnail, observed_at),
        );
        diagnostic::health::synced();
        diagnostic::event(format_args!(
            "event=pull_complete kind={} bytes={bytes} while_disconnected=false{trace}",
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
        // take_pending reserves the click time without invalidating a relay
        // of this same image, queued before the manual conversion.
        let pending = self.images.begin_copy(self.clipboard.sequence_number());
        if let Clip::Images(items) = clip {
            self.queue_phone_group(items, pending, None, ImageTrace::default());
            return;
        }
        if matches!(&clip, Clip::Image { .. }) {
            self.queue_image(clip, pending, ImageTarget::Latest, ImageTrace::default());
            return;
        }
        let result = self.write_clip(&clip, pending.sequence);
        self.finish_latest(&clip, result, Some(Ok(Vec::new())));
    }

    fn save_failed_copy(
        &self,
        clip: &Clip,
        error: &ClipboardError,
        thumbnail: Option<Thumbnail>,
        observed_at: Instant,
    ) -> bool {
        matches!(error, ClipboardError::Win32(_))
            && self.phone.settings.settings().history
            && thumbnail.is_some_and(|thumbnail| {
                matches!(
                    self.history
                        .for_phone(self.phone.key)
                        .observed_at(observed_at)
                        .add(Source::Phone, clip, |_, _, _| thumbnail),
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
            // The held image may no longer be the newest record. Do not scan
            // encrypted history on the UI thread or recreate a deleted entry.
            Err(ClipboardError::Win32(_)) if matches!(clip, Clip::Image { .. }) => {
                self.set_status(
                    message!("Windows 剪贴板被占用。请稍后从历史中重新复制这张图片；若找不到，请在 iPhone 上重新复制"),
                    StatusTone::Warning,
                );
            }
            Err(error) => {
                let saved_to_history =
                    self.save_failed_copy(clip, &error, thumbnail, Instant::now());
                self.set_status(
                    clipboard_error(error, saved_to_history),
                    StatusTone::Warning,
                );
            }
        }
    }

    pub(super) fn copy_from_history(
        &mut self,
        id: HistoryRowId,
        selection: Option<(u32, u32)>,
    ) -> io::Result<HistoryCopy> {
        // Both a full row and a selection can require a slow DPAPI read.
        let pending = self
            .images
            .begin_manual_copy(&mut self.clipboard_sync, self.clipboard.sequence_number());
        let clip = if let Some((start, end)) = selection {
            self.history_page
                .selection_text(id, start, end, || {
                    match self.history.get(id.id).ok()?? {
                        StoredClip::Text(text) => Some(text),
                        _ => None,
                    }
                })
                .map(StoredClip::Text)
        } else {
            self.history.get(id.id)?
        }
        .ok_or(io::ErrorKind::NotFound)?;
        match clip {
            StoredClip::Text(text) => self
                .write_clip(&Clip::Text(text), pending.sequence)
                .map_err(io::Error::other),
            StoredClip::Image(bytes) => {
                self.queue_image(
                    Clip::Image {
                        bytes,
                        uti: String::new(),
                    },
                    pending,
                    ImageTarget::History(id),
                    ImageTrace::default(),
                );
                return Ok(HistoryCopy::Preparing);
            }
            files => return self.copy_history_files(id, files, pending),
        }?;
        Ok(HistoryCopy::Published)
    }

    fn copy_history_files(
        &mut self,
        id: HistoryRowId,
        clip: StoredClip,
        pending: PendingCopy,
    ) -> io::Result<HistoryCopy> {
        let local = self.history_page.single_local_file(id);
        let data_dir = self.data_dir.clone();
        let image = match &clip {
            StoredClip::PcFiles(paths) => {
                matches!(paths.as_slice(), [path] if PreparedFiles::is_image_path(path))
            }
            StoredClip::Saved(_) => true, // Revalidate removable storage off the UI thread.
            StoredClip::File { name, .. } => PreparedFiles::is_image_path(name.as_ref()),
            StoredClip::Received { location } => PreparedFiles::is_image_path(location.as_ref()),
            _ => unreachable!(),
        };
        let prepare = move || -> io::Result<_> {
            match clip {
                StoredClip::PcFiles(paths) => {
                    let prepared = local
                        .and_then(|file| PreparedFiles::from_local(file, None))
                        .unwrap_or_else(|| PreparedFiles::plain(paths));
                    Ok(HistoryFiles::Files(prepared, None))
                }
                StoredClip::Saved(file) => {
                    Ok(HistoryFiles::Files(PreparedFiles::saved(file)?, None))
                }
                StoredClip::File { name, bytes } => {
                    if image
                        && let Some(file) = local
                        && let Some(prepared) =
                            PreparedFiles::from_local(file.clone(), Some(&bytes))
                        && files::refresh_received(&data_dir, &file).is_ok()
                    {
                        return Ok(HistoryFiles::Files(prepared, None));
                    }
                    HistoryFiles::restore(&data_dir, &name, &bytes)
                }
                StoredClip::Received { location } => {
                    let received = files::open_received(&data_dir, &location)?;
                    let prepared = local
                        .and_then(|file| PreparedFiles::from_local(file, None))
                        .unwrap_or_else(|| PreparedFiles::plain(vec![received.path().to_owned()]));
                    Ok(HistoryFiles::Files(prepared, Some(received)))
                }
                _ => unreachable!(),
            }
        };
        if !image {
            self.publish_history_files(prepare()?, pending.sequence)
                .map_err(io::Error::other)?;
            return Ok(HistoryCopy::Published);
        }
        self.images
            .cancel_matching(|op| matches!(op, Operation::Phone(_)));
        self.images.submit(
            Operation::CopyHistory,
            prepare,
            move |host, prepared, now| {
                let copied = prepared.is_ok_and(|files| {
                    host.images
                        .current_copy(pending, host.clipboard.sequence_number())
                        && host.publish_history_files(files, pending.sequence).is_ok()
                });
                let hide = host.hide_after_image.take() == Some(id);
                host.finish_history_copy(id, copied, hide, now);
            },
        );
        Ok(HistoryCopy::Preparing)
    }

    fn record_clip(
        &self,
        source: Source,
        clip: &Clip,
        thumbnail: Thumbnail,
        observed_at: Instant,
    ) -> Message {
        let settings = self.phone.settings.settings();
        let record = match source {
            Source::Phone => settings.history,
            Source::Pc => settings.pc_history,
        };
        if record {
            history_note(
                self.history
                    .for_phone(self.phone.key)
                    .observed_at(observed_at)
                    .add(source, clip, |_, _, _| thumbnail),
            )
        } else {
            Message::new("")
        }
    }

    /// Writes text such as a diagnostic report. Marked as our own write, so it is
    /// neither synced to the iPhone nor recorded in the PC history.
    pub(super) fn write_local_text(&mut self, text: String) -> Result<(), ClipboardError> {
        self.write_clip(&Clip::Text(text), 0)
    }

    fn write_clip(&mut self, clip: &Clip, sequence: u32) -> Result<(), ClipboardError> {
        match clip {
            Clip::Text(text) => self.clipboard.write_text_if_current(text, sequence),
            Clip::Image { .. } | Clip::Images(_) => {
                unreachable!("images are prepared on the image worker")
            }
            Clip::File(_) | Clip::OutboundFile { .. } => unreachable!("files use publish_files"),
        }?;
        self.clipboard_sync
            .mark_written(self.clipboard.sequence_number());
        Ok(())
    }

    fn publish_files(&mut self, files: PreparedFiles, sequence: u32) -> Result<(), ClipboardError> {
        self.publish_history_files(HistoryFiles::Files(files, None), sequence)
    }

    fn publish_history_files(
        &mut self,
        prepared: HistoryFiles,
        sequence: u32,
    ) -> Result<(), ClipboardError> {
        let (published, received) = match prepared {
            HistoryFiles::Files(files, received) => {
                (self.clipboard.publish_files(files, sequence)?, received)
            }
            HistoryFiles::Image(image) => (self.clipboard.publish_image(image, sequence)?, None),
        };
        if !published {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        self.clipboard_sync
            .mark_written(self.clipboard.sequence_number());
        if let Some(file) = received {
            file.keep();
        }
        Ok(())
    }

    pub(super) fn on_file_offer(&mut self, offer: FileOffer, observed_at: Instant) {
        if !self.phone.offer.observe_offer(offer.change.as_ref()) {
            return;
        }
        self.clear_waiting_offer();
        self.consider_offer(offer, |host| FileCopy {
            pending: host.images.begin_auto_file(
                &mut host.clipboard_sync,
                host.clipboard.sequence_number(),
                observed_at,
            ),
            history: host.file_history(),
        });
    }

    fn file_history(&self) -> Option<(u64, u64)> {
        let settings = self.phone.settings.settings();
        (settings.history && settings.pull_types.contains(&SyncKind::File)).then(|| {
            (
                self.images.history_revision(Source::Phone),
                self.phone.history_epoch,
            )
        })
    }

    fn consider_offer(&mut self, offer: FileOffer, reserve: impl FnOnce(&mut Self) -> FileCopy) {
        let mut auto = None;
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
                let copy = reserve(self);
                if self.phone.offer.active.is_none() {
                    self.fetch_file(offer, None, copy);
                    return;
                }
                auto = Some(copy);
                message!("同步中…")
            }
            OfferDecision::Confirm(Confirmation::AutoSyncOff) => {
                message!("已关闭自动同步，需要时点「同步到电脑」")
            }
            OfferDecision::Confirm(Confirmation::OverThreshold) => {
                message!(
                    "超过 {limit} MB，要同步到电脑吗？",
                    limit = self.phone.settings.settings().file_ask_mb
                )
            }
            OfferDecision::Confirm(Confirmation::UnknownSize) => {
                message!("大小未知，要同步到电脑吗？")
            }
        };
        let name = short_name(&offer.name);
        let size = size_message(bytes);
        if !self.popup.visible() && self.phone.settings.settings().pull {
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
        self.phone.offer.waiting = Some(Offered {
            id: self.phone.offer.allocate_id(),
            offer,
            reason,
            auto,
        });
    }

    pub(super) fn answer_file_offer(&mut self, id: u64, accept: bool) {
        if let Some(local) = self
            .phone
            .offer
            .downloaded
            .iter()
            .find(|file| file.id == id)
        {
            if !accept {
                self.phone.offer.downloaded.retain(|file| file.id != id);
                return;
            }
            // Keep the retry available until publication succeeds. It is a
            // manual copy, even while the automatic sync barrier is active.
            let copy = self
                .images
                .begin_manual_copy(&mut self.clipboard_sync, self.clipboard.sequence_number());
            let key = self.phone.key;
            let data_dir = self.data_dir.clone();
            let location = local.location.clone();
            self.images.submit(
                Operation::CopyHistory,
                move || {
                    files::open_received(&data_dir, &location).map(|file| {
                        HistoryFiles::Files(
                            PreparedFiles::new(vec![file.path().to_owned()]),
                            Some(file),
                        )
                    })
                },
                move |host, result, _| {
                    host.with_phone(key, |owner| {
                        if !owner
                            .images
                            .current_copy(copy, owner.clipboard.sequence_number())
                        {
                            return;
                        }
                        let Some(index) = owner
                            .phone
                            .offer
                            .downloaded
                            .iter()
                            .position(|file| file.id == id)
                        else {
                            return;
                        };
                        let prepared = match result {
                            Ok(prepared) => prepared,
                            Err(err) => {
                                if err.kind() == io::ErrorKind::NotFound {
                                    owner.phone.offer.downloaded.remove(index);
                                }
                                owner.set_status(
                                    message!("文件不可用或无法访问"),
                                    StatusTone::Warning,
                                );
                                return;
                            }
                        };
                        if owner.publish_history_files(prepared, copy.sequence).is_ok() {
                            owner.phone.offer.downloaded.remove(index);
                            owner.set_status(message!("已复制"), StatusTone::Success);
                        } else {
                            let notice = message!(
                                "无法把「{name}」放进电脑剪贴板",
                                name = short_name(&owner.phone.offer.downloaded[index].name)
                            );
                            owner.set_status(notice, StatusTone::Warning);
                        }
                    })
                },
            );
            return;
        }
        if self
            .phone
            .offer
            .waiting
            .as_ref()
            .is_none_or(|waiting| waiting.id != id)
        {
            return;
        }
        if accept && self.phone.offer.active.is_some() {
            self.explain(message!("还有一个文件正在同步，请等它完成后再试"));
            return;
        }
        let waiting = self.phone.offer.waiting.take().unwrap();
        if accept {
            let copy = FileCopy {
                pending: self
                    .images
                    .begin_manual_copy(&mut self.clipboard_sync, self.clipboard.sequence_number()),
                history: self.file_history(),
            };
            self.fetch_file(waiting.offer, Some(waiting.id), copy);
        } else {
            self.set_status(
                message!("已忽略「{name}」", name = short_name(&waiting.offer.name)),
                StatusTone::Muted,
            );
            diagnostic::event(format_args!("event=file_ignored"));
        }
    }

    pub(super) fn clear_waiting_offer(&mut self) {
        self.phone.offer.waiting = None;
    }

    fn fetch_file(&mut self, offer: FileOffer, id: Option<u64>, copy: FileCopy) {
        let automatic = id.is_none();
        if !self
            .phone
            .settings
            .settings()
            .pull_types
            .contains(&SyncKind::File)
        {
            self.explain(filtered_to_pc(SyncKind::File));
            return;
        }
        let folder = self.phone.settings.settings().receive_folder.clone();
        let save_requested = folder.is_some();
        let id = id.unwrap_or_else(|| self.phone.offer.allocate_id());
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
            .phone
            .worker
            .commands
            .try_send(DeviceCommand::FetchOffer {
                offer,
                id,
                target: self.phone.sender.target_epoch,
                folder,
                auto: automatic.then(|| self.pause.control.current()),
            })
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
        self.phone.offer.active = Some(Transfer {
            id,
            automatic,
            epoch: self.pause.control.current(),
            name,
            change,
            replaced: false,
            save_requested,
            saved: None,
            progress,
            copy,
        });
        self.set_status(notice, StatusTone::Muted);
        diagnostic::event(format_args!(
            "event=file_requested bytes={bytes} id={id} change_count={count:?}"
        ));
    }

    pub(super) fn on_file_progress(&mut self, id: u64, report: FileProgress) {
        if let Some(notice) = self.phone.offer.update_progress(id, report) {
            self.set_status(notice, StatusTone::Muted);
        }
    }

    pub(super) fn on_file_result(
        &mut self,
        id: u64,
        result: Result<ReceivedFile, FileTransferError>,
    ) {
        let Some(active) = self
            .phone
            .offer
            .active
            .as_ref()
            .filter(|active| active.id == id)
        else {
            return;
        };
        if active.saved.is_some() {
            // The preparation worker failed after the durable rename.
            self.finish_saved(id, None);
            return;
        }
        let result = match result {
            Ok(file) if file.is_saved() => {
                self.prepare_saved(id, file);
                return;
            }
            other => other,
        };
        if !active.replaced
            && self
                .images
                .current_copy(active.copy.pending, self.clipboard.sequence_number())
            && result
                .as_ref()
                .is_ok_and(|file| PreparedFiles::is_image_path(file.path()))
        {
            // Leave the transfer active while decoding. New offers can still
            // supersede it before the completion runs on the owning UI thread.
            let key = self.phone.key;
            self.images.submit(
                Operation::File(key, id),
                move || result.map(|file| (PreparedFiles::new(vec![file.path().to_owned()]), file)),
                move |host, prepared, _| {
                    host.with_phone(key, |owner| owner.finish_file_result(id, prepared))
                },
            );
            return;
        }
        self.finish_file_result(
            id,
            result.map(|file| (PreparedFiles::plain(vec![file.path().to_owned()]), file)),
        );
    }

    fn finish_file_result(
        &mut self,
        id: u64,
        result: Result<(PreparedFiles, ReceivedFile), FileTransferError>,
    ) {
        let Some(active) = self.phone.offer.active.take_if(|active| active.id == id) else {
            return;
        };
        let epoch = self.pause.control.current();
        let keep_local = active.needs_local_retry(epoch);
        if active.replaced && !active.save_requested && !(keep_local && result.is_ok()) {
            // The new file is still waiting and has not written to the Windows
            // clipboard. Its sequence number cannot detect this replacement.
            drop(result);
            diagnostic::event(format_args!("event=file_superseded id={id} source=phone"));
            self.resume_auto_offer();
            return;
        }
        let name = short_name(&active.name);
        let record = epoch.accepts(active.epoch) && active.copy.record(self.file_history());
        let folder_failed =
            active.save_requested && matches!(result, Err(FileTransferError::Destination));
        let result = match result {
            Ok((files, received))
                if active.replaced
                    || !self
                        .images
                        .current_copy(active.copy.pending, self.clipboard.sequence_number()) =>
            {
                drop(files);
                diagnostic::event(format_args!(
                    "event=file_superseded bytes={}",
                    received.bytes()
                ));
                let notice = if keep_local {
                    self.phone.offer.retain_download(active.name, received)
                } else if record
                    && matches!(
                        self.history
                            .for_phone(self.phone.key)
                            .add_received(active.name, &received),
                        Ok(true)
                    )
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
            Ok((files, received)) => {
                let bytes = received.bytes();
                if self
                    .publish_files(files, active.copy.pending.sequence)
                    .is_ok()
                {
                    let note = if record {
                        history_note(
                            self.history
                                .for_phone(self.phone.key)
                                .add_received(active.name, &received),
                        )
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
                    if keep_local {
                        Err(self.phone.offer.retain_download(active.name, received))
                    } else if record
                        && matches!(
                            self.history
                                .for_phone(self.phone.key)
                                .add_received(active.name, &received),
                            Ok(true)
                        )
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
                    FileTransferError::UnsupportedFileType => message!(
                        "「{name}」未保存。出于安全考虑，不支持保存此文件名或类型",
                        name = &name
                    ),
                    FileTransferError::Destination if active.save_requested => message!(
                        "「{name}」未保存。请检查磁盘连接、空间和权限，或在设置 → 接收文件夹中重新选择，再从手机复制",
                        name = &name
                    ),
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
            if folder_failed {
                self.history_page.actionable_notice(
                    notice.clone(),
                    copiago_ui::stream::Tone::Warning,
                    Some(copiago_ui::stream::TipAction::ChangeReceiveFolder),
                );
                self.history_notice = Some((notice, StatusTone::Warning));
            } else {
                self.set_status(notice, StatusTone::Warning);
            }
        }
        self.resume_auto_offer();
    }

    fn resume_auto_offer(&mut self) {
        if let Some(waiting) = self
            .phone
            .offer
            .waiting
            .take_if(|waiting| waiting.auto.is_some())
        {
            // Re-evaluate live settings without treating the delayed file as
            // a new copy. Only manual acceptance starts a fresh sequence.
            self.consider_offer(waiting.offer, |_| waiting.auto.unwrap());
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
        Clip::Images(items) => items.iter().map(|item| item.bytes.len()).sum(),
        Clip::File(_) => 0,
        Clip::OutboundFile { bytes, .. } => bytes.len(),
    }
}

fn image_count(clip: &Clip) -> usize {
    match clip {
        Clip::Images(items) => items.len(),
        _ => 0,
    }
}

fn push_name(kind: SyncKind, images: usize) -> Message {
    if images > 1 {
        message!(" {count} 张图片", count = images)
    } else {
        kind_name(kind)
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
        PasteboardError::ImageSuperseded => message!("已有更新的复制内容，图片未发送"),
        PasteboardError::ImageCheckFailed => {
            message!("无法核对 iPhone 剪贴板，图片未发送。请解锁手机后重试")
        }
        PasteboardError::ImageGroupUnconfirmed => {
            message!("无法确认 iPhone 已收到全部图片。请先核对手机剪贴板，再重试或改用「发送文件」")
        }
        PasteboardError::FileVerificationFailed => {
            message!("无法核对 iPhone 剪贴板里的文件，请重新发送")
        }
        PasteboardError::ShortcutRejected | PasteboardError::ShortcutUnavailable => {
            message!("无法启动「CopiaGo传文件」。请解锁 iPhone，检查指令名称和授权提示。")
        }
        PasteboardError::ShortcutUnconfirmed => {
            message!(
                "{a} · {b}",
                a = message!("已发送，保存未确认"),
                b = copiago_ui::stream::batch::check_before_retry()
            )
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
fn clearing_history_during_a_file_image_copy_does_not_cancel_publication() {
    let mut images = super::images::Images::new(crate::window::WindowWaker::default());
    let copy = FileCopy {
        pending: images.begin_copy(7),
        history: Some((images.history_revision(Source::Phone), 4)),
    };
    images.invalidate_history(Source::Pc);
    let revision = images.history_revision(Source::Phone);
    assert!(copy.record(Some((revision, 4))));
    assert!(!copy.record(Some((revision, 5))));
    assert!(!copy.record(None));
    images.invalidate_history(Source::Phone);
    let current = Some((images.history_revision(Source::Phone), 4));
    assert!(!copy.record(current));
    assert!(images.current_copy(copy.pending, 7));
    assert!(!images.current_copy(copy.pending, 8));
}

#[test]
fn failed_history_restore_only_falls_back_to_a_decodable_image_snapshot() {
    // Deny both file stores without cleaning a real user's paste directory
    // or changing the environment shared by the other tests.
    let blocked = std::env::current_exe().unwrap();
    if std::env::var_os("LOCALAPPDATA").is_some() {
        let result = std::process::Command::new(&blocked)
            .env_remove("LOCALAPPDATA")
            .arg("failed_history_restore_only_falls_back_to_a_decodable_image_snapshot")
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    let jpeg = include_bytes!("../../../copiago-win/src/image/fixtures/two-colors.jpg");
    let HistoryFiles::Image(mut image) =
        HistoryFiles::restore(&blocked, "photo.jpg", jpeg).unwrap()
    else {
        panic!("missing snapshot image")
    };
    image
        .with_png(|png| assert!(png.starts_with(b"\x89PNG\r\n\x1a\n")))
        .unwrap();
    assert!(HistoryFiles::restore(&blocked, "photo.jpg", b"invalid").is_err());
    assert!(HistoryFiles::restore(&blocked, "plain.bin", jpeg).is_err());
}

#[test]
fn confirmed_download_keeps_a_local_copy_action_across_pause_and_resume() {
    let root = std::env::temp_dir().join(format!("copiago-paused-download-{}", std::process::id()));
    let control = copiago_device::SyncControl::default();
    let mut ui = FileUi::default();
    let id = ui.allocate_id();
    let mut images = super::images::Images::new(Default::default());
    ui.active = Some(Transfer {
        id,
        automatic: false,
        epoch: control.current(),
        name: "confirmed.pdf".into(),
        change: None,
        replaced: false,
        save_requested: false,
        saved: None,
        progress: None,
        copy: FileCopy {
            pending: images.begin_copy(1),
            history: None,
        },
    });
    control.set_paused(true);
    assert_eq!(ui.stop_automatic(), None);
    let transfer = ui.active.take().unwrap();
    assert!(!images.current_copy(transfer.copy.pending, 2));
    assert!(transfer.needs_local_retry(control.current()));
    std::fs::create_dir(&root).unwrap();
    let file = files::restore_received(&root, &transfer.name, b"downloaded").unwrap();
    ui.retain_download(transfer.name.clone(), file);
    control.set_paused(false);
    assert!(transfer.needs_local_retry(control.current()));
    assert_eq!(ui.stop_automatic(), None);
    let action = ui.presentations(Language::ZhCn).next().unwrap();
    assert!(action.downloaded && !action.busy);
    assert_ne!(action.id, id);
    let other = files::restore_received(&root, "second.pdf", b"more").unwrap();
    ui.retain_download("second.pdf".into(), other);
    assert_eq!(ui.presentations(Language::ZhCn).count(), 2);
    let local = ui
        .downloaded
        .iter()
        .find(|file| file.id == action.id)
        .unwrap();
    let reopened = files::open_received(&root, &local.location).unwrap();
    assert_eq!(std::fs::read(reopened.path()).unwrap(), b"downloaded");
    drop(reopened);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelled_file_does_not_block_another_while_its_fifo_reply_is_pending() {
    let mut pushes = PushTracker::default();
    let write = FileWrite::default();
    pushes.pending.insert(
        1,
        PendingPush {
            album: None,
            images: 0,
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

#[test]
fn photo_saves_preserve_the_whole_normalized_batch_in_order() {
    use copiago_core::clip::ImageItem;
    let mut photos = vec![
        ImageItem {
            bytes: vec![1],
            uti: "public.png".into(),
        },
        ImageItem {
            bytes: vec![2],
            uti: "public.png".into(),
        },
    ];
    let items = album_pngs(&Clip::Images(photos.clone())).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].as_ref(), &[1]);
    assert_eq!(items[1].as_ref(), &[2]);
    photos[1].uti = "public.jpeg".into();
    assert!(album_pngs(&Clip::Images(photos)).is_none());
}

#[test]
fn clipboard_album_retries_follow_only_the_selected_history_rows() {
    use copiago_core::clip::ImageItem;
    use copiago_ui::history::HistoryPage;
    let list = |ids: &[i64]| HistoryList {
        enabled: true,
        entries: ids
            .iter()
            .map(|&id| history::Entry {
                id,
                kind: "image".into(),
                image_group: if id <= 2 { 42 } else { 0 },
                ..history::Entry::default()
            })
            .collect(),
    };
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_entries(HistoryList::default(), list(&[3, 2, 1]));
    let row = |id| HistoryRowId {
        source: Source::Pc,
        id,
    };
    let image = Clip::Image {
        bytes: vec![1],
        uti: "public.png".into(),
    };
    let group = Clip::Images(vec![
        ImageItem {
            bytes: vec![2],
            uti: "public.png".into()
        };
        2
    ]);
    let origin = |id, clip| {
        PendingAlbum::capture(&page, Some(row(id)), clip)
            .unwrap()
            .origin
            .unwrap()
    };
    let single = origin(3, &image);
    let member = origin(2, &image);
    let both = origin(2, &group);
    assert!(
        PendingAlbum::capture(&page, None, &image)
            .unwrap()
            .origin
            .is_none()
    );
    page.set_entries(HistoryList::default(), list(&[3, 2]));
    assert!(single.current(|r| page.file_source_revision(r)));
    assert!(member.current(|r| page.file_source_revision(r)));
    assert!(!both.current(|r| page.file_source_revision(r)));
    assert!(PendingAlbum::capture(&page, Some(row(2)), &group).is_none());
    page.set_entries(HistoryList::default(), list(&[2]));
    page.set_entries(HistoryList::default(), list(&[3, 2, 1]));
    assert!(!single.current(|r| page.file_source_revision(r)));
    assert!(!both.current(|r| page.file_source_revision(r)));
}

#[test]
fn revoking_group_saves_does_not_revoke_screenshots_and_reenable_cannot_revive_old_reads() {
    let mut tracker = PushTracker::default();
    let revision = tracker.photo_revision;
    for (id, images) in [(1, 0), (2, 2)] {
        tracker.pending.insert(
            id,
            PendingPush {
                album: Some(PendingAlbum {
                    images: [std::sync::Arc::from([1u8])].into(),
                    origin: None,
                }),
                images,
                kind: SyncKind::Image,
                row: None,
                delivery: None,
                started: Instant::now(),
            },
        );
    }
    tracker.stop_synced_groups();
    assert!(tracker.pending[&1].album.is_some());
    assert!(tracker.pending[&2].album.is_none());
    tracker.stop_photos(true);
    assert!(tracker.pending[&1].album.is_none());
    assert_ne!(revision, tracker.photo_revision);
}

#[test]
fn an_unpublished_phone_offer_only_invalidates_that_recipient() {
    let mut a = PushTracker::default();
    let b = PushTracker::default();
    let copied = Instant::now() - std::time::Duration::from_millis(10);
    assert!(a.accepts_images(copied));
    a.invalidate_images();
    assert!(!a.accepts_images(copied));
    assert!(b.accepts_images(copied));
    assert!(a.accepts_images(Instant::now()));
}

#[test]
fn enabling_photos_during_manual_conversion_cannot_grant_consent() {
    let mut tracker = PushTracker::default();
    let allowed = [(1, tracker.manual_photo_revision)];
    assert!(!tracker.manual_photos_allowed(1, &[]));
    assert!(!tracker.manual_photos_allowed(2, &allowed));
    tracker.stop_photos(true);
    assert!(tracker.manual_photos_allowed(1, &allowed));
    tracker.stop_photos(false);
    assert!(!tracker.manual_photos_allowed(1, &allowed));
    assert!(tracker.manual_photos_allowed(1, &[(1, tracker.manual_photo_revision)]));
}
