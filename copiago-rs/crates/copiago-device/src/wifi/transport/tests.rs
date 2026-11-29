use std::{
    net::{IpAddr, Ipv6Addr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
};

use idevice::tcp::{
    adapter::Adapter,
    packets::{Ipv6Packet, ProtocolNumber, TcpFlags, TcpPacket},
    stream::AdapterStream,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf, duplex},
    sync::Notify,
};

use super::*;

#[tokio::test]
async fn close_releases_both_streams_during_a_pending_adapter_connect() {
    let (data, mut data_peer) = duplex(1024);
    let (control, mut control_peer) = duplex(1024);
    let (stream, lifetime) = Transport::new(data, control);
    let mut adapter = Adapter::new(
        Box::new(stream),
        Ipv6Addr::LOCALHOST.into(),
        Ipv6Addr::LOCALHOST.into(),
    )
    .to_async_handle();

    let pending = tokio::spawn(async move { adapter.connect(5000).await });
    let mut syn = [0; 256];
    assert_ne!(
        timeout(Duration::from_secs(1), data_peer.read(&mut syn))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let mut byte = [0];
    assert!(
        timeout(Duration::ZERO, control_peer.read(&mut byte))
            .await
            .is_err()
    );

    lifetime.close().await.unwrap();
    assert!(pending.await.unwrap().is_err());
    assert_eq!(data_peer.read(&mut byte).await.unwrap(), 0);
    assert_eq!(control_peer.read(&mut byte).await.unwrap(), 0);
}

#[tokio::test]
async fn loss_of_data_transport_releases_control_while_handle_is_alive() {
    let (data, data_peer) = duplex(1024);
    let (control, mut control_peer) = duplex(1024);
    let (stream, lifetime) = Transport::new(data, control);
    let mut adapter = Adapter::new(
        Box::new(stream),
        Ipv6Addr::LOCALHOST.into(),
        Ipv6Addr::LOCALHOST.into(),
    )
    .to_async_handle();
    drop(data_peer);

    assert_eq!(
        timeout(Duration::from_secs(1), control_peer.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert!(adapter.connect(5000).await.is_err());
    lifetime.close().await.unwrap();
}

/// Without an MSS option in the SYN, the iPhone sends 1220-byte segments however
/// large the tunnel MTU is. The patched jktcp in vendor/jktcp can advertise one;
/// USB opts in, while Wi-Fi keeps upstream's SYN.
#[tokio::test]
async fn syn_advertises_an_mss_only_when_requested() {
    for advertised in [Some(15_940), None] {
        let (transport, mut peer) = duplex(1024);
        let mut adapter = Adapter::new(
            Box::new(transport),
            Ipv6Addr::LOCALHOST.into(),
            Ipv6Addr::LOCALHOST.into(),
        );
        adapter.set_mss(16_000 - 60);
        adapter.set_advertised_mss(advertised);
        let mut adapter = adapter.to_async_handle();
        let pending = tokio::spawn(async move { adapter.connect(5000).await });

        let mut packet = [0; 256];
        let read = timeout(Duration::from_secs(1), peer.read(&mut packet))
            .await
            .unwrap()
            .unwrap();
        // A 40-byte IPv6 header, then TCP with its data offset in the high nibble of byte 12.
        let tcp = &packet[40..read];
        assert_eq!(tcp[13] & 0x02, 0x02, "SYN flag");
        let options = &tcp[20..usize::from(tcp[12] >> 4) * 4];
        assert_eq!(options.first() == Some(&2), advertised.is_some());
        if let Some(mss) = advertised {
            let [high, low] = mss.to_be_bytes();
            assert_eq!(&options[..4], [2, 4, high, low]);
        }
        assert!(options.windows(2).any(|option| option == [3, 3]));
        pending.abort();
    }
}

#[derive(Debug)]
struct StallableTransport {
    inner: DuplexStream,
    stall_write: Arc<AtomicBool>,
    stall_entered: Arc<Notify>,
    write_waker: Arc<Mutex<Option<Waker>>>,
}

impl StallableTransport {
    fn new(
        inner: DuplexStream,
    ) -> (
        Self,
        Arc<AtomicBool>,
        Arc<Notify>,
        Arc<Mutex<Option<Waker>>>,
    ) {
        let stall_write = Arc::new(AtomicBool::new(false));
        let stall_entered = Arc::new(Notify::new());
        let write_waker = Arc::new(Mutex::new(None));
        (
            Self {
                inner,
                stall_write: Arc::clone(&stall_write),
                stall_entered: Arc::clone(&stall_entered),
                write_waker: Arc::clone(&write_waker),
            },
            stall_write,
            stall_entered,
            write_waker,
        )
    }
}

impl AsyncRead for StallableTransport {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for StallableTransport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.stall_write.load(Ordering::Acquire) {
            *self.write_waker.lock().unwrap() = Some(cx.waker().clone());
            self.stall_entered.notify_one();
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.stall_write.load(Ordering::Acquire) {
            *self.write_waker.lock().unwrap() = Some(cx.waker().clone());
            self.stall_entered.notify_one();
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn read_ip6_tcp(peer: &mut DuplexStream) -> TcpPacket {
    let mut header = [0u8; 40];
    timeout(Duration::from_secs(1), peer.read_exact(&mut header))
        .await
        .expect("timed out waiting for IPv6 header")
        .unwrap();
    assert_eq!(header[0] >> 4, 6, "expected IPv6 packet");
    assert_eq!(header[6], ProtocolNumber::Tcp as u8, "expected TCP payload");
    let len = usize::from(u16::from_be_bytes([header[4], header[5]]));
    let mut payload = vec![0u8; len];
    timeout(Duration::from_secs(1), peer.read_exact(&mut payload))
        .await
        .expect("timed out waiting for TCP payload")
        .unwrap();
    TcpPacket::parse(&payload).unwrap()
}

async fn send_ip6_tcp(
    peer: &mut DuplexStream,
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: TcpFlags,
    payload: &[u8],
) {
    let tcp = TcpPacket::create(
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        src_port,
        dst_port,
        seq,
        ack,
        flags,
        65535,
        &[],
        payload,
    );
    let ip = Ipv6Packet::create(
        Ipv6Addr::LOCALHOST,
        Ipv6Addr::LOCALHOST,
        ProtocolNumber::Tcp,
        64,
        &tcp,
    );
    peer.write_all(&ip).await.unwrap();
}

#[tokio::test]
async fn cancelled_write_buffer_flush_does_not_duplicate_bytes() {
    let (stream_end, mut peer) = duplex(65536);
    let (transport, stall_write, stall_entered, write_waker) = StallableTransport::new(stream_end);
    let mut adapter = Adapter::new(
        Box::new(transport),
        Ipv6Addr::LOCALHOST.into(),
        Ipv6Addr::LOCALHOST.into(),
    );

    let handshake = tokio::spawn(async move {
        let syn = read_ip6_tcp(&mut peer).await;
        assert!(syn.flags.syn);
        let peer_seq = 1000;
        let expected_host_seq = syn.sequence_number.wrapping_add(1);
        send_ip6_tcp(
            &mut peer,
            syn.destination_port,
            syn.source_port,
            peer_seq,
            expected_host_seq,
            TcpFlags {
                syn: true,
                ack: true,
                ..Default::default()
            },
            &[],
        )
        .await;
        let ack = read_ip6_tcp(&mut peer).await;
        assert!(ack.flags.ack && ack.payload.is_empty());
        (peer, syn.source_port, expected_host_seq)
    });

    let mut stream = AdapterStream::connect(&mut adapter, 5000).await.unwrap();
    let (mut peer, host_port, expected_host_seq) = handshake.await.unwrap();

    stall_write.store(true, Ordering::Release);
    tokio::select! {
        result = stream.psh(b"ABCD") => panic!("stalled write unexpectedly completed: {result:?}"),
        _ = stall_entered.notified() => {}
    }

    stall_write.store(false, Ordering::Release);
    if let Some(waker) = write_waker.lock().unwrap().take() {
        waker.wake();
    }
    stream.psh(&[]).await.unwrap();

    let first = read_ip6_tcp(&mut peer).await;
    assert_eq!(first.destination_port, 5000);
    assert_eq!(first.source_port, host_port);
    assert_eq!(first.sequence_number, expected_host_seq);
    assert_eq!(first.payload, b"ABCD");

    let mut extra = [0u8; 256];
    assert!(
        timeout(Duration::from_millis(50), peer.read(&mut extra))
            .await
            .is_err(),
        "cancelled flush must not transmit the same bytes twice"
    );
}

#[tokio::test]
async fn stalled_connect_does_not_block_existing_stream() {
    let (stream_end, mut peer) = duplex(65536);
    let adapter = Adapter::new(
        Box::new(stream_end),
        Ipv6Addr::LOCALHOST.into(),
        Ipv6Addr::LOCALHOST.into(),
    )
    .to_async_handle();

    let mut connect_a = adapter.clone();
    let task_a = tokio::spawn(async move { connect_a.connect(5000).await });

    let syn_a = read_ip6_tcp(&mut peer).await;
    assert_eq!(syn_a.destination_port, 5000);
    let mut peer_seq_a = 2000u32;
    let host_seq_a = syn_a.sequence_number.wrapping_add(1);
    send_ip6_tcp(
        &mut peer,
        5000,
        syn_a.source_port,
        peer_seq_a,
        host_seq_a,
        TcpFlags {
            syn: true,
            ack: true,
            ..Default::default()
        },
        &[],
    )
    .await;
    peer_seq_a = peer_seq_a.wrapping_add(1);
    let ack_a = read_ip6_tcp(&mut peer).await;
    assert!(ack_a.flags.ack);
    let mut stream_a = task_a.await.unwrap().unwrap();

    // Start a second connection whose peer never sends SYN-ACK.
    let mut connect_b = adapter.clone();
    let task_b = tokio::spawn(async move { connect_b.connect(5001).await });
    let syn_b = read_ip6_tcp(&mut peer).await;
    assert_eq!(syn_b.destination_port, 5001);

    // Existing stream A must keep sending and receiving without waiting for B's 10s SYN timeout.
    stream_a.write_all(b"ping").await.unwrap();
    let data_a = loop {
        let pkt = read_ip6_tcp(&mut peer).await;
        if pkt.destination_port == 5000 && !pkt.payload.is_empty() {
            break pkt;
        }
    };
    assert_eq!(data_a.payload, b"ping");

    send_ip6_tcp(
        &mut peer,
        5000,
        syn_a.source_port,
        peer_seq_a,
        data_a.sequence_number.wrapping_add(4),
        TcpFlags {
            psh: true,
            ack: true,
            ..Default::default()
        },
        b"pong",
    )
    .await;
    let mut buf = [0u8; 4];
    timeout(Duration::from_secs(1), stream_a.read_exact(&mut buf))
        .await
        .expect("stream A read must not be blocked by pending connect B")
        .unwrap();
    assert_eq!(&buf, b"pong");

    task_b.abort();
}

#[tokio::test]
async fn cancelled_connect_closes_late_syn_ack_without_leaking() {
    let (stream_end, mut peer) = duplex(65536);
    let adapter = Adapter::new(
        Box::new(stream_end),
        Ipv6Addr::LOCALHOST.into(),
        Ipv6Addr::LOCALHOST.into(),
    )
    .to_async_handle();

    let mut pending = adapter.clone();
    let task = tokio::spawn(async move { pending.connect(5002).await });

    let syn = read_ip6_tcp(&mut peer).await;
    assert_eq!(syn.destination_port, 5002);

    // Cancel the connect caller (drops res_rx) before SYN-ACK arrives.
    task.abort();
    let _ = task.await;

    // Peer responds with a late SYN-ACK; the adapter must immediately close the unwanted stream.
    send_ip6_tcp(
        &mut peer,
        5002,
        syn.source_port,
        3000,
        syn.sequence_number.wrapping_add(1),
        TcpFlags {
            syn: true,
            ack: true,
            ..Default::default()
        },
        &[],
    )
    .await;

    let mut saw_fin = false;
    for _ in 0..4 {
        let pkt = read_ip6_tcp(&mut peer).await;
        if pkt.destination_port == 5002 && pkt.flags.fin {
            saw_fin = true;
            break;
        }
    }
    assert!(saw_fin, "abandoned connect must send FIN on late SYN-ACK");
}
