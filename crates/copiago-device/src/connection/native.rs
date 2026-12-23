use std::{cell::Cell, net::SocketAddr, ops::ControlFlow, path::Path};

use copiago_core::{
    DeviceInfo,
    ddi::{DdiCause, DdiStage, Progress},
    i18n::{Message, message},
};
use copiago_ddi::setup::{SetupError, SetupUpdate, prepare_developer_services};
use idevice::{rsd::RsdHandshake, tcp::handle::AdapterHandle, usbmuxd::UsbmuxdAddr};

use crate::{
    ConnState, DeviceEvent, PasteboardError, UsbProbeError, WifiProbeError, device_info,
    pasteboard::{PASTEBOARD_SERVICE, PasteboardState, WatchOptions, watch_rsd},
    usb::{
        PairingError, RsdTunnel, open_paired_usb_tunnel, pair_over_usb, paired_usb_id,
        paired_usb_provider, reveal_developer_menu, usb_serials,
    },
    wifi::{
        PairedDevice, WifiProbeOptions, WifiTunnel, choose_paired_device, find_paired_device,
        forget_remote_records, local_address_present, open_wifi_tunnel_timed, paired_devices,
        wait_for_advertisement,
    },
};

use super::{Backend, ClipboardQueue, DeviceRunOptions, Failure, Transport};

#[cfg(test)]
mod tests;

pub(super) struct NativeDevice<'a> {
    pub usb_arrival: tokio::sync::Notify,
    pub data_dir: &'a Path,
    pub addr: &'a UsbmuxdAddr,
    pub options: DeviceRunOptions,
    /// Shortens Wi-Fi discovery while the paired phone is on USB.
    pub cable_attached: Cell<bool>,
    /// The local end of the most recently opened Wi-Fi tunnel.
    pub wifi_local: Cell<Option<SocketAddr>>,
    pub scan_idle: Cell<std::time::Duration>,
}

