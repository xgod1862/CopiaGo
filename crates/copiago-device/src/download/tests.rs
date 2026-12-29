use super::*;
use jktcp::adapter::Adapter;

#[tokio::test]
async fn a_manifest_requires_exactly_one_v2_marker_but_a_legacy_download_does_not() {
    let path = "/copiago/v2/token";
    for (headers, expected) in [
        ("", Err(Error::ShortcutVersion)),
        ("X-CopiaGo-Protocol: 1\r\n", Err(Error::ShortcutVersion)),
        ("x-copiago-protocol: 2\r\n", Ok(None)),
        (
            "X-CopiaGo-Protocol: 2\r\nx-copiago-shortcut-version: 1.2.0\r\n",
            Ok(Some([1, 2, 0])),
        ),
        (
            "X-CopiaGo-Protocol: 2\r\nX-CopiaGo-Shortcut-Version: 1.02.0\r\n",
            Ok(None),
        ),
        (
            "X-CopiaGo-Protocol: 2\r\nX-CopiaGo-Shortcut-Version: 1.2.0\r\nX-CopiaGo-Shortcut-Version: 1.2.0\r\n",
            Ok(None),
        ),
        (
            "X-CopiaGo-Protocol: 2\r\nX-CopiaGo-Protocol: 2\r\n",
            Err(Error::InvalidRequest),
        ),
    ] {
        let input = format!("GET {path} HTTP/1.1\r\n{headers}\r\n");
        assert_eq!(
            validate_request(&mut input.as_bytes(), path).await,
            expected
        );
    }
    assert!(
        validate_request(&mut &b"GET /legacy HTTP/1.1\r\n\r\n"[..], "/legacy")
            .await
            .is_ok()
    );
}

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
    assert!(
        t.summary()
            .contains("step=await_ack transport_result=Stalled")
    );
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
    assert!(
        t.summary()
            .contains("step=await_ack transport_result=Disconnected")
    );
    drop(t);
    let mut t = Transfer::new(1, 8, &mut noop);
    assert_eq!(
        t.send(&mut sink, &mut tokio::io::empty(), "x", watch::channel(0).1)
            .await,
        Err(Error::Read)
    );
    t.outcome = Some(Err(Error::Read));
    assert!(
        t.summary()
            .contains("step=source_read transport_result=Read")
    );
}

