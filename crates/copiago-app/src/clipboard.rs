//! Clipboard sequence tracking and sync policy shared by both desktop modes.

use crate::file_task::HistoryOrigin;
use copiago_core::{
    clip::Clip,
    files::{OfferDecision, decide_offer},
    settings::{Settings, SettingsChange, SyncKind},
};
use copiago_device::{DeviceCommand, DeviceEvent, PushGuard, SyncEpoch};
use copiago_ui::history::HistoryRowId;
use copiago_win::clipboard::{
    ClipboardCopy, ClipboardError, ClipboardRead, PreparedImage, ReadSequence,
};
use tokio::sync::mpsc;

mod image_group;
pub(super) use image_group::{local_images, normalized_images, read_local_image};

/// A phone copy that goes to both Windows and other phones needs only one
/// decode and one PNG encode. The unlocked PNG stays owned by the Windows
/// publication, so make the relay copy before handing it to the UI thread.
pub(super) fn prepare_phone_image(
    bytes: &[u8],
    relay: bool,
) -> (Result<PreparedImage, ClipboardError>, Option<Clip>) {
    let mut staged = PreparedImage::new(bytes);
    let copy = image_relay(&mut staged, bytes, relay);
    (staged, copy)
}

fn image_relay(
    staged: &mut Result<PreparedImage, ClipboardError>,
    bytes: &[u8],
    relay: bool,
) -> Option<Clip> {
    if !relay {
        return None;
    }
    let png = match staged {
        Ok(image) => image
            .with_png(|png| {
                (png.len() <= copiago_win::image::MAX_IMAGE_BYTES).then(|| png.to_vec())
            })
            .ok()
            .flatten(),
        // Preserve phone-to-phone delivery if only Windows staging failed.
        Err(ClipboardError::Win32(_)) => copiago_win::image::png_for_device(bytes.to_vec()).ok(),
        Err(_) => None,
    };
    png.map(|bytes| Clip::Image {
        bytes,
        uti: "public.png".into(),
    })
}

/// A clipboard write belongs to exactly one permission path. Manual history
/// writes outlive automatic preference changes, but not source deletions.
#[derive(Clone)]
pub(super) enum PushSource {
    Manual(Option<HistoryOrigin<HistoryRowId>>),
    Windows,
    Relay,
}

struct QueuedImage {
    guard: PushGuard,
    source: PushSource,
    group: bool,
}

impl QueuedImage {
    fn revoked_by(&self, change: &SettingsChange) -> bool {
        use SettingsChange::*;
        match (&self.source, change) {
            (PushSource::Windows, PushImageFiles(false)) => self.group,
            (PushSource::Windows, Push(false)) | (PushSource::Relay, Relay(false)) => true,
            (PushSource::Windows | PushSource::Relay, PushTypes(types))
            | (PushSource::Relay, PullTypes(types)) => !types.contains(&SyncKind::Image),
            _ => false,
        }
    }
}

pub(super) struct ClipboardSync {
    settings: Settings,
    connected: bool,
    epoch: SyncEpoch,
    await_sequence: bool,
    observed_sequence: u32,
    windows_read: Option<ReadSequence>,
    latest: Option<std::time::Instant>,
    // Taking a held copy orders future reads, but does not replace the
    // observation that is still being converted for the other phones.
    taken_at: Option<std::time::Instant>,
    written_sequence: Option<u32>,
    last_sent: Option<[u8; 32]>,
    queued_image: Option<QueuedImage>,
    // Retain an eligible phone copy until it is superseded or used manually.
    pending_clip: Option<Clip>,
}

pub(super) enum PhoneClip {
    Ignore,
    /// The settings exclude this kind from syncing to the PC.
    Filtered(SyncKind),
    Hold(SyncKind),
    Write(Clip, SyncKind),
}

pub(super) enum PushQueueError {
    Full,
    Closed,
}

pub(super) struct WindowsAction {
    pub clip: Clip,
    pub kind: SyncKind,
    pub record: bool,
    pub push: bool,
}

impl ClipboardSync {
    pub(super) fn new(settings: Settings, sequence: u32) -> Self {
        Self {
            settings,
            connected: false,
            epoch: SyncEpoch::default(),
            await_sequence: false,
            observed_sequence: sequence,
            windows_read: None,
            latest: None,
            taken_at: None,
            written_sequence: None,
            last_sent: None,
            queued_image: None,
            pending_clip: None,
        }
    }

