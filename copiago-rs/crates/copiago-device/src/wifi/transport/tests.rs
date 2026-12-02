use std::{
    net::{IpAddr, Ipv6Addr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
};

use idevice::tcp::{
    adapter::{Adapter, TcpDiagnosticEvent},
    packets::{Ipv6Packet, ProtocolNumber, TcpFlags, TcpPacket, icmpv6_packet_too_big, mss_option},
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
    control: StallControl,
}

#[derive(Clone, Debug)]
struct StallControl {
    stall_write: Arc<AtomicBool>,
    stall_entered: Arc<Notify>,
    write_waker: Arc<Mutex<Option<Waker>>>,
}

impl StallableTransport {
    fn new(inner: DuplexStream) -> (Self, StallControl) {
        let control = StallControl {
            stall_write: Arc::new(AtomicBool::new(false)),
            stall_entered: Arc::new(Notify::new()),
            write_waker: Arc::new(Mutex::new(None)),
        };
        (
            Self {
                inner,
                control: control.clone(),
            },
            control,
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
        if self.control.stall_write.load(Ordering::Acquire) {
            *self.control.write_waker.lock().unwrap() = Some(cx.waker().clone());
            self.control.stall_entered.notify_one();
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.control.stall_write.load(Ordering::Acquire) {
            *self.control.write_waker.lock().unwrap() = Some(cx.waker().clone());
            self.control.stall_entered.notify_one();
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
    let (transport, control) = StallableTransport::new(stream_end);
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

    control.stall_write.store(true, Ordering::Release);
    tokio::select! {
        result = stream.psh(b"ABCD") => panic!("stalled write unexpectedly completed: {result:?}"),
        _ = control.stall_entered.notified() => {}
    }

    control.stall_write.store(false, Ordering::Release);
    if let Some(waker) = control.write_waker.lock().unwrap().take() {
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

const TEST_HOST_IP: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1);
const TEST_PEER_IP: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 2);

async fn read_ip6_raw(peer: &mut DuplexStream) -> Vec<u8> {
    let mut header = [0u8; 40];
    timeout(Duration::from_secs(5), peer.read_exact(&mut header))
        .await
        .expect("timed out waiting for IPv6 header")
        .unwrap();
    assert_eq!(header[0] >> 4, 6, "expected IPv6 packet");
    let len = usize::from(u16::from_be_bytes([header[4], header[5]]));
    let mut full = Vec::with_capacity(40 + len);
    full.extend_from_slice(&header);
    full.resize(40 + len, 0);
    timeout(Duration::from_secs(5), peer.read_exact(&mut full[40..]))
        .await
        .expect("timed out waiting for IPv6 payload")
        .unwrap();
    full
}

async fn send_peer_tcp(
    peer: &mut DuplexStream,
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: TcpFlags,
    options: &[u8],
) {
    let tcp = TcpPacket::create(
        IpAddr::V6(TEST_PEER_IP),
        IpAddr::V6(TEST_HOST_IP),
        src_port,
        dst_port,
        seq,
        ack,
        flags,
        65535,
        options,
        &[],
    );
    let ip = Ipv6Packet::create(TEST_PEER_IP, TEST_HOST_IP, ProtocolNumber::Tcp, 64, &tcp);
    peer.write_all(&ip).await.unwrap();
}

/// Workspace-level regression test (executed by Windows CI) covering peer MSS
/// negotiation on concurrent streams and handshake diagnostic recording.
#[tokio::test(start_paused = true)]
async fn upload_segments_respect_peer_and_tunnel_mss() {
    let (stream_end, mut peer) = duplex(1 << 17);
    let mut adapter = Adapter::new(
        Box::new(stream_end),
        TEST_HOST_IP.into(),
        TEST_PEER_IP.into(),
    );
    adapter.set_mss(15_940).set_advertised_mss(Some(15_940));
    let mut handle = adapter.to_async_handle();

    let upload: Vec<u8> = (0..20_000).map(|i| (i % 251) as u8).collect();
    let cases: [(&[u8], Option<u16>, usize, u16); 4] = [
        (&[1, 3, 3, 8, 2, 4, 0x05, 0xa0], Some(1440), 1440, 5100),
        (&[], None, 1220, 5101),
        (&[2, 4, 0, 0], None, 1220, 5102),
        (&[2, 4, 0x50, 0x00], Some(20_480), 15_940, 5103),
    ];

    let mut opened = Vec::new();
    for (options, expected_adv, expected_limit, port) in cases {
        let mut h = handle.clone();
        let connect = tokio::spawn(async move { h.connect(port).await.unwrap() });
        let syn_raw = read_ip6_raw(&mut peer).await;
        let syn = TcpPacket::parse(&syn_raw[40..]).unwrap();
        assert!(syn.flags.syn);
        let base_seq = syn.sequence_number.wrapping_add(1);
        send_peer_tcp(
            &mut peer,
            port,
            syn.source_port,
            1000,
            base_seq,
            TcpFlags {
                syn: true,
                ack: true,
                ..Default::default()
            },
            options,
        )
        .await;
        let ack_raw = read_ip6_raw(&mut peer).await;
        assert!(TcpPacket::parse(&ack_raw[40..]).unwrap().flags.ack);
        let stream = connect.await.unwrap();
        let hs = handle.last_handshake().expect("handshake recorded");
        assert_eq!(hs.advertised_peer_mss, expected_adv);
        assert_eq!(hs.effective_mss, expected_limit);
        opened.push((stream, port, syn.source_port, base_seq, expected_limit));
    }

    for (mut stream, port, hp, base_seq, limit) in opened {
        stream.write_all(&upload).await.unwrap();
        stream.flush().await.unwrap();
        let mut got = Vec::new();
        let mut next_seq = base_seq;
        while got.len() < upload.len() {
            let raw = read_ip6_raw(&mut peer).await;
            let pkt = TcpPacket::parse(&raw[40..]).unwrap();
            if pkt.payload.is_empty() {
                continue;
            }
            assert_eq!(pkt.source_port, hp);
            assert_eq!(pkt.destination_port, port);
            assert!(
                pkt.payload.len() <= limit,
                "segment {} exceeded negotiated limit {limit}",
                pkt.payload.len()
            );
            assert_eq!(pkt.sequence_number, next_seq);
            got.extend_from_slice(&pkt.payload);
            next_seq = next_seq.wrapping_add(pkt.payload.len() as u32);
            send_peer_tcp(
                &mut peer,
                port,
                hp,
                1001,
                next_seq,
                TcpFlags {
                    ack: true,
                    ..Default::default()
                },
                &[],
            )
            .await;
        }
        assert_eq!(got, upload);
        drop(stream);
    }
    let _ = handle.close().await;
}

/// Workspace-level regression test: ICMPv6 Packet Too Big shrinks an active upload's MSS
/// and lets the transfer complete even when SYN-ACK advertised a larger MSS.
#[tokio::test(start_paused = true)]
async fn icmpv6_packet_too_big_shrinks_mss_and_recovers_upload() {
    let (stream_end, mut peer) = duplex(1 << 17);
    let mut adapter = Adapter::new(
        Box::new(stream_end),
        TEST_HOST_IP.into(),
        TEST_PEER_IP.into(),
    );
    adapter.set_mss(15_940).set_advertised_mss(Some(15_940));
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    adapter.set_diagnostic_hook(move |ev| events_cb.lock().unwrap().push(ev));
    let mut handle = adapter.to_async_handle();

    let mut h = handle.clone();
    let connect = tokio::spawn(async move { h.connect(5200).await.unwrap() });
    let syn_raw = read_ip6_raw(&mut peer).await;
    let syn = TcpPacket::parse(&syn_raw[40..]).unwrap();
    let base_seq = syn.sequence_number.wrapping_add(1);
    let mss = mss_option(15_940);
    send_peer_tcp(
        &mut peer,
        5200,
        syn.source_port,
        2000,
        base_seq,
        TcpFlags {
            syn: true,
            ack: true,
            ..Default::default()
        },
        &mss,
    )
    .await;
    let _ = read_ip6_raw(&mut peer).await;
    let mut stream = connect.await.unwrap();

    let upload: Vec<u8> = (0..20_000).map(|i| (i % 241) as u8).collect();
    stream.write_all(&upload).await.unwrap();
    stream.flush().await.unwrap();

    let mut received = Vec::new();
    let mut next_seq = base_seq;
    let mut sent_ptb = false;
    while received.len() < upload.len() {
        let raw = read_ip6_raw(&mut peer).await;
        let pkt = TcpPacket::parse(&raw[40..]).unwrap();
        if pkt.payload.is_empty() {
            continue;
        }
        if raw.len() > 1500 {
            if !sent_ptb {
                // The outer sender can be a router. An earlier invalid report must
                // neither lower the limit nor prevent the valid report from taking effect.
                let router = "fd00::ab".parse().unwrap();
                for (sender, mtu) in [(TEST_PEER_IP, 1279), (router, 1500)] {
                    let ptb = icmpv6_packet_too_big(sender, TEST_HOST_IP, mtu, &raw);
                    let ip =
                        Ipv6Packet::create(sender, TEST_HOST_IP, ProtocolNumber::Icmpv6, 64, &ptb);
                    peer.write_all(&ip).await.unwrap();
                }
                sent_ptb = true;
            }
            continue;
        }
        assert!(pkt.payload.len() <= 1440);
        if pkt.sequence_number == next_seq {
            received.extend_from_slice(&pkt.payload);
            next_seq = next_seq.wrapping_add(pkt.payload.len() as u32);
        }
        send_peer_tcp(
            &mut peer,
            5200,
            syn.source_port,
            2001,
            next_seq,
            TcpFlags {
                ack: true,
                ..Default::default()
            },
            &[],
        )
        .await;
    }

    assert_eq!(received, upload);
    assert!(events.lock().unwrap().iter().any(|ev| matches!(
        ev,
        TcpDiagnosticEvent::PacketTooBig {
            reported_mtu: 1500,
            new_mss: 1440,
            ..
        }
    )));
    drop(stream);
    let _ = handle.close().await;
}

/// Workspace-level regression test: a silent MTU black hole (dropping >1280 B IPv6 packets
/// without ICMPv6 PTB) recovers automatically via baseline MSS fallback instead of timing out.
#[tokio::test(start_paused = true)]
async fn silent_mtu_blackhole_falls_back_to_ipv6_min_mss_and_recovers() {
    let (stream_end, mut peer) = duplex(1 << 17);
    let mut adapter = Adapter::new(
        Box::new(stream_end),
        TEST_HOST_IP.into(),
        TEST_PEER_IP.into(),
    );
    adapter.set_mss(15_940).set_advertised_mss(Some(15_940));
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    adapter.set_diagnostic_hook(move |ev| events_cb.lock().unwrap().push(ev));
    let mut handle = adapter.to_async_handle();

    let mut h = handle.clone();
    let connect = tokio::spawn(async move { h.connect(5300).await.unwrap() });
    let syn_raw = read_ip6_raw(&mut peer).await;
    let syn = TcpPacket::parse(&syn_raw[40..]).unwrap();
    let base_seq = syn.sequence_number.wrapping_add(1);
    let mss = mss_option(15_940);
    send_peer_tcp(
        &mut peer,
        5300,
        syn.source_port,
        3000,
        base_seq,
        TcpFlags {
            syn: true,
            ack: true,
            ..Default::default()
        },
        &mss,
    )
    .await;
    let _ = read_ip6_raw(&mut peer).await;
    let mut stream = connect.await.unwrap();

    let upload: Vec<u8> = (0..10_000).map(|i| (i % 239) as u8).collect();
    stream.write_all(&upload).await.unwrap();
    stream.flush().await.unwrap();

    let mut received = Vec::new();
    let mut next_seq = base_seq;
    while received.len() < upload.len() {
        let raw = read_ip6_raw(&mut peer).await;
        let pkt = TcpPacket::parse(&raw[40..]).unwrap();
        if pkt.payload.is_empty() || raw.len() > 1280 {
            continue;
        }
        assert!(pkt.payload.len() <= 1220);
        if pkt.sequence_number == next_seq {
            received.extend_from_slice(&pkt.payload);
            next_seq = next_seq.wrapping_add(pkt.payload.len() as u32);
        }
        send_peer_tcp(
            &mut peer,
            5300,
            syn.source_port,
            3001,
            next_seq,
            TcpFlags {
                ack: true,
                ..Default::default()
            },
            &[],
        )
        .await;
    }

    assert_eq!(received, upload);
    assert!(events.lock().unwrap().iter().any(|ev| matches!(
        ev,
        TcpDiagnosticEvent::MssBlackholeFallback {
            old_mss: 15_940,
            new_mss: 1220,
            ..
        }
    )));
    drop(stream);
    let _ = handle.close().await;
}

/// Workspace-level regression test: partial ACKs trim the head segment and complete upload;
/// total loss emits a timeout diagnostic snapshot that survives connection cleanup.
#[tokio::test(start_paused = true)]
async fn partial_ack_recovers_and_total_timeout_preserves_diagnostic_snapshot() {
    let (stream_end, mut peer) = duplex(1 << 17);
    let mut adapter = Adapter::new(
        Box::new(stream_end),
        TEST_HOST_IP.into(),
        TEST_PEER_IP.into(),
    );
    adapter.set_mss(15_940);
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    adapter.set_diagnostic_hook(move |ev| events_cb.lock().unwrap().push(ev));
    let mut handle = adapter.to_async_handle();

    // Stream 1: partial ACK advances the head segment cleanly.
    let mut h1 = handle.clone();
    let c1 = tokio::spawn(async move { h1.connect_tracked(5400).await.unwrap() });
    let syn1 = TcpPacket::parse(&read_ip6_raw(&mut peer).await[40..]).unwrap();
    let seq1 = syn1.sequence_number.wrapping_add(1);
    let mss = mss_option(15_940);
    send_peer_tcp(
        &mut peer,
        5400,
        syn1.source_port,
        4000,
        seq1,
        TcpFlags {
            syn: true,
            ack: true,
            ..Default::default()
        },
        &mss,
    )
    .await;
    let _ = read_ip6_raw(&mut peer).await;
    let (mut s1, first_receipt) = c1.await.unwrap();
    s1.write_all(&[0x77; 2000]).await.unwrap();
    s1.flush().await.unwrap();

    let first = TcpPacket::parse(&read_ip6_raw(&mut peer).await[40..]).unwrap();
    assert_eq!(first.payload.len(), 2000);
    // Partially ACK 500 bytes, then expect retransmission of the remaining 1500 bytes.
    send_peer_tcp(
        &mut peer,
        5400,
        syn1.source_port,
        4001,
        seq1.wrapping_add(500),
        TcpFlags {
            ack: true,
            ..Default::default()
        },
        &[],
    )
    .await;
    let tail = TcpPacket::parse(&read_ip6_raw(&mut peer).await[40..]).unwrap();
    assert_eq!(tail.sequence_number, seq1.wrapping_add(500));
    assert_eq!(tail.payload.len(), 1500);
    // Acknowledge the full 2000 bytes alongside a 2-byte reply so reading it guarantees
    // the adapter task has processed the ACK before we inspect the snapshot.
    let done_tcp = TcpPacket::create(
        IpAddr::V6(TEST_PEER_IP),
        IpAddr::V6(TEST_HOST_IP),
        5400,
        syn1.source_port,
        4001,
        seq1.wrapping_add(2000),
        TcpFlags {
            psh: true,
            ack: true,
            ..Default::default()
        },
        65535,
        &[],
        b"ok",
    );
    let done_ip = Ipv6Packet::create(
        TEST_PEER_IP,
        TEST_HOST_IP,
        ProtocolNumber::Tcp,
        64,
        &done_tcp,
    );
    peer.write_all(&done_ip).await.unwrap();
    let mut ack_reply = [0u8; 2];
    timeout(Duration::from_secs(5), s1.read_exact(&mut ack_reply))
        .await
        .expect("timed out waiting for peer ack reply")
        .unwrap();
    assert_eq!(&ack_reply, b"ok");
    let partial_snap = handle.snapshot().await.expect("live snapshot");
    assert_eq!(partial_snap.partial_acks, 1);
    assert_eq!(partial_snap.bytes_acked, 2000);
    drop(s1);
    // Drain ACK for "ok" and FIN for stream 1 before starting stream 2.
    loop {
        let pkt = TcpPacket::parse(&read_ip6_raw(&mut peer).await[40..]).unwrap();
        if pkt.destination_port == 5400 && pkt.flags.fin {
            break;
        }
    }

    // Stream 2: peer drops every data segment -> times out and preserves diagnostic snapshot.
    let mut h2 = handle.clone();
    let c2 = tokio::spawn(async move { h2.connect_tracked(5401).await.unwrap() });
    let syn2 = TcpPacket::parse(&read_ip6_raw(&mut peer).await[40..]).unwrap();
    let seq2 = syn2.sequence_number.wrapping_add(1);
    send_peer_tcp(
        &mut peer,
        5401,
        syn2.source_port,
        5000,
        seq2,
        TcpFlags {
            syn: true,
            ack: true,
            ..Default::default()
        },
        &mss,
    )
    .await;
    let _ = read_ip6_raw(&mut peer).await;
    let (mut s2, second_receipt) = c2.await.unwrap();
    s2.write_all(&[0x99; 4000]).await.unwrap();
    s2.flush().await.unwrap();

    let drain = tokio::spawn(async move {
        while timeout(Duration::from_secs(20), peer.read(&mut [0u8; 4096]))
            .await
            .is_ok_and(|res| res.is_ok_and(|n| n > 0))
        {}
    });
    let mut buf = [0u8; 16];
    let err = timeout(Duration::from_secs(20), s2.read(&mut buf))
        .await
        .expect("stream should fail on retransmit timeout")
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);

    let timeout_snap = handle
        .snapshot()
        .await
        .expect("timeout snapshot must be preserved");
    // Read the first stream's receipt *after* the second stream failed. A tunnel-wide
    // lookup here would silently attribute stream 2's timeout to stream 1.
    let first = first_receipt.await.unwrap();
    assert_eq!(first.bytes_acked, 2000);
    assert_eq!(first.bytes_in_flight, 0);
    assert_eq!(second_receipt.await.unwrap(), timeout_snap);
    assert_eq!(timeout_snap.head_retries, 5);
    assert!(timeout_snap.blackhole_fallback);
    assert_eq!(timeout_snap.effective_mss, 1220);
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|ev| matches!(ev, TcpDiagnosticEvent::RetransmitTimeout(_)))
    );

    let _ = handle.close().await;
    drain.abort();
}

/// Reopening the image mounter replaces its receipt; opening a different service must not.
#[tokio::test(start_paused = true)]
async fn upload_snapshot_follows_mounter_reconnect_only() {
    use crate::tcp_diag::upload::SetupTransport;
    use idevice::{RsdService, mobile_image_mounter::ImageMounter, provider::RsdProvider, rsd};

    let mounter = 5500;
    let service = rsd::RsdService {
        entitlement: String::new(),
        port: mounter,
        uses_remote_xpc: false,
        features: None,
        service_version: None,
    };
    let rsd = rsd::RsdHandshake {
        services: [(ImageMounter::rsd_service_name().into_owned(), service)].into(),
        protocol_version: 1,
        properties: Default::default(),
        uuid: String::new(),
    };
    let (end, mut peer) = duplex(8192);
    let mut adapter =
        Adapter::new(Box::new(end), TEST_HOST_IP.into(), TEST_PEER_IP.into()).to_async_handle();
    let mut provider = SetupTransport::new(&mut adapter, &rsd);
    assert!(provider.final_snapshot().await.is_none());
    for (port, size) in [(mounter, 3), (mounter, 7), (5501, 15)] {
        let (result, ()) = tokio::join!(provider.connect_to_service_port(port), async {
            let syn = read_ip6_tcp(&mut peer).await;
            send_peer_tcp(
                &mut peer,
                port,
                syn.source_port,
                100,
                syn.sequence_number.wrapping_add(1),
                TcpFlags {
                    syn: true,
                    ack: true,
                    ..Default::default()
                },
                &[],
            )
            .await;
            assert!(read_ip6_tcp(&mut peer).await.flags.ack);
        });
        let mut stream = result.unwrap();
        stream.write_all(&vec![0x55; size]).await.unwrap();
        assert_eq!(read_ip6_tcp(&mut peer).await.payload.len(), size);
        drop(stream);
        assert!(read_ip6_tcp(&mut peer).await.flags.fin);
    }
    assert_eq!(
        provider
            .final_snapshot()
            .await
            .expect("reopened mounter")
            .bytes_sent,
        7
    );
    assert!(provider.final_snapshot().await.is_none());
}
