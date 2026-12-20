use std::{io::ErrorKind, ops::ControlFlow, path::Path};

use copiago_core::{
    DeviceInfo, atomic, dpapi,
    i18n::{Message, message},
    paths::{DEVICE_DATA_DIR, ensure_data_dir},
};
use idevice::remote_pairing::{RemotePairingLockdownService, errors::RemotePairingError};
use idevice::usbmuxd::errors::UsbmuxdError;
use tokio::{
    sync::Notify,
    time::{Duration, sleep, timeout},
};
use tracing::{Dispatch, instrument::WithSubscriber};

use super::{
    IdeviceError, IdeviceProvider, IdeviceService, LockdownClient, LockdownRecord,
    USBMUX_PAIR_RECORD_TIMEOUT, UsbProbeError, UsbmuxdAddr, UsbmuxdProvider, local_record_path,
    reveal_developer_menu, single_usb_provider, trusted_lockdown, usb_provider_for,
};
use crate::{
    device_info,
    wifi::{WirelessIdentity, host_identifier, save_remote_record, windows_hostname},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PairingError {
    Usb(UsbProbeError),
    Denied,
    Pending,
    Failed,
    ReadOnly,
    Stopped,
    /// The phone runs a system older than [`MIN_IOS_MAJOR`].
    UnsupportedIos,
}

/// RemotePairing and the CoreDevice tunnel that CopiaGo uses exist from iOS 17.
const MIN_IOS_MAJOR: u32 = 17;

impl PairingError {
    pub(crate) fn message(self) -> Message {
        Message::new(match self {
            Self::Usb(UsbProbeError::NoUsbDevice) => super::NO_USB_IPHONE,
            Self::Usb(UsbProbeError::MultipleUsbDevices(_)) => "请暂时只连接一台 iPhone",
            Self::Usb(UsbProbeError::Usbmuxd) => super::APPLE_SERVICE_UNAVAILABLE,
            Self::Usb(UsbProbeError::DeviceLocked) => "请先解锁 iPhone，再点「连接 iPhone」",
            Self::Usb(UsbProbeError::DeveloperModeRequired) => {
                "需要开启开发者模式：在 iPhone「设置 → 隐私与安全性 → 开发者模式」中开启并重启手机，解锁后点「继续连接」"
            }
            Self::Usb(UsbProbeError::DeveloperMenu) => super::DEVELOPER_MENU_RETRY,
            Self::Denied => {
                "iPhone 上选择了「不信任」。请重新插拔数据线，在提示时点「信任」，再点「连接 iPhone」"
            }
            Self::Pending | Self::Usb(UsbProbeError::Timeout) => {
                "未完成配对：请在 iPhone 上点「信任」并输入锁屏密码，然后再点「连接 iPhone」"
            }
            Self::ReadOnly => "当前为只读模式，无法配对",
            Self::UnsupportedIos => {
                "CopiaGo 需要 iOS 17 或更高版本，这台 iPhone 的系统版本过低。请在 iPhone「设置 → 通用 → 软件更新」升级后，再点「连接 iPhone」。"
            }
            _ => "配对未完成：请保持 iPhone 解锁并连着数据线，然后再点「连接 iPhone」",
        })
    }
}

impl From<IdeviceError> for PairingError {
    fn from(error: IdeviceError) -> Self {
        match error {
            IdeviceError::UserDeniedPairing
            | IdeviceError::CanceledByUser
            | IdeviceError::RemotePairing(RemotePairingError::PairingRejected(_)) => Self::Denied,
            IdeviceError::PairingDialogResponsePending | IdeviceError::Timeout => Self::Pending,
            IdeviceError::DeviceLocked | IdeviceError::PasswordProtected => {
                Self::Usb(UsbProbeError::DeviceLocked)
            }
            IdeviceError::DeveloperModeNotEnabled => {
                Self::Usb(UsbProbeError::DeveloperModeRequired)
            }
            IdeviceError::Usbmuxd(UsbmuxdError::ConnectionRefused) => {
                Self::Usb(UsbProbeError::Usbmuxd)
            }
            IdeviceError::Socket(error) if error.kind() == ErrorKind::ConnectionRefused => {
                Self::Usb(UsbProbeError::Usbmuxd)
            }
            _ => Self::Failed,
        }
    }
}

pub(crate) async fn pair_over_usb(
    addr: &UsbmuxdAddr,
    arrival: &Notify,
    data_dir: &Path,
    allow_developer_setup: bool,
    phone_key: Option<i64>,
    prompt: impl Fn(Message) -> ControlFlow<()>,
) -> Result<DeviceInfo, PairingError> {
    // idevice diagnostics include the underlying pairing payloads.
    async {
        let provider =
            pairing_provider(addr, arrival, phone_key.map(|_| data_dir), &prompt).await?;
        let result = pair(&provider, phone_key, data_dir, prompt).await;
        if allow_developer_setup
            && matches!(
                result,
                Err(PairingError::Usb(UsbProbeError::DeveloperModeRequired))
            )
            && reveal_developer_menu(&provider, data_dir).await.is_err()
        {
            return Err(PairingError::Usb(UsbProbeError::DeveloperMenu));
        }
        result
    }
    .with_subscriber(Dispatch::none())
    .await
}

// Filter every enumeration, including those following an arrival notification.
// A phone already managed by its own worker may stay attached during pairing.
async fn available_provider(
    addr: &UsbmuxdAddr,
    enrollment: Option<&Path>,
) -> Result<UsbmuxdProvider, UsbProbeError> {
    let Some(root) = enrollment else {
        return single_usb_provider(addr).await;
    };
    let mut devices = super::list_usb_devices(addr).await?;
    devices.retain(|d| matches!(crate::profiles::enrolled(root, &d.udid), Ok(false)));
    match devices.as_slice() {
        [d] => Ok(d.to_provider(addr.clone(), "CopiaGo")),
        [] => Err(UsbProbeError::NoUsbDevice),
        _ => Err(UsbProbeError::MultipleUsbDevices(devices.len())),
    }
}

/// After installing Apple support its port can be ready before the USB
/// interfaces bind. Only wait during an explicit pairing, never on Wi-Fi
/// fallback or on an ambiguous device list.
pub(super) async fn pairing_provider(
    addr: &UsbmuxdAddr,
    arrival: &Notify,
    enrollment: Option<&Path>,
    prompt: &impl Fn(Message) -> ControlFlow<()>,
) -> Result<UsbmuxdProvider, PairingError> {
    let started = tokio::time::Instant::now();
    let mut arrivals = 0;
    let mut polls = 0;
    let first = available_provider(addr, enrollment).await;
    let (provider, timed_out) = if matches!(first, Err(UsbProbeError::NoUsbDevice)) {
        if prompt(message!(
            "正在等待 Apple 服务识别 iPhone。请解锁手机，重新插拔数据线，识别后会自动继续。"
        ))
        .is_break()
        {
            return Err(PairingError::Stopped);
        }
        match timeout(Duration::from_secs(10), async {
            loop {
                // Unlocking doesn't always trigger an attach event.
                tokio::select! {
                    () = arrival.notified() => arrivals += 1,
                    () = sleep(Duration::from_secs(1)) => polls += 1,
                }
                match available_provider(addr, enrollment).await {
                    Err(UsbProbeError::NoUsbDevice) => continue,
                    other => return other,
                }
            }
        })
        .await
        {
            Ok(result) => (result, false),
            Err(_) => (Err(UsbProbeError::NoUsbDevice), true),
        }
    } else {
        (first, false)
    };
    // The count comes from the existing list operation, never an extra probe.
    let count = match &provider {
        Ok(_) => "1".to_owned(),
        Err(UsbProbeError::NoUsbDevice) => "0".to_owned(),
        Err(UsbProbeError::MultipleUsbDevices(n)) => n.to_string(),
        Err(_) => "unknown".to_owned(),
    };
    copiago_core::diagnostic::event(format_args!(
        "event=usb_enumeration mux_usb={count} timed_out={timed_out} arrivals={arrivals} polls={polls} duration_ms={} error={:?}",
        started.elapsed().as_millis(),
        provider.as_ref().err()
    ));
    provider.map_err(PairingError::Usb)
}

async fn pair(
    provider: &UsbmuxdProvider,
    phone_key: Option<i64>,
    data_dir: &Path,
    prompt: impl Fn(Message) -> ControlFlow<()>,
) -> Result<DeviceInfo, PairingError> {
    let local_path = local_record_path(data_dir, &provider.udid).ok_or(PairingError::Failed)?;
    let remote_path = local_path.with_file_name(format!("remote_{}.plist", provider.udid));
    ensure_data_dir(data_dir).map_err(|_| PairingError::Failed)?;
    ensure_data_dir(&data_dir.join(DEVICE_DATA_DIR)).map_err(|_| PairingError::Failed)?;

    if prompt(message!(
        "正在等待 iPhone 信任此电脑。请解锁手机，按提示点「信任」并输入锁屏密码。"
    ))
    .is_break()
    {
        return Err(PairingError::Stopped);
    }
    // Serialize fresh pairings in this directory through the final record write.
    let identity = WirelessIdentity::acquire(data_dir).map_err(|_| PairingError::Failed)?;
    let hostname = windows_hostname().map_err(|_| PairingError::Failed)?;
    let host_id = host_identifier(&hostname);
    let (mut lockdown, record, legacy_tls) =
        ensure_usb_trust(provider, data_dir, &local_path, &hostname, &host_id).await?;
    if prompt(message!("已确认 iPhone 信任，正在准备无线配对…")).is_break() {
        return Err(PairingError::Stopped);
    }
    let profile = phone_key.map(|key| crate::profiles::phone_dir(data_dir, key));
    let info_dir = profile.as_deref().unwrap_or(data_dir);
    let info = device_info::read_lockdown(&mut lockdown, info_dir).await;
    // Older phones would otherwise fail at the next step with a generic message that
    // no retry can fix. An unreadable version is not treated as too old.
    if ios_major(&info.os_version).is_some_and(|major| major < MIN_IOS_MAJOR) {
        return Err(PairingError::UnsupportedIos);
    }
    let _ = info.save(info_dir);
    enable_wifi_connections(&mut lockdown).await?;

    // A second setup may have finished since the worker last checked its records.
    match std::fs::metadata(&remote_path) {
        Ok(metadata) if metadata.is_file() => {
            if let Some(key) = phone_key {
                if !matches!(
                    crate::profiles::enrolled(data_dir, &provider.udid),
                    Ok(false)
                ) {
                    return Err(PairingError::Failed);
                }
                crate::profiles::enroll(&remote_path, key).map_err(|_| PairingError::Failed)?;
            }
            return Ok(info);
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        _ => return Err(PairingError::Failed),
    }
    let (port, use_tls) = lockdown
        .start_service(RemotePairingLockdownService::service_name())
        .await?;
    let mut connection = provider.connect(port).await?;
    if use_tls {
        connection.start_session(&record.0, legacy_tls).await?;
    }
    drop(record);
    let mut client = RemotePairingLockdownService::new(connection).into_client(&hostname)?;
    let mut pairing = identity.new_pairing(&hostname);
    client
        .connect(&mut pairing, || async { "000000".into() })
        .await?;

    // Do not request createRemoteUnlockKey: reconnecting never uses it, and a stored
    // remote unlock credential would only add risk to this PC's data.
    save_remote_record(&remote_path, pairing).map_err(|_| PairingError::Failed)?;
    if let Some(key) = phone_key {
        crate::profiles::enroll(&remote_path, key).map_err(|_| PairingError::Failed)?;
    }
    Ok(info)
}

/// Recover only USB trust. A cable swap or multiple attached phones must not
/// cause a trust request for a different device. Keep the wireless key intact.
///
/// The phone is picked by its serial, so another Apple device on USB (an iPad that
/// is charging, say) no longer blocks recovery with "connect only one iPhone".
pub(crate) async fn renew_usb_trust(
    addr: &UsbmuxdAddr,
    data_dir: &Path,
    serial: &str,
) -> Result<(), PairingError> {
    async {
        let provider = usb_provider_for(addr, serial)
            .await
            .map_err(PairingError::Usb)?;
        let path = local_record_path(data_dir, serial).ok_or(PairingError::Failed)?;
        let hostname = windows_hostname().map_err(|_| PairingError::Failed)?;
        let host_id = host_identifier(&hostname);
        ensure_usb_trust(&provider, data_dir, &path, &hostname, &host_id).await?;
        Ok(())
    }
    .with_subscriber(Dispatch::none())
    .await
}

async fn ensure_usb_trust(
    provider: &UsbmuxdProvider,
    data_dir: &Path,
    local_path: &Path,
    hostname: &str,
    host_id: &str,
) -> Result<(LockdownClient, LockdownRecord, bool), PairingError> {
    match trusted_lockdown(provider, data_dir).await {
        Ok((lockdown, record, legacy_tls, _)) => Ok((lockdown, record, legacy_tls)),
        Err(UsbProbeError::PairingRecordUnavailable | UsbProbeError::TrustRequired) => {
            create_lockdown_pairing(provider, local_path, hostname, host_id).await
        }
        Err(error) => Err(PairingError::Usb(error)),
    }
}

async fn create_lockdown_pairing(
    provider: &UsbmuxdProvider,
    local_path: &Path,
    hostname: &str,
    host_id: &str,
) -> Result<(LockdownClient, LockdownRecord, bool), PairingError> {
    let mut mux = provider.addr.connect(provider.tag).await?;
    let buid = mux.get_buid().await?;
    let mut lockdown = LockdownClient::connect(provider).await?;
    let record = LockdownRecord(lockdown.pair(host_id, buid, Some(hostname)).await?);
    let mut bytes = zeroize::Zeroizing::new(record.0.clone().serialize()?);
    let sealed = dpapi::protect(&bytes).map_err(|_| PairingError::Failed)?;
    atomic::write(local_path, &sealed).map_err(|_| PairingError::Failed)?;
    // A local record remains usable when the Apple device service cannot cache it.
    let _ = tokio::time::timeout(
        USBMUX_PAIR_RECORD_TIMEOUT,
        mux.save_pair_record(&provider.udid, std::mem::take(&mut *bytes)),
    )
    .await;
    let legacy_tls = lockdown.start_session(&record.0).await?;
    Ok((lockdown, record, legacy_tls))
}

fn ios_major(version: &str) -> Option<u32> {
    version.split('.').next()?.trim().parse().ok()
}

async fn enable_wifi_connections(lockdown: &mut LockdownClient) -> Result<(), IdeviceError> {
    const KEY: &str = "EnableWifiConnections";
    const DOMAIN: &str = "com.apple.mobile.wireless_lockdown";
    let enabled = match lockdown.get_value(Some(KEY), Some(DOMAIN)).await {
        Ok(value) => value.as_boolean().unwrap_or(false),
        Err(IdeviceError::UnknownErrorType(error))
            if error == "MissingValue" || error.starts_with("MissingValue (") =>
        {
            false
        }
        Err(IdeviceError::UnexpectedResponse(error))
            if error == "missing Value in GetValue response" =>
        {
            false
        }
        Err(error) => return Err(error),
    };
    if !enabled {
        lockdown.set_value(KEY, true.into(), Some(DOMAIN)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