    pub(super) fn connected(&mut self, connected: bool) {
        self.connected = connected;
    }

    pub(super) fn update_settings(&mut self, settings: Settings, sequence: u32) {
        if self.settings.push != settings.push || self.settings.pc_history != settings.pc_history {
            self.observed_sequence = sequence;
        }
        self.settings = settings;
    }

    /// Keep all user preferences and live connections. Only discard observations
    /// and deduplication from the previous interval, never replay a queued WM.
    pub(super) fn set_epoch(&mut self, epoch: SyncEpoch, sequence: u32) {
        self.epoch = epoch;
        self.pending_clip = None;
        self.last_sent = None;
        self.latest = None;
        self.taken_at = None;
        if !epoch.paused() {
            self.observed_sequence = sequence;
            self.await_sequence = sequence == 0;
        }
    }

    pub(super) fn auto_push_images(&self) -> bool {
        self.auto_push()
            && self.settings.push_image_files
            && self.settings.push_types.contains(&SyncKind::Image)
    }

    pub(super) fn auto_push(&self) -> bool {
        !self.epoch.paused() && self.settings.push && self.connected
    }

    /// Reading a delayed format can change the sequence across resume. Keep
    /// tracking that exact read across epoch changes and until the next copy.
    pub(super) fn begin_windows_read(&mut self) -> ReadSequence {
        let read = ReadSequence::new(self.observed_sequence);
        self.windows_read = Some(read.clone());
        read
    }

    fn observed(&self, sequence: u32) -> bool {
        sequence == self.observed_sequence
            || self
                .windows_read
                .as_ref()
                .is_some_and(|read| read.matches(sequence))
    }

    /// Carry the original event time through group preparation. Reading the
    /// clock again here would invalidate this very copy as soon as it started.
    pub(super) fn should_read_windows(
        &mut self,
        sequence: u32,
        record: bool,
        at: std::time::Instant,
    ) -> bool {
        if sequence != 0 && std::mem::take(&mut self.await_sequence) {
            self.observed_sequence = sequence;
            return false;
        }
        if sequence == 0 || self.observed(sequence) {
            return false;
        }
        self.windows_read = None;
        self.observed_sequence = sequence;
        if Some(sequence) == self.written_sequence {
            return false;
        }
        // A local copy still wins over an older phone read when both outgoing
        // sync and PC history are off.
        self.admit_copy(at);
        record || self.auto_push()
    }

    pub(super) fn newer_copy(&self, at: std::time::Instant) -> bool {
        self.latest.max(self.taken_at).is_some_and(|last| last > at)
    }

    pub(super) fn admit_copy(&mut self, at: std::time::Instant) -> bool {
        if self.newer_copy(at) {
            return false;
        }
        self.taken_at = None;
        self.latest = Some(at);
        true
    }

    pub(super) fn queue_push(
        &mut self,
        clip: Clip,
        id: Option<u64>,
        source: PushSource,
        commands: &mpsc::Sender<DeviceCommand>,
    ) -> Result<bool, PushQueueError> {
        let manual = matches!(source, PushSource::Manual(_));
        if !manual && self.epoch.paused() {
            return Ok(false);
        }
        let image = matches!(clip, Clip::Image { .. } | Clip::Images(_)).then(|| QueuedImage {
            guard: PushGuard::image((!manual).then_some(self.epoch)),
            source,
            group: matches!(clip, Clip::Images(_)),
        });
        // File sends are explicit. Hash only once on the device worker, not on the GUI.
        let fingerprint = if matches!(clip, Clip::OutboundFile { .. }) {
            None
        } else {
            Some(clip.fingerprint())
        };
        if !manual && fingerprint.is_some() && self.last_sent == fingerprint {
            return Ok(false);
        }
        commands
            .try_send(if let Some(image) = &image {
                DeviceCommand::GuardedPush(clip, id, image.guard.clone())
            } else if manual {
                DeviceCommand::Push(clip, id)
            } else {
                DeviceCommand::GuardedPush(clip, id, PushGuard::automatic(self.epoch))
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => PushQueueError::Full,
                mpsc::error::TrySendError::Closed(_) => PushQueueError::Closed,
            })?;
        self.cancel_queued_image();
        self.queued_image = image;
        self.last_sent = fingerprint;
        Ok(true)
    }

