//! Clipboard synchronization on a live CoreDevice tunnel.

use std::fmt;
use std::ops::ControlFlow;
use std::pin::pin;
use std::time::Duration;

use copiago_core::{
    clip::{Clip, FileDelivery, FileOffer, ImageItem, MAX_OUTBOUND_BYTES, PasteboardChange},
    files::ReceivedFile,
    i18n::{Language, Message},
};
use futures_util::future::OptionFuture;
use tokio::{
    sync::{Notify, mpsc},
    time::{Instant, sleep_until, timeout},
};

use crate::{ConnState, DeviceCommand, DeviceEvent, FileProgress, SyncControl, SyncEpoch};

mod content;
mod file_offer;
mod file_receive;
pub(crate) mod file_transfer;
mod rsd;

#[cfg(test)]
pub(crate) use rsd::verify_push_round_trip;
pub(crate) use rsd::{PASTEBOARD_SERVICE, WatchOptions, read_rsd_types, watch_rsd};

pub use content::ImageTrace;
use content::{PNG_UTI, Snapshot, Update, read_clip};
pub use file_transfer::FileTransferError;

const NOTIFICATIONS: [&str; 3] = [
    "com.apple.pasteboard.notify.changed",
    "com.apple.springboard.lockstate",
    "com.apple.mobile.keybagd.lock_status",
];
const METADATA_TIMEOUT: Duration = Duration::from_secs(8);
// Matches copiago_win::image::MAX_IMAGE_BYTES for the optional RESOLVE path.
const MAX_ALTERNATE_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const SET_TIMEOUT: Duration = Duration::from_secs(20);
const ECHO_WINDOW: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const LISTING_RETRY: Duration = Duration::from_secs(5);
const MAX_POLL_FAILURES: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteboardError {
    ServiceMissing,
    NotificationsUnavailable,
    NotificationsClosed,
    RequestFailed,
    RequestTimeout,
    MetadataUnresponsive,
    UnsupportedPush,
    FileCancelled,
    FileSuperseded,
    FileVerificationFailed,
    ImageGroupUnconfirmed,
    ImageSuperseded,
    ImageCheckFailed,
    ShortcutUnavailable,
    ShortcutRejected,
    ShortcutUnconfirmed,
    Disconnected,
    PushBusy,
}

impl fmt::Display for PasteboardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::ServiceMissing => "pasteboard service is not advertised",
            Self::NotificationsUnavailable => "could not subscribe to pasteboard notifications",
            Self::NotificationsClosed => "pasteboard notification stream closed",
            Self::RequestFailed => "pasteboard request failed",
            Self::RequestTimeout => "pasteboard request timed out",
            Self::MetadataUnresponsive => "device tunnel stopped responding to pasteboard polls",
            Self::UnsupportedPush => "unsupported pasteboard push",
            Self::FileCancelled => "file_cancelled",
            Self::FileSuperseded => "file_superseded",
            Self::FileVerificationFailed => "file_verification_failed",
            Self::ImageGroupUnconfirmed => "image_group_unconfirmed",
            Self::ImageSuperseded => "image_superseded",
            Self::ImageCheckFailed => "image_check_failed",
            Self::ShortcutUnavailable => "shortcut_unavailable",
            Self::ShortcutRejected => "shortcut_rejected",
            Self::ShortcutUnconfirmed => "shortcut_unconfirmed",
            Self::Disconnected => "iPhone is not connected",
            Self::PushBusy => "the waiting pasteboard pushes exceed the queue's memory budget",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for PasteboardError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PullPolicy {
    AllPromised,
    PromiseSecondary,
    AllResolved,
    Threshold(i64),
}

enum PullReply {
    Snapshot(Snapshot),
    TooLarge,
}

trait PasteboardBackend {
    /// Another handle to the same pasteboard whose requests may run concurrently
    /// with this one's. Reading, writing and file downloads each use their own.
    fn fork(&self) -> Self
    where
        Self: Sized;
    async fn pull(&mut self, policy: PullPolicy) -> Result<PullReply, PasteboardError>;
    async fn alternate_listing(&mut self) -> Result<Snapshot, PasteboardError>;
    async fn resolve_alternate(
        &mut self,
        item_index: usize,
        uti: &str,
    ) -> Result<Vec<u8>, PasteboardError>;
    // Record the SET change before any fallible or cancellable verification.
    async fn set(
        &mut self,
        item: SetItem,
        accepted: &mut Option<PasteboardChange>,
        image: Option<&ImageFence>,
    ) -> Result<(), PasteboardError>;
    async fn upload(
        &mut self,
        file: crate::Upload,
        id: u64,
        progress: &mut dyn FnMut(crate::UploadProgress),
    ) -> Result<(), crate::UploadError>;
    async fn fetch_file(
        &mut self,
        offer: FileOffer,
        folder: Option<&std::path::Path>,
        progress: &mut dyn FnMut(FileProgress),
    ) -> Result<ReceivedFile, FileTransferError>;
}

