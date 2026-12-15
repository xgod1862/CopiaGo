use super::*;
use idevice::tcp::adapter::Adapter;

#[tokio::test]
async fn accepts_only_the_issued_full_download_and_escapes_the_name() {
    for bad in [
        "HEAD /a HTTP/1.1",
        "GET /b HTTP/1.1",
        "GET /a?b HTTP/1.1",
        "GET /a HTTP/1.1\r\nRange: bytes=9-",
        "GET /a HTTP/1.1\r\nBad",
    ] {
        let input = format!("{bad}\r\n\r\n");
        assert_eq!(
            validate_request(&mut input.as_bytes(), "/a").await,
            Err(Error::InvalidRequest)
        );
    }
    assert_eq!(
        validate_request(&mut &[b'a'; 8500][..], "/a").await,
        Err(Error::InvalidRequest)
    );
    validate_request(
        &mut &b"GET /a HTTP/1.1\r\nHost: [fd11::2]\r\n\r\n"[..],
        "/a",
    )
    .await
    .unwrap();
    let header = response("中 文\r\n\".mp4", 5 << 30);
    assert!(header.contains("filename*=UTF-8''%E4%B8%AD%20%E6%96%87%0D%0A%22.mp4"));
    assert!(header.contains("Content-Length: 5368709120\r\n"));
    assert_eq!(header.lines().count(), 7);
    assert_eq!(
        escape("http://[fd11::2]:123/ab"),
        "http%3A%2F%2F%5Bfd11%3A%3A2%5D%3A123%2Fab"
    );
}

#[tokio::test(start_paused = true)]
async fn bounded_without_acks_and_no_false_success_on_a_short_read_or_disconnect() {
    let mut sink = tokio::io::sink();
    let mut noop = |_| {};
    let mut t = Transfer::new(1, 1 << 33, &mut noop);
    let (_tx, rx) = watch::channel(0);
    assert_eq!(
        t.send(&mut sink, &mut tokio::io::repeat(0), "x", rx).await,
        Err(Error::Stalled)
    );
    assert!(t.sent > 0 && t.sent <= WINDOW && t.peak <= WINDOW);
    assert_eq!(t.confirmed, 0);
    t.outcome = Some(Err(Error::Stalled));
    assert!(t.summary().contains("step=await_ack result=Stalled"));
    drop(t);
    let (tx, rx) = watch::channel(response("x", 8).len() as u64 + 7);
    drop(tx);
    let mut t = Transfer::new(1, 8, &mut noop);
    assert_eq!(
        t.send(&mut sink, &mut tokio::io::repeat(0), "x", rx).await,
        Err(Error::Disconnected)
    );
    assert_eq!(t.confirmed, 7);
    t.outcome = Some(Err(Error::Disconnected));
    assert!(t.summary().contains("step=await_ack result=Disconnected"));
    drop(t);
    let mut t = Transfer::new(1, 8, &mut noop);
    assert_eq!(
        t.send(&mut sink, &mut tokio::io::empty(), "x", watch::channel(0).1)
            .await,
        Err(Error::Read)
    );
    t.outcome = Some(Err(Error::Read));
    assert!(t.summary().contains("step=source_read result=Read"));
}

#[tokio::test]
async fn two_passive_downloads_share_a_tunnel_and_only_count_body_acks() {
    let (a, b) = tokio::io::duplex(1024 * 1024);
    let host = "fd11::2".parse().unwrap();
    let peer = "fd11::1".parse().unwrap();
    let computer = Adapter::new(Box::new(a), host, peer).to_async_handle();
    let mut phone = Adapter::new(Box::new(b), peer, host).to_async_handle();
    drop(computer.listen_once().await.unwrap());
    for n in [WINDOW as usize + 1853, 1024] {
        let listener = computer.listen_once().await.unwrap();
        let port = listener.port();
        let source: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
        let server = async {
            let (mut stream, acks) = listener.accept().await.unwrap();
            validate_request(&mut stream, "/a").await.unwrap();
            let mut reports = Vec::new();
            let mut emit = |p| reports.push(p);
            let mut t = Transfer::new(1, n as u64, &mut emit);
            t.send(&mut stream, &mut source.as_slice(), "test.bin", acks)
                .await
                .unwrap();
            t.outcome = Some(Ok(()));
            assert!(t.peak <= WINDOW);
            assert!(t.summary().contains("step=body_confirmed result=ok"));
            assert!(!t.summary().contains("test.bin"));
            drop(t);
            assert_eq!(reports.first().unwrap().acknowledged, 0);
            assert_eq!(reports.last().unwrap().acknowledged, n as u64);
        };
        let client = async {
            let mut stream = phone.connect(port).await.unwrap();
            stream
                .write_all(b"GET /a HTTP/1.1\r\nHost: [fd11::2]\r\n\r\n")
                .await
                .unwrap();
            stream.flush().await.unwrap();
            let header = response("test.bin", n as u64);
            let mut received = vec![0; n + header.len()];
            stream.read_exact(&mut received).await.unwrap();
            assert_eq!(&received[..header.len()], header.as_bytes());
            assert_eq!(&received[header.len()..], source.as_slice());
        };
        timeout(Duration::from_secs(15), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn diagnostics_separate_wait_and_body_time_even_when_a_session_ends() {
    let mut noop = |_| {};
    let mut task = Transfer::new(17, 1024, &mut noop);
    tokio::time::advance(Duration::from_secs(3)).await;
    task.body_started = Some(Instant::now());
    task.step = "await_ack";
    task.sent = 1024;
    task.confirmed = 512;
    tokio::time::advance(Duration::from_millis(500)).await;
    let line = task.summary();
    assert!(line.contains("id=17 stage=end step=await_ack result=session_ended"));
    assert!(line.contains("task_ms=3500 stream_ms=500 avg_bytes_per_second=1024"));
    assert!(line.contains("total=1024 sent=1024 acknowledged=512"));
    assert!(line.ends_with("save=unconfirmed"));
    assert!(!line.contains("elapsed_ms="));
}