    /// A new local copy supersedes even a queued selection that is still
    /// waiting for a slow SET. Each recipient has its own cancellation token.
    pub(super) fn cancel_queued_image(&mut self) {
        if let Some(image) = self.queued_image.take() {
            image.guard.cancel_image();
            self.last_sent = None;
        }
    }

    pub(super) fn revoke_image_setting(&mut self, change: &SettingsChange) {
        if self
            .queued_image
            .as_ref()
            .is_some_and(|image| image.revoked_by(change))
        {
            self.withdraw_image();
        }
    }

    pub(super) fn revoke_history_image(&mut self, row: Option<HistoryRowId>) {
        if matches!(self.queued_image.as_ref().map(|image| &image.source),
            Some(PushSource::Manual(Some(origin))) if origin.affected(row))
        {
            self.withdraw_image();
        }
    }

    fn withdraw_image(&mut self) {
        if let Some(image) = self.queued_image.take() {
            image.guard.withdraw_image();
            self.last_sent = None;
        }
    }

    /// Classifies a Windows copy for PC history recording and automatic push.
    /// Copies marked as private by another app are never recorded, and are pushed
    /// only when settings allow marked copies and that type.
    pub(super) fn classify_windows(
        &self,
        copy: ClipboardCopy,
        record_history: bool,
    ) -> Option<WindowsAction> {
        let (clip, kind) = match copy.content {
            ClipboardRead::Text(text) => (Clip::Text(text), SyncKind::Text),
            ClipboardRead::Png(bytes) => (
                Clip::Image {
                    bytes,
                    uti: "public.png".to_owned(),
                },
                SyncKind::Image,
            ),
            ClipboardRead::ImageFiles(_)
            | ClipboardRead::Files(_)
            | ClipboardRead::Empty
            | ClipboardRead::Own => return None,
        };
        let record = record_history && !copy.marked;
        let push = self.auto_push()
            && self.settings.push_types.contains(&kind)
            && (!copy.marked || self.settings.push_marked);
        (record || push).then_some(WindowsAction {
            clip,
            kind,
            record,
            push,
        })
    }

    /// A Windows copy to record or send. The flag is true for a copy another app marked
    /// as private: it may be sent when the settings allow it, but is never recorded.
    pub(super) fn read_windows(&self, copy: ClipboardCopy) -> Option<(Clip, SyncKind, bool)> {
        if copy.marked && !self.settings.push_marked {
            return None;
        }
        let (clip, kind) = match copy.content {
            ClipboardRead::Text(text) => (Clip::Text(text), SyncKind::Text),
            ClipboardRead::Png(bytes) => (
                Clip::Image {
                    bytes,
                    uti: "public.png".to_owned(),
                },
                SyncKind::Image,
            ),
            ClipboardRead::ImageFiles(_)
            | ClipboardRead::Files(_)
            | ClipboardRead::Empty
            | ClipboardRead::Own => return None,
        };
        self.settings
            .push_types
            .contains(&kind)
            .then_some((clip, kind, copy.marked))
    }

    /// The kind of a Windows copy that automatic sending would have pushed but the
    /// settings exclude, so the host can say why nothing was sent.
    pub(super) fn push_filtered(&self, copy: &ClipboardCopy) -> Option<SyncKind> {
        if copy.marked && !self.settings.push_marked {
            return None;
        }
        let kind = match copy.content {
            ClipboardRead::Text(_) => SyncKind::Text,
            ClipboardRead::Png(_) => SyncKind::Image,
            ClipboardRead::ImageFiles(_)
            | ClipboardRead::Files(_)
            | ClipboardRead::Empty
            | ClipboardRead::Own => return None,
        };
        (self.auto_push() && !self.settings.push_types.contains(&kind)).then_some(kind)
    }

    /// Sample the OS after image conversion. A new local copy may be waiting
    /// for its window message while the phone event is being handled.
    pub(super) fn plan_phone_copy(
        &mut self,
        clip: &Clip,
        disconnected: bool,
        observed_at: std::time::Instant,
        has_peers: bool,
        current_sequence: impl FnOnce() -> u32,
    ) -> (bool, Option<Clip>) {
        if disconnected || !self.admit_copy(observed_at) {
            return (true, None);
        }
        let outgoing = if has_peers { self.relay(clip) } else { None };
        if self.local_copy_waiting(current_sequence()) {
            return (true, None);
        }
        (false, outgoing)
    }

