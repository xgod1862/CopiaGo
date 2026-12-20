//! Thread-safe handle over a background-task [`crate::adapter::Adapter`].
//!
//! [`AdapterHandle`] spawns the adapter's I/O loop onto whatever async
//! executor is current (tokio on native, `wasm_bindgen_futures::spawn_local`
//! on `wasm32-unknown-unknown`) and communicates with it through tokio
//! `mpsc` channels. The resulting [`StreamHandle`] is `Send + Sync + 'static`,
//! enabling use cases that [`crate::stream::AdapterStream`] cannot support:
//!
//! - **Multiple concurrent connections** on the same adapter.
//! - Passing a stream to a `spawn` call or storing it in an `Arc<Mutex<…>>`.
//! - Storing the stream in a struct without a lifetime parameter.
//! - FFI or any context that requires `'static` bounds.
//!
//! The trade-off versus [`crate::stream::AdapterStream`] is a small channel
//! round-trip on every write, and the adapter runs in a dedicated background
//! task rather than being driven directly by the caller.
//!
//! # Background task
//!
//! [`AdapterHandle::new`] immediately spawns a task. The spawned task runs a
//! `select!` loop that races three branches:
//!
//! 1. **Incoming messages**: connect/send/pcap/close requests from callers.
//! 2. **Incoming packets**: reads the next frame from the transport and updates
//!    connection state.
//! 3. **1 ms tick**: calls `write_buffer_flush`, which drains pending writes and
//!    checks for retransmission timeouts.
//!
//! The task exits when the last [`AdapterHandle`] is dropped or when
//! [`AdapterHandle::close`] is called.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    task::Poll,
};

#[cfg(feature = "pcap")]
use std::path::PathBuf;

use futures::{StreamExt, stream::FuturesUnordered};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, oneshot},
};
use tracing::trace;

use crate::adapter::{
    ConnectionStatus, HandshakeDiagnostic, TcpDiagnosticSnapshot, TunnelDiagnosticState,
    UdpDatagram,
};
use crate::time::timeout;
pub use crate::adapter::AckThreshold;
use crate::adapter::FirstByteCheck;

enum HandleMessage {
    ListenOnce {
        requested: Option<u16>,
        first_byte: Option<FirstByteCheck>,
        threshold: AckThreshold,
        ready: oneshot::Sender<std::io::Result<u16>>,
        accepted: oneshot::Sender<ConnectResult>,
        acknowledged: tokio::sync::watch::Sender<u64>,
    },
    /// Returns the host port
    ConnectToPort {
        target: u16,
        receipt: Option<oneshot::Sender<TcpDiagnosticSnapshot>>,
        res: oneshot::Sender<
            Result<
                (
                    u16,
                    mpsc::UnboundedReceiver<Result<Vec<u8>, std::io::Error>>,
                ),
                std::io::Error,
            >,
        >,
    },
    Close {
        host_port: u16,
    },
    Send {
        host_port: u16,
        data: Vec<u8>,
        res: oneshot::Sender<Result<(), std::io::Error>>,
    },
    BindUdp {
        port: u16,
        res: oneshot::Sender<(u16, mpsc::UnboundedReceiver<UdpDatagram>)>,
    },
    UnbindUdp {
        port: u16,
    },
    SendUdp {
        source_port: u16,
        destination_port: u16,
        data: Vec<u8>,
        res: oneshot::Sender<Result<(), std::io::Error>>,
    },
    #[cfg(feature = "pcap")]
    Pcap {
        path: PathBuf,
        res: oneshot::Sender<Result<(), std::io::Error>>,
    },
    Snapshot {
        res: oneshot::Sender<Option<TcpDiagnosticSnapshot>>,
    },
    Die,
}

type ConnectResult = Result<
    (
        u16,
        mpsc::UnboundedReceiver<Result<Vec<u8>, std::io::Error>>,
    ),
    std::io::Error,
>;