#[derive(PartialEq, Eq)]
enum SetItem {
    File {
        write: copiago_core::clip::FileWrite,
        bytes: Vec<u8>,
        delivery: FileDelivery,
        digest: [u8; 32],
        id: u64,
    },
    Text(String),
    Png(Vec<u8>),
    Images(Vec<Vec<u8>>, [u8; 32]),
}

struct PreparedSet {
    item: SetItem,
    image_prefixes: Vec<[u8; 32]>,
}

/// Use the same length framing as Clip::fingerprint, saving the digest at each
/// item boundary. SET takes ownership of the PNGs, so retain only the digests.
fn image_prefixes(items: &[ImageItem]) -> Vec<[u8; 32]> {
    use sha2::{Digest, Sha256};

    let mut digest = Sha256::new();
    digest.update(b"CopiaGo images\0");
    items
        .iter()
        .map(|item| {
            digest.update((item.bytes.len() as u64).to_le_bytes());
            digest.update(&item.bytes);
            digest.clone().finalize().into()
        })
        .collect()
}

/// Open the SET connection first, then confirm the phone still has the
/// expected clipboard revision. Notifications and polls can lag behind the
/// actual copy, especially while a previous SET is being verified.
struct ImageFence {
    guard: crate::PushGuard,
    expected: Option<PasteboardChange>,
}

impl ImageFence {
    async fn check(&self, backend: &mut impl PasteboardBackend) -> Result<(), PasteboardError> {
        if let Some(error) = self.guard.cancellation() {
            return Err(error);
        }
        let listing = pull_snapshot(backend, PullPolicy::AllPromised)
            .await
            .map_err(|_| PasteboardError::ImageCheckFailed)?;
        if let Some(error) = self.guard.cancellation() {
            return Err(error);
        }
        if listing.change != self.expected {
            return Err(PasteboardError::ImageSuperseded);
        }
        // Empty pasteboards may have no change ID. Content with no identity
        // (including Universal Clipboard) cannot be compared safely.
        if listing.remote || (listing.change.is_none() && listing.types().next().is_some()) {
            return Err(PasteboardError::ImageCheckFailed);
        }
        Ok(())
    }
}

/// State owned by the worker for one paired phone. Drop it when switching phones.
#[derive(Default)]
pub(crate) struct PasteboardState {
    pub(crate) sync: SyncControl,
    baseline: SyncEpoch,
    last_change: Option<PasteboardChange>,
    last_push: Option<([u8; 32], Instant)>,
    confirmed: bool,
    recent_writes: std::collections::VecDeque<(PasteboardChange, Instant)>,
    /// The remote-clipboard notice was sent and the pasteboard has not been readable
    /// since. Kept across reconnects so a reconnect does not repeat it.
    remote_shown: bool,
}

impl PasteboardState {
    /// Never turn a pause-time snapshot into a reconnect copy. An unreadable
    /// listing with content isn't a safe baseline; keep polling metadata only.
    fn rebase(&mut self, epoch: SyncEpoch, listing: Snapshot) -> bool {
        self.remote_shown = listing.remote;
        if listing.change.is_none() && !listing.remote && listing.types().next().is_some() {
            return false;
        }
        self.last_change = listing.change;
        self.baseline = epoch;
        true
    }

    pub(super) fn reconnect(&mut self, initial: Option<PasteboardChange>) -> bool {
        if self.last_change.is_none() {
            self.last_change = initial;
            return false;
        }
        initial != self.last_change
    }

    /// A whole push on one backend. The watch loop runs the same steps on its
    /// writing lane; tests use this for push behavior alone.
    #[cfg(test)]
    async fn push(
        &mut self,
        backend: &mut impl PasteboardBackend,
        clip: Clip,
    ) -> Result<(), PasteboardError> {
        let prepared = self.begin_push(clip, None)?;
        let file = matches!(prepared.item, SetItem::File { .. });
        let (change, result) = set_with_timeout(backend, prepared, None).await;
        if change.is_some() || result.is_ok() {
            self.finish_push(change, file, self.baseline);
        }
        result
    }