    pub(super) fn local_copy_waiting(&self, sequence: u32) -> bool {
        sequence != 0 && !self.observed(sequence) && Some(sequence) != self.written_sequence
    }

    pub(super) fn is_latest(&self, at: std::time::Instant) -> bool {
        self.latest == Some(at)
    }

    /// With automatic pull disabled, a relay still runs independently.
    pub(super) fn share_image_write(&self) -> bool {
        self.settings.pull && self.may_relay(SyncKind::Image)
    }

    pub(super) fn may_relay(&self, kind: SyncKind) -> bool {
        !self.epoch.paused()
            && kind != SyncKind::File
            && self.settings.relay
            && self.settings.pull_types.contains(&kind)
            && self.settings.push_types.contains(&kind)
    }

    /// A phone copy is forwarded directly (never through the Windows listener).
    /// Respect both content allowlists even when one clipboard direction is off.
    fn relay(&self, clip: &Clip) -> Option<Clip> {
        if !self.may_relay(clip_kind(clip)) {
            return None;
        }
        match clip {
            Clip::Text(_) => Some(clip.clone()),
            Clip::Images(items) => normalized_images(items).ok().map(Clip::Images),
            Clip::Image { bytes, .. } => copiago_win::image::png_for_device(bytes.clone())
                .ok()
                .map(|bytes| Clip::Image {
                    bytes,
                    uti: "public.png".into(),
                }),
            _ => None,
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        self.pending_clip.is_some()
    }

    pub(super) fn pending(&self) -> Option<&Clip> {
        self.pending_clip.as_ref()
    }

    pub(super) fn take_pending(&mut self) -> Option<Clip> {
        let clip = self.pending_clip.take()?;
        self.taken_at = Some(std::time::Instant::now());
        Some(clip)
    }

    pub(super) fn forget(&mut self) {
        self.connected = false;
        self.pending_clip = None;
        self.last_sent = None;
    }

    pub(super) fn allow_resend(&mut self) {
        self.last_sent = None;
    }

    /// These changes bypass receive_phone. Never offer a stale held copy or
    /// suppress the next PC copy just because it matched an earlier push.
    pub(super) fn observe_device_event(&mut self, event: &DeviceEvent) -> bool {
        if event.is_observation() || matches!(event, DeviceEvent::FileTargetChanged(_)) {
            self.cancel_queued_image();
        }
        if matches!(
            event,
            DeviceEvent::ClipboardCleared
                | DeviceEvent::FileOffer(..)
                | DeviceEvent::Unsupported { .. }
                | DeviceEvent::ReadFailed { .. }
                | DeviceEvent::RemoteClipboard
                | DeviceEvent::FileTargetChanged(_)
        ) {
            self.allow_resend();
            self.pending_clip = None;
            return true;
        }
        false
    }

    pub(super) fn receive_phone(&mut self, clip: Clip, stale: bool) -> PhoneClip {
        // The worker already filtered echoes. The previous PC push no longer
        // describes the phone's clipboard, even if the new copy is filtered.
        self.allow_resend();
        self.pending_clip = None;
        let kind = clip_kind(&clip);
        if self.epoch.paused() || kind == SyncKind::File {
            return PhoneClip::Ignore;
        }
        if !self.settings.pull_types.contains(&kind) {
            return PhoneClip::Filtered(kind);
        }
        // Reconnection snapshots are history only. Even our own last Windows
        // write might be a newer copy from a different phone.
        if !self.settings.pull || stale {
            self.pending_clip = Some(clip);
            return PhoneClip::Hold(kind);
        }
        PhoneClip::Write(clip, kind)
    }

    pub(super) fn mark_written(&mut self, sequence: u32) {
        self.written_sequence = (sequence != 0).then_some(sequence);
    }

    pub(super) fn receive_folder(&self) -> Option<std::path::PathBuf> {
        self.settings.receive_folder.clone()
    }

    pub(super) fn decide_offer(&self, size: u64) -> OfferDecision {
        if self.epoch.paused() {
            return OfferDecision::Ignore;
        }
        decide_offer(&self.settings, size)
    }
}

/// Automatic routes never contain files, and never include the originating
/// phone. Move the last payload instead of cloning another large image.
pub(super) fn fan_out<K: Copy + Eq>(
    clip: Clip,
    keys: impl IntoIterator<Item = K>,
    origin: Option<K>,
    mut send: impl FnMut(K, Clip),
) {
    if !matches!(clip, Clip::Text(_) | Clip::Image { .. } | Clip::Images(_)) {
        return;
    }
    let mut keys = keys.into_iter().filter(|k| Some(*k) != origin);
    let Some(mut last) = keys.next() else { return };
    for key in keys {
        send(last, clip.clone());
        last = key;
    }
    send(last, clip);
}

/// Whether the Windows clipboard changed since a phone download began. Reads run
/// beside downloads, so a newer copy can reach the clipboard first and the finished
/// file must not replace it. A zero sequence means Windows could not report one,
/// so nothing is known to be newer.
pub(super) fn superseded(started: u32, now: u32) -> bool {
    started != 0 && now != started
}

pub(super) fn clip_kind(clip: &Clip) -> SyncKind {
    match clip {
        Clip::Text(_) => SyncKind::Text,
        Clip::Image { .. } | Clip::Images(_) => SyncKind::Image,
        Clip::File(_) | Clip::OutboundFile { .. } => SyncKind::File,
    }
}

#[cfg(test)]
mod broadcast;

#[cfg(test)]
mod tests {
    use super::*;