/// Finish or reap in-flight `ConnectToPort` requests without blocking the adapter loop.
async fn deliver_connects(
    adapter: &mut crate::adapter::Adapter,
    handles: &mut HashMap<u16, mpsc::UnboundedSender<Result<Vec<u8>, std::io::Error>>>,
    pending_connects: &mut HashMap<u16, oneshot::Sender<ConnectResult>>,
) {
    let ports: Vec<u16> = pending_connects.keys().copied().collect();
    for hp in ports {
        let abandoned = pending_connects
            .get(&hp)
            .is_some_and(oneshot::Sender::is_closed);
        if abandoned {
            pending_connects.remove(&hp);
            if matches!(adapter.get_status(hp), Ok(ConnectionStatus::Connected)) {
                let _ = adapter.close(hp).await;
            } else {
                adapter.discard(hp);
            }
            continue;
        }
        match adapter.get_status(hp) {
            Ok(ConnectionStatus::WaitingForSyn | ConnectionStatus::Listening) => {}
            Ok(ConnectionStatus::Connected) => {
                if let Some(res) = pending_connects.remove(&hp) {
                    let (ptx, prx) = mpsc::unbounded_channel();
                    if res.send(Ok((hp, prx))).is_ok() {
                        handles.insert(hp, ptx);
                    } else {
                        let _ = adapter.close(hp).await;
                    }
                }
            }
            Ok(ConnectionStatus::Error(kind)) => {
                adapter.discard(hp);
                if let Some(res) = pending_connects.remove(&hp) {
                    let _ = res.send(Err(std::io::Error::new(kind, "failed to connect")));
                }
            }
            Err(e) => {
                if let Some(res) = pending_connects.remove(&hp) {
                    let _ = res.send(Err(e));
                }
            }
        }
    }
}

/// Push newly received bytes to each connection's channel, and close the ones
/// that died, passing any error other than a clean EOF on to the reader.
async fn deliver(
    adapter: &mut crate::adapter::Adapter,
    handles: &mut HashMap<u16, mpsc::UnboundedSender<Result<Vec<u8>, std::io::Error>>>,
) {
    let mut dead = Vec::new();
    for (&hp, tx) in handles.iter() {
        // The connecting side may abandon an accepted stream while its
        // result is still in the oneshot, before any StreamHandle exists.
        if tx.is_closed() {
            dead.push(hp);
            continue;
        }
        match adapter.uncache_all(hp) {
            Ok(buf) if !buf.is_empty() => {
                if tx.send(Ok(buf)).is_err() {
                    dead.push(hp);
                }
            }
            Err(e) => {
                let _ = tx.send(Err(e));
                dead.push(hp);
            }
            _ => {}
        }
    }
    for hp in dead {
        handles.remove(&hp);
        let _ = adapter.close(hp).await;
    }

    let mut to_close = Vec::new();
    for (&hp, tx) in handles.iter() {
        if let Ok(ConnectionStatus::Error(kind)) = adapter.get_status(hp) {
            if kind != std::io::ErrorKind::UnexpectedEof {
                let _ = tx.send(Err(std::io::Error::from(kind)));
            }
            to_close.push(hp);
        }
    }
    for hp in to_close {
        handles.remove(&hp);
        // Best-effort close. For RST this just tidies state on our side
        let _ = adapter.close(hp).await;
    }
}

/// A cloneable, thread-safe handle to a background [`crate::adapter::Adapter`] task.
///
/// Constructed via [`crate::adapter::Adapter::to_async_handle`]. Cheap to clone.
/// Each clone shares the same channel sender to the background task.
///
/// Drop all clones (or call [`AdapterHandle::close`]) to shut down the background task.
#[derive(Debug, Clone)]
pub struct AdapterHandle {
    sender: mpsc::UnboundedSender<HandleMessage>,
    host_ip: IpAddr,
    peer_ip: IpAddr,
    diagnostics: Arc<Mutex<TunnelDiagnosticState>>,
}