    /// Validates a push and records its fingerprint before the SET starts, so a pull
    /// that reads the item back while the SET is still in flight counts as an echo.
    fn begin_push(&mut self, clip: Clip, id: Option<u64>) -> Result<PreparedSet, PasteboardError> {
        if matches!(&clip, Clip::OutboundFile { write, .. } if write.cancelled()) {
            return Err(PasteboardError::FileCancelled);
        }
        let image_prefixes = if let Clip::Images(items) = &clip {
            if !copiago_core::clip::valid_images(items)
                || items.iter().any(|item| item.uti != PNG_UTI)
            {
                return Err(PasteboardError::UnsupportedPush);
            }
            image_prefixes(items)
        } else {
            Vec::new()
        };
        let fingerprint = image_prefixes
            .last()
            .copied()
            .unwrap_or_else(|| clip.fingerprint());
        let item = match clip {
            Clip::OutboundFile {
                bytes,
                delivery,
                write,
            } if !bytes.is_empty() && bytes.len() <= MAX_OUTBOUND_BYTES => {
                // The GUI may still cancel while we hash the file. Claim the
                // writer only when ready to issue SET, never at enqueue time.
                if !write.start() {
                    return Err(PasteboardError::FileCancelled);
                }
                return Ok(PreparedSet {
                    item: SetItem::File {
                        write,
                        bytes,
                        delivery,
                        digest: fingerprint,
                        id: id.unwrap_or_default(),
                    },
                    image_prefixes,
                });
            }
            Clip::Images(items) => SetItem::Images(
                items.into_iter().map(|item| item.bytes).collect(),
                fingerprint,
            ),
            Clip::Text(text) => SetItem::Text(text),
            Clip::Image { bytes, uti } if uti == PNG_UTI && !bytes.is_empty() => {
                SetItem::Png(bytes)
            }
            _ => return Err(PasteboardError::UnsupportedPush),
        };
        // A timed-out SET can still have changed the phone's clipboard.
        self.confirmed = false;
        self.last_push = Some((fingerprint, Instant::now()));
        Ok(PreparedSet {
            item,
            image_prefixes,
        })
    }

    fn finish_push(&mut self, change: Option<PasteboardChange>, file: bool, baseline: SyncEpoch) {
        // Even a SET from before resume can echo after it. Keep that identity
        // independently of which pasteboard snapshot we now consider current.
        if file {
            self.last_push = None;
        }
        if let Some(own) = change.as_ref().filter(|own| own.nonce.is_some()) {
            self.confirmed = true;
            if self.recent_writes.len() >= 8 {
                self.recent_writes.pop_front();
            }
            self.recent_writes.push_back((own.clone(), Instant::now()));
        }
        // Verification or a shortcut reply can arrive after a newer baseline.
        // Rewinding it would expose the copy made during the pause.
        if self.baseline != baseline {
            return;
        }
        if file {
            self.remote_shown = false;
        }
        if change.is_some() {
            self.last_change = change;
        }
    }

    /// Records whether the pasteboard holds Universal Clipboard content, and whether
    /// that is news the user has not been told about yet.
    fn note_remote(&mut self, remote: bool) -> bool {
        if remote {
            !std::mem::replace(&mut self.remote_shown, true)
        } else {
            self.remote_shown = false;
            false
        }
    }

    fn wrote_change(&self, current: Option<&PasteboardChange>) -> bool {
        current.is_some_and(|change| {
            self.recent_writes
                .iter()
                .any(|(own, at)| own == change && at.elapsed() < ECHO_WINDOW)
        })
    }

    fn is_echo(&self, clip: &Clip) -> bool {
        // A SET can cause another immediate notification with a different
        // count. Once the write was acknowledged, avoid hiding later
        // deliberate copies with identical content for the full timeout.
        let limit = if self.confirmed {
            POLL_INTERVAL
        } else {
            ECHO_WINDOW
        };
        self.last_push
            .is_some_and(|(sent, at)| at.elapsed() < limit && clip.fingerprint() == sent)
    }
}

async fn pull(
    backend: &mut impl PasteboardBackend,
    policy: PullPolicy,
) -> Result<PullReply, PasteboardError> {
    let deadline = match policy {
        PullPolicy::AllPromised => METADATA_TIMEOUT,
        PullPolicy::PromiseSecondary => Duration::from_secs(15),
        PullPolicy::AllResolved | PullPolicy::Threshold(_) => Duration::from_secs(30),
    };
    timeout(deadline, backend.pull(policy))
        .await
        .map_err(|_| PasteboardError::RequestTimeout)?
}

async fn pull_snapshot(
    backend: &mut impl PasteboardBackend,
    policy: PullPolicy,
) -> Result<Snapshot, PasteboardError> {
    match pull(backend, policy).await? {
        PullReply::Snapshot(snapshot) => Ok(snapshot),
        PullReply::TooLarge => Err(PasteboardError::RequestFailed),
    }
}

async fn watch(
    backend: &mut impl PasteboardBackend,
    receive: impl AsyncFnMut() -> Result<String, PasteboardError>,
    wireless: bool,
    language: impl Fn() -> Language,
    state: &mut PasteboardState,
    next_command: impl AsyncFnMut(bool) -> Option<DeviceCommand>,
    emit: impl FnMut(DeviceEvent) -> ControlFlow<()>,
) -> Result<Option<DeviceCommand>, PasteboardError> {
    let signals = WatchSignals::default();
    // Keep the notification reader alive while pulls and timers run. Dropping an
    // in-progress read can leave the proxy between its length header and payload.
    // Keep the long-lived lane futures out of the session's stack frame.
    let updates = Box::pin(watch_updates(
        backend,
        &signals,
        wireless,
        language,
        state,
        next_command,
        emit,
    ));
    tokio::select! {
        result = Box::pin(relay_changes(&signals, receive)) => result.map(|()| None),
        result = updates => result,
    }
}

