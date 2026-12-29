use super::*;
#[cfg(not(windows))]
use ::jktcp::adapter::Adapter;
#[cfg(windows)]
use idevice::tcp::adapter::Adapter;
use tokio::time::{advance, sleep};

fn tunnel() -> (AdapterHandle, AdapterHandle) {
    let (a, b) = tokio::io::duplex(65536);
    let pc = "fd11::2".parse().unwrap();
    let phone = "fd11::1".parse().unwrap();
    (
        Adapter::new(Box::new(a), pc, phone).to_async_handle(),
        Adapter::new(Box::new(b), phone, pc).to_async_handle(),
    )
}

// Unit tests without a transfer model an already acknowledged download
// with a zero threshold. Wire-order tests below use actual response bytes.
async fn simulated(pc: &AdapterHandle, receipt: SaveReceipt, threshold: u64) -> Endpoint {
    let download = pc.listen_once().await.unwrap();
    Endpoint::reserve(pc, receipt, &download, threshold)
        .await
        .unwrap()
}

fn confirmed() -> oneshot::Receiver<bool> {
    let (tx, rx) = oneshot::channel();
    tx.send(true).unwrap();
    rx
}

#[tokio::test]
async fn only_the_exact_capability_with_one_explicit_result_is_valid() {
    for bad in [
        "GET /other HTTP/1.1\r\nX-CopiaGo-Save: saved",
        "GET /task?result=saved HTTP/1.1\r\nX-CopiaGo-Save: saved",
        "HEAD /task HTTP/1.1\r\nX-CopiaGo-Save: saved",
        "GET /task HTTP/1.1",
        "GET /task HTTP/1.1\r\nX-CopiaGo-Save: success",
        "GET /task HTTP/1.1\r\nX-CopiaGo-Save: saved\r\nx-copiago-save: failed",
        "GET /task HTTP/1.1\r\nX-CopiaGo-Save: saved\r\nContent-Length: 1",
        "GET /task HTTP/1.1\r\nX-CopiaGo-Save: saved\r\nTransfer-Encoding: chunked",
        "GET /task HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\nGET /task HTTP/1.1",
    ] {
        let req = format!("{bad}\r\n\r\n");
        assert_eq!(
            read_report(&mut req.as_bytes(), "/task", false, false, confirmed()).await,
            Err(Report::Invalid)
        );
    }
    assert_eq!(
        read_report(&mut &[b'A'; 8193][..], "/task", false, false, confirmed()).await,
        Err(Report::Invalid)
    );
}