impl AdapterHandle {
    pub fn new(mut adapter: crate::adapter::Adapter) -> Self {
        let host_ip = adapter.host_ip();
        let peer_ip = adapter.peer_ip();
        let diagnostics = adapter.shared_diagnostics();
        let (tx, mut rx) = mpsc::unbounded_channel::<HandleMessage>();
        crate::spawn(async move {
            let mut handles: HashMap<u16, mpsc::UnboundedSender<Result<Vec<u8>, std::io::Error>>> =
                HashMap::new();
            let mut pending_connects: HashMap<u16, oneshot::Sender<ConnectResult>> = HashMap::new();
            let mut udp_handles: HashMap<u16, mpsc::UnboundedSender<UdpDatagram>> = HashMap::new();

            loop {
                let has_pending_work = adapter.has_pending_work();

                tokio::select! {
                    // check for messages for us
                    msg = rx.recv() => {
                        match msg {
                            Some(m) => match m {
                                HandleMessage::ListenOnce { requested, first_byte, threshold, ready, accepted, acknowledged } => {
                                    if !ready.is_closed() {
                                        let result = adapter.listen_once(requested, acknowledged, threshold, first_byte);
                                        if let Ok(port) = &result {
                                            pending_connects.insert(*port, accepted);
                                        }
                                        let _ = ready.send(result);
                                    }
                                }
                                HandleMessage::ConnectToPort { target, receipt, res } => {
                                    if !res.is_closed() {
                                        match adapter.start_connect(target).await {
                                            Ok(hp) => {
                                                if let Some(tx) = receipt { adapter.track_close(hp, tx); }
                                                pending_connects.insert(hp, res);
                                            }
                                            Err(e) => {
                                                let _ = res.send(Err(e));
                                            }
                                        }
                                    }
                                }
                                HandleMessage::Close { host_port } => {
                                    handles.remove(&host_port);
                                    adapter.close(host_port).await.ok();
                                }
                                HandleMessage::Send {
                                    host_port,
                                    data,
                                    res,
                                } => {
                                    if let Err(e) = adapter.queue_send(&data, host_port) {
                                        res.send(Err(e)).ok();
                                    } else {
                                        let response = adapter.write_buffer_flush().await;
                                        res.send(response).ok();
                                    }
                                }
                                HandleMessage::BindUdp { port, res } => {
                                    let bound = adapter.bind_udp(port);
                                    let (utx, urx) = mpsc::unbounded_channel();
                                    udp_handles.insert(bound, utx);
                                    res.send((bound, urx)).ok();
                                }
                                HandleMessage::UnbindUdp { port } => {
                                    udp_handles.remove(&port);
                                    adapter.unbind_udp(port);
                                }
                                HandleMessage::SendUdp {
                                    source_port,
                                    destination_port,
                                    data,
                                    res,
                                } => {
                                    let r = adapter
                                        .send_udp(source_port, destination_port, &data)
                                        .await;
                                    res.send(r).ok();
                                }
                                #[cfg(feature = "pcap")]
                                HandleMessage::Pcap {
                                    path,
                                    res
                                } => {
                                    res.send(adapter.pcap(path).await).ok();
                                },
                                HandleMessage::Snapshot { res } => {
                                    res.send(adapter.snapshot()).ok();
                                }
                                HandleMessage::Die => {
                                    break;
                                }
                            },
                            None => {
                                break;
                            },
                        }
                    }

                    r = adapter.process_tcp_packet() => {
                        if let Err(e) = r {
                            // propagate error to all streams and pending connects; close them
                            for (hp, res) in pending_connects.drain() {
                                let _ = res.send(Err(e.kind().into()));
                                adapter.discard(hp);
                            }
                            for (hp, tx) in handles.drain() {
                                let _ = tx.send(Err(e.kind().into())); // or clone/convert
                                let _ = adapter.close(hp).await;
                            }
                            break;
                        }

                        // Forward any inbound UDP datagrams to their bound port's channel.
                        if !udp_handles.is_empty() {
                            for dg in adapter.udp_drain() {
                                if let Some(tx) = udp_handles.get(&dg.destination_port) {
                                    let _ = tx.send(dg);
                                }
                            }
                        }

                        // An ACK in that packet may have cleared `unacked` for some
                        // connection; flush now instead of waiting up to 1ms for the tick.
                        let _ = adapter.write_buffer_flush().await;
                    }

                    _ = crate::time::sleep(std::time::Duration::from_millis(250)), if has_pending_work => {
                        let _ = adapter.write_buffer_flush().await;
                    }
                }

                deliver_connects(&mut adapter, &mut handles, &mut pending_connects).await;
                deliver(&mut adapter, &mut handles).await;
            }
        });

        Self {
            sender: tx,
            host_ip,
            peer_ip,
            diagnostics,
        }
    }

    /// The local (host) IP of the tunnel — use this as the RTP `receiverIP`.
    pub fn host_ip(&self) -> IpAddr {
        self.host_ip
    }

    /// The remote (device) IP of the tunnel.
    pub fn peer_ip(&self) -> IpAddr {
        self.peer_ip
    }

    /// Parameters observed in the most recent SYN-ACK on this tunnel.
    pub fn last_handshake(&self) -> Option<HandshakeDiagnostic> {
        self.diagnostics.lock().ok()?.last_handshake
    }