#[derive(Default)]
struct WatchSignals {
    changed: Notify,
    probe: Notify,
}

impl WatchSignals {
    async fn next_poll(&self, deadline: Instant) -> bool {
        tokio::select! {
            biased;
            () = self.probe.notified() => true,
            () = sleep_until(deadline) => false,
        }
    }
}

async fn relay_changes(
    signals: &WatchSignals,
    mut receive: impl AsyncFnMut() -> Result<String, PasteboardError>,
) -> Result<(), PasteboardError> {
    let mut delay = Duration::from_secs(1);
    loop {
        let started = Instant::now();
        match receive().await {
            Ok(name) => {
                delay = Duration::from_secs(1);
                if NOTIFICATIONS.contains(&name.as_str()) {
                    copiago_core::diagnostic::health::notice();
                    signals.changed.notify_one();
                }
            }
            Err(
                error @ (PasteboardError::NotificationsClosed
                | PasteboardError::NotificationsUnavailable),
            ) => {
                // A proxy disconnect is also the first symptom of a dead
                // tunnel. Probe through the existing reader, without dropping
                // an in-flight copy, upload or download.
                if error == PasteboardError::NotificationsClosed {
                    signals.probe.notify_one();
                }
                if started.elapsed() >= Duration::from_secs(30) {
                    delay = Duration::from_secs(1);
                }
                copiago_core::diagnostic::health::retry();
                copiago_core::diagnostic::detail(format_args!(
                    "event=notification_retry error={error:?} delay_ms={}",
                    delay.as_millis()
                ));
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(30));
            }
            Err(error) => return Err(error),
        }
    }
}

