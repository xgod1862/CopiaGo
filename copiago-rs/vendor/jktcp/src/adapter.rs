//! Core TCP state machine.
//!
//! [`Adapter`] owns the underlying transport and manages all TCP connections.
//! It is the entry point for both usage patterns exposed by this crate:
//!
//! - **Single-task use**:  keep the `Adapter` directly and open streams with
//!   [`crate::stream::AdapterStream::connect`].
//! - **Multi-task use**: call [`Adapter::to_async_handle`] to move the adapter
//!   into a background task and obtain an [`crate::handle::AdapterHandle`] that
//!   can be shared across threads.
//!
//! See the [crate-level documentation](crate) for a full comparison.

use std::{
    collections::{HashMap, VecDeque},
    io::ErrorKind,
    net::IpAddr,
    sync::{Arc, Mutex, OnceLock},
};

#[cfg(feature = "pcap")]
use std::path::Path;

use crate::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, trace, warn};

use crate::packets::{Ipv4Packet, Ipv6Packet, ProtocolNumber, TcpFlags, TcpPacket, UdpPacket};
use crate::{PcapLog, ReadWrite, packets::IpParseError};

/// A received UDP datagram, addressed from `peer_ip:source_port` to the local
/// `destination_port`. UDP is connectionless, so there is no socket state
/// beyond the set of bound local ports.
#[derive(Debug, Clone)]
pub struct UdpDatagram {
    pub source_port: u16,
    pub destination_port: u16,
    pub data: Vec<u8>,
}

/// Maximum number of retransmission attempts before a connection is killed.
const MAX_RETRIES: u32 = 5;

/// Initial retransmission timeout in milliseconds. Doubles on each retry.
const INITIAL_RTO_MS: u64 = 200;

const OUR_WSCALE: u8 = 8;
/// Raw window field used in every segment we send. Scaling starts after negotiation.
const ADVERTISED_WINDOW: u16 = u16::MAX - 1;

/// Default cap on bytes in flight per connection, in bytes. Overridden via
/// [`Adapter::set_send_window`].
const DEFAULT_SEND_WINDOW: usize = 1 << 20; // 1 MiB

// ---------------------------------------------------------------------------
// Unacknowledged segment tracking
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct UnackedSegment {
    seq: u32,
    data: Arc<[u8]>,
    sent_at: Instant,
    retries: u32,
}

impl UnackedSegment {
    fn rto(&self) -> std::time::Duration {
        // 200ms, 400ms, 800ms, 1600ms, 3200ms, 6400ms (capped)
        std::time::Duration::from_millis(INITIAL_RTO_MS << self.retries.min(6))
    }

    fn is_timed_out(&self) -> bool {
        self.sent_at.elapsed() >= self.rto()
    }
}

/// Negotiated parameters observed in the peer's SYN-ACK (no addresses or ports).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeDiagnostic {
    pub advertised_peer_mss: Option<u16>,
    pub peer_mss: usize,
    pub effective_mss: usize,
    pub peer_wscale: Option<u8>,
    pub peer_window: u32,
}

/// Per-connection counters and limits for diagnostics (no addresses, ports, or payloads).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TcpDiagnosticSnapshot {
    pub tunnel_mss: usize,
    pub advertised_peer_mss: Option<u16>,
    pub peer_mss: usize,
    pub effective_mss: usize,
    pub peer_window: u32,
    pub peer_wscale: Option<u8>,
    pub bytes_sent: u64,
    pub bytes_acked: u64,
    pub bytes_in_flight: usize,
    pub write_buffered: usize,
    pub head_segment_len: usize,
    pub head_retries: u32,
    pub retransmits: u32,
    pub partial_acks: u32,
    pub ptb_count: u32,
    pub last_ptb_mtu: Option<u32>,
    pub blackhole_fallback: bool,
    pub other_proto_packets: u32,
}

/// Notable TCP recovery and failure events emitted to an optional diagnostic hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpDiagnosticEvent {
    /// Peer replied with ICMPv6 Packet Too Big and the connection shrank its MSS.
    PacketTooBig {
        reported_mtu: u32,
        old_mss: usize,
        new_mss: usize,
        bytes_in_flight: usize,
    },
    /// Repeated retransmission timeouts on an oversized segment triggered RFC minimum MSS fallback.
    MssBlackholeFallback {
        old_mss: usize,
        new_mss: usize,
        head_segment_len: usize,
        bytes_in_flight: usize,
        write_buffered: usize,
    },
    /// Connection exhausted MAX_RETRIES without ACK progress and was closed with TimedOut.
    RetransmitTimeout(TcpDiagnosticSnapshot),
    /// Peer reset the connection with RST.
    Reset(TcpDiagnosticSnapshot),
}

#[derive(Debug, Default)]
pub(crate) struct TunnelDiagnosticState {
    pub last_handshake: Option<HandshakeDiagnostic>,
    pub last_error_snapshot: Option<TcpDiagnosticSnapshot>,
    pub last_closed_snapshot: Option<TcpDiagnosticSnapshot>,
}

struct DiagnosticHook(Arc<dyn Fn(TcpDiagnosticEvent) + Send + Sync>);

impl std::fmt::Debug for DiagnosticHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DiagnosticHook")
    }
}

/// RFC 9293 §3.7.1 baseline MSS when SYN-ACK omits MSS or a path black-holes larger packets.
fn baseline_mss(peer_ip: IpAddr) -> usize {
    if peer_ip.is_ipv4() { 536 } else { 1220 }
}

// ---------------------------------------------------------------------------
// Connection state
// ---------------------------------------------------------------------------

struct ReceivedIp {
    source: IpAddr,
    destination: IpAddr,
    protocol: u8,
    payload: Vec<u8>,
}

#[derive(Debug)]
struct ConnectionState {
    // A passive stream serves a single request, with bounded input. Its sender
    // observes acknowledgments even if the peer closes immediately after the GET.
    passive: Option<Passive>,
    /// Next sequence number we will send.
    seq: u32,
    /// Exclusive end of original transmissions. Re-segmentation rewinds only `seq`.
    sent_end: u32,
    /// Next sequence number we expect from the peer (= what we put in ACK field).
    ack: u32,
    host_port: u16,
    peer_port: u16,
    read_buffer: Vec<u8>,
    write_buffer: VecDeque<u8>,
    status: ConnectionStatus,
    /// Segments we have sent but not yet received an ACK for, in send order.
    unacked: VecDeque<UnackedSegment>,
    bytes_in_flight: usize,
    peer_window: u32,
    peer_wscale: Option<u8>,
    /// Raw usable MSS option advertised by the peer in SYN-ACK, if any.
    advertised_peer_mss: Option<u16>,
    /// Maximum TCP payload this peer accepts, independent of our advertised MSS.
    peer_mss: usize,
    bytes_sent: u64,
    bytes_acked: u64,
    retransmits: u32,
    partial_acks: u32,
    ptb_count: u32,
    last_ptb_mtu: Option<u32>,
    blackhole_fallback: bool,
    /// Optional one-shot receipt for this connection only, even if its port is reused.
    final_snapshot: Option<tokio::sync::oneshot::Sender<TcpDiagnosticSnapshot>>,
    syn_started_at: Instant,
    syn_last_sent: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ConnectionStatus {
    WaitingForSyn,
    Listening,
    Connected,
    Error(ErrorKind),
}

/// Records the instant the adapter first processes a cumulative ACK covering
/// one passive stream's response. Survives closure and reuse of the same port.
#[derive(Debug, Clone, Default)]
pub struct AckThreshold(Arc<OnceLock<AckTarget>>);

#[derive(Debug)]
struct AckTarget {
    bytes: u64,
    at: OnceLock<Instant>,
}

impl AckThreshold {
    pub(crate) fn arm(&self, bytes: u64) -> std::io::Result<Self> {
        let target = self.0.get_or_init(|| AckTarget { bytes, at: OnceLock::new() });
        if target.bytes != bytes {
            return Err(ErrorKind::InvalidInput.into());
        }
        Ok(self.clone())
    }

    // OnceLock::get is nonblocking. Only the final ACK records a timestamp.
    fn observe(&self, bytes: u64) {
        if let Some(target) = self.0.get() && bytes >= target.bytes {
            target.at.get_or_init(Instant::now);
        }
    }

    /// True once the configured number of bytes is acknowledged.
    pub fn reached(&self) -> bool {
        self.0.get().is_some_and(|target| target.bytes == 0 || target.at.get().is_some())
    }

    /// Timestamp from the adapter, independent of application scheduling.
    pub fn reached_at(&self) -> Option<Instant> {
        self.0.get()?.at.get().copied()
    }
}

pub(crate) type FirstByteCheck = (AckThreshold, tokio::sync::oneshot::Sender<bool>);

#[derive(Debug)]
struct Passive {
    threshold: AckThreshold,
    first_byte: Option<FirstByteCheck>,
    acknowledged: tokio::sync::watch::Sender<u64>,
    remaining: usize,
}

impl ConnectionState {
    fn new(host_port: u16, peer_port: u16, peer_ip: IpAddr) -> Self {
        let now = Instant::now();
        let seq = rand::random();
        Self {
            passive: None,
            seq,
            sent_end: seq,
            ack: 0,
            host_port,
            peer_port,
            read_buffer: Vec::new(),
            write_buffer: VecDeque::new(),
            status: ConnectionStatus::WaitingForSyn,
            unacked: VecDeque::new(),
            bytes_in_flight: 0,
            peer_window: 0,
            peer_wscale: None,
            advertised_peer_mss: None,
            // RFC 9293 §3.7.1 defaults if the SYN-ACK omits a usable MSS.
            peer_mss: baseline_mss(peer_ip),
            bytes_sent: 0,
            bytes_acked: 0,
            retransmits: 0,
            partial_acks: 0,
            ptb_count: 0,
            last_ptb_mtu: None,
            blackhole_fallback: false,
            final_snapshot: None,
            syn_started_at: now,
            syn_last_sent: now,
        }
    }

    /// A retransmission can rewind the cursor and leave previously sent bytes queued again.
    /// When the probe is fully acknowledged, the cursor is the first of those outstanding bytes.
    fn has_outstanding_sequence(&self, seq: u32) -> bool {
        let oldest = self.unacked.front().map_or(self.seq, |seg| seg.seq);
        seq_lte(oldest, seq) && seq_lt(seq, self.sent_end)
    }

    fn snapshot(&self, tunnel_mss: usize, other_proto_packets: u32) -> TcpDiagnosticSnapshot {
        let head = self.unacked.front();
        TcpDiagnosticSnapshot {
            tunnel_mss,
            advertised_peer_mss: self.advertised_peer_mss,
            peer_mss: self.peer_mss,
            effective_mss: tunnel_mss.min(self.peer_mss),
            peer_window: self.peer_window,
            peer_wscale: self.peer_wscale,
            bytes_sent: self.bytes_sent,
            bytes_acked: self.bytes_acked,
            bytes_in_flight: self.bytes_in_flight,
            write_buffered: self.write_buffer.len(),
            head_segment_len: head.map_or(0, |seg| seg.data.len()),
            head_retries: head.map_or(0, |seg| seg.retries),
            retransmits: self.retransmits,
            partial_acks: self.partial_acks,
            ptb_count: self.ptb_count,
            last_ptb_mtu: self.last_ptb_mtu,
            blackhole_fallback: self.blackhole_fallback,
            other_proto_packets,
        }
    }
}

/// Shrink the head unacked segment to at most `new_mss` bytes and return all
/// remaining in-flight bytes back to the front of `write_buffer` so they will
/// be re-segmented under the smaller MSS once the head probe is acknowledged.
fn resegment_unacked(state: &mut ConnectionState, new_mss: usize) -> Option<(u32, Arc<[u8]>)> {
    if new_mss == 0 || !state.unacked.iter().any(|seg| seg.data.len() > new_mss) {
        return None;
    }
    let first = state.unacked.pop_front()?;
    let head_len = first.data.len().min(new_mss);
    let mut requeued = Vec::with_capacity(state.bytes_in_flight.saturating_sub(head_len));
    if head_len < first.data.len() {
        requeued.extend_from_slice(&first.data[head_len..]);
    }
    while let Some(seg) = state.unacked.pop_front() {
        requeued.extend_from_slice(&seg.data);
    }
    for byte in requeued.into_iter().rev() {
        state.write_buffer.push_front(byte);
    }
    let head_data: Arc<[u8]> = if head_len == first.data.len() {
        first.data
    } else {
        Arc::from(&first.data[..head_len])
    };
    let head_seq = first.seq;
    state.seq = head_seq.wrapping_add(head_len as u32);
    state.bytes_in_flight = head_len;
    state.unacked.push_front(UnackedSegment {
        seq: head_seq,
        data: head_data.clone(),
        sent_at: first.sent_at,
        retries: first.retries,
    });
    Some((head_seq, head_data))
}

// ---------------------------------------------------------------------------
// Sequence number helpers (wrapping arithmetic)
// ---------------------------------------------------------------------------

/// Returns true if `a < b` in TCP sequence-number space.
#[inline]
fn seq_lt(a: u32, b: u32) -> bool {
    (b.wrapping_sub(a) as i32) > 0
}

/// Returns true if `a <= b` in TCP sequence-number space.
#[inline]
fn seq_lte(a: u32, b: u32) -> bool {
    (b.wrapping_sub(a) as i32) >= 0
}

// ---------------------------------------------------------------------------
// Adapter
// ---------------------------------------------------------------------------

/// A userspace TCP stack backed by an arbitrary [`crate::ReadWrite`] transport.
///
/// `Adapter` drives the TCP state machine: it sends and receives raw IPv4/IPv6
/// packets over `peer`, maintains per-connection state, and implements
/// stop-and-wait retransmission.
///
/// # Lifecycle
///
/// 1. Construct with [`Adapter::new`], supplying the framed transport and the
///    local/remote IP addresses.
/// 2. Open connections with [`crate::stream::AdapterStream::connect`] **or** call
///    [`Adapter::to_async_handle`] to get a thread-safe [`crate::handle::AdapterHandle`].
/// 3. Optionally enable PCAP logging with [`Adapter::pcap`].
///
/// See the [crate-level documentation](crate) for a full comparison of both
/// usage patterns.
/// Default MSS: IPv6 min MTU (1280) minus headers.
const DEFAULT_MSS: usize = 1280 - 40 - 20;

#[derive(Debug)]
pub struct Adapter {
    peer: Box<dyn ReadWrite>,
    host_ip: IpAddr,
    peer_ip: IpAddr,
    states: HashMap<u16, ConnectionState>,
    dropped: Vec<u16>,
    read_buf: [u8; 65536],
    bytes_in_buf: usize,
    pcap: Option<PcapLog>,
    /// Maximum Segment Size for TCP data (payload only, no headers).
    mss: usize,
    advertised_mss: Option<u16>,
    send_window: usize,
    udp_sockets: HashMap<u16, VecDeque<UdpDatagram>>,
    /// IP packets waiting to be written to `peer`, oldest first. Writes go
    /// through here because the adapter's futures are raced in `select!`s and
    /// may be dropped at any await: a cancelled `write_all` would leave a
    /// partial IP packet on the transport and desync the peer's framing.
    outbox: VecDeque<Vec<u8>>,
    /// How much of `outbox.front()` has already been written.
    outbox_offset: usize,
    diagnostic_hook: Option<DiagnosticHook>,
    diagnostics: Arc<Mutex<TunnelDiagnosticState>>,
    other_proto_packets: u32,
}

impl Adapter {
    pub fn new(peer: Box<dyn ReadWrite>, host_ip: IpAddr, peer_ip: IpAddr) -> Self {
        Self {
            peer,
            host_ip,
            peer_ip,
            states: HashMap::new(),
            dropped: Vec::new(),
            read_buf: [0u8; 65536],
            bytes_in_buf: 0,
            pcap: None,
            mss: DEFAULT_MSS,
            advertised_mss: None,
            send_window: DEFAULT_SEND_WINDOW,
            udp_sockets: HashMap::new(),
            outbox: VecDeque::new(),
            outbox_offset: 0,
            diagnostic_hook: None,
            diagnostics: Arc::new(Mutex::new(TunnelDiagnosticState::default())),
            other_proto_packets: 0,
        }
    }