    /// Snapshot of the last terminal error (timeout/RST) or closed connection.
    pub fn last_snapshot(&self) -> Option<TcpDiagnosticSnapshot> {
        let guard = self.diagnostics.lock().ok()?;
        guard.last_error_snapshot.or(guard.last_closed_snapshot)
    }

    /// Queries the live adapter for the connection most likely to explain an active stall,
    /// falling back to [`Self::last_snapshot`] if the background task has already exited.
    pub async fn snapshot(&self) -> Option<TcpDiagnosticSnapshot> {
        let (res_tx, res_rx) = oneshot::channel();
        if self
            .sender
            .send(HandleMessage::Snapshot { res: res_tx })
            .is_err()
        {
            return self.last_snapshot();
        }
        match timeout(std::time::Duration::from_millis(200), res_rx).await {
            Ok(Ok(Some(snap))) => Some(snap),
            _ => self.last_snapshot(),
        }
    }

    /// Bind a local UDP port for connectionless send/receive. Pass 0 to let
    /// the stack choose a free port (returned in [`UdpSocketHandle::local_port`]).
    pub async fn bind_udp(&self, port: u16) -> Result<UdpSocketHandle, std::io::Error> {
        let (res_tx, res_rx) = oneshot::channel();
        if self
            .sender
            .send(HandleMessage::BindUdp { port, res: res_tx })
            .is_err()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NetworkUnreachable,
                "adapter closed",
            ));
        }
        match res_rx.await {
            Ok((local_port, recv_channel)) => Ok(UdpSocketHandle {
                local_port,
                recv_channel: tokio::sync::Mutex::new(recv_channel),
                send_channel: self.sender.clone(),
            }),
            Err(_) => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "adapter closed",
            )),
        }
    }

    /// Reserve a one-shot HTTP request stream inside this tunnel. This never
    /// binds an OS socket. Dropping the waiter cancels the reservation.
    pub async fn listen_once(&self) -> std::io::Result<IncomingStream> {
        self.reserve_incoming(None, None, AckThreshold::default()).await
    }

    /// Re-arm a previously issued ephemeral tunnel port after dropping its
    /// stream. Never displace an active connection or another reservation.
    pub async fn relisten_once(&self, port: u16) -> std::io::Result<IncomingStream> {
        self.reserve_incoming(Some(port), None, AckThreshold::default()).await
    }

    /// Retry a rejected request on the same download port. The caller must
    /// drop the rejected stream without writing any response bytes first.
    /// The existing receipt still checks this task's original ACK threshold.
    pub async fn relisten_unanswered(&self, port: u16, threshold: &AckThreshold) -> std::io::Result<IncomingStream> {
        if threshold.reached() || !(49152..57344).contains(&port) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        self.reserve_incoming(Some(port), None, threshold.clone()).await
    }

    /// Reserve or re-arm a stream and report whether the required ACKs
    /// had arrived when the first in-order payload byte was received.
    /// The verdict is available before the first non-empty read completes.
    pub async fn listen_with_ack_check(
        &self,
        requested: Option<u16>,
        required: &AckThreshold,
    ) -> std::io::Result<(IncomingStream, oneshot::Receiver<bool>)> {
        let (tx, rx) = oneshot::channel();
        let stream = self.reserve_incoming(requested, Some((required.clone(), tx)), AckThreshold::default()).await?;
        Ok((stream, rx))
    }

    async fn reserve_incoming(
        &self,
        requested: Option<u16>,
        first_byte: Option<FirstByteCheck>,
        threshold: AckThreshold,
    ) -> std::io::Result<IncomingStream> {
        let (ready, port) = oneshot::channel();
        let (accepted, result) = oneshot::channel();
        let (acknowledged, progress) = tokio::sync::watch::channel(0);
        self.sender.send(HandleMessage::ListenOnce {
            requested, first_byte, threshold: threshold.clone(), ready, accepted, acknowledged,
        })
            .map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        Ok(IncomingStream {
            port: port.await.map_err(|_| std::io::ErrorKind::BrokenPipe)??,
            result, progress, threshold, sender: self.sender.clone(),
        })
    }

    /// Opens a stream without collecting a per-stream diagnostic receipt.
    pub async fn connect(&mut self, port: u16) -> Result<StreamHandle, std::io::Error> {
        self.connect_inner(port, None).await
    }

    /// Opens a stream and returns its final counters, captured before timeout/reset cleanup
    /// or on close. If the adapter disappears first, the receiver can close without a value.
    pub async fn connect_tracked(
        &mut self,
        port: u16,
    ) -> Result<(StreamHandle, oneshot::Receiver<TcpDiagnosticSnapshot>), std::io::Error> {
        let (tx, rx) = oneshot::channel();
        Ok((self.connect_inner(port, Some(tx)).await?, rx))
    }

    async fn connect_inner(
        &mut self,
        port: u16,
        receipt: Option<oneshot::Sender<TcpDiagnosticSnapshot>>,
    ) -> Result<StreamHandle, std::io::Error> {
        let (res_tx, res_rx) = oneshot::channel();
        if self
            .sender
            .send(HandleMessage::ConnectToPort {
                target: port,
                receipt,
                res: res_tx,
            })
            .is_err()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NetworkUnreachable,
                "adapter closed",
            ));
        }

        match timeout(std::time::Duration::from_secs(8), res_rx).await {
            Ok(Ok(r)) => {
                let (host_port, recv_channel) = r?;
                Ok(StreamHandle {
                    host_port,
                    recv_channel: Mutex::new(recv_channel),
                    send_channel: self.sender.clone(),
                    read_buffer: Vec::new(),
                    pending_writes: FuturesUnordered::new(),
                })
            }
            Ok(Err(_)) => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "adapter closed",
            )),
            Err(_) => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "channel recv timeout",
            )),
        }
    }

    #[cfg(feature = "pcap")]
    pub async fn pcap(&mut self, path: impl Into<PathBuf>) -> Result<(), std::io::Error> {
        let (res_tx, res_rx) = oneshot::channel();
        let path: PathBuf = path.into();

        if self
            .sender
            .send(HandleMessage::Pcap { path, res: res_tx })
            .is_err()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NetworkUnreachable,
                "adapter closed",
            ));
        }

        match res_rx.await {
            Ok(r) => r,
            Err(_) => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "adapter closed",
            )),
        }
    }

    pub async fn close(&mut self) -> Result<(), std::io::Error> {
        if self.sender.send(HandleMessage::Die).is_err() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NetworkUnreachable,
                "adapter closed",
            ));
        }
        Ok(())
    }
}

