use copiago_core::DeviceInfo;
use copiago_core::clip::{Clip, FileOffer};
use copiago_core::ddi::{DdiStage, Progress};
use copiago_core::files::ReceivedFile;
use copiago_core::i18n::Message;

use crate::{FileTransferError, PasteboardError, UploadError, UploadProgress};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnState {
    Idle,
    Setup,
    Pairing,
    Waiting,
    Connecting,
    Developer,
    Connected { wireless: bool },
    Unsupported,
    Hold,
    Error,
}

/// Events the device worker sends to the host.
pub enum DeviceEvent {
    /// Latest completed Wi-Fi attempt. Only fixed diagnostic fields, never peer data.
    WifiAttempt {
        summary: String,
        error: Option<crate::WifiProbeError>,
    },
    Status(ConnState, Message),
    /// FIFO barrier: subsequent clipboard observations use this fresh baseline.
    SyncBoundary(crate::SyncEpoch),
    DeviceInfo(DeviceInfo),
    /// Revoke any retry belonging to the previously paired phone.
    FileTargetChanged(u64),
    Clip {
        clip: Clip,
        while_disconnected: bool,
        /// Monotonic time before the phone read, shared across workers.
        observed_at: std::time::Instant,
        image_trace: crate::ImageTrace,
    },
    UploadProgress(u64, UploadProgress),
    /// Transport result. A requested save has its own per-upload SaveReceipt.
    UploadResult(u64, Result<(), UploadError>),
    /// The read start time orders automatic downloads against later local copies.
    FileOffer(FileOffer, std::time::Instant),
    FileProgress(u64, FileProgress),
    FileResult(u64, Result<ReceivedFile, FileTransferError>),
    /// A new phone change has no types. Retire paste hints without clearing Windows.
    ClipboardCleared,
    Unsupported {
        kind: Message,
    },
    /// The phone copied something CopiaGo syncs, but its data could not be read:
    /// the request timed out, or the phone declared the type without supplying bytes.
    /// The copy is not retried; the user can copy it again.
    ReadFailed {
        kind: Message,
        /// The copy declared an image type, so photo-specific advice applies.
        image: bool,
        /// A selection could not be read in full. Never imply that one image was synced.
        image_group: bool,
        timed_out: bool,
    },
    /// The phone's pasteboard holds content handed off from a Mac or another Apple
    /// device (Universal Clipboard), which the phone refuses to sync. The connection
    /// stays up; the content syncs once it is copied again on the phone. Sent once
    /// until the pasteboard is readable again.
    RemoteClipboard,
    /// The file has left the queue and can no longer be cancelled.
    FileWriteStarted(u64),
    PushResult(Option<u64>, Result<(), PasteboardError>),
    ForgetResult(bool),
    /// The tunnel opened but RSD did not advertise the pasteboard service.
    DeveloperServicesMissing {
        wireless: bool,
    },
    SetupProgress(DdiStage, Progress),
    PairingPrompt(Message),
    Error(Message),
}

impl DeviceEvent {
    /// Clipboard observations are fenced by SyncBoundary; connection events and
    /// user-initiated transfers must continue through a pause.
    pub fn is_observation(&self) -> bool {
        matches!(
            self,
            Self::Clip { .. }
                | Self::FileOffer(..)
                | Self::ClipboardCleared
                | Self::Unsupported { .. }
                | Self::ReadFailed { .. }
                | Self::RemoteClipboard
        )
    }
}

/// File payload bytes written so far and the validated payload length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileProgress {
    pub received_bytes: u64,
    pub total_bytes: u64,
}

/// An explicit image send survives a pause, but never a newer copy. The host
/// keeps a clone so a superseded image can be revoked even in a device queue.
#[derive(Clone)]
pub struct PushGuard {
    pub epoch: Option<crate::SyncEpoch>,
    pub(crate) queued_at: std::time::Instant,
    cancelled: Option<std::sync::Arc<std::sync::atomic::AtomicU8>>,
}

impl PushGuard {
    const SUPERSEDED: u8 = 1;
    const WITHDRAWN: u8 = 2;

    pub fn automatic(epoch: crate::SyncEpoch) -> Self {
        Self {
            epoch: Some(epoch),
            queued_at: std::time::Instant::now(),
            cancelled: None,
        }
    }

    pub fn image(epoch: Option<crate::SyncEpoch>) -> Self {
        Self {
            epoch,
            queued_at: std::time::Instant::now(),
            cancelled: Some(Default::default()),
        }
    }

    pub fn cancel_image(&self) {
        if let Some(flag) = &self.cancelled {
            flag.store(Self::SUPERSEDED, std::sync::atomic::Ordering::Release);
        }
    }

    /// The source was deleted or its permission was withdrawn. Do not report
    /// a newer clipboard copy as the reason in this case.
    pub fn withdraw_image(&self) {
        if let Some(flag) = &self.cancelled {
            flag.store(Self::WITHDRAWN, std::sync::atomic::Ordering::Release);
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancellation().is_some()
    }

    pub(crate) fn cancellation(&self) -> Option<PasteboardError> {
        match self
            .cancelled
            .as_ref()?
            .load(std::sync::atomic::Ordering::Acquire)
        {
            Self::SUPERSEDED => Some(PasteboardError::ImageSuperseded),
            Self::WITHDRAWN => Some(PasteboardError::FileCancelled),
            _ => None,
        }
    }
}

/// Commands the host sends to the device worker.
pub enum DeviceCommand {
    /// The optional host-supplied id is echoed on success, rejection and disconnect.
    Push(Clip, Option<u64>),
    /// Automatic copies are revoked by pause. Images also check for a newer copy.
    GuardedPush(Clip, Option<u64>, PushGuard),
    /// The host-supplied id is echoed by progress and the terminal result.
    FetchOffer {
        offer: FileOffer,
        id: u64,
        target: u64,
        /// Never resolve a later folder choice for a queued download.
        folder: Option<std::path::PathBuf>,
        /// Automatic downloads can be revoked by pause; confirmed ones cannot.
        auto: Option<crate::SyncEpoch>,
    },
    Upload(Upload, u64),
    /// Pair one USB iPhone when no record exists, or retry a paused connection.
    RequestPair,
    /// Cancel the current operation and remove CopiaGo's wireless pairing records and cached device info.
    Forget,
    Retry,
    Shutdown,
}

impl DeviceCommand {
    pub(crate) fn into_push(self) -> (Clip, Option<u64>, Option<PushGuard>) {
        match self {
            Self::Push(clip, id) => (clip, id, None),
            Self::GuardedPush(clip, id, guard) => (clip, id, Some(guard)),
            _ => unreachable!("not a push"),
        }
    }
}

/// Only prevalidated handles cross the device queue, never local paths.
pub enum UploadSource {
    Single {
        file: std::fs::File,
        name: String,
        size: u64,
        receipt: Option<crate::SaveReceipt>,
    },
    Batch(Vec<crate::BatchFile>),
    /// Versioned one-to-many transfer to the shared CopiaGo shortcut.
    Manifest(Vec<crate::BatchFile>),
}

/// Dropping the host's sender cancels the queued or active request.
pub struct Upload {
    pub target_epoch: u64,
    pub source: UploadSource,
    pub cancel: tokio::sync::oneshot::Receiver<()>,
}