impl Backend for NativeDevice<'_> {
    fn paired_device(&self) -> Result<PairedDevice, WifiProbeError> {
        match self.options.phone_key {
            Some(key) => crate::profiles::bound(self.data_dir, key),
            None => find_paired_device(self.data_dir),
        }
    }

    async fn choose_paired_device(&self) -> Option<PairedDevice> {
        if self.options.phone_key.is_some() {
            return None;
        }
        let records = paired_devices(self.data_dir).ok()?;
        let count = records.len();
        // Without the Apple service the choice falls back to the newest record.
        let attached = usb_serials(self.addr).await.unwrap_or_default();
        let (device, reason) = choose_paired_device(records, &attached)?;
        copiago_core::diagnostic::event(format_args!(
            "event=paired_record_chosen count={count} by={reason}"
        ));
        Some(device)
    }

    async fn pair(
        &self,
        prompt: impl Fn(Message) -> ControlFlow<()>,
    ) -> Result<DeviceInfo, PairingError> {
        if !self.options.persist_device_data {
            return Err(PairingError::ReadOnly);
        }
        let result = pair_over_usb(
            self.addr,
            &self.usb_arrival,
            self.data_dir,
            self.options.allow_developer_setup,
            self.options.phone_key,
            prompt,
        )
        .await;
        match &result {
            Ok(_) => copiago_core::diagnostic::event(format_args!("event=pair_ok")),
            Err(error) => {
                copiago_core::diagnostic::event(format_args!("event=pair_failed error={error:?}"))
            }
        }
        result
    }

    fn forget(&self) -> std::io::Result<()> {
        if !self.options.persist_device_data {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "read-only device worker",
            ));
        }
        match self.options.phone_key {
            Some(key) => crate::profiles::forget(self.data_dir, key),
            None if matches!(
                find_paired_device(self.data_dir),
                Err(WifiProbeError::MultiplePairingRecords)
            ) =>
            {
                Err(std::io::ErrorKind::InvalidInput.into())
            }
            None => forget_remote_records(self.data_dir),
        }
    }

    async fn renew_usb_trust(&self, device: &PairedDevice) -> Result<(), PairingError> {
        if !self.options.persist_device_data {
            return Err(PairingError::ReadOnly);
        }
        crate::usb::renew_usb_trust(self.addr, self.data_dir, &device.serial).await
    }

    async fn usb_id(&self, device: &PairedDevice) -> Result<Option<u32>, UsbProbeError> {
        paired_usb_id(self.addr, device).await
    }

    fn set_cable_attached(&self, attached: bool) {
        self.cable_attached.set(attached);
        self.scan_idle.set(std::time::Duration::ZERO);
    }

    fn wifi_scan_idle(&self) -> std::time::Duration {
        self.scan_idle.get()
    }

    async fn advertisement(&self, device: &PairedDevice) {
        wait_for_advertisement(device).await;
    }

    fn network_path_intact(&self, transport: Transport) -> bool {
        match transport {
            // The USB tunnel runs through usbmuxd, and detachment has its own signal.
            Transport::Usb(_) => true,
            Transport::Wifi => self.wifi_local.get().is_some_and(local_address_present),
        }
    }

    async fn reveal_developer_menu(
        &self,
        device: &PairedDevice,
        id: u32,
    ) -> Result<(), UsbProbeError> {
        if self.options.persist_device_data && self.options.allow_developer_setup {
            let provider = paired_usb_provider(self.addr, device, id);
            reveal_developer_menu(&provider, self.data_dir).await?;
        }
        Ok(())
    }

    async fn session(
        &self,
        device: &PairedDevice,
        transport: Transport,
        clipboard: &mut PasteboardState,
        commands: &ClipboardQueue,
        emit: impl Fn(DeviceEvent) -> ControlFlow<()>,
    ) -> Result<(), Failure> {
        clipboard.sync = self.options.sync.clone();
        let wireless = transport == Transport::Wifi;
        // A USB lookup error is not a USB attempt. Only starting a real
        // session discards any idle discovery time from the previous attempt.
        self.scan_idle.set(std::time::Duration::ZERO);
        let opened = open_pasteboard(
            async || self.open(device, transport, &emit).await,
            async |tunnel: &mut Tunnel| {
                let (adapter, rsd) = tunnel.parts();
                let mut provider = crate::tcp_diag::upload::SetupTransport::new(adapter, rsd);
                let phase = provider.phase.clone();
                let result =
                    prepare_developer_services(&mut provider, rsd, self.data_dir, |update| {
                        if update == SetupUpdate::Installing {
                            phase.start();
                        }
                        setup_progress(update, &emit)
                    })
                    .await;
                if matches!(
                    result,
                    Err(SetupError::Failed {
                        step: "UploadImage",
                        ..
                    })
                ) {
                    let snapshot = provider.final_snapshot().await;
                    crate::tcp_diag::log_setup_snapshot(
                        if wireless { "wifi" } else { "usb" },
                        phase.label(),
                        snapshot,
                    );
                }
                result
            },
            wireless,
            self.options.persist_device_data && self.options.allow_developer_setup,
            &emit,
        )
        .await?;
        let Some(mut tunnel) = opened else {
            return Ok(());
        };
        let (adapter, rsd) = tunnel.parts();
        let profile = self
            .options
            .phone_key
            .map(|key| crate::profiles::phone_dir(self.data_dir, key));
        let info_dir = profile.as_deref().unwrap_or(self.data_dir);
        let info = device_info::read_rsd(adapter, rsd, info_dir).await;
        if self.options.persist_device_data {
            let _ = info.save(info_dir);
        }
        let result = if emit(DeviceEvent::DeviceInfo(info)).is_break() {
            Ok(())
        } else {
            watch_rsd(
                adapter,
                rsd,
                WatchOptions {
                    data_dir: self.data_dir,
                    wireless,
                    language: self.options.language,
                    follow_saved_language: self.options.follow_saved_language,
                },
                clipboard,
                async |upload_only| Some(commands.recv(upload_only).await),
                emit,
            )
            .await
            .map(|_| ())
            .map_err(|error| {
                copiago_core::diagnostic::event(format_args!(
                    "event=session_ended transport={} error={error:?}",
                    if wireless { "wifi" } else { "usb" }
                ));
                match error {
                    PasteboardError::ServiceMissing => Failure::setup(DdiStage::Install),
                    _ => Failure::Session,
                }
            })
        };
        tunnel.close().await;
        result
    }
}