#[tokio::test(start_paused = true)]
async fn separate_download_and_receipt_streams_share_one_tunnel_and_never_leak_input() {
    let (pc, mut phone) = tunnel();
    let mut previous = String::new();
    for (value, expected) in [
        ("saved", SaveResult::Saved),
        ("failed", SaveResult::Failed),
        ("replay", SaveResult::Unconfirmed),
    ] {
        let receipt = SaveReceipt::new(false);
        let listener = pc.listen_once().await.unwrap();
        let endpoint = Endpoint::reserve(&pc, receipt.clone(), &listener, 6)
            .await
            .unwrap();
        let port = endpoint.listener.port();
        let download_port = listener.port();
        assert_ne!(port, download_port);
        assert_ne!(previous, endpoint.path);
        let uri = endpoint.launch_uri("fd11::2".parse().unwrap(), "private-url", str::to_owned);
        assert!(
            uri.contains("name=CopiaGo保存回执&input=text&text=private-url\nhttp://[fd11::2]:")
        );
        let path = if value == "replay" {
            previous.clone()
        } else {
            endpoint.path.clone()
        };
        previous = endpoint.path.clone();
        let server = endpoint.run(async {
            let (mut file, mut acks) = listener.accept().await.unwrap();
            file.write_all(b"secret").await.unwrap();
            file.flush().await.unwrap();
            acks.wait_for(|n| *n == 6).await.unwrap();
            Ok::<_, ()>(())
        });
        let client = async {
            let mut file = phone.connect(download_port).await.unwrap();
            let mut body = [0; 6];
            file.read_exact(&mut body).await.unwrap();
            assert_eq!(&body, b"secret");
            while !receipt.sent() {
                tokio::task::yield_now().await;
            }
            let mut stream = phone.connect(port).await.unwrap();
            let status = if value == "replay" { "saved" } else { value };
            let request = format!(
                "GET {path} HTTP/1.1\r\nHost: [fd11::2]:{port}\r\nx-copiago-save: {status}\r\n"
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            stream.write_all(b"\r\n").await.unwrap();
            stream.flush().await.unwrap();
            if value != "replay" {
                let mut header = [0; 12];
                stream.read_exact(&mut header).await.unwrap();
                assert_eq!(&header, b"HTTP/1.1 204");
            }
        };
        timeout(WAIT + Duration::from_secs(5), async {
            tokio::join!(server, client).0.unwrap()
        })
        .await
        .unwrap();
        assert_eq!(receipt.result(), Some(expected));
        receipt.cancel();
        assert_eq!(receipt.result(), Some(expected));
        for private in ["secret", "private-url", "fd11", &path] {
            assert!(!receipt.summary().contains(private));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn only_an_ordinary_confirmed_save_can_use_the_compact_log() {
    let receipt = SaveReceipt::new(false);
    receipt.mark_sent();
    tokio::time::advance(Duration::from_millis(250)).await;
    receipt
        .0
        .report
        .set((Report::Saved, Instant::now()))
        .unwrap();
    assert_eq!(receipt.clean_save_wait(), None);
    receipt.0.response.set("confirmed").unwrap();
    assert_eq!(receipt.clean_save_wait(), Some(Duration::from_millis(250)));
    receipt.0.invalid.fetch_add(1, Ordering::Relaxed);
    assert_eq!(receipt.clean_save_wait(), None);
    assert!(receipt.summary().contains("invalid=1"));
}

#[tokio::test(start_paused = true)]
async fn deadline_starts_after_ack_and_includes_partial_request() {
    let (pc, mut phone) = tunnel();
    let receipt = SaveReceipt::new(false);
    let endpoint = simulated(&pc, receipt.clone(), 0).await;
    let port = endpoint.listener.port();
    let task = tokio::spawn(endpoint.run(async {
        sleep(WAIT * 2).await;
        Ok::<_, ()>(())
    }));
    tokio::task::yield_now().await;
    advance(WAIT).await;
    assert_eq!(receipt.result(), None);
    advance(WAIT).await;
    tokio::task::yield_now().await;
    assert!(receipt.sent());
    let mut stream = phone.connect(port).await.unwrap();
    stream.write_all(b"GET /").await.unwrap();
    advance(WAIT).await;
    task.await.unwrap().unwrap();
    assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
    assert!(receipt.summary().contains("reason=Timeout"));
    assert!(!receipt.summary().contains("saved"));
}

#[tokio::test]
async fn cancellation_and_session_drop_close_waiter_without_overstating_delivery() {
    for cancel in [true, false] {
        let (pc, mut phone) = tunnel();
        let receipt = SaveReceipt::new(false);
        let endpoint = simulated(&pc, receipt.clone(), 0).await;
        let port = endpoint.listener.port();
        let task = tokio::spawn(endpoint.run(async { Ok::<_, ()>(()) }));
        tokio::task::yield_now().await;
        assert!(receipt.sent());
        if cancel {
            receipt.cancel();
        }
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
        assert!(
            receipt
                .summary()
                .contains(if cancel { "Cancelled" } else { "Disconnected" })
        );
        drop(pc.listen_once().await.unwrap());
        assert!(!matches!(
            timeout(Duration::from_millis(150), phone.connect(port)).await,
            Ok(Ok(_))
        ));
    }
    let (pc, _phone) = tunnel();
    let receipt = SaveReceipt::new(false);
    let endpoint = simulated(&pc, receipt.clone(), 0).await;
    assert_eq!(endpoint.run(async { Err("read") }).await, Err("read"));
    assert_eq!(receipt.result(), None);
}

#[tokio::test]
async fn callback_results_are_observations_only() {
    let (pc, _phone) = tunnel();
    let endpoint = simulated(&pc, SaveReceipt::new(true), 1).await;
    let uri = endpoint.launch_uri("fd11::2".parse().unwrap(), "test", str::to_owned);
    assert!(uri.starts_with("shortcuts://x-callback-url/run-shortcut?name=CopiaGo回调实验"));
    for (route, report) in [
        ("success", Report::XSuccess),
        ("error", Report::XError),
        ("cancel", Report::XCancel),
    ] {
        assert!(uri.contains(&format!("&x-{route}=")));
        let req =
            format!("GET /task/{route}?result=private HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\n");
        assert_eq!(
            read_report(&mut req.as_bytes(), "/task", true, false, confirmed()).await,
            Ok(report)
        );
        assert_eq!(report.result(), SaveResult::Unconfirmed);
        assert_eq!(
            read_report(&mut req.as_bytes(), "/task", false, false, confirmed()).await,
            Err(Report::Invalid)
        );
    }
}

#[test]
fn probe_requires_both_switches() {
    assert!(!SaveReceipt::configured(false, true, false).is_probe());
    assert!(!SaveReceipt::configured(false, false, false).requested());
    assert!(!SaveReceipt::configured(true, false, false).is_probe());
    assert!(SaveReceipt::configured(true, true, false).is_probe());
    assert_eq!(
        SaveReceipt::from_env().requested(),
        std::env::var("COPIAGO_RECEIPT").as_deref() == Ok("1")
    );
}

#[tokio::test(start_paused = true)]
async fn early_save_cannot_win_but_early_x_cancel_can_be_observed() {
    for probe in [false, true] {
        let (pc, mut phone) = tunnel();
        let receipt = SaveReceipt::new(probe);
        let endpoint = simulated(&pc, receipt.clone(), 1).await;
        let mut stream = phone.connect(endpoint.listener.port()).await.unwrap();
        let route = if probe { "/cancel" } else { "" };
        let request = format!(
            "GET {}{route} HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\n",
            endpoint.path
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let (done, wait) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(endpoint.run(wait));
        timeout(Duration::from_secs(2), async {
            while receipt.0.report.get().is_none() && receipt.0.early.load(Ordering::Relaxed) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(receipt.result(), None);
        done.send(()).unwrap();
        task.await.unwrap().unwrap();
        assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
        assert!(
            receipt
                .summary()
                .contains(if probe { "XCancel" } else { "early=1" })
        );
    }
}

#[tokio::test]
async fn a_valid_request_cannot_override_cancellation_or_an_earlier_receipt() {
    for cancel in [false, true] {
        let (pc, mut phone) = tunnel();
        let receipt = SaveReceipt::new(false);
        let endpoint = simulated(&pc, receipt.clone(), 0).await;
        let port = endpoint.listener.port();
        let req = format!(
            "GET {} HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\n",
            endpoint.path
        );
        let task = tokio::spawn(endpoint.run(async { Ok::<_, ()>(()) }));
        tokio::task::yield_now().await;
        if cancel {
            receipt.cancel();
        }
        let mut stream = phone.connect(port).await.unwrap();
        stream.write_all(req.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        drop(stream);
        assert!(!matches!(
            timeout(Duration::from_millis(150), phone.connect(port)).await,
            Ok(Ok(_))
        ));
        assert_eq!(
            receipt.result(),
            Some(if cancel {
                SaveResult::Unconfirmed
            } else {
                SaveResult::Saved
            })
        );
        assert_eq!(
            receipt.0.report.get().map(|(report, _)| report),
            Some(if cancel {
                &Report::Cancelled
            } else {
                &Report::Saved
            })
        );
    }
}

#[tokio::test(start_paused = true)]
async fn split_early_claim_does_not_become_valid_when_the_last_crlf_arrives_after_ack() {
    let (pc, mut phone) = tunnel();
    let receipt = SaveReceipt::new(false);
    let endpoint = simulated(&pc, receipt.clone(), 1).await;
    let mut stream = phone.connect(endpoint.listener.port()).await.unwrap();
    let request = format!(
        "GET {} HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n",
        endpoint.path
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let (done, wait) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(endpoint.run(wait));
    // With time paused the clock advances only once pending I/O has drained.
    sleep(Duration::from_millis(1)).await;
    done.send(()).unwrap();
    while !receipt.sent() {
        tokio::task::yield_now().await;
    }
    let _ = stream.write_all(b"\r\n").await;
    let _ = stream.flush().await;
    task.await.unwrap().unwrap();
    assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
    assert!(receipt.summary().contains("early=1"));
}

#[tokio::test(start_paused = true)]
async fn stale_path_does_not_prevent_a_valid_report_on_the_issued_port() {
    let (pc, mut phone) = tunnel();
    let receipt = SaveReceipt::new(false);
    let endpoint = simulated(&pc, receipt.clone(), 0).await;
    let port = endpoint.listener.port();
    let path = endpoint.path.clone();
    let task = tokio::spawn(endpoint.run(async { Ok::<_, ()>(()) }));
    tokio::task::yield_now().await;
    let mut stale = phone.connect(port).await.unwrap();
    stale
        .write_all(b"GET /old HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\n")
        .await
        .unwrap();
    stale.flush().await.unwrap();
    let _ = stale.read_u8().await;
    assert!(!task.is_finished());
    let mut current = phone.connect(port).await.unwrap();
    current
        .write_all(format!("GET {path} HTTP/1.1\r\nX-CopiaGo-Save: failed\r\n\r\n").as_bytes())
        .await
        .unwrap();
    current.flush().await.unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(receipt.result(), Some(SaveResult::Failed));
    assert!(receipt.summary().contains("invalid=1"));
}

#[tokio::test(start_paused = true)]
async fn rearming_does_not_move_the_first_ack_deadline() {
    let (pc, mut phone) = tunnel();
    let receipt = SaveReceipt::new(false);
    let endpoint = simulated(&pc, receipt.clone(), 0).await;
    let port = endpoint.listener.port();
    let start = receipt.mark_sent();
    advance(Duration::from_secs(3)).await;
    let task = tokio::spawn(endpoint.run(async { Ok::<_, ()>(()) }));
    tokio::task::yield_now().await;
    assert_eq!(receipt.mark_sent(), start);
    advance(Duration::from_secs(55)).await;
    let mut stale = phone.connect(port).await.unwrap();
    stale
        .write_all(b"GET /old HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\n")
        .await
        .unwrap();
    stale.flush().await.unwrap();
    let _ = stale.read_u8().await;
    assert!(!task.is_finished());
    task.await.unwrap().unwrap();
    assert_eq!(start.elapsed(), WAIT);
    assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
    let summary = receipt.summary();
    assert!(summary.contains("receipt_ms=60000 receipts=0 reason=Timeout invalid=1"));
    assert!(summary.contains("response=none"));
}

#[tokio::test]
async fn rearming_cannot_take_a_reserved_or_active_port() {
    let (pc, mut phone) = tunnel();
    let listener = pc.listen_once().await.unwrap();
    let port = listener.port();
    assert!(
        matches!(pc.relisten_once(49151).await, Err(e) if e.kind() == std::io::ErrorKind::InvalidInput)
    );
    assert!(
        matches!(pc.relisten_once(port).await, Err(e) if e.kind() == std::io::ErrorKind::AddrInUse)
    );
    let mut client = phone.connect(port).await.unwrap();
    let (mut current, _) = listener.accept().await.unwrap();
    assert!(
        matches!(pc.relisten_once(port).await, Err(e) if e.kind() == std::io::ErrorKind::AddrInUse)
    );
    client.write_u8(7).await.unwrap();
    client.flush().await.unwrap();
    assert_eq!(current.read_u8().await.unwrap(), 7);
}

#[tokio::test(start_paused = true)]
async fn queued_save_is_classified_by_first_byte_at_the_adapter() {
    for early in [true, false] {
        let (pc, mut phone) = tunnel();
        let receipt = SaveReceipt::new(false);
        let download = pc.listen_once().await.unwrap();
        let endpoint = Endpoint::reserve(&pc, receipt.clone(), &download, 2)
            .await
            .unwrap();
        let mut reader = phone.connect(download.port()).await.unwrap();
        let (mut writer, mut acks) = download.accept().await.unwrap();
        let mut stream = phone.connect(endpoint.listener.port()).await.unwrap();
        let request = format!(
            "GET {} HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\n",
            endpoint.path
        );
        writer.write_all(b"H").await.unwrap();
        writer.flush().await.unwrap();
        assert_eq!(reader.read_u8().await.unwrap(), b'H');
        acks.wait_for(|&n| n == 1).await.unwrap();
        assert!(!receipt.sent());
        if early {
            stream.write_all(request.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            sleep(Duration::from_millis(1)).await;
        }
        writer.write_all(b"B").await.unwrap();
        writer.flush().await.unwrap();
        assert_eq!(reader.read_u8().await.unwrap(), b'B');
        acks.wait_for(|&n| n == 2).await.unwrap();
        assert!(receipt.sent());
        let ack_time = receipt.sent_at().unwrap();
        if !early {
            stream.write_all(request.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            sleep(Duration::from_millis(1)).await;
        }
        // Both events are already queued when the application resumes.
        endpoint.run(async { Ok::<_, ()>(()) }).await.unwrap();
        if early {
            assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
            assert!(receipt.summary().contains("early=1"));
        } else {
            assert_eq!(receipt.result(), Some(SaveResult::Saved));
            assert!(
                receipt
                    .summary()
                    .contains(&format!("receipt_ms={} ", ack_time.elapsed().as_millis()))
            );
            assert!(receipt.summary().contains("response=confirmed"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn partial_header_releases_the_port_for_a_later_valid_report() {
    let (pc, mut phone) = tunnel();
    let receipt = SaveReceipt::new(false);
    let endpoint = simulated(&pc, receipt.clone(), 0).await;
    let port = endpoint.listener.port();
    let path = endpoint.path.clone();
    let task = tokio::spawn(endpoint.run(async { Ok::<_, ()>(()) }));
    let mut stale = phone.connect(port).await.unwrap();
    stale.write_all(b"GET /stale").await.unwrap();
    stale.flush().await.unwrap();
    sleep(Duration::from_secs(6)).await;
    assert!(!task.is_finished());
    let mut current = phone.connect(port).await.unwrap();
    current
        .write_all(format!("GET {path} HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\n").as_bytes())
        .await
        .unwrap();
    current.flush().await.unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(receipt.result(), Some(SaveResult::Saved));
    assert!(receipt.summary().contains("header_timeouts=1"));
}

#[tokio::test(start_paused = true)]
async fn queued_receipt_expires_from_wire_ack_even_when_the_application_was_not_polled() {
    for pending in [false, true] {
        let (pc, mut phone) = tunnel();
        let receipt = SaveReceipt::new(false);
        let download = pc.listen_once().await.unwrap();
        let endpoint = Endpoint::reserve(&pc, receipt.clone(), &download, 1)
            .await
            .unwrap();
        let mut client = phone.connect(download.port()).await.unwrap();
        let (mut stream, mut acks) = download.accept().await.unwrap();
        stream.write_u8(7).await.unwrap();
        stream.flush().await.unwrap();
        assert_eq!(client.read_u8().await.unwrap(), 7);
        acks.wait_for(|&n| n == 1).await.unwrap();
        let ack_time = Instant::now();
        drop(stream);
        advance(WAIT + Duration::from_secs(1)).await;
        let mut report = phone.connect(endpoint.listener.port()).await.unwrap();
        let req = format!(
            "GET {} HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\n",
            endpoint.path
        );
        report.write_all(req.as_bytes()).await.unwrap();
        report.flush().await.unwrap();
        sleep(Duration::from_millis(1)).await;
        endpoint
            .run(async {
                if pending {
                    sleep(Duration::from_millis(10)).await;
                }
                Ok::<_, ()>(())
            })
            .await
            .unwrap();
        assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
        assert_eq!(receipt.sent_at(), Some(ack_time));
        assert!(receipt.summary().contains("receipts=0 reason=Timeout"));
    }
}

#[tokio::test]
async fn tray_sees_ack_before_final_progress_for_empty_and_nonempty_files() {
    for size in [0, 1] {
        use crate::download::Transfer;
        let receipt = SaveReceipt::new(false);
        let mut observations = Vec::new();
        let mut emit = |_| observations.push(receipt.sent());
        let mut task = Transfer::new(7, size, &mut emit);
        task.receipt = Some(receipt.clone());
        let (mut server, mut client) = tokio::io::duplex(1024);
        let (ack, acks) = tokio::sync::watch::channel(0u64);
        let phone = async {
            client.write_all(b"GET /a HTTP/1.1\r\n\r\n").await.unwrap();
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                header.push(client.read_u8().await.unwrap());
            }
            assert!(!receipt.sent());
            if size != 0 {
                assert_eq!(client.read_u8().await.unwrap(), 0);
            }
            ack.send(header.len() as u64 + size).unwrap();
        };
        let pc = async {
            task.serve(
                &mut server,
                "/a",
                &mut tokio::io::repeat(0),
                "empty.txt",
                acks,
            )
            .await
            .unwrap();
        };
        tokio::join!(pc, phone);
        drop(task);
        assert_eq!(observations, [false, true]);
        assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
    }
}

#[tokio::test]
async fn no_receipt_mode_still_observes_the_last_ack_on_cancel() {
    let (pc, mut phone) = tunnel();
    let receipt = SaveReceipt::configured(false, false, false);
    let download = pc.listen_once().await.unwrap();
    receipt.track(&download, 2).unwrap();
    let mut client = phone.connect(download.port()).await.unwrap();
    let (mut writer, mut acks) = download.accept().await.unwrap();
    for n in 1..=2 {
        writer.write_u8(0).await.unwrap();
        writer.flush().await.unwrap();
        client.read_u8().await.unwrap();
        acks.wait_for(|&v| v == n).await.unwrap();
        assert_eq!(receipt.sent(), n == 2);
    }
    receipt.cancel();
    assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
    assert!(!receipt.requested());
}

#[tokio::test(start_paused = true)]
async fn queued_tail_of_an_expired_header_cannot_confirm_a_save() {
    let (pc, mut phone) = tunnel();
    let receipt = SaveReceipt::new(false);
    let endpoint = simulated(&pc, receipt.clone(), 0).await;
    let mut stream = phone.connect(endpoint.listener.port()).await.unwrap();
    let request = format!(
        "GET {} HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n",
        endpoint.path
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    sleep(Duration::from_millis(1)).await;
    let mut task = std::pin::pin!(endpoint.run(async { Ok::<_, ()>(()) }));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(task.as_mut().poll(&mut cx).is_pending());
    advance(HEADER_WAIT + Duration::from_secs(1)).await;
    stream.write_all(b"\r\n").await.unwrap();
    stream.flush().await.unwrap();
    sleep(Duration::from_millis(1)).await;
    task.await.unwrap();
    assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
    assert!(receipt.summary().contains("header_timeouts=1"));
}

#[tokio::test(start_paused = true)]
async fn a_timely_response_ack_survives_late_polling() {
    let (pc, mut phone) = tunnel();
    let listener = pc.listen_once().await.unwrap();
    let threshold = listener.ack_threshold(RESPONSE.len() as u64).unwrap();
    let mut client = phone.connect(listener.port()).await.unwrap();
    let (mut writer, acks) = listener.accept().await.unwrap();
    let mut observed = acks.clone();
    let mut task = std::pin::pin!(confirm_report(&mut writer, acks, &threshold));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(task.as_mut().poll(&mut cx).is_pending());
    let mut data = vec![0; RESPONSE.len()];
    client.read_exact(&mut data).await.unwrap();
    assert_eq!(data, RESPONSE);
    observed
        .wait_for(|&n| n == RESPONSE.len() as u64)
        .await
        .unwrap();
    advance(Duration::from_secs(3)).await;
    assert_eq!(task.await, "confirmed");
}

#[tokio::test(start_paused = true)]
async fn late_response_ack_does_not_allow_the_next_batch_item() {
    let (tx, rx) = tokio::sync::watch::channel(0_u64);
    let mut sink = tokio::io::sink();
    let threshold = AckThreshold::default();
    let mut task = std::pin::pin!(confirm_report(&mut sink, rx, &threshold));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(task.as_mut().poll(&mut cx).is_pending());
    advance(Duration::from_secs(3)).await;
    tx.send(u64::MAX).unwrap();
    assert_eq!(task.await, "timeout");
}

#[tokio::test(start_paused = true)]
async fn a_queued_error_callback_is_observed_even_if_the_download_also_failed() {
    let (pc, mut phone) = tunnel();
    let receipt = SaveReceipt::new(true);
    let endpoint = simulated(&pc, receipt.clone(), 1).await;
    let mut stream = phone.connect(endpoint.listener.port()).await.unwrap();
    let request = format!("GET {}/error HTTP/1.1\r\n\r\n", endpoint.path);
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    sleep(Duration::from_millis(1)).await;
    let result = endpoint
        .run_with_abort(async { Err("transport") }, Some(("cancelled", "failed")))
        .await;
    assert_eq!(result, Err("transport"));
    assert_eq!(receipt.result(), None);
    assert!(receipt.summary().contains("XError"));
}

#[tokio::test(start_paused = true)]
async fn a_flushed_response_is_not_a_confirmed_response() {
    let (tx, rx) = tokio::sync::watch::channel(1_u64);
    assert_eq!(
        confirm_report(&mut tokio::io::sink(), rx.clone(), &AckThreshold::default()).await,
        "timeout"
    );
    tx.send(u64::MAX).unwrap();
    assert_eq!(
        confirm_report(&mut tokio::io::sink(), rx, &AckThreshold::default()).await,
        "confirmed"
    );
}

#[tokio::test]
async fn cancel_callback_can_end_the_wait_for_a_download_that_never_started() {
    let (pc, mut phone) = tunnel();
    let receipt = SaveReceipt::new(true);
    let download = pc.listen_once().await.unwrap();
    let endpoint = Endpoint::reserve(&pc, receipt.clone(), &download, 1)
        .await
        .unwrap();
    assert!(download.port() < 57344 && endpoint.listener.port() >= 57344);
    let mut stream = phone.connect(endpoint.listener.port()).await.unwrap();
    let request = format!("GET {}/cancel HTTP/1.1\r\n\r\n", endpoint.path);
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let result = timeout(
        Duration::from_secs(4),
        endpoint.run_with_abort(
            std::future::pending(),
            Some((crate::UploadError::Cancelled, crate::UploadError::Shortcut)),
        ),
    )
    .await
    .unwrap();
    assert_eq!(result, Err(crate::UploadError::Cancelled));
    assert!(!receipt.sent());
    assert!(receipt.summary().contains("XCancel"));
}

#[tokio::test]
async fn photos_and_files_accept_only_their_own_receipts() {
    for (value, photos, expected) in [
        ("photos", true, Ok(Report::Saved)),
        ("saved", true, Err(Report::Invalid)),
        ("photos", false, Err(Report::Invalid)),
        ("failed", true, Ok(Report::Failed)),
    ] {
        let request = format!("GET /item HTTP/1.1\r\nX-CopiaGo-Save: {value}\r\n\r\n");
        assert_eq!(
            read_report(&mut request.as_bytes(), "/item", false, photos, confirmed()).await,
            expected
        );
    }
}