async fn watch_updates(
    backend: &mut impl PasteboardBackend,
    signals: &WatchSignals,
    wireless: bool,
    language: impl Fn() -> Language,
    state: &mut PasteboardState,
    mut next_command: impl AsyncFnMut(bool) -> Option<DeviceCommand>,
    mut emit: impl FnMut(DeviceEvent) -> ControlFlow<()>,
) -> Result<Option<DeviceCommand>, PasteboardError> {
    let changed = &signals.changed;
    let sync = state.sync.clone();
    let mut updates = sync.subscribe();
    let mut epoch = *updates.borrow_and_update();
    let initial = pull_snapshot(backend, PullPolicy::AllPromised).await?;
    let _health = copiago_core::diagnostic::health::connected(wireless);
    let initial_notice = epoch.accepts(state.baseline) && state.note_remote(initial.remote);
    if initial.remote || !epoch.accepts(state.baseline) {
        state.last_push = None;
    }
    copiago_core::diagnostic::event(format_args!("monitor_ready"));
    let mut stale = if epoch.accepts(state.baseline) {
        state.reconnect(initial.change)
    } else {
        state.rebase(epoch, initial);
        false
    };
    if stale {
        changed.notify_one();
    }
    let connected = Message::new(if wireless {
        "已连接（无线）"
    } else {
        "已通过 USB 连接"
    });
    if emit(DeviceEvent::Status(
        ConnState::Connected { wireless },
        connected,
    ))
    .is_break()
    {
        return Ok(None);
    }
    if epoch != SyncEpoch::default()
        && epoch.accepts(state.baseline)
        && emit(DeviceEvent::SyncBoundary(epoch)).is_break()
    {
        return Ok(None);
    }
    // A remote listing has no change ID, so nothing else schedules a read for it.
    if initial_notice && emit(DeviceEvent::RemoteClipboard).is_break() {
        return Ok(None);
    }

    // Four lanes that never wait for one another: reading the phone (polls and
    // change notifications, in order), writing to it (pushes, in order), and file
    // downloads and uploads. Before, one slow image read or a large file held up every push.
    // A lane's backend is `None` while its request runs and comes back with the result.
    let mut reader = Some(backend.fork());
    let mut writer = Some(backend.fork());
    let mut downloader = Some(backend.fork());
    let mut reading = pin!(OptionFuture::default());
    let mut writing = pin!(OptionFuture::default());
    let mut uploading = pin!(OptionFuture::default());
    let mut upload_active = false;
    let (upload_tx, mut uploads) = mpsc::unbounded_channel();
    let mut fetching = pin!(OptionFuture::default());
    let (progress_sender, mut progress) = mpsc::unbounded_channel();
    // A command waiting for a busy lane. Only independent uploads may pass it until it
    // starts, so at most the running SET and this one sit outside the queue's
    // memory budget, and a FetchOffer waits behind at most one push.
    let mut deferred: Option<DeviceCommand> = None;

    // Counts pushes that may have replaced the phone's clipboard. A read that
    // started before one of them finished returns content the user has already
    // overwritten from the PC; writing it back would undo that copy.
    let mut writes = 0_u64;
    let mut read_started_at_write = writes;
    let mut read_at = std::time::Instant::now();
    let mut poll_started_at_write = writes;
    let mut probing = false;

    let mut writing_file = false;
    let mut checking_image = false;
    let mut writing_baseline = state.baseline;
    let mut manual_set = false;
    let mut last_observation = None;
    let mut previous_echo = None;
    let mut next_poll = Instant::now() + POLL_INTERVAL;
    let mut retry = None;
    let mut failures = 0;
    loop {
        tokio::select! {
            _ = updates.changed() => {
                epoch = *updates.borrow_and_update();
                // A manual SET still in flight can be read back before its reply.
                if !manual_set {
                    state.last_push = None;
                }
                // Each read owns a private service connection. Drop any pending
                // RESOLVE, but leave the notification, upload and explicit lanes up.
                reading.set(None.into());
                reader = Some(backend.fork());
                stale = false;
                retry = None;
                next_poll = Instant::now();
            }
            command = next_command(deferred.is_some()) => match command {
                Some(DeviceCommand::Upload(file, id)) => {
                    if upload_active {
                        if emit(DeviceEvent::UploadResult(id, Err(crate::UploadError::Busy))).is_break() {
                            return Ok(None);
                        }
                    } else {
                        upload_active = true;
                        uploading.set(Some(upload_lane(backend.fork(), file, id, upload_tx.clone())).into());
                    }
                }
                Some(command @ (DeviceCommand::Push(..) | DeviceCommand::GuardedPush(..) | DeviceCommand::FetchOffer { .. })) => {
                    deferred = Some(command);
                }
                // The connection manager owns lifecycle commands.
                other => return Ok(other),
            },
            Some((lane, id, change, result)) = writing.as_mut(), if writer.is_none() => {
                writing.set(None.into());
                writer = Some(lane);
                let change: Option<PasteboardChange> = change;
                // A timed-out SET may still have reached the phone.
                if change.is_some() || matches!(result, Ok(_) | Err(PasteboardError::RequestTimeout | PasteboardError::ImageGroupUnconfirmed | PasteboardError::ShortcutRejected | PasteboardError::ShortcutUnconfirmed | PasteboardError::FileSuperseded | PasteboardError::FileVerificationFailed)) {
                    writes += 1;
                }
                if change.is_some() || result.is_ok() {
                    state.finish_push(change, writing_file, writing_baseline);
                }
                // A rejected preflight did not write anything. Do not suppress a
                // real phone copy that happens to match the rejected payload.
                if let Some((last_push, confirmed)) = previous_echo.take()
                    && writing_baseline == state.baseline
                    && sync.current().accepts(writing_baseline)
                    && matches!(result, Err(PasteboardError::ImageSuperseded | PasteboardError::ImageCheckFailed | PasteboardError::FileCancelled))
                {
                    state.last_push = last_push;
                    state.confirmed = confirmed;
                }
                if result == Err(PasteboardError::ImageSuperseded) {
                    changed.notify_one();
                }
                manual_set = false;
                writing_file = false;
                checking_image = false;
                if emit(DeviceEvent::PushResult(id, result)).is_break() {
                    return Ok(None);
                }
            }
            Some((id, result)) = uploading.as_mut(), if upload_active => {
                uploading.set(None.into());
                upload_active = false;
                while let Ok((id, report)) = uploads.try_recv() {
                    if emit(DeviceEvent::UploadProgress(id, report)).is_break() {
                        return Ok(None);
                    }
                }
                if emit(DeviceEvent::UploadResult(id, result)).is_break() {
                    return Ok(None);
                }
            }
            Some((id, report)) = uploads.recv() => {
                if emit(DeviceEvent::UploadProgress(id, report)).is_break() {
                    return Ok(None);
                }
            }
            Some((lane, id, result)) = fetching.as_mut(), if downloader.is_none() => {
                fetching.set(None.into());
                downloader = Some(lane);
                // Deliver queued progress before the terminal result.
                while let Ok((progress_id, report)) = progress.try_recv() {
                    if emit(DeviceEvent::FileProgress(progress_id, report)).is_break() {
                        return Ok(None);
                    }
                }
                if emit(DeviceEvent::FileResult(id, result)).is_break() {
                    return Ok(None);
                }
            }
            Some((id, report)) = progress.recv() => {
                if emit(DeviceEvent::FileProgress(id, report)).is_break() {
                    return Ok(None);
                }
            }
            // Until SET readback finishes a truncated image batch could look
            // like a new phone copy. Hold any older read until writes advances.
            Some((lane, outcome)) = reading.as_mut(), if reader.is_none() && !checking_image => {
                reading.set(None.into());
                reader = Some(lane);
                if epoch != sync.current() {
                    continue;
                }
                match outcome {
                    ReadOutcome::Polled(Ok(listing)) => {
                        copiago_core::diagnostic::health::poll(true);
                        if failures > 0 || (probing && copiago_core::diagnostic::verbose()) {
                            copiago_core::diagnostic::event(format_args!("event=metadata_recovered probe={probing} previous_failures={failures}"));
                        }
                        failures = 0;
                        next_poll = Instant::now() + POLL_INTERVAL;
                        if !epoch.accepts(state.baseline) {
                            if state.rebase(epoch, listing) && !epoch.paused()
                                && emit(DeviceEvent::SyncBoundary(epoch)).is_break()
                            {
                                return Ok(None);
                            }
                            continue;
                        }
                        // A remote listing has no change ID and so never schedules a
                        // read: report it here, unless a push replaced it meanwhile.
                        if poll_started_at_write == writes && writer.is_some() && listing.remote {
                            state.last_push = None;
                        }
                        if poll_started_at_write == writes
                            && state.note_remote(listing.remote)
                            && emit(DeviceEvent::RemoteClipboard).is_break()
                        {
                            return Ok(None);
                        }
                        if listing.change.is_some() && listing.change != state.last_change {
                            changed.notify_one();
                        }
                    }
                    ReadOutcome::Polled(Err(error)) => {
                        copiago_core::diagnostic::health::poll(false);
                        failures += 1;
                        copiago_core::diagnostic::event(format_args!("event=metadata_failed probe={probing} error={error:?} consecutive={failures}"));
                        if probing || failures == MAX_POLL_FAILURES {
                            return Err(PasteboardError::MetadataUnresponsive);
                        }
                        next_poll = Instant::now() + POLL_INTERVAL;
                    }
                    ReadOutcome::ListingTimedOut => {
                        copiago_core::diagnostic::event(format_args!("pull timeout types=unknown"));
                        retry = Some(Instant::now() + LISTING_RETRY);
                    }
                    ReadOutcome::Seen => stale = false,
                    ReadOutcome::Read(update) => {
                        let Update { change, mut event, skipped } = *update?;
                        if read_started_at_write != writes {
                            // Superseded by a push: keep the push's change as the
                            // latest, and let the next poll pick up anything newer.
                            copiago_core::diagnostic::event(format_args!("pull_superseded"));
                            continue;
                        }
                        // Lock-state notifications also start reads, so the remote
                        // notice would otherwise repeat on every unlock.
                        if matches!(event, Some(DeviceEvent::RemoteClipboard)) {
                            if !state.note_remote(true) {
                                event = None;
                            }
                        } else if change.is_some() {
                            state.note_remote(false);
                        }
                        // Compared with the state as it is now: a push may have
                        // finished while this read ran.
                        let duplicate = already_seen(change.as_ref(), state.last_change.as_ref()) || state.wrote_change(change.as_ref());
                        // A different phone copy supersedes the previous PC push.
                        // Keep the guard for an in-flight SET whose echo may arrive later.
                        let echo = matches!(&event, Some(DeviceEvent::Clip { clip, .. }) if !duplicate && state.is_echo(clip));
                        if !duplicate && !echo && event.is_some() {
                            // The command may still sit in the host channel. Do
                            // not treat a newer, already-read copy as its baseline.
                            last_observation = Some(std::time::Instant::now());
                            if writer.is_some() {
                                state.last_push = None;
                            }
                        }
                        if change.is_some() {
                            state.last_change = change;
                        }
                        // An abandoned pull leaves the reconnect marker available. Its
                        // failure notice, if any, still reaches the user.
                        if skipped {
                            if let Some(event) = event
                                && emit(event).is_break()
                            {
                                return Ok(None);
                            }
                            continue;
                        }
                        let was_stale = std::mem::take(&mut stale);
                        if duplicate || echo {
                            continue;
                        }
                        match &mut event {
                            Some(DeviceEvent::Clip { while_disconnected, observed_at, .. }) => {
                                *observed_at = read_at;
                                *while_disconnected = was_stale;
                            }
                            Some(DeviceEvent::FileOffer(_, observed_at)) => *observed_at = read_at,
                            _ => {}
                        }
                        if let Some(event) = event
                            && emit(event).is_break()
                        {
                            return Ok(None);
                        }
                    }
                }
            }
            probe = signals.next_poll(next_poll), if reader.is_some() => {
                probing = probe;
                let lane = reader.take().unwrap();
                poll_started_at_write = writes;
                reading.set(Some(read_lane(lane, ReadJob::Poll, &language)).into());
            }
            // File SET also verifies the pasteboard change ID. Defer classification
            // of its notification until that ID is known, otherwise our ZIP looks
            // like an unsupported phone copy. Notify retains a pending change.
            _ = changed.notified(), if epoch.accepts(state.baseline) && !writing_file && !checking_image && retry.is_none() && reader.is_some() => {
                let lane = reader.take().unwrap();
                if epoch != sync.current() {
                    reader = Some(lane);
                    continue;
                }
                let job = ReadJob::Changed(state.last_change.clone(), epoch);
                read_started_at_write = writes;
                read_at = std::time::Instant::now();
                reading.set(Some(read_lane(lane, job, &language)).into());
            }
            _ = sleep_until(retry.unwrap_or(next_poll)), if retry.is_some() => {
                retry = None;
                changed.notify_one();
            }
        }

        match deferred.take() {
            Some(command @ (DeviceCommand::Push(..) | DeviceCommand::GuardedPush(..)))
                if writer.is_some() =>
            {
                let (clip, id, guard) = command.into_push();
                let auto = guard.as_ref().and_then(|guard| guard.epoch);
                if auto.is_some_and(|started| !sync.current().accepts(started)) {
                    if emit(DeviceEvent::PushResult(
                        id,
                        Err(PasteboardError::FileCancelled),
                    ))
                    .is_break()
                    {
                        return Ok(None);
                    }
                    continue;
                }
                let image = guard.filter(|_| matches!(clip, Clip::Images(_) | Clip::Image { .. }));
                if let Some(error) = image.as_ref().and_then(|guard| {
                    guard.cancellation().or_else(|| {
                        last_observation
                            .is_some_and(|at| at > guard.queued_at)
                            .then_some(PasteboardError::ImageSuperseded)
                    })
                }) {
                    if emit(DeviceEvent::PushResult(id, Err(error))).is_break() {
                        return Ok(None);
                    }
                    continue;
                }
                let image = image.map(|guard| ImageFence {
                    guard,
                    expected: state.last_change.clone(),
                });
                previous_echo = image.as_ref().map(|_| (state.last_push, state.confirmed));
                match state.begin_push(clip, id) {
                    Ok(prepared) => {
                        writing_baseline = state.baseline;
                        writing_file = matches!(prepared.item, SetItem::File { .. });
                        checking_image =
                            image.is_some() || matches!(prepared.item, SetItem::Images(..));
                        manual_set = auto.is_none() && !writing_file;
                        if writing_file
                            && let Some(id) = id
                            && emit(DeviceEvent::FileWriteStarted(id)).is_break()
                        {
                            return Ok(None);
                        }
                        let lane = writer.take().unwrap();
                        writing
                            .set(Some(write_lane(lane, prepared, id, &sync, auto, image)).into());
                    }
                    Err(error) => {
                        if emit(DeviceEvent::PushResult(id, Err(error))).is_break() {
                            return Ok(None);
                        }
                    }
                }
            }
            Some(DeviceCommand::FetchOffer {
                offer,
                id,
                folder,
                auto,
                ..
            }) if downloader.is_some() => {
                let lane = downloader.take().unwrap();
                fetching.set(
                    Some(fetch_lane(
                        lane,
                        offer,
                        id,
                        folder,
                        progress_sender.clone(),
                        &sync,
                        auto,
                    ))
                    .into(),
                );
            }
            other => deferred = other,
        }
    }
}