impl NativeDevice<'_> {
    async fn open(
        &self,
        device: &PairedDevice,
        transport: Transport,
        emit: &impl Fn(DeviceEvent) -> ControlFlow<()>,
    ) -> Result<Option<Tunnel>, Failure> {
        let open = match transport {
            Transport::Wifi => {
                let options = WifiProbeOptions {
                    write_identifier: self.options.persist_device_data,
                    discovery_timeout: self
                        .cable_attached
                        .get()
                        .then_some(crate::discovery::QUICK_DISCOVERY_TIMEOUT),
                    ..WifiProbeOptions::default()
                };
                let mut stopped = false;
                let result = open_wifi_tunnel_timed(
                    device,
                    options,
                    |idle| self.scan_idle.set(idle),
                    |summary, error| {
                        stopped = emit(DeviceEvent::WifiAttempt { summary, error }).is_break();
                    },
                )
                .await;
                if stopped {
                    if let Ok((tunnel, _)) = result {
                        Tunnel::Wifi(tunnel).close().await;
                    }
                    return Ok(None);
                }
                let (tunnel, _) = result.map_err(Failure::Wifi)?;
                self.wifi_local.set(tunnel.local_addr);
                Ok(Tunnel::Wifi(tunnel))
            }
            Transport::Usb(id) => open_paired_usb_tunnel(self.addr, self.data_dir, device, id)
                .await
                .map(Tunnel::Usb)
                .map_err(Failure::Usb),
        };
        if open.is_ok() {
            let transport = if transport == Transport::Wifi {
                "wifi"
            } else {
                "usb"
            };
            copiago_core::diagnostic::event(format_args!("tunnel_open transport={transport}"));
        }
        open.map(Some)
    }
}

async fn open_pasteboard<T: PasteboardTunnel>(
    mut open: impl AsyncFnMut() -> Result<Option<T>, Failure>,
    prepare: impl AsyncFnOnce(&mut T) -> Result<(), SetupError>,
    wireless: bool,
    allow_setup: bool,
    emit: &impl Fn(DeviceEvent) -> ControlFlow<()>,
) -> Result<Option<T>, Failure> {
    let Some(mut tunnel) = open().await? else {
        return Ok(None);
    };
    if tunnel.has_pasteboard() {
        return Ok(Some(tunnel));
    }
    copiago_core::diagnostic::event(format_args!(
        "event=pasteboard_missing wireless={wireless} setup={allow_setup}"
    ));
    let missing = emit(DeviceEvent::DeveloperServicesMissing { wireless });
    let result = if missing.is_break() {
        Err(SetupError::Canceled)
    } else if allow_setup {
        prepare(&mut tunnel).await
    } else {
        Err(SetupError::Failed {
            step: "SetupDisabled",
            stage: DdiStage::Install,
            timed_out: false,
            cause: DdiCause::Unknown,
        })
    };
    tunnel.close().await;
    copiago_core::diagnostic::event(format_args!("event=setup_result ok={}", result.is_ok()));
    match result {
        Ok(()) => {}
        Err(SetupError::Canceled) => return Ok(None),
        Err(SetupError::DeveloperModeRequired) => return Err(Failure::DeveloperModeRequired),
        Err(SetupError::Failed {
            stage,
            timed_out,
            cause,
            ..
        }) => {
            return Err(Failure::Setup {
                stage,
                timed_out,
                cause,
            });
        }
    }

    if emit(DeviceEvent::Status(
        ConnState::Connecting,
        message!("正在重新连接并验证剪贴板服务…"),
    ))
    .is_break()
    {
        return Ok(None);
    }
    let Some(reopened) = open().await? else {
        return Ok(None);
    };
    if reopened.has_pasteboard() {
        return Ok(Some(reopened));
    }
    reopened.close().await;
    Err(Failure::setup(DdiStage::Install))
}