    /// Set the tunnel's outbound Maximum Segment Size (MSS). Each connection also
    /// respects the receive MSS in the peer's SYN-ACK.
    ///
    /// This should be `MTU - 40 (IPv6 header) - 20 (TCP header)` for the
    /// tunnel you are using. Defaults to 1220 (based on IPv6 min MTU 1280).
    pub fn set_mss(&mut self, mss: usize) -> &mut Self {
        self.mss = mss;
        self
    }

    /// CopiaGo patch: the MSS to advertise in SYNs, so the peer may send segments
    /// larger than the IPv6 default of 1220 bytes. `None`, the default, sends no
    /// MSS option, as upstream does.
    pub fn set_advertised_mss(&mut self, mss: Option<u16>) -> &mut Self {
        self.advertised_mss = mss;
        self
    }

    /// CopiaGo patch: register a callback for notable TCP recovery and failure events
    /// (ICMPv6 Packet Too Big, MTU black-hole fallback, retransmission timeout, RST).
    pub fn set_diagnostic_hook(
        &mut self,
        hook: impl Fn(TcpDiagnosticEvent) + Send + Sync + 'static,
    ) -> &mut Self {
        self.diagnostic_hook = Some(DiagnosticHook(Arc::new(hook)));
        self
    }

    pub(crate) fn shared_diagnostics(&self) -> Arc<Mutex<TunnelDiagnosticState>> {
        Arc::clone(&self.diagnostics)
    }

    fn emit_diagnostic(&self, event: TcpDiagnosticEvent) {
        if let Some(hook) = &self.diagnostic_hook {
            (hook.0)(event);
        }
    }

    /// Returns a snapshot of the connection most likely to explain an active stall,
    /// or the last terminal error / closed connection on this tunnel.
    pub fn snapshot(&self) -> Option<TcpDiagnosticSnapshot> {
        if let Some(stalled) = self
            .states
            .values()
            .filter(|s| s.bytes_in_flight > 0 || !s.write_buffer.is_empty())
            .max_by_key(|s| {
                (
                    s.bytes_in_flight + s.write_buffer.len(),
                    s.retransmits,
                    s.bytes_sent,
                )
            })
        {
            return Some(stalled.snapshot(self.mss, self.other_proto_packets));
        }
        if let Ok(guard) = self.diagnostics.lock()
            && let Some(error_snap) = guard.last_error_snapshot
        {
            return Some(error_snap);
        }
        if let Some(active) = self
            .states
            .values()
            .max_by_key(|s| (s.retransmits, s.bytes_sent))
        {
            return Some(active.snapshot(self.mss, self.other_proto_packets));
        }
        self.diagnostics
            .lock()
            .ok()
            .and_then(|guard| guard.last_closed_snapshot)
    }

    pub fn set_send_window(&mut self, window: usize) -> &mut Self {
        self.send_window = window;
        self
    }

    /// The local (host) IP address of this tunnel endpoint.
    pub fn host_ip(&self) -> IpAddr {
        self.host_ip
    }

    /// The remote (peer/device) IP address of this tunnel endpoint.
    pub fn peer_ip(&self) -> IpAddr {
        self.peer_ip
    }

    /// Wraps this adapter in a thread-safe handle.
    pub fn to_async_handle(self) -> crate::handle::AdapterHandle {
        crate::handle::AdapterHandle::new(self)
    }

    // -----------------------------------------------------------------------
    // Public API
    // -----------------------------------------------------------------------

    fn allocate_host_port(&self) -> u16 {
        loop {
            let p: u16 = rand::random();
            if p != 0 && !self.states.contains_key(&p) {
                return p;
            }
        }
    }

    pub(crate) async fn start_connect(&mut self, port: u16) -> Result<u16, std::io::Error> {
        let host_port = self.allocate_host_port();
        self.states.insert(
            host_port,
            ConnectionState::new(host_port, port, self.peer_ip),
        );
        if let Err(e) = self.send_syn(host_port).await {
            self.states.remove(&host_port);
            return Err(e);
        }
        Ok(host_port)
    }

    pub(crate) fn listen_once(
        &mut self,
        requested: Option<u16>,
        acknowledged: tokio::sync::watch::Sender<u64>,
        threshold: AckThreshold,
        first_byte: Option<FirstByteCheck>,
    ) -> std::io::Result<u16> {
        let port = match requested {
            Some(p) if p < 49152 => return Err(ErrorKind::InvalidInput.into()),
            Some(p) if self.states.contains_key(&p) => return Err(ErrorKind::AddrInUse.into()),
            Some(p) => p,
            // Keep delayed receipt requests away from fresh one-shot downloads.
            // Use a bounded walk rather than spin if a pool is exhausted.
            None => {
                let base: u16 = if first_byte.is_some() { 57344 } else { 49152 };
                let offset = rand::random::<u16>() % 8192;
                (0..8192u16)
                    .map(|i| base + ((offset + i) % 8192))
                    .find(|p| !self.states.contains_key(p))
                    .ok_or(ErrorKind::AddrNotAvailable)?
            }
        };
        let mut state = ConnectionState::new(port, 0, self.peer_ip);
        state.status = ConnectionStatus::Listening;
        state.passive = Some(Passive { acknowledged, threshold, first_byte, remaining: 16 * 1024 });
        self.states.insert(port, state);
        Ok(port)
    }

    pub(crate) fn track_close(
        &mut self,
        port: u16,
        receipt: tokio::sync::oneshot::Sender<TcpDiagnosticSnapshot>,
    ) {
        if let Some(state) = self.states.get_mut(&port) {
            state.final_snapshot = Some(receipt);
        }
    }

    pub(crate) fn discard(&mut self, host_port: u16) {
        self.states.remove(&host_port);
    }

    pub(crate) async fn connect(&mut self, port: u16) -> Result<u16, std::io::Error> {
        let host_port = self.start_connect(port).await?;

        // Wait for SYN-ACK, retransmitting the SYN on timeout.
        let start = Instant::now();
        let mut last_syn = Instant::now();
        loop {
            if let Err(e) = self.process_tcp_packet().await {
                self.states.remove(&host_port);
                return Err(e);
            }

            if let Some(s) = self.states.get(&host_port) {
                match s.status {
                    ConnectionStatus::Connected => break,
                    ConnectionStatus::Listening => unreachable!("active open"),
                    ConnectionStatus::Error(e) => {
                        self.states.remove(&host_port);
                        return Err(std::io::Error::new(e, "failed to connect"));
                    }
                    ConnectionStatus::WaitingForSyn => {
                        if start.elapsed() > std::time::Duration::from_secs(10) {
                            self.states.remove(&host_port);
                            return Err(std::io::Error::new(ErrorKind::TimedOut, "SYN timed out"));
                        }
                        // Retransmit SYN every INITIAL_RTO_MS * 2^retry ms.
                        if last_syn.elapsed() >= std::time::Duration::from_millis(INITIAL_RTO_MS) {
                            debug!("retransmitting SYN for port {host_port}");
                            if let Err(e) = self.send_syn(host_port).await {
                                self.states.remove(&host_port);
                                return Err(e);
                            }
                            last_syn = Instant::now();
                        }
                    }
                }
            }
        }

        Ok(host_port)
    }

    #[cfg(feature = "pcap")]
    pub async fn pcap(&mut self, path: impl AsRef<Path>) -> Result<(), std::io::Error> {
        let mut file = tokio::fs::File::create(path).await?;
        file.write_all(&0xa1b2c3d4_u32.to_le_bytes()).await?;
        file.write_all(&2_u16.to_le_bytes()).await?;
        file.write_all(&4_u16.to_le_bytes()).await?;
        file.write_all(&0_i32.to_le_bytes()).await?;
        file.write_all(&0_u32.to_le_bytes()).await?;
        file.write_all(&(u16::MAX as u32).to_le_bytes()).await?;
        file.write_all(&101_u32.to_le_bytes()).await?;
        self.pcap = Some(std::sync::Arc::new(tokio::sync::Mutex::new(file)));
        Ok(())
    }