enum ReadJob {
    Poll,
    /// Handle a change notification. Carries the last change seen when it started,
    /// so an already-seen listing skips the content request.
    Changed(Option<PasteboardChange>, SyncEpoch),
}

enum ReadOutcome {
    Polled(Result<Snapshot, PasteboardError>),
    ListingTimedOut,
    Seen,
    Read(Result<Box<Update>, PasteboardError>),
}

async fn read_lane<B: PasteboardBackend>(
    mut lane: B,
    job: ReadJob,
    language: &impl Fn() -> Language,
) -> (B, ReadOutcome) {
    let outcome = match job {
        ReadJob::Poll => {
            ReadOutcome::Polled(pull_snapshot(&mut lane, PullPolicy::AllPromised).await)
        }
        ReadJob::Changed(last, epoch) => {
            match pull_snapshot(&mut lane, PullPolicy::AllPromised).await {
                Err(PasteboardError::RequestTimeout) => ReadOutcome::ListingTimedOut,
                Err(error) => ReadOutcome::Read(Err(error)),
                Ok(listing)
                    if already_seen(listing.change.as_ref(), last.as_ref())
                        || (epoch != SyncEpoch::default()
                            && listing.change.is_none()
                            && !listing.remote
                            && listing.types().next().is_some()) =>
                {
                    ReadOutcome::Seen
                }
                Ok(listing) => {
                    ReadOutcome::Read(read_clip(&mut lane, listing, language).await.map(Box::new))
                }
            }
        }
    };
    (lane, outcome)
}

