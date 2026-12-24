//! Wi-Fi RemotePairing and the userspace CoreDevice tunnel.

use std::fmt::{self, Write as _};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use copiago_core::diagnostic;
use idevice::{
    IdeviceError,
    remote_pairing::{
        RemotePairingClient, RpPairingFile, RpPairingSocket, connect_tls_psk_tunnel_native,
    },
    rsd::RsdHandshake,
    tcp::{adapter::Adapter, handle::AdapterHandle},
};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tracing::{Dispatch, instrument::WithSubscriber};

use crate::{
    discovery,
    pasteboard::{PASTEBOARD_SERVICE, PasteboardError, read_rsd_types},
    wifi_connect::{self, Failure, Handshake, diagnostics::ScanLog},
};

mod record;
mod transport;

pub(crate) use record::identity::WirelessIdentity;
pub(crate) use record::{
    PairedDevice, choose_paired_device, find_paired_device, forget_one, forget_remote_records,
    host_identifier, paired_devices, save_remote_record, windows_hostname,
};
/// Whether there are saved records to show in the desktop connection settings.
pub fn has_pairing_records(data_dir: &Path) -> bool {
    matches!(
        find_paired_device(data_dir),
        Ok(_) | Err(WifiProbeError::MultiplePairingRecords)
    )
}

const IPV6_TCP_HEADERS: usize = 60;

/// Options for probing one already-paired iPhone.
#[derive(Clone, Copy, Debug, Default)]
pub struct WifiProbeOptions {
    /// Use this RemotePairing address directly. Otherwise, use Windows mDNS.
    pub address: Option<SocketAddr>,
    /// Persist a missing identifier after a successful verification and RSD handshake.
    pub write_identifier: bool,
    /// mDNS discovery budget. None uses the five-second default.
    pub discovery_timeout: Option<Duration>,
}

/// Result of adding the verified identifier to the pairing record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentifierMigration {
    AlreadyPresent,
    ReadOnly,
    Written,
    WriteFailed,
}

/// Aggregate service information from a verified Wi-Fi tunnel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WifiProbe {
    pub service_count: usize,
    pub pasteboard_advertised: bool,
    pub identifier_migration: IdentifierMigration,
}

/// Wi-Fi probe failures with device and connection details omitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WifiProbeError {
    NoPairingRecord,
    MultiplePairingRecords,
    ReadPairingRecord,
    InvalidPairingRecord,
    HostName,
    Discovery,
    NoEndpoint,
    /// A matched endpoint was advertised, but no TCP dial received a response.
    /// A timeout alone cannot establish what blocked the connection.
    Unreachable,
    /// TCP failed, possibly locally. The peer need not have refused it.
    Connect,
    PairVerify,
    CreateListener,
    Tunnel,
    Rsd,
    Pasteboard(PasteboardError),
    /// TCP to the phone succeeded, but pair-verify, the tunnel or RSD did not finish
    /// in time. Silence before TCP completes is [`Self::Unreachable`] instead.
    Timeout,
    CloseTimeout,
}

impl From<Failure<WifiProbeError>> for WifiProbeError {
    fn from(failure: Failure<WifiProbeError>) -> Self {
        match failure {
            Failure::NoEndpoint => Self::NoEndpoint,
            Failure::Unreachable => Self::Unreachable,
            Failure::Connect => Self::Connect,
            Failure::Timeout => Self::Timeout,
            Failure::Handshake(error) => error,
        }
    }
}

impl fmt::Display for WifiProbeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::NoPairingRecord => "no RemotePairing record found",
            Self::MultiplePairingRecords => "expected one RemotePairing record",
            Self::ReadPairingRecord => "could not read or decrypt the RemotePairing record",
            Self::InvalidPairingRecord => "invalid RemotePairing record",
            Self::HostName => "could not determine the host name",
            Self::Discovery => "could not start DNS-SD discovery",
            Self::NoEndpoint => "no matching RemotePairing endpoint found",
            Self::Unreachable => "RemotePairing endpoint was advertised but did not answer",
            Self::Connect => "could not connect to the RemotePairing endpoint",
            Self::PairVerify => "RemotePairing pair-verify failed",
            Self::CreateListener => "could not create the CoreDevice tunnel listener",
            Self::Tunnel => "could not open the TLS-PSK tunnel",
            Self::Rsd => "could not discover tunnel services through RSD",
            Self::Pasteboard(error) => return error.fmt(formatter),
            Self::Timeout => "Wi-Fi connection timed out",
            Self::CloseTimeout => "Wi-Fi tunnel did not close in time",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for WifiProbeError {}