#[tokio::test]
async fn multi_device_downloads_isolate_identical_tunnel_endpoints() {
    // Same addresses, port, path, task ID and size. Only the adapters and
    // payloads differ. Hold both reservations open before either client dials.
    let ready = tokio::sync::Barrier::new(2);
    let exchange = async |byte: u8| {
        let (a, b) = tokio::io::duplex(1024 * 1024);
        let host = "fd11::2".parse().unwrap();
        let peer = "fd11::1".parse().unwrap();
        let computer = Adapter::new(Box::new(a), host, peer).to_async_handle();
        let mut phone = Adapter::new(Box::new(b), peer, host).to_async_handle();
        let port = 51000;
        let listener = computer.relisten_once(port).await.unwrap();
        ready.wait().await;
        let body = vec![byte; 64 * 1024];
        let size = body.len() as u64;
        let server = async {
            let (mut stream, acks) = listener.accept().await.unwrap();
            let mut acknowledged = 0;
            let mut emit = |p: UploadProgress| acknowledged = p.acknowledged;
            let mut transfer = Transfer::new(1, size, &mut emit);
            transfer
                .serve(&mut stream, "/same", &mut body.as_slice(), "same.bin", acks)
                .await
                .unwrap();
            transfer.outcome = Some(Ok(()));
            drop(transfer);
            assert_eq!(acknowledged, size);
        };
        let client = async {
            let mut stream = phone.connect(port).await.unwrap();
            stream
                .write_all(b"GET /same HTTP/1.1\r\nHost: [fd11::2]\r\n\r\n")
                .await
                .unwrap();
            stream.flush().await.unwrap();
            let header = response("same.bin", size);
            let mut received = vec![0; header.len() + body.len()];
            stream.read_exact(&mut received).await.unwrap();
            assert_eq!(&received[..header.len()], header.as_bytes());
            assert!(received[header.len()..] == body);
        };
        tokio::join!(server, client);
    };
    timeout(Duration::from_secs(15), async {
        tokio::join!(exchange(b'A'), exchange(b'B'))
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn passive_downloads_share_a_tunnel_and_only_count_body_acks() {
    let (a, b) = tokio::io::duplex(1024 * 1024);
    let host = "fd11::2".parse().unwrap();
    let peer = "fd11::1".parse().unwrap();
    let computer = Adapter::new(Box::new(a), host, peer).to_async_handle();
    let mut phone = Adapter::new(Box::new(b), peer, host).to_async_handle();
    drop(computer.listen_once().await.unwrap());
    for n in [WINDOW as usize + 1853, 0, 1024] {
        let listener = computer.listen_once().await.unwrap();
        let port = listener.port();
        let source: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
        let server = async {
            let (mut stream, acks) = listener.accept().await.unwrap();
            let mut reports = Vec::new();
            let mut emit = |p| reports.push(p);
            let mut t = Transfer::new(1, n as u64, &mut emit);
            t.serve(&mut stream, "/a", &mut source.as_slice(), "test.bin", acks)
                .await
                .unwrap();
            t.outcome = Some(Ok(()));
            assert!(t.peak <= WINDOW);
            let step = if n == 0 {
                "header_confirmed"
            } else {
                "body_confirmed"
            };
            assert!(
                t.summary()
                    .contains(&format!("step={step} transport_result=ok"))
            );
            assert!(t.summary().ends_with("save=unconfirmed"));
            assert!(t.clean_save_summary().is_none());
            assert!(!t.summary().contains("test.bin"));
            drop(t);
            if n == 0 {
                assert_eq!(reports.len(), 1);
                assert_eq!(reports[0].bytes_per_second, 0);
            }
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
    assert!(line.contains("id=17 stage=end step=await_ack transport_result=session_ended"));
    assert!(line.contains("task_ms=3500 stream_ms=500 avg_bytes_per_second=1024"));
    assert!(line.contains("total=1024 sent=1024 acknowledged=512"));
    assert!(line.ends_with("save=unconfirmed"));
    assert!(!line.contains("elapsed_ms="));
    assert!(!line.contains(" item="));
    task.item = Some(17);
    assert!(
        task.summary()
            .contains("transport_result=session_ended item=17 ")
    );
}

#[tokio::test(start_paused = true)]
async fn empty_response_requires_every_header_byte_even_on_disconnect() {
    let name = "空白.txt";
    let header = response(name, 0);
    assert!(header.contains("Content-Length: 0\r\n"));
    assert!(header.contains("filename*=UTF-8''%E7%A9%BA%E7%99%BD.txt"));
    let last = header.len() as u64;
    for (ack, expected) in [
        (0, Err(Error::Disconnected)),
        (last - 1, Err(Error::Disconnected)),
        (last, Ok(())),
    ] {
        let (tx, rx) = watch::channel(ack);
        drop(tx);
        let mut output = Vec::new();
        let mut noop = |_| {};
        let mut t = Transfer::new(1, 0, &mut noop);
        let result = t.send(&mut output, &mut tokio::io::empty(), name, rx).await;
        assert_eq!(result, expected);
        assert_eq!(output, header.as_bytes());
    }
}

#[tokio::test(start_paused = true)]
async fn empty_response_waits_for_last_ack_or_times_out() {
    let mut noop = |_| {};
    let n = response("x", 0).len() as u64;
    let mut t = Transfer::new(2, 0, &mut noop);
    let (tx, rx) = watch::channel(n - 1);
    let mut sink = tokio::io::sink();
    let mut source = tokio::io::empty();
    {
        let mut sending = std::pin::pin!(t.send(&mut sink, &mut source, "x", rx));
        assert!(timeout(Duration::from_secs(1), &mut sending).await.is_err());
        tx.send(n).unwrap();
        sending.await.unwrap();
    }
    assert_eq!(t.step, "header_confirmed");
    drop(t);
    let mut t = Transfer::new(3, 0, &mut noop);
    let (_tx, rx) = watch::channel(n - 1);
    let result = t.send(&mut sink, &mut source, "x", rx).await;
    assert_eq!(result, Err(Error::Stalled));
    t.outcome = Some(result);
    assert!(
        t.summary()
            .contains("step=await_header_ack transport_result=Stalled")
    );
    assert!(t.summary().contains("total=0 sent=0 acknowledged=0"));
}

#[tokio::test]
async fn rejected_last_write_is_not_a_complete_response() {
    for size in [0, 4, BLOCK as u64 + 1] {
        let receipt = SaveReceipt::new(false);
        let mut noop = |_| {};
        let mut task = Transfer::new(1, size, &mut noop);
        task.receipt = Some(receipt.clone());
        let (_tx, rx) = watch::channel(0);
        let space = if size == 0 {
            0
        } else {
            response("x", size).len() + if size > BLOCK as u64 { BLOCK } else { 0 }
        };
        let mut output = vec![0; space];
        let result = task
            .send(
                &mut std::io::Cursor::new(output.as_mut_slice()),
                &mut tokio::io::repeat(1),
                "x",
                rx,
            )
            .await;
        assert_eq!(result, Err(Error::Disconnected));
        assert!(!receipt.may_have_arrived());
    }
}

#[tokio::test]
async fn cancelling_before_the_final_write_blocks_it_even_if_the_worker_resumes() {
    for size in [0, 4] {
        let receipt = SaveReceipt::new(false);
        receipt.cancel();
        let mut noop = |_| {};
        let mut task = Transfer::new(1, size, &mut noop);
        task.receipt = Some(receipt.clone());
        let (_tx, rx) = watch::channel(0);
        let mut output = Vec::new();
        let result = task
            .send(&mut output, &mut tokio::io::repeat(1), "x", rx)
            .await;
        assert_eq!(result, Err(Error::Cancelled));
        assert_eq!(
            output.len(),
            if size == 0 {
                0
            } else {
                response("x", size).len()
            }
        );
        assert!(!receipt.may_have_arrived());
    }
}

/// The tunnel may have accepted the final block before the write future is flushed.
#[tokio::test(start_paused = true)]
async fn cancellation_during_final_flush_does_not_imply_non_delivery() {
    use std::{
        io,
        pin::Pin,
        task::{Context, Poll},
    };
    struct DelayedFlush(usize);
    impl AsyncWrite for DelayedFlush {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.0 -= 1;
            Poll::Ready(Ok(bytes.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.0 == 0 {
                Poll::Pending
            } else {
                Poll::Ready(Ok(()))
            }
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }
    for (size, writes, possible) in [(0, 1, true), (4, 2, true), (4, 1, false)] {
        let receipt = SaveReceipt::new(false);
        let mut noop = |_| {};
        let mut task = Transfer::new(1, size, &mut noop);
        task.receipt = Some(receipt.clone());
        let (_tx, rx) = watch::channel(0);
        let mut writer = DelayedFlush(writes);
        let mut data = tokio::io::repeat(1);
        assert!(
            timeout(
                Duration::from_millis(1),
                task.send(&mut writer, &mut data, "x", rx)
            )
            .await
            .is_err()
        );
        assert_eq!(receipt.may_have_arrived(), possible);
        assert_eq!(receipt.prevent_final_write(), !possible);
        assert!(!receipt.sent());
    }
}