/// Check the number of actual PNG items independently of SET acceptance.
/// An unconfirmed result is never retried over a possibly newer phone copy.
async fn verify_images(
    backend: &mut impl PasteboardBackend,
    change: &mut Option<PasteboardChange>,
    prefixes: &[[u8; 32]],
) -> Result<(), PasteboardError> {
    let unconfirmed = PasteboardError::ImageGroupUnconfirmed;
    let listing = pull_snapshot(backend, PullPolicy::AllPromised)
        .await
        .map_err(|_| unconfirmed)?;
    let expected = prefixes.len();
    let count = listing.png_count();
    copiago_core::diagnostic::event(format_args!(
        "event=image_batch_check expected={expected} actual={count}"
    ));
    if count == 0 || count > expected {
        return Err(unconfirmed);
    }
    // A truncated group can only identify an echo, never confirm delivery.
    // Without an ID on both reads we cannot safely suppress even an exact prefix.
    if count < expected && (change.is_some() || listing.change.is_none()) {
        return Err(unconfirmed);
    }
    if let (Some(accepted), Some(current)) = (&*change, &listing.change) {
        return if accepted == current {
            Ok(())
        } else {
            Err(unconfirmed)
        };
    }
    let listed = listing.change.clone();
    let update = read_clip(backend, listing, || Language::ZhCn)
        .await
        .map_err(|_| unconfirmed)?;
    if count < expected && update.change != listed {
        return Err(unconfirmed);
    }
    let Some(DeviceEvent::Clip { clip, .. }) = update.event else {
        return Err(unconfirmed);
    };
    // Frame a single surviving PNG just like the first item of a batch.
    let items = match clip {
        Clip::Image { bytes, uti } => vec![ImageItem { bytes, uti }],
        Clip::Images(items) => items,
        _ => return Err(unconfirmed),
    };
    if items.len() != count
        || items.iter().any(|item| item.uti != PNG_UTI)
        || Clip::Images(items).fingerprint() != prefixes[count - 1]
    {
        return Err(unconfirmed);
    }
    if change.is_none() {
        *change = update.change;
    }
    if count < expected {
        return Err(unconfirmed);
    }
    Ok(())
}