/// Reads the advertised services through Wi-Fi and closes the tunnel.
/// Pass the CopiaGo data root and run on a Tokio runtime with I/O and time enabled.
pub async fn probe_wifi(
    data_dir: &Path,
    options: WifiProbeOptions,
) -> Result<WifiProbe, WifiProbeError> {
    let device = find_paired_device(data_dir)?;
    let (tunnel, identifier_migration) = open_wifi_tunnel(&device, options).await?;
    let summary = WifiProbe {
        service_count: tunnel.rsd.services.len(),
        pasteboard_advertised: tunnel.rsd.services.contains_key(PASTEBOARD_SERVICE),
        identifier_migration,
    };
    tunnel.close().await?;
    Ok(summary)
}

/// Reads the ordered pasteboard UTIs per item over an authenticated Wi-Fi tunnel.
pub async fn probe_wifi_pasteboard_types(
    data_dir: &Path,
    address: Option<SocketAddr>,
) -> Result<Vec<Vec<String>>, WifiProbeError> {
    let device = find_paired_device(data_dir)?;
    let options = WifiProbeOptions {
        address,
        write_identifier: false,
        ..WifiProbeOptions::default()
    };
    let (mut tunnel, _) = open_wifi_tunnel(&device, options).await?;
    let items = read_rsd_types(&mut tunnel.adapter, &tunnel.rsd, data_dir).await;
    let closed = tunnel.close().await;
    let items = items.map_err(WifiProbeError::Pasteboard)?;
    closed?;
    Ok(items)
}

/// Wait until the paired phone advertises itself on the local network.
/// Never resolves when the record has no IRK or browsing is unavailable.
pub(crate) async fn wait_for_advertisement(device: &PairedDevice) {
    let irk = record::RemoteRecord::read(&device.path)
        .ok()
        .and_then(|record| record.peer_alt_irk().copied());
    match irk {
        Some(irk) => {
            discovery::watch(&irk)
                .with_subscriber(Dispatch::none())
                .await
        }
        None => std::future::pending().await,
    }
}

pub(crate) async fn open_wifi_tunnel(
    device: &PairedDevice,
    options: WifiProbeOptions,
) -> Result<(WifiTunnel, IdentifierMigration), WifiProbeError> {
    open_wifi_tunnel_timed(device, options, |_| {}, |_, _| {}).await
}

pub(crate) async fn open_wifi_tunnel_timed(
    device: &PairedDevice,
    options: WifiProbeOptions,
    mut report_idle: impl FnMut(Duration),
    mut report_attempt: impl FnMut(String, Option<WifiProbeError>),
) -> Result<(WifiTunnel, IdentifierMigration), WifiProbeError> {
    // Upstream debug tracing can include RemotePairing and RSD payloads.
    let started = Instant::now();
    let scan_log = ScanLog::default();
    wifi_connect::with_summary(
        async |stats| open(device, options, stats, &scan_log).await,
        |stats, outcome| {
            if matches!(outcome, Some(Err(_))) && let Some(last) = stats.last_failure {
                report_idle(last.elapsed());
            }
            let error = outcome.and_then(Result::err);
            let mut fields = format!(
                "total_ms={} first_match_ms={:?} candidates={} attempts={} connected={} handshakes={} error={error:?} cancelled={} advertisements={}",
                started.elapsed().as_millis(),
                stats.first_match.map(|time| (time - started).as_millis()),
                stats.candidates,
                stats.attempts,
                stats.connected,
                stats.handshakes,
                outcome.is_none(),
                if options.address.is_some() { 0 } else { stats.advertisements },
            );
            if options.address.is_some() {
                fields.push_str(" source=direct");
            } else if matches!(error, Some(WifiProbeError::ReadPairingRecord | WifiProbeError::InvalidPairingRecord)) {
                fields.push_str(" source=none discovery_stage=pairing_record");
            } else {
                let _ = write!(fields, " source=mdns {}", scan_log.snapshot());
            }
            if let Some((kind, code)) = stats.last_tcp_error {
                let _ = write!(fields, " last_tcp={kind:?} tcp_code={code:?}");
            }
            diagnostic::event(format_args!("event=wifi_connect {fields}"));
            // A retry, network change or shutdown can cancel the scan. Preserve
            // the last completed attempt in the UI's per-phone snapshot.
            if outcome.is_some() {
                report_attempt(fields, error);
            }
        },
    )
    .with_subscriber(Dispatch::none())
    .await
}

