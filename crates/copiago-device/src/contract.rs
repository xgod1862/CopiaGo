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
    FileOffer(FileOffer),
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

/// File payload bytes written so far and the validated payload length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileProgress {
    pub received_bytes: u64,
    pub total_bytes: u64,
}

/// Commands the host sends to the device worker.
pub enum DeviceCommand {
    /// The optional host-supplied id is echoed on success, rejection and disconnect.
    Push(Clip, Option<u64>),
    /// The host-supplied id is echoed by progress and the terminal result.
    /// Offer, request ID, target generation and destination at acceptance.
    /// Never resolve a later folder choice for an already queued download.
    FetchOffer(FileOffer, u64, u64, Option<std::path::PathBuf>),
    Upload(Upload, u64),
    /// Pair one USB iPhone when no record exists, or retry a paused connection.
    RequestPair,
    /// Cancel the current operation and remove CopiaGo's wireless pairing records and cached device info.
    Forget,
    Retry,
    Shutdown,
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