async fn set_with_timeout(
    backend: &mut impl PasteboardBackend,
    prepared: PreparedSet,
    image: Option<&ImageFence>,
) -> (Option<PasteboardChange>, Result<(), PasteboardError>) {
    let mut change = None;
    let PreparedSet {
        item,
        image_prefixes,
    } = prepared;
    let result = timeout(SET_TIMEOUT, async {
        backend.set(item, &mut change, image).await?;
        if !image_prefixes.is_empty() {
            verify_images(backend, &mut change, &image_prefixes).await?;
        }
        Ok(())
    })
    .await
    .unwrap_or(Err(PasteboardError::RequestTimeout));
    (change, result)
}

async fn write_lane<B: PasteboardBackend>(
    mut lane: B,
    prepared: PreparedSet,
    id: Option<u64>,
    sync: &SyncControl,
    auto: Option<SyncEpoch>,
    image: Option<ImageFence>,
) -> (
    B,
    Option<u64>,
    Option<PasteboardChange>,
    Result<(), PasteboardError>,
) {
    let file = matches!(prepared.item, SetItem::File { .. });
    let (change, result) = sync
        .run(auto, set_with_timeout(&mut lane, prepared, image.as_ref()))
        .await
        .unwrap_or((None, Err(PasteboardError::FileCancelled)));
    if file && matches!(result, Err(PasteboardError::RequestTimeout)) {
        copiago_core::diagnostic::event(format_args!(
            "event=file_push id={} result=timeout",
            id.unwrap_or_default()
        ));
    }
    (lane, id, change, result)
}

async fn upload_lane(
    mut lane: impl PasteboardBackend,
    file: crate::Upload,
    id: u64,
    progress: mpsc::UnboundedSender<(u64, crate::UploadProgress)>,
) -> (u64, Result<(), crate::UploadError>) {
    let result = lane
        .upload(file, id, &mut |report| {
            let _ = progress.send((id, report));
        })
        .await;
    (id, result)
}

async fn fetch_lane<B: PasteboardBackend>(
    mut lane: B,
    offer: FileOffer,
    id: u64,
    folder: Option<std::path::PathBuf>,
    progress: mpsc::UnboundedSender<(u64, FileProgress)>,
    sync: &SyncControl,
    auto: Option<SyncEpoch>,
) -> (B, u64, Result<ReceivedFile, FileTransferError>) {
    let result = sync
        .run(
            auto,
            lane.fetch_file(offer, folder.as_deref(), &mut |report| {
                let _ = progress.send((id, report));
            }),
        )
        .await
        .unwrap_or(Err(FileTransferError::OfferExpired));
    (lane, id, result)
}

fn already_seen(current: Option<&PasteboardChange>, last: Option<&PasteboardChange>) -> bool {
    current.is_some() && current == last
}

#[cfg(test)]
mod tests;