async fn open(
    device: &PairedDevice,
    options: WifiProbeOptions,
    stats: &mut wifi_connect::Stats,
    log: &ScanLog,
) -> Result<(WifiTunnel, IdentifierMigration), WifiProbeError> {
    let mut record = record::RemoteRecord::read(&device.path)?;
    let started = Instant::now();
    let mut direct = options.address;
    let mut scan = if direct.is_some() {
        None
    } else {
        let irk = record
            .peer_alt_irk()
            .ok_or(WifiProbeError::InvalidPairingRecord)?;
        let scan =
            discovery::matched_scan(*irk, log.clone()).map_err(|_| WifiProbeError::Discovery)?;
        if log.snapshot().browsers == 0 {
            return Err(WifiProbeError::Discovery);
        }
        Some(scan)
    };
    // An explicit probe bypasses mDNS even when its discovery budget is zero.
    let budget = options
        .discovery_timeout
        .filter(|_| direct.is_none())
        .unwrap_or(discovery::DISCOVERY_TIMEOUT);
    let result = wifi_connect::connect(
        started + budget,
        options.discovery_timeout.is_some(),
        async move || match &mut scan {
            Some(next) => next().await,
            None => direct.take().map(|endpoint| vec![endpoint]),
        },
        TcpStream::connect,
        async |endpoint, control, progress| {
            open_at(endpoint, control, &mut record.pairing, progress).await
        },
        stats,
        |attempt, progress, failure, stats| {
            let error = WifiProbeError::from(failure);
            let tcp = match (progress.step, stats.last_tcp_error) {
                ("tcp", Some((kind, code))) => format!(" tcp_kind={kind:?} os_code={code:?}"),
                _ => String::new(),
            };
            diagnostic::event(format_args!(
                "event=wifi_endpoint_failed family={} error={error:?} step={} step_ms={} total_ms={} candidate={} candidates={}{tcp}",
                if attempt.endpoint.is_ipv4() { "v4" } else { "v6" },
                progress.step,
                progress.since.elapsed().as_millis(),
                attempt.start.elapsed().as_millis(),
                attempt.index,
                stats.candidates,
            ));
        },
    )
    .await
    .map_err(WifiProbeError::from);
    if matches!(result, Err(WifiProbeError::NoEndpoint)) {
        diagnostic::detail(format_args!(
            "event=wifi_no_endpoint advertisements={}",
            stats.advertisements
        ));
    }
    let (tunnel, attempt) = result?;
    // Logged, not enforced: see `PairedDevice::rsd_identity_fields`.
    diagnostic::event(format_args!(
        "event=wifi_tunnel_opened handshake_ms={} dial_ms={} queued_ms={} candidate={} mtu={} {} services={} pasteboard={} {}",
        stats.handshake_time.as_millis(),
        stats.dial_time.as_millis(),
        stats.queued_time.as_millis(),
        attempt.index,
        tunnel.mtu,
        crate::tcp_diag::format_handshake(tunnel.adapter.last_handshake()),
        tunnel.rsd.services.len(),
        tunnel.rsd.services.contains_key(PASTEBOARD_SERVICE),
        device.rsd_identity_fields(&tunnel.rsd)
    ));
    let migration = record.persist_identifier(options.write_identifier);
    Ok((tunnel, migration))
}

/// Records which RSD step failed; both map to [`WifiProbeError::Rsd`].
fn rsd_failed(step: &str) -> WifiProbeError {
    diagnostic::event(format_args!("event=wifi_rsd_failed step={step}"));
    WifiProbeError::Rsd
}

// Library error strings can embed the full phone response. Only expose
// fixed categories, library codes and OS error numbers to diagnostics.
fn tunnel_error(step: &'static str, error: IdeviceError) {
    let (reason, os_code) = match &error {
        IdeviceError::Socket(e) => ("socket", e.raw_os_error()),
        IdeviceError::Timeout => ("timeout", None),
        IdeviceError::DeviceLocked | IdeviceError::PasswordProtected => ("locked", None),
        IdeviceError::UnexpectedResponse(_) => ("unexpected_response", None),
        IdeviceError::RemotePairing(_) => ("remote_pairing", None),
        IdeviceError::CdTunnel(_) => ("tunnel", None),
        _ => ("device", None),
    };
    diagnostic::event(format_args!(
        "event=wifi_tunnel_error step={step} reason={reason} code={} sub_code={} os_code={os_code:?}",
        error.code(),
        error.sub_code()
    ));
}

