//! iPhone connections and clipboard synchronization.

#[cfg(any(windows, test))]
mod auto_sync;
#[cfg(any(windows, test))]
pub use auto_sync::{SyncControl, SyncEpoch};
#[cfg(any(windows, test))]
mod batch;
#[cfg(windows)]
pub use batch::{Batch, BatchFile, ItemResult, is_media};

#[cfg(windows)]
mod connection;
#[cfg(windows)]
mod profiles;
#[cfg(windows)]
pub use profiles::{new_phone_key, phone_dir, phone_keys};
#[cfg(windows)]
mod contract;
#[cfg(windows)]
mod device_info;
#[cfg(windows)]
pub mod discovery;
#[cfg(any(windows, test))]
mod download;
#[cfg(windows)]
pub mod file_bench;
#[cfg(windows)]
mod pasteboard;
#[cfg(any(windows, test))]
#[path = "pasteboard/rsd/receipt.rs"]
mod receipt;
#[cfg(windows)]
pub use receipt::{SaveReceipt, SaveResult};
#[cfg(windows)]
mod tcp_diag;
#[cfg(windows)]
mod usb;
#[cfg(windows)]
mod wifi;
#[cfg(any(windows, test))]
mod wifi_connect;

#[cfg(windows)]
pub use connection::{
    DeviceRunOptions, HostSignal, HostSignals, NETWORK_WAIT_HINTS, WAITING_FOR_IPHONE,
    WIFI_UNREACHABLE, run_device,
};
#[cfg(windows)]
pub use contract::{
    ConnState, DeviceCommand, DeviceEvent, FileProgress, PushGuard, Upload, UploadSource,
};
#[cfg(any(windows, test))]
pub use download::{UploadError, UploadProgress};
#[cfg(windows)]
pub use pasteboard::{FileTransferError, ImageTrace, PasteboardError};
#[cfg(windows)]
pub use usb::{
    APPLE_SERVICE_UNAVAILABLE, NO_USB_IPHONE, PairingRecordSource, UsbProbe, UsbProbeError,
    UsbWatchError, probe_usb, sync_usb, watch_usb,
};
#[cfg(windows)]
pub use wifi::{
    IdentifierMigration, WifiProbe, WifiProbeError, WifiProbeOptions, has_pairing_records,
    probe_wifi, probe_wifi_pasteboard_types,
};