/// A single inbound connection reserved within the current tunnel.
pub struct IncomingStream {
    port: u16,
    threshold: AckThreshold,
    result: oneshot::Receiver<ConnectResult>,
    progress: tokio::sync::watch::Receiver<u64>,
    sender: mpsc::UnboundedSender<HandleMessage>,
}

impl IncomingStream {
    pub fn port(&self) -> u16 { self.port }

    /// Arm a single byte threshold before accepting this stream. Callers
    /// cannot move a previously armed threshold to an earlier or later ACK.
    pub fn ack_threshold(&self, bytes: u64) -> std::io::Result<AckThreshold> {
        self.threshold.arm(bytes)
    }

    /// The progress channel reports cumulative TCP payload bytes acknowledged
    /// on this exact stream, including any response headers. Input is capped at 16 KiB.
    pub async fn accept(self) -> std::io::Result<(StreamHandle, tokio::sync::watch::Receiver<u64>)> {
        let (host_port, rx) = self.result.await.map_err(|_| std::io::ErrorKind::BrokenPipe)??;
        Ok((StreamHandle {
            host_port,
            recv_channel: Mutex::new(rx),
            send_channel: self.sender,
            read_buffer: Vec::new(),
            pending_writes: FuturesUnordered::new(),
        }, self.progress))
    }
}

/// A `Send + Sync + 'static` stream produced by [`AdapterHandle::connect`].
///
/// Implements [`tokio::io::AsyncRead`] and [`tokio::io::AsyncWrite`], so it can
/// be used anywhere a Tokio I/O stream is expected.
///
/// Dropping this handle automatically sends a `Close` message to the background
/// task, which sends a TCP FIN and cleans up connection state.
#[derive(Debug)]
pub struct StreamHandle {
    host_port: u16,
    // Mutex only exists to satisfy the `Sync` bound on `ReadWrite`; this is the
    // sole owner of the receiver, so it should never actually contend.
    recv_channel: Mutex<mpsc::UnboundedReceiver<Result<Vec<u8>, std::io::Error>>>,
    send_channel: mpsc::UnboundedSender<HandleMessage>,

    read_buffer: Vec<u8>,
    pending_writes: FuturesUnordered<oneshot::Receiver<Result<(), std::io::Error>>>,
}