    fn text() -> Clip {
        Clip::Text("示例 😀".to_owned())
    }

    #[test]
    fn pause_keeps_pc_history_independent_and_never_holds_or_relays_phone_copies() {
        let control = copiago_device::SyncControl::default();
        let mut sync = ClipboardSync::new(
            Settings {
                relay: true,
                pull: false,
                push: true,
                ..Settings::default()
            },
            10,
        );
        sync.connected(true);
        assert!(matches!(
            sync.receive_phone(text(), false),
            PhoneClip::Hold(_)
        ));
        control.set_paused(true);
        sync.set_epoch(control.current(), 10);
        assert!(!sync.has_pending());
        assert!(matches!(
            sync.receive_phone(text(), false),
            PhoneClip::Ignore
        ));
        assert!(!sync.has_pending());
        assert!(!sync.may_relay(SyncKind::Text));
        assert!(matches!(sync.decide_offer(5), OfferDecision::Ignore));
        assert!(!sync.should_read_windows(11, false, std::time::Instant::now()));
        assert!(sync.should_read_windows(12, true, std::time::Instant::now()));
        let action = sync
            .classify_windows(copy(ClipboardRead::Text("local".into()), false), true)
            .unwrap();
        assert!(action.record && !action.push);
        assert!(
            sync.classify_windows(copy(ClipboardRead::Png(vec![1]), true), true)
                .is_none()
        );
        let (tx, mut rx) = mpsc::channel(2);
        assert!(matches!(
            sync.queue_push(text(), None, PushSource::Windows, &tx),
            Ok(false)
        ));
        assert!(matches!(
            sync.queue_push(text(), None, PushSource::Manual(None), &tx),
            Ok(true)
        ));
        assert!(matches!(rx.try_recv(), Ok(DeviceCommand::Push(_, None))));

        control.set_paused(false);
        sync.set_epoch(control.current(), 13);
        assert!(!sync.should_read_windows(13, true, std::time::Instant::now()));
        assert!(sync.should_read_windows(14, false, std::time::Instant::now()));
        assert!(matches!(
            sync.queue_push(text(), None, PushSource::Windows, &tx),
            Ok(true)
        ));
        assert!(
            matches!(rx.try_recv(), Ok(DeviceCommand::GuardedPush(_, None, guard)) if guard.epoch == Some(control.current()))
        );
        assert!(matches!(
            sync.receive_phone(text(), false),
            PhoneClip::Hold(_)
        ));
    }

    #[test]
    fn late_windows_notification_is_recorded_once_under_the_paused_epoch() {
        for connected in [false, true] {
            let control = copiago_device::SyncControl::default();
            let mut sync = ClipboardSync::new(
                Settings {
                    push: true,
                    push_types: vec![SyncKind::Text],
                    pc_history: true,
                    ..Settings::default()
                },
                10,
            );
            sync.connected(connected);
            control.set_paused(true);
            let paused = control.current();
            sync.set_epoch(paused, 10);
            // On resume, observe the sequence before installing the baseline.
            assert!(sync.should_read_windows(11, true, std::time::Instant::now()));
            let reading = sync.begin_windows_read();
            let action = sync
                .classify_windows(copy(ClipboardRead::Text("late".into()), false), true)
                .unwrap();
            assert!(action.record && !action.push);
            control.set_paused(false);
            sync.set_epoch(control.current(), 11);
            assert!(!control.current().accepts(paused));
            assert!(!sync.should_read_windows(11, true, std::time::Instant::now()));
            assert!(sync.windows_read.is_some() && reading.matches(11));
            assert!(sync.should_read_windows(12, true, std::time::Instant::now()));
            assert!(sync.windows_read.is_none());
            let next = sync
                .classify_windows(copy(ClipboardRead::Text("next".into()), false), true)
                .unwrap();
            assert!(next.record);
            assert_eq!(next.push, connected);
        }
    }