async fn open_at(
    endpoint: SocketAddr,
    mut control: TcpStream,
    pairing: &mut RpPairingFile,
    progress: &Handshake,
) -> Result<WifiTunnel, WifiProbeError> {
    let local_addr = control.local_addr().ok();
    let tunnel = {
        let mut client =
            RemotePairingClient::new(RpPairingSocket::new(&mut control), pairing.identifier());
        client
            .attempt_pair_verify()
            .await
            .map_err(|_| WifiProbeError::PairVerify)?;
        progress.enter("pair_validate");
        client
            .validate_pairing(pairing)
            .await
            .map_err(|_| WifiProbeError::PairVerify)?;
        progress.enter("create_listener");
        let port = client.create_tcp_listener().await.map_err(|error| {
            tunnel_error("create_listener", error);
            WifiProbeError::CreateListener
        })?;
        let mut listener = endpoint;
        listener.set_port(port);
        progress.enter("data_tcp");
        let data = TcpStream::connect(listener).await.map_err(|error| {
            tunnel_error("data_tcp", IdeviceError::Socket(error));
            WifiProbeError::Tunnel
        })?;
        progress.enter("tls");
        connect_tls_psk_tunnel_native(data, client.encryption_key())
            .await
            .map_err(|error| {
                tunnel_error("tls", error);
                WifiProbeError::Tunnel
            })?
    };

    progress.enter("tunnel_info");
    let info = &tunnel.info;
    let host_ip = info
        .client_address
        .parse::<IpAddr>()
        .map_err(|_| WifiProbeError::Tunnel)?;
    let peer_ip = info
        .server_address
        .parse::<IpAddr>()
        .map_err(|_| WifiProbeError::Tunnel)?;
    let rsd_port = info.server_rsd_port;
    let tunnel_mtu = info.mtu;
    let mtu = usize::from(tunnel_mtu);
    if rsd_port == 0 || mtu <= IPV6_TCP_HEADERS || host_ip.is_ipv4() != peer_ip.is_ipv4() {
        return Err(WifiProbeError::Tunnel);
    }

    let (stream, lifetime) = transport::Transport::new(tunnel.into_inner(), control);
    let mut adapter = Adapter::new(Box::new(stream), host_ip, peer_ip);
    adapter.set_mss(mtu - IPV6_TCP_HEADERS);
    crate::tcp_diag::attach(&mut adapter, "wifi");
    let mut adapter = adapter.to_async_handle();
    progress.enter("rsd_connect");
    let stream = adapter
        .connect(rsd_port)
        .await
        .map_err(|_| rsd_failed("connect"))?;
    progress.enter("rsd_handshake");
    let rsd = RsdHandshake::new(stream)
        .await
        .map_err(|_| rsd_failed("handshake"))?;
    Ok(WifiTunnel {
        rsd,
        adapter,
        mtu: tunnel_mtu,
        lifetime,
        local_addr,
    })
}

pub(crate) struct WifiTunnel {
    pub(crate) rsd: RsdHandshake,
    pub(crate) adapter: AdapterHandle,
    pub(crate) mtu: u16,
    lifetime: transport::Lifetime,
    /// This computer's end of the connection to the iPhone, if Windows reported it.
    pub(crate) local_addr: Option<SocketAddr>,
}

/// Whether `addr` is still assigned to this computer. Windows raises IP interface
/// notifications for changes on any adapter, including virtual ones, so a
/// notification alone does not mean the tunnel's path changed. Opening an Explorer
/// context menu reliably raised one and cancelled a running file transfer.
pub(crate) fn local_address_present(addr: SocketAddr) -> bool {
    let mut probe = addr;
    probe.set_port(0);
    std::net::UdpSocket::bind(probe).is_ok()
}

impl WifiTunnel {
    pub(crate) async fn close(mut self) -> Result<(), WifiProbeError> {
        let _ = self.adapter.close().await;
        self.lifetime.close().await
    }
}