impl StreamHandle {
    pub fn close(&mut self) {
        let _ = self.send_channel.send(HandleMessage::Close {
            host_port: self.host_port,
        });
    }
}

impl AsyncRead for StreamHandle {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        // 1) Serve from cache first.
        if !self.read_buffer.is_empty() {
            let n = buf.remaining().min(self.read_buffer.len());
            buf.put_slice(&self.read_buffer[..n]);
            self.read_buffer.drain(..n); // fewer allocs than to_vec + reassign
            return Poll::Ready(Ok(()));
        }

        // 2) Poll the channel directly; this registers the waker on Empty.
        let mut lock = self
            .recv_channel
            .lock()
            .expect("somehow the mutex was poisoned");
        // this should always return, since we're the only owner of the mutex. The mutex is only
        // used to satisfy the `Send` bounds of ReadWrite.
        let mut extend_slice = Vec::new();
        let res = match lock.poll_recv(cx) {
            Poll::Pending => Poll::Pending,

            // Disconnected/ended: map to BrokenPipe
            Poll::Ready(None) => Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "channel closed",
            ))),

            // Got a chunk: copy what fits; cache the tail.
            Poll::Ready(Some(res)) => match res {
                Ok(data) => {
                    let n = buf.remaining().min(data.len());
                    buf.put_slice(&data[..n]);
                    if n < data.len() {
                        extend_slice = data[n..].to_vec();
                    }
                    Poll::Ready(Ok(()))
                }
                Err(e) => Poll::Ready(Err(e)),
            },
        };
        std::mem::drop(lock);
        self.read_buffer.extend(extend_slice);
        res
    }
}

impl AsyncWrite for StreamHandle {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<Result<usize, std::io::Error>> {
        trace!("poll psh {}", buf.len());
        let (tx, rx) = oneshot::channel();
        self.send_channel
            .send(HandleMessage::Send {
                host_port: self.host_port,
                data: buf.to_vec(),
                res: tx,
            })
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "channel closed"))?;
        self.pending_writes.push(rx);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Result<(), std::io::Error>> {
        while let Poll::Ready(maybe) = self.pending_writes.poll_next_unpin(cx) {
            match maybe {
                Some(Ok(Ok(()))) => {}
                Some(Ok(Err(e))) => return Poll::Ready(Err(e)),
                Some(Err(_canceled)) => {
                    return Poll::Ready(Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "channel closed",
                    )));
                }
                None => break, // nothing pending
            }
        }
        if self.pending_writes.is_empty() {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), std::io::Error>> {
        // Just a drop will close the channel, which will trigger a close
        std::task::Poll::Ready(Ok(()))
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        let _ = self.send_channel.send(HandleMessage::Close {
            host_port: self.host_port,
        });
    }
}

/// A bound UDP port on the userspace stack. Connectionless: [`recv`] yields
/// whole datagrams and [`send_to`] sends to a peer port. Dropping it unbinds
/// the port.
#[derive(Debug)]
pub struct UdpSocketHandle {
    local_port: u16,
    // Mutex only to satisfy `Sync`; this is the sole owner of the receiver.
    recv_channel: tokio::sync::Mutex<mpsc::UnboundedReceiver<UdpDatagram>>,
    send_channel: mpsc::UnboundedSender<HandleMessage>,
}

impl UdpSocketHandle {
    /// The local port datagrams are received on (and the source port of sends).
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Await the next inbound datagram. Returns `BrokenPipe` if the stack closed.
    pub async fn recv(&self) -> Result<UdpDatagram, std::io::Error> {
        let mut lock = self.recv_channel.lock().await;
        match lock.recv().await {
            Some(dg) => Ok(dg),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "adapter closed",
            )),
        }
    }

    /// Send a datagram from `local_port` to the peer's `destination_port`.
    pub async fn send_to(
        &self,
        destination_port: u16,
        data: Vec<u8>,
    ) -> Result<(), std::io::Error> {
        let (res_tx, res_rx) = oneshot::channel();
        self.send_channel
            .send(HandleMessage::SendUdp {
                source_port: self.local_port,
                destination_port,
                data,
                res: res_tx,
            })
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "adapter closed"))?;
        match res_rx.await {
            Ok(r) => r,
            Err(_) => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "adapter closed",
            )),
        }
    }
}

impl Drop for UdpSocketHandle {
    fn drop(&mut self) {
        let _ = self.send_channel.send(HandleMessage::UnbindUdp {
            port: self.local_port,
        });
    }
}