    #[test]
    fn unknown_resume_sequence_does_not_replay_the_first_readable_snapshot() {
        let mut sync = ClipboardSync::new(Settings::default(), 10);
        sync.set_epoch(SyncEpoch::default(), 0);
        assert!(!sync.should_read_windows(0, true, std::time::Instant::now()));
        assert!(!sync.should_read_windows(15, true, std::time::Instant::now()));
        assert!(sync.should_read_windows(16, true, std::time::Instant::now()));
    }

    #[test]
    fn holds_disconnected_copy_when_another_app_has_copied() {
        let mut sync = ClipboardSync::new(Settings::default(), 10);
        sync.mark_written(11);
        // Seeing a Windows notification must not change the last-write baseline.
        assert!(!sync.should_read_windows(12, false, std::time::Instant::now()));
        assert!(matches!(
            sync.receive_phone(text(), true),
            PhoneClip::Hold(SyncKind::Text)
        ));
        assert!(
            sync.pending_clip
                .as_ref()
                .is_some_and(|clip| clip == &text())
        );
        assert!(matches!(
            sync.receive_phone(text(), false),
            PhoneClip::Write(Clip::Text(_), SyncKind::Text)
        ));
        assert!(sync.pending_clip.is_none());
    }

    #[test]
    fn a_new_phone_copy_allows_the_same_windows_text_or_image_again() {
        for clip in [
            text(),
            Clip::Image {
                bytes: vec![4, 5],
                uti: "public.png".into(),
            },
        ] {
            let mut sync = ClipboardSync::new(Settings::default(), 10);
            let (tx, mut rx) = mpsc::channel(2);
            assert!(matches!(
                sync.queue_push(clip.clone(), None, PushSource::Windows, &tx),
                Ok(true)
            ));
            assert!(matches!(
                sync.queue_push(clip.clone(), None, PushSource::Windows, &tx),
                Ok(false)
            ));
            sync.receive_phone(Clip::Text("different".into()), false);
            assert!(matches!(
                sync.queue_push(clip, None, PushSource::Windows, &tx),
                Ok(true)
            ));
            assert!(rx.try_recv().is_ok() && rx.try_recv().is_ok());
        }
    }

    #[test]
    fn phone_changes_without_text_invalidate_previous_push_and_held_copy() {
        for event in [
            DeviceEvent::ClipboardCleared,
            DeviceEvent::FileOffer(
                copiago_core::clip::FileOffer {
                    name: "sample.pdf".into(),
                    uti: "com.adobe.pdf".into(),
                    size: 1,
                    change: None,
                    data: None,
                },
                std::time::Instant::now(),
            ),
            DeviceEvent::RemoteClipboard,
        ] {
            let mut sync = ClipboardSync::new(Settings::default(), 10);
            let (tx, _rx) = mpsc::channel(2);
            sync.pending_clip = Some(text());
            assert!(matches!(
                sync.queue_push(text(), None, PushSource::Windows, &tx),
                Ok(true)
            ));
            sync.observe_device_event(&DeviceEvent::PushResult(None, Ok(())));
            assert!(matches!(
                sync.queue_push(text(), None, PushSource::Windows, &tx),
                Ok(false)
            ));
            sync.observe_device_event(&event);
            assert!(matches!(
                sync.queue_push(text(), None, PushSource::Windows, &tx),
                Ok(true)
            ));
            assert!(!sync.has_pending());
        }
    }