    pub(crate) async fn close(&mut self, host_port: u16) -> Result<(), std::io::Error> {
        if let Some(mut state) = self.states.remove(&host_port) {
            let snapshot = state.snapshot(self.mss, self.other_proto_packets);
            if let Some(receipt) = state.final_snapshot.take() {
                let _ = receipt.send(snapshot);
            }
            if !matches!(
                state.status,
                ConnectionStatus::Error(ErrorKind::TimedOut | ErrorKind::ConnectionReset)
            ) && let Ok(mut guard) = self.diagnostics.lock()
            {
                guard.last_closed_snapshot = Some(snapshot);
            }
            let tcp = TcpPacket::create(
                self.host_ip,
                self.peer_ip,
                state.host_port,
                state.peer_port,
                state.seq,
                state.ack,
                TcpFlags {
                    fin: true,
                    ack: true,
                    ..Default::default()
                },
                ADVERTISED_WINDOW,
                &[],
                &[],
            );
            let ip = self.ip_wrap(&tcp);
            self.log_packet(&ip)?;
            self.send_packet(ip).await?;
            Ok(())
        } else {
            Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "not connected",
            ))
        }
    }

    pub(crate) fn connection_drop(&mut self, host_port: u16) {
        self.dropped.push(host_port);
    }

    pub(crate) fn queue_send(
        &mut self,
        payload: &[u8],
        host_port: u16,
    ) -> Result<(), std::io::Error> {
        match self.states.get_mut(&host_port) {
            Some(s) => {
                s.write_buffer.extend(payload.iter().copied());
                Ok(())
            }
            None => Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "not connected",
            )),
        }
    }

    pub(crate) fn uncache(
        &mut self,
        to_copy: usize,
        host_port: u16,
    ) -> Result<Vec<u8>, std::io::Error> {
        match self.states.get_mut(&host_port) {
            Some(s) => {
                let n = to_copy.min(s.read_buffer.len());
                let out = s.read_buffer[..n].to_vec();
                s.read_buffer.drain(..n);
                Ok(out)
            }
            None => Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "not connected",
            )),
        }
    }

    pub(crate) fn uncache_all(&mut self, host_port: u16) -> Result<Vec<u8>, std::io::Error> {
        match self.states.get_mut(&host_port) {
            Some(s) => {
                let out = std::mem::take(&mut s.read_buffer);
                Ok(out)
            }
            None => Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "not connected",
            )),
        }
    }

    pub(crate) fn cache_read(
        &mut self,
        payload: &[u8],
        host_port: u16,
    ) -> Result<(), std::io::Error> {
        match self.states.get_mut(&host_port) {
            Some(s) => {
                s.read_buffer.extend_from_slice(payload);
                Ok(())
            }
            None => Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "not connected",
            )),
        }
    }

    pub(crate) fn get_status(&self, host_port: u16) -> Result<ConnectionStatus, std::io::Error> {
        match self.states.get(&host_port) {
            Some(s) => Ok(s.status.clone()),
            None => Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "not connected",
            )),
        }
    }

    pub(crate) async fn recv(&mut self, host_port: u16) -> Result<Vec<u8>, std::io::Error> {
        loop {
            if let Some(state) = self.states.get_mut(&host_port) {
                if !state.read_buffer.is_empty() {
                    return Ok(std::mem::take(&mut state.read_buffer));
                }
                if let ConnectionStatus::Error(e) = state.status {
                    return Err(std::io::Error::new(e, "socket io error"));
                }
            } else {
                return Err(std::io::Error::new(
                    ErrorKind::NotConnected,
                    "not connected",
                ));
            }
            self.process_tcp_packet().await?;
        }
    }

    /// Queue an IP packet and write out as much of the outbox as possible.
    async fn send_packet(&mut self, ip: Vec<u8>) -> Result<(), std::io::Error> {
        self.outbox.push_back(ip);
        self.flush_outbox().await
    }

    /// Write queued packets to the transport. Cancel safe: each `write` either
    /// completes and is recorded in `outbox_offset`, or writes nothing.
    async fn flush_outbox(&mut self) -> Result<(), std::io::Error> {
        if self.outbox.is_empty() {
            return Ok(());
        }
        while let Some(packet) = self.outbox.front() {
            let n = self.peer.write(&packet[self.outbox_offset..]).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "transport accepted no bytes",
                ));
            }
            self.outbox_offset += n;
            if self.outbox_offset == packet.len() {
                self.outbox.pop_front();
                self.outbox_offset = 0;
            }
        }
        self.peer.flush().await
    }

    // -----------------------------------------------------------------------
    // Flush / retransmit
    // -----------------------------------------------------------------------

    /// Returns true if any connection has unacked segments in flight, pending write-buffer bytes,
    /// or connections waiting for SYN-ACK.
    #[inline]
    pub(crate) fn has_pending_work(&self) -> bool {
        !self.dropped.is_empty()
            || !self.outbox.is_empty()
            || self.states.values().any(|s| {
                !s.unacked.is_empty()
                    || !s.write_buffer.is_empty()
                    || matches!(s.status, ConnectionStatus::WaitingForSyn | ConnectionStatus::Listening)
            })
    }

    /// Drain pending write-buffer data into outbound segments, up to the
    /// effective send window (`min(send_window, peer_window)`), then check
    /// for timed-out retransmissions.
    pub(crate) async fn write_buffer_flush(&mut self) -> Result<(), std::io::Error> {
        // Finish writing anything a cancelled flush left behind first.
        self.flush_outbox().await?;
        // Drive non-blocking connects (SYN retries and 10s timeout) alongside data.
        self.check_pending_connects().await?;
        // Check retransmissions first so a timed-out connection is marked before
        // we attempt to send new data on it.
        self.check_retransmissions().await?;

        let host_ports: Vec<u16> = self.states.keys().cloned().collect();
        for hp in host_ports {
            // Inner loop: keep peeling off MSS-sized chunks until either the
            // write buffer is empty or the window is full.
            loop {
                let chunk: Arc<[u8]> = {
                    let Some(state) = self.states.get_mut(&hp) else {
                        break;
                    };
                    if state.write_buffer.is_empty() {
                        break;
                    }
                    // Hold new segments while the head segment is in timeout retransmission
                    // (including an MTU black-hole probe) so we do not flood a stalled link.
                    if state.unacked.front().is_some_and(|seg| seg.retries > 0) {
                        break;
                    }
                    let cap = self.send_window.min(state.peer_window as usize);
                    if state.bytes_in_flight >= cap {
                        break;
                    }
                    let remaining = cap - state.bytes_in_flight;
                    let mss = self.mss.min(state.peer_mss);
                    let n = state.write_buffer.len().min(mss).min(remaining);
                    if n == 0 {
                        break;
                    }
                    // CopiaGo patch: drain before calling `psh`, because `psh`
                    // advances `seq` and queues the segment into `outbox` before
                    // its `await`. A cancelled flush must not leave these bytes
                    // in `write_buffer` to be sent again under a newer `seq`.
                    let v: Vec<u8> = state.write_buffer.drain(..n).collect();
                    Arc::from(v)
                };

                if self.psh(chunk, hp).await.is_err() {
                    break;
                }
            }
        }

        // Reap connections that were dropped while we had the lock.
        let dropped: Vec<u16> = self.dropped.drain(..).collect();
        for hp in dropped {
            if self.states.contains_key(&hp) {
                self.close(hp).await.ok();
            }
        }

        Ok(())
    }

    async fn check_pending_connects(&mut self) -> Result<(), std::io::Error> {
        let host_ports: Vec<u16> = self.states.keys().copied().collect();
        for hp in host_ports {
            enum SynAction {
                Timeout,
                Retransmit,
                None,
            }
            let action = match self.states.get(&hp) {
                Some(state) if matches!(state.status, ConnectionStatus::WaitingForSyn) => {
                    if state.syn_started_at.elapsed() > std::time::Duration::from_secs(10) {
                        SynAction::Timeout
                    } else if state.syn_last_sent.elapsed()
                        >= std::time::Duration::from_millis(INITIAL_RTO_MS)
                    {
                        SynAction::Retransmit
                    } else {
                        SynAction::None
                    }
                }
                _ => SynAction::None,
            };
            match action {
                SynAction::Timeout => {
                    if let Some(state) = self.states.get_mut(&hp) {
                        state.status = ConnectionStatus::Error(ErrorKind::TimedOut);
                    }
                }
                SynAction::Retransmit => {
                    if let Some(state) = self.states.get_mut(&hp) {
                        state.syn_last_sent = Instant::now();
                    }
                    debug!("retransmitting SYN for port {hp}");
                    self.send_syn(hp).await?;
                }
                SynAction::None => {}
            }
        }
        Ok(())
    }

    /// Check every connection for timed-out unacked segments. Retransmit the
    /// oldest in-flight segment with exponential back-off; kill the connection
    /// after MAX_RETRIES. Head-only retransmit suffices because TCP's
    /// cumulative ACK semantics cause the peer to ACK everything they have
    /// once the missing piece arrives.
    async fn check_retransmissions(&mut self) -> Result<(), std::io::Error> {
        let host_ports: Vec<u16> = self.states.keys().cloned().collect();

        for hp in host_ports {
            // Decide what to do before borrowing mutably.
            enum Action {
                Kill,
                Retransmit,
                None,
            }

            let action = match self.states.get(&hp) {
                Some(state) => match state.unacked.front() {
                    Some(seg) if seg.is_timed_out() => {
                        if seg.retries >= MAX_RETRIES {
                            Action::Kill
                        } else {
                            Action::Retransmit
                        }
                    }
                    _ => Action::None,
                },
                None => Action::None,
            };

            match action {
                Action::Kill => {
                    warn!("hp={hp} timed out after {MAX_RETRIES} retransmissions; closing");
                    let snapshot = self
                        .states
                        .get(&hp)
                        .map(|state| state.snapshot(self.mss, self.other_proto_packets));
                    if let Some(state) = self.states.get_mut(&hp) {
                        if let (Some(receipt), Some(snapshot)) =
                            (state.final_snapshot.take(), snapshot)
                        {
                            let _ = receipt.send(snapshot);
                        }
                        state.status = ConnectionStatus::Error(ErrorKind::TimedOut);
                        // Nothing will be sent on this connection again. Leaving the
                        // segments queued would kill it again on every check and keep
                        // reporting pending work forever.
                        state.unacked.clear();
                        state.bytes_in_flight = 0;
                        state.write_buffer.clear();
                    }
                    if let Some(snapshot) = snapshot {
                        if let Ok(mut guard) = self.diagnostics.lock() {
                            guard.last_error_snapshot = Some(snapshot);
                        }
                        self.emit_diagnostic(TcpDiagnosticEvent::RetransmitTimeout(snapshot));
                    }
                }
                Action::Retransmit => {
                    let base_mss = baseline_mss(self.peer_ip);
                    let mut fallback_event = None;
                    let (seq, data) = if let Some(state) = self.states.get_mut(&hp) {
                        // Silent MTU black-hole recovery: if an oversized segment times out
                        // twice in a row with no ACK progress, clamp to the RFC baseline MSS
                        // and re-segment the unacked queue so a small probe goes out next.
                        let trigger_fallback = state
                            .unacked
                            .front()
                            .is_some_and(|seg| seg.retries >= 1 && seg.data.len() > base_mss);
                        if trigger_fallback {
                            let old_mss = self.mss.min(state.peer_mss);
                            let head_segment_len =
                                state.unacked.front().map_or(0, |seg| seg.data.len());
                            state.peer_mss = state.peer_mss.min(base_mss);
                            state.blackhole_fallback = true;
                            let new_mss = self.mss.min(state.peer_mss);
                            resegment_unacked(state, new_mss);
                            fallback_event = Some(TcpDiagnosticEvent::MssBlackholeFallback {
                                old_mss,
                                new_mss,
                                head_segment_len,
                                bytes_in_flight: state.bytes_in_flight,
                                write_buffered: state.write_buffer.len(),
                            });
                        }
                        let Some(seg) = state.unacked.front_mut() else {
                            continue;
                        };
                        // Bump retry counter before the await so it's visible even if we're cancelled.
                        seg.retries += 1;
                        seg.sent_at = Instant::now();
                        state.retransmits = state.retransmits.saturating_add(1);
                        (seg.seq, seg.data.clone())
                    } else {
                        continue;
                    };

                    debug!("retransmitting {} bytes for hp={hp}", data.len());
                    if let Some(event) = fallback_event {
                        self.emit_diagnostic(event);
                    }
                    self.send_retransmit(hp, seq, &data).await?;
                }
                Action::None => {}
            }
        }

        Ok(())
    }

    async fn send_retransmit(
        &mut self,
        hp: u16,
        seq: u32,
        data: &[u8],
    ) -> Result<(), std::io::Error> {
        let ip = {
            let Some(state) = self.states.get(&hp) else {
                return Ok(());
            };
            let tcp = TcpPacket::create(
                self.host_ip,
                self.peer_ip,
                state.host_port,
                state.peer_port,
                seq,
                state.ack,
                TcpFlags {
                    psh: true,
                    ack: true,
                    ..Default::default()
                },
                ADVERTISED_WINDOW,
                &[],
                data,
            );
            self.ip_wrap(&tcp)
        };
        self.log_packet(&ip)?;
        self.send_packet(ip).await
    }

    // -----------------------------------------------------------------------
    // Packet processing
    // -----------------------------------------------------------------------

    pub(crate) async fn process_tcp_packet(&mut self) -> Result<(), std::io::Error> {
        tokio::select! {
            ip_packet = self.read_ip_packet() => {
                let ReceivedIp { source, destination, protocol, payload } = ip_packet?;
                match protocol {
                    p if p == ProtocolNumber::Tcp as u8 => {
                        if (source != self.peer_ip || destination != self.host_ip)
                            && payload.len() >= 4
                            && self.states.get(&u16::from_be_bytes([payload[2], payload[3]]))
                                .is_some_and(|s| s.passive.is_some())
                        {
                            return Ok(());
                        }
                        self.process_tcp_packet_from_payload(&payload).await
                    }
                    p if p == ProtocolNumber::Udp as u8 => {
                        self.process_udp_packet(&payload);
                        Ok(())
                    }
                    p if p == ProtocolNumber::Icmpv6 as u8 => {
                        self.process_icmpv6_packet(source, destination, &payload).await
                    }
                    _ => {
                        self.other_proto_packets = self.other_proto_packets.saturating_add(1);
                        Ok(())
                    }
                }
            }
            // Short timeout so retransmissions fire in the AdapterStream case
            // (the AdapterHandle has a 1ms tick that calls write_buffer_flush directly).
            _ = crate::time::sleep(std::time::Duration::from_millis(500)) => {
                self.check_retransmissions().await
            }
        }
    }

    /// Handle inbound ICMPv6 Packet Too Big (RFC 4443 §3.2) by shrinking the affected
    /// connection's MSS, re-segmenting oversized in-flight data, and retransmitting the head.
    async fn process_icmpv6_packet(
        &mut self,
        source: IpAddr,
        destination: IpAddr,
        payload: &[u8],
    ) -> Result<(), std::io::Error> {
        let (IpAddr::V6(host_ip), IpAddr::V6(peer_ip), IpAddr::V6(sender)) =
            (self.host_ip, self.peer_ip, source)
        else {
            self.other_proto_packets = self.other_proto_packets.saturating_add(1);
            return Ok(());
        };
        if destination != self.host_ip {
            return Ok(());
        }
        let Some(ptb) =
            crate::packets::parse_icmpv6_packet_too_big(host_ip, peer_ip, sender, payload)
        else {
            self.other_proto_packets = self.other_proto_packets.saturating_add(1);
            return Ok(());
        };
        let new_mss = usize::try_from(ptb.mtu)
            .unwrap_or(usize::MAX)
            .saturating_sub(60);
        let mut retransmit: Option<(u16, u32, Arc<[u8]>)> = None;
        let mut event = None;
        if let Some(state) = self.states.get_mut(&ptb.host_port)
            && state.peer_port == ptb.peer_port
            && state.status == ConnectionStatus::Connected
            && state.has_outstanding_sequence(ptb.sequence_number)
        {
            state.ptb_count = state.ptb_count.saturating_add(1);
            state.last_ptb_mtu = Some(ptb.mtu);
            let old_mss = self.mss.min(state.peer_mss);
            if new_mss < old_mss {
                state.peer_mss = state.peer_mss.min(new_mss);
                let eff_mss = self.mss.min(state.peer_mss);
                if let Some((seq, data)) = resegment_unacked(state, eff_mss) {
                    if let Some(seg) = state.unacked.front_mut() {
                        seg.sent_at = Instant::now();
                    }
                    state.retransmits = state.retransmits.saturating_add(1);
                    retransmit = Some((ptb.host_port, seq, data));
                }
                event = Some(TcpDiagnosticEvent::PacketTooBig {
                    reported_mtu: ptb.mtu,
                    old_mss,
                    new_mss: eff_mss,
                    bytes_in_flight: state.bytes_in_flight,
                });
            }
        }
        if let Some(event) = event {
            self.emit_diagnostic(event);
        }
        if let Some((hp, seq, data)) = retransmit {
            self.send_retransmit(hp, seq, &data).await?;
        }
        Ok(())
    }

    /// Parse an inbound UDP datagram and queue it if its destination port is
    /// bound
    fn process_udp_packet(&mut self, payload: &[u8]) {
        let udp = match UdpPacket::parse(payload) {
            Ok(u) => u,
            Err(_) => return,
        };
        if let Some(queue) = self.udp_sockets.get_mut(&udp.destination_port) {
            trace!(
                "udp {} bytes -> local port {}",
                udp.payload.len(),
                udp.destination_port
            );
            queue.push_back(UdpDatagram {
                source_port: udp.source_port,
                destination_port: udp.destination_port,
                data: udp.payload,
            });
        }
    }

    /// Bind a local UDP port so inbound datagrams to it are queued
    pub(crate) fn bind_udp(&mut self, port: u16) -> u16 {
        let port = if port == 0 {
            loop {
                let p: u16 = rand::random();
                if p >= 1024 && !self.udp_sockets.contains_key(&p) {
                    break p;
                }
            }
        } else {
            port
        };
        self.udp_sockets.entry(port).or_default();
        port
    }

    pub(crate) fn unbind_udp(&mut self, port: u16) {
        self.udp_sockets.remove(&port);
    }

    /// Send a UDP datagram from `source_port` to the peer's `destination_port`.
    pub(crate) async fn send_udp(
        &mut self,
        source_port: u16,
        destination_port: u16,
        data: &[u8],
    ) -> Result<(), std::io::Error> {
        let udp = UdpPacket::create(
            self.host_ip,
            self.peer_ip,
            source_port,
            destination_port,
            data,
        );
        let ip = self.ip_wrap_proto(&udp, ProtocolNumber::Udp);
        self.log_packet(&ip)?;
        self.send_packet(ip).await
    }

    /// Drain all queued inbound UDP datagrams across every bound port.
    pub(crate) fn udp_drain(&mut self) -> Vec<UdpDatagram> {
        let mut out = Vec::new();
        for queue in self.udp_sockets.values_mut() {
            out.extend(queue.drain(..));
        }
        out
    }

    pub(crate) async fn process_tcp_packet_from_payload(
        &mut self,
        payload: &[u8],
    ) -> Result<(), std::io::Error> {
        self.process_tcp_segment(TcpPacket::parse(payload)?).await
    }

    /// Validate a reset in the current connection state before its ACK or window can
    /// affect outstanding data or the diagnostic snapshot (RFC 9293 §3.10.7).
    async fn process_reset(&mut self, res: &TcpPacket) -> Result<(), std::io::Error> {
        let hp = res.destination_port;
        let Some(state) = self.states.get_mut(&hp) else {
            return Ok(());
        };
        if res.source_port != state.peer_port {
            return Ok(());
        }
        match state.status {
            ConnectionStatus::Listening if state.peer_port == 0 || !res.flags.ack
                || res.acknowledgment_number != state.seq.wrapping_add(1) => return Ok(()),
            ConnectionStatus::Listening if state.passive.is_some() => {
                // Abandon only the half-open handshake. Preserve the reservation
                // and any first-byte check until the original task expires.
                state.peer_port = 0;
                state.seq = rand::random();
                state.sent_end = state.seq;
                state.ack = 0;
                return Ok(());
            }
            ConnectionStatus::Listening => {}
            ConnectionStatus::WaitingForSyn => {
                // We never send data in the SYN, so there is exactly one acceptable ACK.
                if !res.flags.ack || res.acknowledgment_number != state.seq.wrapping_add(1) {
                    return Ok(());
                }
            }
            ConnectionStatus::Connected if res.sequence_number != state.ack => {
                // Compare the unsigned distance to our advertised window, including at wraparound.
                // The peer's scale applies to its own windows. Its presence enables OUR_WSCALE locally.
                let shift = if state.peer_wscale.is_some() {
                    OUR_WSCALE
                } else {
                    0
                };
                let window = u32::from(ADVERTISED_WINDOW) << shift;
                if res.sequence_number.wrapping_sub(state.ack) < window {
                    return self.ack(hp).await;
                }
                return Ok(());
            }
            ConnectionStatus::Connected => {}
            ConnectionStatus::Error(_) => return Ok(()),
        }

        warn!("RST on hp={hp}");
        let snapshot = state.snapshot(self.mss, self.other_proto_packets);
        state.status = ConnectionStatus::Error(ErrorKind::ConnectionReset);
        if let Some(receipt) = state.final_snapshot.take() {
            let _ = receipt.send(snapshot);
        }
        if let Ok(mut guard) = self.diagnostics.lock() {
            guard.last_error_snapshot = Some(snapshot);
        }
        self.emit_diagnostic(TcpDiagnosticEvent::Reset(snapshot));
        Ok(())
    }

    async fn process_tcp_segment(&mut self, res: TcpPacket) -> Result<(), std::io::Error> {
        if res.flags.rst {
            return self.process_reset(&res).await;
        }
        let mut ack_me = None;
        let mut handshake_diag = None;

        if let Some(state) = self.states.get_mut(&res.destination_port) {
            // Only the tunnel peer may initiate a connection to an explicitly
            // reserved port. Retransmitted SYNs use the same sequence number.
            if state.passive.is_some() {
                if res.source_port == 0 { return Ok(()); }
                let other_port = state.peer_port != 0 && state.peer_port != res.source_port;
                if state.status == ConnectionStatus::Listening {
                    if res.flags.syn && !res.flags.ack && !res.flags.fin {
                        let next = res.sequence_number.wrapping_add(1);
                        if state.peer_port != 0 && (other_port || state.ack != next) {
                            // A passive SYN may have been abandoned before the last
                            // handshake ACK. Allow a fresh attempt from the same tunnel
                            // peer, never replacing a stream that has completed setup.
                            state.seq = rand::random();
                        }
                        state.peer_port = res.source_port;
                        state.ack = next;
                        state.peer_wscale = crate::packets::parse_window_scale(&res.options);
                        state.advertised_peer_mss = crate::packets::parse_mss(&res.options);
                        state.peer_mss = usize::from(state.advertised_peer_mss.unwrap_or(1220)).max(1);
                        let mut opts = crate::packets::mss_option(self.mss.min(u16::MAX as usize) as u16).to_vec();
                        if state.peer_wscale.is_some() {
                            opts.extend_from_slice(&crate::packets::window_scale_option(OUR_WSCALE));
                        }
                        let tcp = TcpPacket::create(
                            self.host_ip, self.peer_ip, state.host_port, state.peer_port, state.seq,
                            state.ack, TcpFlags {syn:true, ack:true, ..Default::default()},
                            ADVERTISED_WINDOW, &opts, &[],
                        );
                        return self.send_packet(self.ip_wrap(&tcp)).await;
                    }
                    if other_port || state.peer_port == 0 || !res.flags.ack || res.flags.syn
                        || res.sequence_number != state.ack
                        || res.acknowledgment_number != state.seq.wrapping_add(1) {
                        return Ok(());
                    }
                    state.seq = state.seq.wrapping_add(1);
                    state.sent_end = state.seq;
                    state.status = ConnectionStatus::Connected;
                } else if other_port {
                    return Ok(());
                }
            }
            // ------------------------------------------------------------------
            // ACK processing: advance the unacked window.
            // The peer's acknowledgment_number is the next seq they expect from us,
            // so any segment with (seg.seq + seg.len) <= ack_num has been received.
            // ------------------------------------------------------------------
            if res.flags.ack && state.status == ConnectionStatus::Connected {
                let ack_num = res.acknowledgment_number;
                // Validate before changing queues or accepting the advertised window. A
                // delayed ACK may pass the rewound cursor, but never the original send end.
                if seq_lt(state.sent_end, ack_num) {
                    return self.ack(res.destination_port).await;
                }
                let mut made_progress = false;
                while let Some(seg) = state.unacked.front() {
                    let seg_end = seg.seq.wrapping_add(seg.data.len() as u32);
                    if seq_lte(seg_end, ack_num) {
                        let popped = state.unacked.pop_front().unwrap();
                        let len = popped.data.len();
                        state.bytes_in_flight = state.bytes_in_flight.saturating_sub(len);
                        state.bytes_acked = state.bytes_acked.saturating_add(len as u64);
                        made_progress = true;
                    } else if seq_lt(seg.seq, ack_num) {
                        // Partial ACK: trim the acknowledged prefix so the segment does not
                        // stall and time out while forward progress is still being made.
                        let acked = ack_num.wrapping_sub(seg.seq) as usize;
                        if acked < seg.data.len() {
                            let seg = state.unacked.front_mut().unwrap();
                            seg.seq = ack_num;
                            seg.data = Arc::from(&seg.data[acked..]);
                            seg.sent_at = Instant::now();
                            seg.retries = 0;
                            state.bytes_in_flight = state.bytes_in_flight.saturating_sub(acked);
                            state.bytes_acked = state.bytes_acked.saturating_add(acked as u64);
                            state.partial_acks = state.partial_acks.saturating_add(1);
                            made_progress = true;
                        }
                        break;
                    } else {
                        break;
                    }
                }
                // After re-segmentation rewinds `state.seq`, a peer that already buffered
                // later bytes can send a cumulative ACK beyond `state.seq`.
                if state.unacked.is_empty() && seq_lt(state.seq, ack_num) {
                    let advance = ack_num.wrapping_sub(state.seq) as usize;
                    if advance <= state.write_buffer.len() {
                        state.write_buffer.drain(..advance);
                        state.seq = ack_num;
                        state.bytes_acked = state.bytes_acked.saturating_add(advance as u64);
                        made_progress = true;
                    }
                }
                // RFC 6298 §5.3: restart RTO for the remaining head segment whenever new
                // data is acknowledged, avoiding false timeouts across large bursts.
                if made_progress && let Some(passive) = &state.passive {
                    passive.threshold.observe(state.bytes_acked);
                    passive.acknowledged.send_replace(state.bytes_acked);
                }
                if made_progress && let Some(front) = state.unacked.front_mut() {
                    front.sent_at = Instant::now();
                    front.retries = 0;
                }
            }

            // Update peer's advertised receive window
            if !(res.flags.syn) {
                let shift = state.peer_wscale.unwrap_or(0);
                state.peer_window = (res.window_size as u32) << shift;
            }

            match state.status {
                ConnectionStatus::Listening => return Ok(()),
                ConnectionStatus::WaitingForSyn => {
                    // We expect a SYN-ACK.
                    if res.flags.syn && res.flags.ack {
                        // SYN-ACK: peer's SYN consumes one seq number.
                        state.ack = res.sequence_number.wrapping_add(1);
                        // Our SYN consumed one sequence number on our side.
                        state.seq = state.seq.wrapping_add(1);
                        state.sent_end = state.seq;
                        state.status = ConnectionStatus::Connected;
                        state.advertised_peer_mss = crate::packets::parse_mss(&res.options);
                        if let Some(mss) = state.advertised_peer_mss {
                            state.peer_mss = usize::from(mss);
                        }
                        state.peer_wscale = crate::packets::parse_window_scale(&res.options);
                        let shift = state.peer_wscale.unwrap_or(0);
                        state.peer_window = (res.window_size as u32) << shift;
                        handshake_diag = Some(HandshakeDiagnostic {
                            advertised_peer_mss: state.advertised_peer_mss,
                            peer_mss: state.peer_mss,
                            effective_mss: self.mss.min(state.peer_mss),
                            peer_wscale: state.peer_wscale,
                            peer_window: state.peer_window,
                        });
                        ack_me = Some(res.destination_port);
                    }
                    // Anything else while waiting for SYN-ACK is ignored.
                }

                ConnectionStatus::Connected => {
                    // ----------------------------------------------------------
                    // Keep-alive probe: seq == RCV.NXT - 1, no payload.
                    // Just re-ACK without changing state.
                    // ----------------------------------------------------------
                    let is_keepalive = res.payload.is_empty()
                        && !res.flags.fin
                        && res.sequence_number.wrapping_add(1) == state.ack;

                    let seg_end = res.sequence_number.wrapping_add(res.payload.len() as u32);

                    if is_keepalive {
                        debug!("keep-alive on hp={}", res.destination_port);
                        ack_me = Some(res.destination_port);
                    } else if !res.payload.is_empty() {
                        // ------------------------------------------------------
                        // Data segment: enforce in-order delivery.
                        // ------------------------------------------------------
                        if seq_lte(res.sequence_number, state.ack) && seq_lt(state.ack, seg_end) {
                            let skip = state.ack.wrapping_sub(res.sequence_number) as usize;
                            if skip > 0 {
                                debug!(
                                    "overlapping data seq={} expected={} hp={}",
                                    res.sequence_number, state.ack, res.destination_port
                                );
                            }
                            if let Some(passive) = &mut state.passive {
                                let Some(remaining) = passive.remaining.checked_sub(res.payload.len() - skip) else {
                                    state.status = ConnectionStatus::Error(ErrorKind::InvalidData);
                                    return Ok(());
                                };
                                // Sample before delivery: the application might read this
                                // request only after a later ACK has also been processed.
                                if let Some((required, verdict)) = passive.first_byte.take() {
                                    let _ = verdict.send(required.reached());
                                }
                                passive.remaining = remaining;
                            }
                            state.read_buffer.extend(&res.payload[skip..]);
                            state.ack = seg_end;
                        } else if seq_lt(res.sequence_number, state.ack) {
                            // Duplicate (already received): re-ACK, don't buffer.
                            debug!(
                                "duplicate data seq={} expected={} hp={}",
                                res.sequence_number, state.ack, res.destination_port
                            );
                        } else {
                            debug!(
                                "out-of-order seq={} expected={} hp={}",
                                res.sequence_number, state.ack, res.destination_port
                            );
                        }
                        ack_me = Some(res.destination_port);
                    }

                    if res.flags.fin {
                        if seg_end == state.ack {
                            state.ack = state.ack.wrapping_add(1);
                            state.status = ConnectionStatus::Error(ErrorKind::UnexpectedEof);
                        }
                        ack_me = Some(res.destination_port);
                    }
                }

                ConnectionStatus::Error(_) => {
                    // Connection is already dead; ignore everything.
                    trace!(
                        "packet received on errored connection hp={}",
                        res.destination_port
                    );
                }
            }
        }

        if let Some(diag) = handshake_diag
            && let Ok(mut guard) = self.diagnostics.lock()
        {
            guard.last_handshake = Some(diag);
        }

        if let Some(hp) = ack_me {
            self.ack(hp).await?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Low-level send helpers
    // -----------------------------------------------------------------------

    async fn send_syn(&mut self, host_port: u16) -> Result<(), std::io::Error> {
        let Some(state) = self.states.get(&host_port) else {
            return Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "not connected",
            ));
        };
        // CopiaGo patch: optionally advertise an MSS as well as window scaling.
        // Without the MSS option the peer falls back to the protocol default
        // (1220 bytes for IPv6) regardless of the tunnel MTU.
        let mut options = Vec::with_capacity(7);
        if let Some(mss) = self.advertised_mss {
            options.extend_from_slice(&crate::packets::mss_option(mss));
        }
        options.extend_from_slice(&crate::packets::window_scale_option(OUR_WSCALE));
        let wscale = options;
        let tcp = TcpPacket::create(
            self.host_ip,
            self.peer_ip,
            state.host_port,
            state.peer_port,
            state.seq,
            0,
            TcpFlags {
                syn: true,
                ..Default::default()
            },
            ADVERTISED_WINDOW,
            &wscale,
            &[],
        );
        let ip = self.ip_wrap(&tcp);
        self.log_packet(&ip)?;
        self.send_packet(ip).await
    }

    async fn ack(&mut self, host_port: u16) -> Result<(), std::io::Error> {
        let Some(state) = self.states.get(&host_port) else {
            return Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "not connected",
            ));
        };
        let tcp = TcpPacket::create(
            self.host_ip,
            self.peer_ip,
            state.host_port,
            state.peer_port,
            state.sent_end,
            state.ack,
            TcpFlags {
                ack: true,
                ..Default::default()
            },
            ADVERTISED_WINDOW,
            &[],
            &[],
        );
        let ip = self.ip_wrap(&tcp);
        let _ = state;
        self.log_packet(&ip)?;
        self.send_packet(ip).await
    }

    /// Send a PSH segment and record it in the unacked queue.
    async fn psh(&mut self, data: Arc<[u8]>, host_port: u16) -> Result<(), std::io::Error> {
        let Some(state) = self.states.get(&host_port) else {
            return Err(std::io::Error::new(
                ErrorKind::NotConnected,
                "not connected",
            ));
        };
        if let ConnectionStatus::Error(e) = state.status {
            return Err(std::io::Error::new(e, "socket error"));
        }
        trace!("psh {} bytes on hp={host_port}", data.len());
        let seq = state.seq;
        let tcp = TcpPacket::create(
            self.host_ip,
            self.peer_ip,
            state.host_port,
            state.peer_port,
            seq,
            state.ack,
            TcpFlags {
                psh: true,
                ack: true,
                ..Default::default()
            },
            ADVERTISED_WINDOW,
            &[],
            &data,
        );
        let ip = self.ip_wrap(&tcp);
        let _ = state;

        // Record the segment before the await: the packet is queued either way, so
        // a cancelled flush must not leave it to be sent again under a stale seq.
        if let Some(state) = self.states.get_mut(&host_port) {
            let len = data.len();
            state.bytes_in_flight += len;
            state.unacked.push_back(UnackedSegment {
                seq,
                data,
                sent_at: Instant::now(),
                retries: 0,
            });
            state.seq = state.seq.wrapping_add(len as u32);
            if seq_lt(state.sent_end, state.seq) {
                state.bytes_sent += u64::from(state.seq.wrapping_sub(state.sent_end));
                state.sent_end = state.seq;
            }
        }

        self.log_packet(&ip)?;
        self.send_packet(ip).await
    }

    async fn read_ip_packet(&mut self) -> Result<ReceivedIp, std::io::Error> {
        self.write_buffer_flush().await?;
        loop {
            let parsed = match self.host_ip {
                IpAddr::V4(_) => Self::try_parse_v4(&self.read_buf[..self.bytes_in_buf]),
                IpAddr::V6(_) => {
                    match Ipv6Packet::parse(&self.read_buf[..self.bytes_in_buf], &self.pcap) {
                        IpParseError::Ok {
                            packet,
                            bytes_consumed,
                        } => IpParseError::Ok {
                            packet: ReceivedIp {
                                source: packet.source.into(),
                                destination: packet.destination.into(),
                                protocol: packet.next_header,
                                payload: packet.payload,
                            },
                            bytes_consumed,
                        },
                        IpParseError::NotEnough => IpParseError::NotEnough,
                        IpParseError::Invalid => IpParseError::Invalid,
                    }
                }
            };
            match parsed {
                IpParseError::Ok {
                    packet,
                    bytes_consumed,
                } => {
                    if let Some(pcap) = &self.pcap
                        && matches!(self.host_ip, IpAddr::V4(_))
                    {
                        crate::log_packet(pcap, &self.read_buf[..bytes_consumed]);
                    }

                    self.read_buf
                        .copy_within(bytes_consumed..self.bytes_in_buf, 0);
                    self.bytes_in_buf -= bytes_consumed;
                    return Ok(packet);
                }
                IpParseError::NotEnough => {}
                IpParseError::Invalid => {
                    let kind = if matches!(self.host_ip, IpAddr::V4(_)) {
                        "invalid IPv4 packet"
                    } else {
                        "invalid IPv6 packet"
                    };
                    return Err(std::io::Error::new(ErrorKind::InvalidData, kind));
                }
            }
            let n = self
                .peer
                .read(&mut self.read_buf[self.bytes_in_buf..])
                .await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "transport closed",
                ));
            }
            self.bytes_in_buf += n;
        }
    }

    /// Inspect the buffer for a complete IPv4 packet. Returns `(protocol,
    /// payload)` and the number of bytes consumed.
    fn try_parse_v4(buf: &[u8]) -> IpParseError<ReceivedIp> {
        if buf.len() < 20 {
            return IpParseError::NotEnough;
        }
        if (buf[0] >> 4) != 4 {
            return IpParseError::Invalid;
        }
        let ihl_bytes = ((buf[0] & 0x0F) as usize) * 4;
        let total_length = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        if ihl_bytes < 20 || total_length < ihl_bytes {
            return IpParseError::Invalid;
        }
        if buf.len() < total_length {
            return IpParseError::NotEnough;
        }
        let packet = match Ipv4Packet::parse(&buf[..total_length]) {
            Some(p) => p,
            None => return IpParseError::Invalid,
        };
        IpParseError::Ok {
            packet: ReceivedIp {
                source: packet.source.into(),
                destination: packet.destination.into(),
                protocol: packet.protocol,
                payload: packet.payload,
            },
            bytes_consumed: total_length,
        }
    }

    fn log_packet(&self, packet: &[u8]) -> Result<(), std::io::Error> {
        if let Some(file) = &self.pcap {
            crate::log_packet(file, packet);
        }
        Ok(())
    }

    fn ip_wrap(&self, packet: &[u8]) -> Vec<u8> {
        self.ip_wrap_proto(packet, ProtocolNumber::Tcp)
    }

    fn ip_wrap_proto(&self, packet: &[u8], protocol: ProtocolNumber) -> Vec<u8> {
        match (self.host_ip, self.peer_ip) {
            (IpAddr::V4(src), IpAddr::V4(dst)) => {
                Ipv4Packet::create(src, dst, protocol, 255, packet)
            }
            (IpAddr::V6(src), IpAddr::V6(dst)) => {
                Ipv6Packet::create(src, dst, protocol, 255, packet)
            }
            _ => panic!("host_ip and peer_ip must be the same IP version"),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packets::{IpParseError, ProtocolNumber, TcpFlags, TcpPacket};
    use std::net::{IpAddr, Ipv6Addr};
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use std::time::Duration;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};

    const HOST_IP: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1);
    const PEER_IP: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 2);
    const PEER_PORT: u16 = 80;
    /// Peer's initial sequence number
    const PEER_ISN: u32 = 5000;

    // ------------------------------------------------------------------
    // Test transport
    // ------------------------------------------------------------------

    struct TestTransport(DuplexStream);

    impl std::fmt::Debug for TestTransport {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "TestTransport")
        }
    }

    impl AsyncRead for TestTransport {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for TestTransport {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }
        fn poll_shutdown(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    // ------------------------------------------------------------------
    // Packet helpers
    // ------------------------------------------------------------------

    /// Build a raw TCP segment (not IP-wrapped) from PEER→adapter.
    fn tcp_seg(dst_port: u16, seq: u32, ack_num: u32, flags: TcpFlags, payload: &[u8]) -> Vec<u8> {
        tcp_seg_with_opts(dst_port, seq, ack_num, flags, &[], payload)
    }

    fn tcp_seg_with_opts(
        dst_port: u16,
        seq: u32,
        ack_num: u32,
        flags: TcpFlags,
        options: &[u8],
        payload: &[u8],
    ) -> Vec<u8> {
        TcpPacket::create(
            IpAddr::V6(PEER_IP),
            IpAddr::V6(HOST_IP),
            PEER_PORT,
            dst_port,
            seq,
            ack_num,
            flags,
            u16::MAX - 1,
            options,
            payload,
        )
    }

    /// Build an IPv6-wrapped TCP packet from PEER→adapter (for injection into transport).
    fn peer_ipv6_pkt(
        dst_port: u16,
        seq: u32,
        ack_num: u32,
        flags: TcpFlags,
        payload: &[u8],
    ) -> Vec<u8> {
        let tcp = tcp_seg(dst_port, seq, ack_num, flags, payload);
        crate::packets::Ipv6Packet::create(PEER_IP, HOST_IP, ProtocolNumber::Tcp, 255, &tcp)
    }

    /// Read one complete IPv6 packet the adapter wrote to the transport.
    async fn read_pkt(reader: &mut (impl AsyncRead + Unpin)) -> TcpPacket {
        let mut hdr = [0u8; 40];
        reader.read_exact(&mut hdr).await.unwrap();
        let plen = u16::from_be_bytes([hdr[4], hdr[5]]) as usize;
        let mut rest = vec![0u8; plen];
        reader.read_exact(&mut rest).await.unwrap();
        let mut full = hdr.to_vec();
        full.extend_from_slice(&rest);
        let ip = match crate::packets::Ipv6Packet::parse(&full, &None) {
            IpParseError::Ok { packet, .. } => packet,
            _ => panic!("not a valid IPv6 packet from adapter"),
        };
        TcpPacket::parse(&ip.payload).unwrap()
    }

    // ------------------------------------------------------------------
    // Handshake helper
    // ------------------------------------------------------------------

    /// Drive the adapter's `connect` and the test-peer response concurrently.
    /// Returns the host port the adapter chose.
    async fn handshake(
        adapter: &mut Adapter,
        test_rx: &mut (impl AsyncRead + Unpin),
        test_tx: &mut (impl AsyncWrite + Unpin),
    ) -> u16 {
        let (hp_result, peer_hp) = tokio::join!(adapter.connect(PEER_PORT), async {
            // Read the SYN the adapter sends immediately on connect().
            let syn = read_pkt(test_rx).await;
            assert!(syn.flags.syn, "first packet from adapter should be SYN");
            let hp = syn.source_port;

            // Send SYN-ACK.
            test_tx
                .write_all(&peer_ipv6_pkt(
                    hp,
                    PEER_ISN,
                    syn.sequence_number.wrapping_add(1),
                    TcpFlags {
                        syn: true,
                        ack: true,
                        ..Default::default()
                    },
                    &[],
                ))
                .await
                .unwrap();

            // Consume the ACK the adapter sends to complete the handshake.
            let ack = read_pkt(test_rx).await;
            assert!(
                ack.flags.ack,
                "adapter should send ACK to complete handshake"
            );

            hp
        });
        let hp = hp_result.expect("connect failed");
        assert_eq!(hp, peer_hp);
        hp
    }

    // ------------------------------------------------------------------
    // Tests
    // ------------------------------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn half_open_receipt_does_not_block_a_new_handshake() {
        check_half_open(true).await;
        check_half_open(false).await;
    }

    async fn check_half_open(receipt: bool) {
        let (tx, mut peer) = tokio::io::duplex(1 << 16);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        let (progress_tx, _) = tokio::sync::watch::channel(0);
        let (verdict, mut observed) = tokio::sync::oneshot::channel();
        let required = AckThreshold::default().arm(1).unwrap();
        required.observe(1);
        let port = adapter.listen_once(
            None, progress_tx, AckThreshold::default(), receipt.then_some((required, verdict)),
        ).unwrap();
        let packet = |src, seq, ack, syn, bytes: &[u8]| {
            TcpPacket::create(
                PEER_IP.into(), HOST_IP.into(), src, port, seq, ack,
                TcpFlags { syn, ack: !syn, ..Default::default() },
                u16::MAX - 1, &[], bytes,
            )
        };
        let stale = packet(40001, 1, 0, true, &[]);
        adapter.process_tcp_packet_from_payload(&stale).await.unwrap();
        let old = read_pkt(&mut peer).await;
        assert!(old.flags.syn && old.flags.ack);
        adapter.process_tcp_packet_from_payload(&stale).await.unwrap();
        assert_eq!(read_pkt(&mut peer).await.sequence_number, old.sequence_number);
        let fresh = packet(40002, 11, 0, true, &[]);
        adapter.process_tcp_packet_from_payload(&fresh).await.unwrap();
        let new = tokio::time::timeout(Duration::from_secs(1), read_pkt(&mut peer))
            .await.expect("stale SYN blocked the new receipt");
        assert_eq!(new.destination_port, 40002);
        let old_ack = packet(40001, 2, old.sequence_number.wrapping_add(1), false, b"bad");
        adapter.process_tcp_packet_from_payload(&old_ack).await.unwrap();
        assert_eq!(adapter.get_status(port).unwrap(), ConnectionStatus::Listening);
        // Abandon this incomplete handshake. A reset must not consume the
        // task's receipt port or allow the old final ACK to finish a retry.
        let reset = TcpPacket::create(
            PEER_IP.into(), HOST_IP.into(), 40002, port, 12,
            new.sequence_number.wrapping_add(1),
            TcpFlags { rst: true, ack: true, ..Default::default() },
            0, &[], &[],
        );
        adapter.process_tcp_packet_from_payload(&reset).await.unwrap();
        assert_eq!(adapter.get_status(port).unwrap(), ConnectionStatus::Listening);
        let stale_ack = packet(40002, 12, new.sequence_number.wrapping_add(1), false, b"bad");
        adapter.process_tcp_packet_from_payload(&stale_ack).await.unwrap();
        assert_eq!(adapter.get_status(port).unwrap(), ConnectionStatus::Listening);
        adapter.process_tcp_packet_from_payload(&fresh).await.unwrap();
        let new = read_pkt(&mut peer).await;
        let ack = packet(40002, 12, new.sequence_number.wrapping_add(1), false, b"ok");
        adapter.process_tcp_packet_from_payload(&ack).await.unwrap();
        adapter.process_tcp_packet_from_payload(&stale).await.unwrap();
        assert_eq!(adapter.get_status(port).unwrap(), ConnectionStatus::Connected);
        assert_eq!(adapter.states[&port].peer_port, 40002);
        assert_eq!(adapter.uncache_all(port).unwrap(), b"ok");
        if receipt {
            assert!(observed.try_recv().unwrap());
        }
    }

    /// A large upload must fit both the tunnel and the limit on this specific connection.
    #[tokio::test(start_paused = true)]
    async fn upload_segments_respect_the_peer_and_tunnel_limits() {
        let (tx, mut peer) = tokio::io::duplex(1 << 16);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        adapter.set_mss(15_940).set_advertised_mss(Some(15_940));
        let upload: Vec<u8> = (0..20_000).map(|i| (i % 251) as u8).collect();

        // Keep the streams open together: a limit negotiated on one must not leak to another.
        let mut streams = Vec::new();
        for (options, limit) in [
            (vec![1, 3, 3, 8, 2, 4, 0x05, 0xa0], 1440),
            (vec![], 1220),                   // IPv6 default when MSS is omitted
            (vec![2, 4, 0, 0], 1220),         // zero must not stall the sender
            (vec![2, 4, 0x50, 0x00], 15_940), // tunnel is smaller
        ] {
            let hp = adapter.start_connect(PEER_PORT).await.unwrap();
            let syn = read_pkt(&mut peer).await;
            let seq = syn.sequence_number.wrapping_add(1);
            adapter
                .process_tcp_packet_from_payload(&tcp_seg_with_opts(
                    hp,
                    PEER_ISN,
                    seq,
                    TcpFlags {
                        syn: true,
                        ack: true,
                        ..Default::default()
                    },
                    &options,
                    &[],
                ))
                .await
                .unwrap();
            assert!(read_pkt(&mut peer).await.flags.ack);
            streams.push((hp, seq, limit));
        }
        for (hp, seq, limit) in streams {
            adapter.queue_send(&upload, hp).unwrap();
            adapter.write_buffer_flush().await.unwrap();
            for (index, expected) in upload.chunks(limit).enumerate() {
                let packet = tokio::time::timeout(Duration::from_secs(1), read_pkt(&mut peer))
                    .await
                    .expect("upload stalled before the next segment");
                assert_eq!(packet.source_port, hp);
                assert_eq!(
                    packet.sequence_number,
                    seq.wrapping_add((index * limit) as u32)
                );
                assert_eq!(
                    packet.payload.len(),
                    expected.len(),
                    "segment exceeds negotiated size"
                );
                assert_eq!(packet.payload, expected);
            }
        }
    }

    /// After the RTO elapses without an ACK, the same segment is retransmitted
    /// with the same sequence number.
    #[tokio::test]
    async fn retransmit_fires_after_rto() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(
            Box::new(TestTransport(adapter_end)),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        // Queue and flush data; the adapter sends a PSH segment.
        adapter.queue_send(b"hello", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        let psh1 = read_pkt(&mut test_rx).await;
        assert_eq!(psh1.payload, b"hello");
        let original_seq = psh1.sequence_number;

        // Advance past the initial RTO without ACKing.
        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.write_buffer_flush().await.unwrap();

        // The adapter should retransmit the same segment.
        let psh2 = read_pkt(&mut test_rx).await;
        assert_eq!(
            psh2.payload, b"hello",
            "retransmit payload must match original"
        );
        assert_eq!(
            psh2.sequence_number, original_seq,
            "retransmit must reuse the original sequence number"
        );
    }

    /// Advancing through all retry intervals marks the connection as
    /// `Error(TimedOut)` once MAX_RETRIES is exhausted.
    #[tokio::test]
    async fn connection_killed_after_max_retries() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(
            Box::new(TestTransport(adapter_end)),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        adapter.queue_send(b"data", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        read_pkt(&mut test_rx).await; // initial send

        // Drive through MAX_RETRIES retransmits (each with its doubled RTO),
        // then one more check which should kill the connection.
        for i in 0..=MAX_RETRIES {
            let rto = Duration::from_millis(INITIAL_RTO_MS << i.min(6));
            tokio::time::advance(rto + Duration::from_millis(1)).await;
            adapter.write_buffer_flush().await.unwrap();

            if i < MAX_RETRIES {
                // Drain the retransmit so the duplex buffer doesn't fill up.
                read_pkt(&mut test_rx).await;
            }
            // On the final iteration the connection is killed instead of retransmitting.
        }

        assert_eq!(
            adapter.get_status(hp).unwrap(),
            ConnectionStatus::Error(ErrorKind::TimedOut),
            "connection should be Error(TimedOut) after exhausting retries"
        );
    }

    #[tokio::test]
    async fn ack_clears_unacked_queue() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(
            Box::new(TestTransport(adapter_end)),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );
        adapter.set_send_window(5);

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        adapter.queue_send(b"first", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        let psh1 = read_pkt(&mut test_rx).await;
        assert_eq!(psh1.payload, b"first");

        // Queue second chunk; window is full, must be held.
        adapter.queue_send(b"secnd", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        // Nothing should appear on the wire yet.
        let nothing = tokio::time::timeout(Duration::from_millis(10), read_pkt(&mut test_rx)).await;
        assert!(
            nothing.is_err(),
            "second chunk must not be sent while window is full"
        );

        // ACK the first chunk (ack = psh1.seq + len).
        let peer_ack_num = psh1.sequence_number.wrapping_add(psh1.payload.len() as u32);
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                PEER_ISN + 1,
                peer_ack_num,
                TcpFlags {
                    ack: true,
                    ..Default::default()
                },
                &[],
            ))
            .await
            .unwrap();

        // ACK frees window; second chunk goes out on the next flush.
        adapter.write_buffer_flush().await.unwrap();
        let psh2 = read_pkt(&mut test_rx).await;
        assert_eq!(psh2.payload, b"secnd");
        assert_eq!(
            psh2.sequence_number, peer_ack_num,
            "second segment starts where first left off"
        );
    }

    /// With a window larger than `mss`, multiple segments go out back-to-back
    /// before any ACK is received.
    #[tokio::test]
    async fn sliding_window_sends_multiple_segments() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(
            Box::new(TestTransport(adapter_end)),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );
        adapter.set_mss(10);
        adapter.set_send_window(40); // 4 segments worth.

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        adapter.queue_send(&[b'x'; 35], hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        let mut total = 0;
        for _ in 0..4 {
            let pkt = read_pkt(&mut test_rx).await;
            total += pkt.payload.len();
        }
        assert_eq!(total, 35, "all 35 bytes should be on the wire pre-ACK");
    }

    /// `send_window` caps how much can be in flight; data past the cap waits.
    #[tokio::test]
    async fn send_window_caps_in_flight_bytes() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(
            Box::new(TestTransport(adapter_end)),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );
        adapter.set_mss(10);
        adapter.set_send_window(20);

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;

        adapter.queue_send(&[b'x'; 50], hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        // First 20 bytes go out as two 10-byte segments.
        let p1 = read_pkt(&mut test_rx).await;
        let p2 = read_pkt(&mut test_rx).await;
        assert_eq!(p1.payload.len() + p2.payload.len(), 20);

        // The next 30 bytes are blocked behind the window.
        let blocked = tokio::time::timeout(Duration::from_millis(10), read_pkt(&mut test_rx)).await;
        assert!(blocked.is_err(), "must not exceed send_window before ACK");
    }

    /// Our outbound SYN advertises the Window Scale option (RFC 7323).
    #[tokio::test]
    async fn syn_advertises_window_scale() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, _test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(
            Box::new(TestTransport(adapter_end)),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );

        // Drive connect() far enough that the SYN hits the wire.
        let connect_fut = adapter.connect(PEER_PORT);
        let (_unused, syn) = tokio::join!(connect_fut, async { read_pkt(&mut test_rx).await });

        assert!(syn.flags.syn, "first packet must be SYN");
        let shift =
            crate::packets::parse_window_scale(&syn.options).expect("SYN should include WSopt");
        assert_eq!(shift, OUR_WSCALE, "advertised wscale should match constant");
    }

    /// When the peer's SYN-ACK includes a window scale, subsequent window
    /// advertisements are interpreted as `field << peer_wscale`.
    #[tokio::test]
    async fn peer_window_scale_is_honored() {
        tokio::time::pause();

        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(
            Box::new(TestTransport(adapter_end)),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );
        adapter.set_mss(10);
        adapter.set_send_window(1 << 20); // effectively unlimited from our side.

        let peer_wscale = 4u8;
        let peer_raw_window = 2u16; // scaled: 2 << 4 = 32 bytes.

        // Drive connect() while we manually act as the peer.
        let (hp_result, peer_hp) = tokio::join!(adapter.connect(PEER_PORT), async {
            let syn = read_pkt(&mut test_rx).await;
            assert!(syn.flags.syn);
            let hp = syn.source_port;

            // SYN-ACK with WSopt and a tiny scaled window.
            let wscale_opt = crate::packets::window_scale_option(peer_wscale);
            let tcp = TcpPacket::create(
                IpAddr::V6(PEER_IP),
                IpAddr::V6(HOST_IP),
                PEER_PORT,
                hp,
                PEER_ISN,
                syn.sequence_number.wrapping_add(1),
                TcpFlags {
                    syn: true,
                    ack: true,
                    ..Default::default()
                },
                peer_raw_window,
                &wscale_opt,
                &[],
            );
            let ip = crate::packets::Ipv6Packet::create(
                PEER_IP,
                HOST_IP,
                ProtocolNumber::Tcp,
                255,
                &tcp,
            );
            test_tx.write_all(&ip).await.unwrap();

            // Consume the adapter's ACK.
            let _ack = read_pkt(&mut test_rx).await;
            hp
        });
        let hp = hp_result.expect("connect failed");
        assert_eq!(hp, peer_hp);

        // Try to send 100 bytes. With peer_window=32 and mss=10, we expect
        // 3 full segments (30 bytes) plus one short segment (2 bytes) = 32
        // bytes on the wire; the remaining 68 bytes must be held.
        adapter.queue_send(&[b'a'; 100], hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        let mut sent = 0;
        while sent < 32 {
            let p = read_pkt(&mut test_rx).await;
            sent += p.payload.len();
            assert!(sent <= 32, "must never exceed peer_window={}", 32);
        }
        assert_eq!(sent, 32);

        let blocked = tokio::time::timeout(Duration::from_millis(10), read_pkt(&mut test_rx)).await;
        assert!(blocked.is_err(), "must not exceed peer's scaled window");
    }

    #[tokio::test]
    async fn out_of_order_packet_dropped() {
        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(
            Box::new(TestTransport(adapter_end)),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;
        let host_seq = adapter.states[&hp].sent_end;

        // After handshake the adapter expects seq = PEER_ISN + 1 from the peer.
        // Send seq = PEER_ISN + 100
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                PEER_ISN + 100,
                host_seq,
                TcpFlags {
                    psh: true,
                    ack: true,
                    ..Default::default()
                },
                b"ooo",
            ))
            .await
            .unwrap();

        // No data should have been buffered.
        let buffered = adapter.uncache_all(hp).unwrap();
        assert!(
            buffered.is_empty(),
            "out-of-order data must not be buffered"
        );

        // A duplicate ACK for what we do have tells the peer about the gap.
        let dup_ack = read_pkt(&mut test_rx).await;
        assert!(dup_ack.flags.ack);
        assert_eq!(
            dup_ack.acknowledgment_number,
            PEER_ISN + 1,
            "out-of-order packet must be answered with a duplicate ACK"
        );
    }

    /// A duplicate segment (seq < expected, already received) is re-ACKed but
    /// its payload is not buffered a second time.
    #[tokio::test]
    async fn duplicate_packet_reacked_not_buffered() {
        let (adapter_end, test_end) = tokio::io::duplex(1 << 16);
        let (mut test_rx, mut test_tx) = tokio::io::split(test_end);
        let mut adapter = Adapter::new(
            Box::new(TestTransport(adapter_end)),
            IpAddr::V6(HOST_IP),
            IpAddr::V6(PEER_IP),
        );

        let hp = handshake(&mut adapter, &mut test_rx, &mut test_tx).await;
        let host_seq = adapter.states[&hp].sent_end;

        // Inject the expected data packet.
        let data_seq = PEER_ISN + 1;
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                data_seq,
                host_seq,
                TcpFlags {
                    psh: true,
                    ack: true,
                    ..Default::default()
                },
                b"hi",
            ))
            .await
            .unwrap();

        // Consume the ACK for the first delivery.
        let ack1 = read_pkt(&mut test_rx).await;
        assert!(ack1.flags.ack);
        assert_eq!(
            ack1.acknowledgment_number,
            data_seq.wrapping_add(2),
            "ACK should cover both bytes"
        );

        // Drain the read buffer so we can check it is not doubled.
        let first_read = adapter.uncache_all(hp).unwrap();
        assert_eq!(first_read, b"hi");

        // Re-inject the same segment (peer retransmit / duplicate).
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                data_seq,
                host_seq,
                TcpFlags {
                    psh: true,
                    ack: true,
                    ..Default::default()
                },
                b"hi",
            ))
            .await
            .unwrap();

        // Should get a re-ACK with the same acknowledgment number.
        let ack2 = read_pkt(&mut test_rx).await;
        assert!(ack2.flags.ack);
        assert_eq!(
            ack2.acknowledgment_number, ack1.acknowledgment_number,
            "re-ACK must use same ack number as original"
        );

        // Data must NOT have been buffered again.
        let second_read = adapter.uncache_all(hp).unwrap();
        assert!(
            second_read.is_empty(),
            "duplicate payload must not be re-buffered"
        );
    }

    async fn read_raw_ipv6(reader: &mut (impl AsyncRead + Unpin)) -> Vec<u8> {
        let mut hdr = [0u8; 40];
        reader.read_exact(&mut hdr).await.unwrap();
        let plen = u16::from_be_bytes([hdr[4], hdr[5]]) as usize;
        let mut rest = vec![0u8; plen];
        reader.read_exact(&mut rest).await.unwrap();
        let mut full = hdr.to_vec();
        full.extend_from_slice(&rest);
        full
    }

    #[tokio::test(start_paused = true)]
    async fn ipv4_peer_mss_defaults_to_536_without_option() {
        let host_v4 = std::net::Ipv4Addr::new(10, 0, 0, 1);
        let peer_v4 = std::net::Ipv4Addr::new(10, 0, 0, 2);
        let (tx, mut peer) = tokio::io::duplex(1 << 16);
        let mut adapter = Adapter::new(Box::new(tx), host_v4.into(), peer_v4.into());
        adapter.set_mss(1460);

        let hp = adapter.start_connect(PEER_PORT).await.unwrap();
        let mut hdr = [0u8; 20];
        peer.read_exact(&mut hdr).await.unwrap();
        let total = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
        let mut body = vec![0u8; total - 20];
        peer.read_exact(&mut body).await.unwrap();
        let syn = TcpPacket::parse(&body).unwrap();
        let seq = syn.sequence_number.wrapping_add(1);

        let syn_ack = TcpPacket::create(
            peer_v4.into(),
            host_v4.into(),
            PEER_PORT,
            hp,
            PEER_ISN,
            seq,
            TcpFlags {
                syn: true,
                ack: true,
                ..Default::default()
            },
            u16::MAX - 1,
            &[],
            &[],
        );
        adapter
            .process_tcp_packet_from_payload(&syn_ack)
            .await
            .unwrap();
        peer.read_exact(&mut hdr).await.unwrap();
        let ack_total = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
        let mut ack_body = vec![0u8; ack_total - 20];
        peer.read_exact(&mut ack_body).await.unwrap();

        let upload = vec![0x5au8; 1500];
        adapter.queue_send(&upload, hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        let mut received = Vec::new();
        while received.len() < upload.len() {
            peer.read_exact(&mut hdr).await.unwrap();
            let pkt_total = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
            let mut pkt_body = vec![0u8; pkt_total - 20];
            peer.read_exact(&mut pkt_body).await.unwrap();
            let seg = TcpPacket::parse(&pkt_body).unwrap();
            assert!(seg.payload.len() <= 536, "IPv4 segment exceeded 536 bytes");
            received.extend_from_slice(&seg.payload);
        }
        assert_eq!(received, upload);
    }

    // Exercise the state machine directly, without a live network or a device.
    fn reset_segment(hp: u16, seq: u32, ack: Option<u32>) -> TcpPacket {
        TcpPacket {
            source_port: PEER_PORT,
            destination_port: hp,
            sequence_number: seq,
            acknowledgment_number: ack.unwrap_or_default(),
            data_offset: 20,
            flags: TcpFlags {
                rst: true,
                ack: ack.is_some(),
                ..Default::default()
            },
            window_size: 0,
            checksum: 0,
            urgent_pointer: 0,
            options: vec![],
            payload: vec![],
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reset_in_connected_state_preserves_the_last_live_snapshot() {
        // Neither an otherwise usable ACK nor a future ACK can affect reset handling.
        for ack_offset in [0, 1] {
            let (tx, peer) = tokio::io::duplex(4096);
            let (mut rx, mut writer) = tokio::io::split(peer);
            let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
            let hp = handshake(&mut adapter, &mut rx, &mut writer).await;
            adapter.queue_send(b"pending", hp).unwrap();
            adapter.write_buffer_flush().await.unwrap();
            let _ = read_pkt(&mut rx).await;
            let state = &adapter.states[&hp];
            let before = state.snapshot(adapter.mss, adapter.other_proto_packets);
            let reset = reset_segment(hp, state.ack, Some(state.sent_end.wrapping_add(ack_offset)));
            let (sender, mut receipt) = tokio::sync::oneshot::channel();
            adapter.track_close(hp, sender);
            adapter.process_tcp_segment(reset).await.unwrap();
            assert_eq!(
                adapter.get_status(hp).unwrap(),
                ConnectionStatus::Error(ErrorKind::ConnectionReset)
            );
            assert_eq!(receipt.try_recv().unwrap(), before);
            assert!(
                tokio::time::timeout(Duration::from_millis(1), read_pkt(&mut rx))
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reset_checks_the_negotiated_local_receive_window() {
        let (tx, mut rx) = tokio::io::duplex(4096);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        let hp = 1000;
        let next = u32::MAX - 4;
        let mut state = ConnectionState::new(hp, PEER_PORT, PEER_IP.into());
        state.status = ConnectionStatus::Connected;
        state.ack = next;
        state.peer_window = 1234;
        adapter.states.insert(hp, state);
        for (peer_scale, width) in [(None, 65_534u32), (Some(2), 65_534u32 << 8)] {
            adapter.states.get_mut(&hp).unwrap().peer_wscale = peer_scale;
            for (offset, expect_reply) in [(u32::MAX, false), (width, false), (width - 1, true)] {
                adapter
                    .process_tcp_segment(reset_segment(hp, next.wrapping_add(offset), None))
                    .await
                    .unwrap();
                assert_eq!(adapter.get_status(hp).unwrap(), ConnectionStatus::Connected);
                assert_eq!(adapter.states[&hp].peer_window, 1234);
                let response =
                    tokio::time::timeout(Duration::from_millis(1), read_pkt(&mut rx)).await;
                assert_eq!(response.is_ok(), expect_reply);
                if let Ok(ack) = response {
                    assert!(ack.flags.ack && !ack.flags.rst);
                    assert_eq!(ack.acknowledgment_number, next);
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reset_during_handshake_requires_acknowledgment_of_our_syn() {
        let (tx, mut rx) = tokio::io::duplex(4096);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        let hp = adapter.start_connect(PEER_PORT).await.unwrap();
        let syn = read_pkt(&mut rx).await.sequence_number;
        for ack in [None, Some(syn), Some(syn.wrapping_add(2))] {
            adapter
                .process_tcp_segment(reset_segment(hp, 0, ack))
                .await
                .unwrap();
            assert_eq!(
                adapter.get_status(hp).unwrap(),
                ConnectionStatus::WaitingForSyn
            );
        }
        adapter
            .process_tcp_segment(reset_segment(hp, 0, Some(syn.wrapping_add(1))))
            .await
            .unwrap();
        assert_eq!(
            adapter.get_status(hp).unwrap(),
            ConnectionStatus::Error(ErrorKind::ConnectionReset)
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(1), read_pkt(&mut rx))
                .await
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_ptb_matches_only_previously_sent_unacknowledged_data() {
        let (tx, peer) = tokio::io::duplex(1 << 16);
        let (mut rx, mut writer) = tokio::io::split(peer);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        let hp = handshake(&mut adapter, &mut rx, &mut writer).await;
        adapter.set_mss(3000);
        let state = adapter.states.get_mut(&hp).unwrap();
        state.peer_mss = 3000;
        state.seq = u32::MAX - 2000;
        state.sent_end = state.seq;
        adapter.queue_send(&vec![0u8; 6000], hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        let first = read_raw_ipv6(&mut rx).await;
        let second = read_raw_ipv6(&mut rx).await;
        let report =
            |mtu, pkt: &[u8]| crate::packets::icmpv6_packet_too_big(PEER_IP, HOST_IP, mtu, pkt);
        adapter
            .process_icmpv6_packet(PEER_IP.into(), HOST_IP.into(), &report(1500, &first))
            .await
            .unwrap();
        let probe = read_pkt(&mut rx).await;
        assert_eq!(probe.payload.len(), 1440);
        // While the tail awaits retransmission, its original segment is still outstanding.
        adapter
            .process_icmpv6_packet(PEER_IP.into(), HOST_IP.into(), &report(1400, &second))
            .await
            .unwrap();
        assert_eq!(adapter.states[&hp].peer_mss, 1340);
        let probe = read_pkt(&mut rx).await;
        let ack = tcp_seg(
            hp,
            PEER_ISN + 1,
            probe.sequence_number.wrapping_add(1340),
            TcpFlags {
                ack: true,
                ..Default::default()
            },
            &[],
        );
        adapter.process_tcp_packet_from_payload(&ack).await.unwrap();
        let state = &adapter.states[&hp];
        assert!(state.unacked.is_empty());
        assert!(
            !state.has_outstanding_sequence(state.sent_end),
            "first unsent byte"
        );
        adapter
            .process_icmpv6_packet(PEER_IP.into(), HOST_IP.into(), &report(1280, &first))
            .await
            .unwrap();
        assert_eq!(
            adapter.states[&hp].peer_mss, 1340,
            "first segment start is already acknowledged"
        );
        adapter
            .process_icmpv6_packet(PEER_IP.into(), HOST_IP.into(), &report(1280, &second))
            .await
            .unwrap();
        assert_eq!(
            adapter.states[&hp].peer_mss, 1220,
            "requeued tail is still outstanding"
        );
    }

    /// A queued byte is eligible for cumulative ACK only if previously transmitted.
    #[tokio::test(start_paused = true)]
    async fn cumulative_ack_never_consumes_unsent_bytes_after_resegmentation() {
        let (tx, peer) = tokio::io::duplex(1 << 16);
        let (mut rx, mut writer) = tokio::io::split(peer);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        let hp = handshake(&mut adapter, &mut rx, &mut writer).await;
        // Cross the 32-bit sequence boundary on the original transmission and partial resend.
        let state = adapter.states.get_mut(&hp).unwrap();
        state.seq = u32::MAX - 4;
        state.sent_end = state.seq;
        adapter.set_send_window(8);
        adapter.queue_send(b"abcdefghij", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        let sent = read_pkt(&mut rx).await;
        assert_eq!(sent.payload, b"abcdefgh");
        let seq = sent.sequence_number;
        let state = adapter.states.get_mut(&hp).unwrap();
        resegment_unacked(state, 3).unwrap();
        let ack = |n| {
            tcp_seg(
                hp,
                PEER_ISN + 1,
                seq.wrapping_add(n),
                TcpFlags {
                    ack: true,
                    ..Default::default()
                },
                &[],
            )
        };
        adapter
            .process_tcp_packet_from_payload(&ack(9))
            .await
            .unwrap();
        let state = &adapter.states[&hp];
        assert_eq!(
            state.bytes_acked, 0,
            "ignore the entire out-of-range acknowledgment"
        );
        assert_eq!(state.bytes_in_flight, 3);
        assert_eq!(
            state.write_buffer.iter().copied().collect::<Vec<_>>(),
            b"defghij"
        );
        adapter
            .process_tcp_packet_from_payload(&ack(8))
            .await
            .unwrap();
        let state = &adapter.states[&hp];
        assert_eq!(state.bytes_acked, 8);
        assert_eq!(state.bytes_sent, 8);
        assert_eq!(
            state.write_buffer.iter().copied().collect::<Vec<_>>(),
            b"ij"
        );
    }

    /// Valid ICMPv6 Packet Too Big shrinks the connection's MSS, re-segments oversized
    /// in-flight data, and retransmits a fitting head segment immediately.
    #[tokio::test(start_paused = true)]
    async fn icmpv6_ptb_resegments_unacked_and_recovers() {
        let (tx, mut peer) = tokio::io::duplex(1 << 17);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        adapter.set_mss(15_940).set_advertised_mss(Some(15_940));
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        adapter.set_diagnostic_hook(move |ev| events_cb.lock().unwrap().push(ev));

        let hp = adapter.start_connect(PEER_PORT).await.unwrap();
        let syn = read_pkt(&mut peer).await;
        let base_seq = syn.sequence_number.wrapping_add(1);
        let mss_15940 = crate::packets::mss_option(15_940);
        adapter
            .process_tcp_packet_from_payload(&tcp_seg_with_opts(
                hp,
                PEER_ISN,
                base_seq,
                TcpFlags {
                    syn: true,
                    ack: true,
                    ..Default::default()
                },
                &mss_15940,
                &[],
            ))
            .await
            .unwrap();
        assert!(read_pkt(&mut peer).await.flags.ack);

        let upload: Vec<u8> = (0..20_000).map(|i| (i % 251) as u8).collect();
        adapter.queue_send(&upload, hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        let raw_first = read_raw_ipv6(&mut peer).await;
        let _raw_second = read_raw_ipv6(&mut peer).await;
        assert!(raw_first.len() > 1500);

        let router: Ipv6Addr = "fd00::ab".parse().unwrap();
        for (source, mtu) in [(PEER_IP, 1279), (router, 1500)] {
            let ptb = crate::packets::icmpv6_packet_too_big(source, HOST_IP, mtu, &raw_first);
            let ip = crate::packets::Ipv6Packet::create(
                source,
                HOST_IP,
                ProtocolNumber::Icmpv6,
                64,
                &ptb,
            );
            peer.write_all(&ip).await.unwrap();
            adapter.process_tcp_packet().await.unwrap();
            if mtu < 1280 {
                let st = &adapter.states[&hp];
                assert_eq!((st.peer_mss, st.ptb_count, st.retransmits), (15_940, 0, 0));
                assert!(events.lock().unwrap().is_empty());
            }
        }

        let mut received = Vec::new();
        let mut next_seq = base_seq;
        loop {
            let pkt = tokio::time::timeout(Duration::from_secs(1), read_pkt(&mut peer))
                .await
                .expect("expected next re-segmented packet");
            assert!(
                pkt.payload.len() <= 1440,
                "segment {} exceeded PTB MSS 1440",
                pkt.payload.len()
            );
            assert_eq!(pkt.sequence_number, next_seq);
            received.extend_from_slice(&pkt.payload);
            next_seq = next_seq.wrapping_add(pkt.payload.len() as u32);
            adapter
                .process_tcp_packet_from_payload(&tcp_seg(
                    hp,
                    PEER_ISN + 1,
                    next_seq,
                    TcpFlags {
                        ack: true,
                        ..Default::default()
                    },
                    &[],
                ))
                .await
                .unwrap();
            adapter.write_buffer_flush().await.unwrap();
            if received.len() >= upload.len() {
                break;
            }
        }
        assert_eq!(received, upload);
        assert!(events.lock().unwrap().iter().any(|ev| matches!(
            ev,
            TcpDiagnosticEvent::PacketTooBig {
                reported_mtu: 1500,
                old_mss: 15_940,
                new_mss: 1440,
                ..
            }
        )));
    }

    /// When oversized segments are silently black-holed without ICMPv6 PTB, the second
    /// retransmission timeout falls back to the RFC baseline MSS (1220 for IPv6) and recovers.
    #[tokio::test(start_paused = true)]
    async fn silent_blackhole_falls_back_to_baseline_mss_and_recovers() {
        let (tx, mut peer) = tokio::io::duplex(1 << 17);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        adapter.set_mss(15_940).set_advertised_mss(Some(15_940));
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        adapter.set_diagnostic_hook(move |ev| events_cb.lock().unwrap().push(ev));

        let hp = adapter.start_connect(PEER_PORT).await.unwrap();
        let syn = read_pkt(&mut peer).await;
        let base_seq = syn.sequence_number.wrapping_add(1);
        let mss_15940 = crate::packets::mss_option(15_940);
        adapter
            .process_tcp_packet_from_payload(&tcp_seg_with_opts(
                hp,
                PEER_ISN,
                base_seq,
                TcpFlags {
                    syn: true,
                    ack: true,
                    ..Default::default()
                },
                &mss_15940,
                &[],
            ))
            .await
            .unwrap();
        assert!(read_pkt(&mut peer).await.flags.ack);

        let upload: Vec<u8> = (0..10_000).map(|i| (i % 251) as u8).collect();
        adapter.queue_send(&upload, hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();

        let p0 = read_pkt(&mut peer).await;
        assert_eq!(p0.payload.len(), 10_000);

        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.write_buffer_flush().await.unwrap();
        let p1 = read_pkt(&mut peer).await;
        assert_eq!(p1.payload.len(), 10_000);

        tokio::time::advance(Duration::from_millis((INITIAL_RTO_MS << 1) + 1)).await;
        adapter.write_buffer_flush().await.unwrap();
        let probe = read_pkt(&mut peer).await;
        assert_eq!(probe.sequence_number, base_seq);
        assert_eq!(probe.payload.len(), 1220);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), read_pkt(&mut peer))
                .await
                .is_err(),
            "must not burst remaining data while probe is unacked"
        );

        let mut received = probe.payload.clone();
        let mut next_seq = base_seq.wrapping_add(probe.payload.len() as u32);
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                PEER_ISN + 1,
                next_seq,
                TcpFlags {
                    ack: true,
                    ..Default::default()
                },
                &[],
            ))
            .await
            .unwrap();
        adapter.write_buffer_flush().await.unwrap();

        while received.len() < upload.len() {
            let pkt = read_pkt(&mut peer).await;
            assert!(pkt.payload.len() <= 1220);
            assert_eq!(pkt.sequence_number, next_seq);
            received.extend_from_slice(&pkt.payload);
            next_seq = next_seq.wrapping_add(pkt.payload.len() as u32);
        }
        assert_eq!(received, upload);
        assert!(events.lock().unwrap().iter().any(|ev| matches!(
            ev,
            TcpDiagnosticEvent::MssBlackholeFallback {
                old_mss: 15_940,
                new_mss: 1220,
                head_segment_len: 10_000,
                ..
            }
        )));
    }

    /// A partial ACK trims the head segment, resets retries/RTO, and counts partial_acks.
    #[tokio::test(start_paused = true)]
    async fn partial_ack_advances_head_and_resets_rto() {
        let (tx, mut peer) = tokio::io::duplex(1 << 16);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        let hp = adapter.start_connect(PEER_PORT).await.unwrap();
        let syn = read_pkt(&mut peer).await;
        let base_seq = syn.sequence_number.wrapping_add(1);
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                PEER_ISN,
                base_seq,
                TcpFlags {
                    syn: true,
                    ack: true,
                    ..Default::default()
                },
                &[],
            ))
            .await
            .unwrap();
        assert!(read_pkt(&mut peer).await.flags.ack);

        adapter.queue_send(b"0123456789", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        let p0 = read_pkt(&mut peer).await;
        assert_eq!(p0.payload, b"0123456789");

        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.write_buffer_flush().await.unwrap();
        let _retrans = read_pkt(&mut peer).await;

        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                PEER_ISN + 1,
                base_seq.wrapping_add(4),
                TcpFlags {
                    ack: true,
                    ..Default::default()
                },
                &[],
            ))
            .await
            .unwrap();
        let snap = adapter.snapshot().unwrap();
        assert_eq!(snap.partial_acks, 1);
        assert_eq!(snap.bytes_acked, 4);
        assert_eq!(snap.bytes_in_flight, 6);
        assert_eq!(snap.head_segment_len, 6);
        assert_eq!(snap.head_retries, 0);

        tokio::time::advance(Duration::from_millis(INITIAL_RTO_MS + 1)).await;
        adapter.write_buffer_flush().await.unwrap();
        let tail = read_pkt(&mut peer).await;
        assert_eq!(tail.sequence_number, base_seq.wrapping_add(4));
        assert_eq!(tail.payload, b"456789");
    }

    /// RFC 6298 §5.3: acknowledging segment 1 restarts RTO on segment 2 so later segments
    /// in a burst do not spuriously retransmit while steady progress is being made.
    #[tokio::test(start_paused = true)]
    async fn ack_progress_restarts_rto_for_remaining_burst() {
        let (tx, mut peer) = tokio::io::duplex(1 << 16);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        adapter.set_mss(10);
        let hp = adapter.start_connect(PEER_PORT).await.unwrap();
        let syn = read_pkt(&mut peer).await;
        let base_seq = syn.sequence_number.wrapping_add(1);
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                PEER_ISN,
                base_seq,
                TcpFlags {
                    syn: true,
                    ack: true,
                    ..Default::default()
                },
                &[],
            ))
            .await
            .unwrap();
        assert!(read_pkt(&mut peer).await.flags.ack);

        adapter.queue_send(b"0123456789abcdefghij", hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        let p1 = read_pkt(&mut peer).await;
        let p2 = read_pkt(&mut peer).await;
        assert_eq!(p1.payload, b"0123456789");
        assert_eq!(p2.payload, b"abcdefghij");

        tokio::time::advance(Duration::from_millis(150)).await;
        adapter
            .process_tcp_packet_from_payload(&tcp_seg(
                hp,
                PEER_ISN + 1,
                base_seq.wrapping_add(10),
                TcpFlags {
                    ack: true,
                    ..Default::default()
                },
                &[],
            ))
            .await
            .unwrap();

        tokio::time::advance(Duration::from_millis(150)).await;
        adapter.write_buffer_flush().await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(10), read_pkt(&mut peer))
                .await
                .is_err(),
            "segment 2 should not spuriously retransmit after recent ACK progress"
        );
    }

    /// Retransmission exhaustion preserves the terminal snapshot after close.
    #[tokio::test(start_paused = true)]
    async fn timeout_emits_and_preserves_snapshot() {
        let (tx, mut peer) = tokio::io::duplex(1 << 16);
        let mut adapter = Adapter::new(Box::new(tx), HOST_IP.into(), PEER_IP.into());
        adapter.set_mss(15_940);
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_cb = Arc::clone(&events);
        adapter.set_diagnostic_hook(move |ev| events_cb.lock().unwrap().push(ev));

        let hp = adapter.start_connect(PEER_PORT).await.unwrap();
        let syn = read_pkt(&mut peer).await;
        let base_seq = syn.sequence_number.wrapping_add(1);
        let mss_15940 = crate::packets::mss_option(15_940);
        adapter
            .process_tcp_packet_from_payload(&tcp_seg_with_opts(
                hp,
                PEER_ISN,
                base_seq,
                TcpFlags {
                    syn: true,
                    ack: true,
                    ..Default::default()
                },
                &mss_15940,
                &[],
            ))
            .await
            .unwrap();
        assert!(read_pkt(&mut peer).await.flags.ack);

        adapter.queue_send(&vec![0x33; 4000], hp).unwrap();
        adapter.write_buffer_flush().await.unwrap();
        let _ = read_pkt(&mut peer).await;

        for i in 0..=MAX_RETRIES {
            let rto = Duration::from_millis(INITIAL_RTO_MS << i.min(6));
            tokio::time::advance(rto + Duration::from_millis(1)).await;
            adapter.write_buffer_flush().await.unwrap();
            if i < MAX_RETRIES {
                let _ = read_pkt(&mut peer).await;
            }
        }
        assert_eq!(
            adapter.get_status(hp).unwrap(),
            ConnectionStatus::Error(ErrorKind::TimedOut)
        );
        let _ = adapter.close(hp).await;
        let snap = adapter.snapshot().expect("timeout snapshot preserved");
        assert_eq!(snap.head_retries, MAX_RETRIES);
        assert!(snap.blackhole_fallback);
        assert_eq!(snap.effective_mss, 1220);
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .any(|ev| matches!(ev, TcpDiagnosticEvent::RetransmitTimeout(_)))
        );
    }
}