fn setup_progress(
    update: SetupUpdate,
    emit: &impl Fn(DeviceEvent) -> ControlFlow<()>,
) -> ControlFlow<()> {
    if !matches!(update, SetupUpdate::Download(_)) {
        copiago_core::diagnostic::event(format_args!("event=setup_stage stage={update:?}"));
    }
    let (message, progress) = match update {
        SetupUpdate::Checking => (message!("正在检查 iPhone 开发者服务…"), None),
        SetupUpdate::CheckingCache => (message!("正在检查电脑上已有的 iPhone 开发组件…"), None),
        SetupUpdate::Download(event) => {
            let message = if event.switching_source {
                message!(
                    "正在换用备用下载源 · 文件 {index}/{count}",
                    index = event.index,
                    count = event.count
                )
            } else if let Some(total) = event.progress.total_bytes {
                message!(
                    "正在下载到电脑 {index}/{count} · {received} / {total}",
                    index = event.index,
                    count = event.count,
                    received = human_size(event.progress.received_bytes),
                    total = human_size(total),
                )
            } else {
                message!(
                    "正在下载到电脑 {index}/{count} · 已收到 {received}",
                    index = event.index,
                    count = event.count,
                    received = human_size(event.progress.received_bytes),
                )
            };
            (message, Some((DdiStage::Download, event.progress)))
        }
        SetupUpdate::Preparing => (message!("正在准备安装开发者镜像…"), None),
        SetupUpdate::Signing => (
            message!("正在请求 Apple 签名…"),
            Some((DdiStage::Sign, Progress::default())),
        ),
        SetupUpdate::Installing => (
            message!("正在将开发者镜像安装到 iPhone…"),
            Some((DdiStage::Install, Progress::default())),
        ),
    };
    emit(DeviceEvent::Status(ConnState::Connecting, message))?;
    if let Some((stage, progress)) = progress {
        emit(DeviceEvent::SetupProgress(stage, progress))?;
    }
    ControlFlow::Continue(())
}

fn human_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    match bytes {
        GIB.. => format!("{:.1} GB", bytes as f64 / GIB as f64),
        MIB.. => format!("{:.1} MB", bytes as f64 / MIB as f64),
        KIB.. => format!("{:.0} KB", bytes as f64 / KIB as f64),
        _ => format!("{bytes} B"),
    }
}

enum Tunnel {
    Wifi(WifiTunnel),
    Usb(RsdTunnel),
}

impl Tunnel {
    fn parts(&mut self) -> (&mut AdapterHandle, &mut RsdHandshake) {
        match self {
            Self::Wifi(tunnel) => (&mut tunnel.adapter, &mut tunnel.rsd),
            Self::Usb(tunnel) => (&mut tunnel.adapter, &mut tunnel.rsd),
        }
    }
}

trait PasteboardTunnel {
    fn has_pasteboard(&self) -> bool;
    async fn close(self);
}

impl PasteboardTunnel for Tunnel {
    fn has_pasteboard(&self) -> bool {
        let services = match self {
            Self::Wifi(tunnel) => &tunnel.rsd.services,
            Self::Usb(tunnel) => &tunnel.rsd.services,
        };
        services.contains_key(PASTEBOARD_SERVICE)
    }

    async fn close(self) {
        match self {
            Self::Wifi(tunnel) => {
                let _ = tunnel.close().await;
            }
            Self::Usb(mut tunnel) => {
                let _ = tunnel.adapter.close().await;
            }
        }
    }
}