    #[test]
    fn queues_allowed_nonsensitive_copies_without_repeating_a_payload() {
        let mut sync = ClipboardSync::new(
            Settings {
                push: true,
                push_types: vec![SyncKind::Image],
                ..Settings::default()
            },
            10,
        );
        let (send, mut receive) = mpsc::channel(1);
        assert!(sync.read_windows(copy(ClipboardRead::Own, false)).is_none());
        assert!(
            sync.read_windows(copy(ClipboardRead::Text("example".to_owned()), false))
                .is_none()
        );
        assert!(receive.try_recv().is_err());

        let bytes = vec![1, 2, 3];
        let (image, kind, marked) = sync
            .read_windows(copy(ClipboardRead::Png(bytes.clone()), false))
            .unwrap();
        assert!(!marked);
        assert_eq!(kind, SyncKind::Image);
        assert!(matches!(
            sync.queue_push(image.clone(), Some(7), PushSource::Windows, &send),
            Ok(true)
        ));
        assert!(matches!(
            receive.try_recv(),
            Ok(DeviceCommand::GuardedPush(Clip::Image { bytes: png, uti }, Some(7), _))
                if png == bytes && uti == "public.png"
        ));
        assert!(matches!(
            sync.queue_push(image.clone(), None, PushSource::Windows, &send),
            Ok(false)
        ));
        assert!(receive.try_recv().is_err());

        // A manual send can resend the same image independently of automatic options.
        sync.settings.push_types = vec![SyncKind::Text];
        assert!(matches!(
            sync.queue_push(image.clone(), Some(8), PushSource::Manual(None), &send),
            Ok(true)
        ));
        assert!(matches!(
            receive.try_recv(),
            Ok(DeviceCommand::GuardedPush(_, Some(8), guard)) if guard.epoch.is_none()
        ));

        sync.allow_resend();
        assert!(matches!(
            sync.queue_push(image, None, PushSource::Windows, &send),
            Ok(true)
        ));
    }

    fn copy(content: ClipboardRead, marked: bool) -> ClipboardCopy {
        ClipboardCopy { content, marked }
    }

    #[test]
    fn unpaired_pc_history_records_only_new_unmarked_copies_during_opt_in() {
        let mut prefs = Settings::default();
        let mut sync = ClipboardSync::new(prefs.clone(), 10);
        assert!(!sync.should_read_windows(11, prefs.pc_history, std::time::Instant::now()));
        prefs.pc_history = true;
        sync.update_settings(prefs.clone(), 12);
        // Even a pending notification must not import the pre-opt-in clipboard.
        assert!(!sync.should_read_windows(12, prefs.pc_history, std::time::Instant::now()));
        assert!(sync.should_read_windows(13, prefs.pc_history, std::time::Instant::now()));
        let note = |marked| copy(ClipboardRead::Text("local".into()), marked);
        let action = sync
            .classify_windows(note(false), prefs.pc_history)
            .unwrap();
        assert!(action.record && !action.push);
        assert!(
            sync.classify_windows(note(true), prefs.pc_history)
                .is_none()
        );
        prefs.pc_history = false;
        sync.update_settings(prefs.clone(), 14);
        assert!(!sync.should_read_windows(15, prefs.pc_history, std::time::Instant::now()));
        assert!(
            sync.classify_windows(note(false), prefs.pc_history)
                .is_none()
        );
    }

    #[test]
    fn pc_history_records_types_excluded_from_auto_push_but_skips_marked() {
        let mut sync = ClipboardSync::new(
            Settings {
                push: true,
                push_types: vec![SyncKind::Image],
                pc_history: true,
                ..Settings::default()
            },
            10,
        );
        sync.connected(true);

        let files = || copy(ClipboardRead::Files(vec![r"C:\sample.pdf".into()]), false);
        assert!(sync.push_filtered(&files()).is_none());
        assert!(sync.classify_windows(files(), true).is_none());
        assert!(sync.read_windows(files()).is_none());

        let excluded_text = sync
            .classify_windows(copy(ClipboardRead::Text("local note".into()), false), true)
            .expect("pc history should still record types excluded from auto-push");
        assert_eq!(excluded_text.kind, SyncKind::Text);
        assert!(excluded_text.record);
        assert!(!excluded_text.push);

        assert!(
            sync.classify_windows(copy(ClipboardRead::Text("secret".into()), true), true)
                .is_none()
        );

        let allowed_secret_image = sync
            .classify_windows(copy(ClipboardRead::Png(vec![1, 2]), true), true)
            .expect("marked image allowed by push_types/push_marked should push without recording");
        assert!(!allowed_secret_image.record);
        assert!(allowed_secret_image.push);

        sync.settings.push_marked = false;
        assert!(
            sync.classify_windows(copy(ClipboardRead::Png(vec![1, 2]), true), true)
                .is_none()
        );
    }
}
