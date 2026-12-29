use super::*;
use ::jktcp::adapter::Adapter;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

fn tunnel() -> (AdapterHandle, AdapterHandle) {
    let (a, b) = tokio::io::duplex(65536);
    let pc = "fd11::2".parse().unwrap();
    let phone = "fd11::1".parse().unwrap();
    (
        Adapter::new(Box::new(a), pc, phone).to_async_handle(),
        Adapter::new(Box::new(b), phone, pc).to_async_handle(),
    )
}

fn samples(n: usize) -> Batch {
    Batch::new((1..=n).map(|i| format!("测试 ({i}).bin")).collect()).unwrap()
}

fn data(i: usize) -> Vec<u8> {
    vec![
        i as u8;
        if i == 0 {
            0
        } else if i == 1 {
            300_000
        } else {
            i
        }
    ]
}

async fn prepare(pc: &AdapterHandle, batch: &Batch) -> (Session, String) {
    prepare_mode(pc, batch, true).await
}

async fn prepare_mode(pc: &AdapterHandle, batch: &Batch, unified: bool) -> (Session, String) {
    let files = batch
        .indices()
        .map(|i| {
            let path = std::env::temp_dir().join(uuid::Uuid::new_v4().simple().to_string());
            let data = data(i);
            std::fs::write(&path, &data).unwrap();
            let file = std::fs::File::open(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            let source = batch.file(i, file, data.len() as u64).unwrap();
            assert_eq!(source.size(), data.len() as u64);
            source
        })
        .collect();
    let session = Session::reserve(pc, files, unified).await.unwrap();
    assert_eq!(session.path.starts_with("/copiago/v2/"), unified);
    let url = format!(
        "http://[fd11::2]:{}{}",
        session.listener.port(),
        session.path
    );
    assert_eq!(
        session.uri,
        format!(
            "shortcuts://run-shortcut?name={}&input=text&text={}",
            escape(if unified {
                "CopiaGo传文件"
            } else {
                "CopiaGo逐个保存"
            }),
            escape(&url)
        )
    );
    (session, url)
}

async fn get(phone: &mut AdapterHandle, url: &str, report: Option<&str>) -> Vec<u8> {
    let (port, path) = url
        .strip_prefix("http://[fd11::2]:")
        .unwrap()
        .split_once('/')
        .unwrap();
    let mut stream = phone.connect(port.parse().unwrap()).await.unwrap();
    let save = report.map_or(String::new(), |v| format!("X-CopiaGo-Save: {v}\r\n"));
    let version = if path.starts_with("copiago/v2/") {
        "X-CopiaGo-Protocol: 2\r\nX-CopiaGo-Shortcut-Version: 1.2.0\r\n"
    } else {
        ""
    };
    stream
        .write_all(
            format!("GET /{path} HTTP/1.1\r\nHost: [fd11::2]:{port}\r\n{version}{save}\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    stream.flush().await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut header = String::new();
    while !header.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut header).await.unwrap(), 0);
    }
    if report.is_some() {
        assert!(header.starts_with("HTTP/1.1 204"));
        return Vec::new();
    }
    assert!(header.starts_with("HTTP/1.1 200"));
    let len = header
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut body = vec![0; len];
    reader.read_exact(&mut body).await.unwrap();
    body
}

async fn manifest(phone: &mut AdapterHandle, url: &str) -> Vec<Value> {
    let json: Value = serde_json::from_slice(&get(phone, url, None).await).unwrap();
    json["items"].as_array().unwrap().clone()
}

async fn round_trip(batch: &Batch, fail: Option<usize>) {
    let (pc, mut phone) = tunnel();
    let (session, url) = prepare(&pc, batch).await;
    let client = async {
        let items = manifest(&mut phone, &url).await;
        assert_eq!(batch.observed_revision(), Some(Some([1, 2, 0])));
        assert_eq!(items.len(), batch.indices().len());
        let mut issued = std::collections::HashSet::new();
        for (item, i) in items.iter().zip(batch.indices()) {
            assert_eq!(item["id"], i + 1);
            assert_eq!(item["name"], format!("测试 ({}).bin", i + 1));
            assert_eq!(item["size"], data(i).len());
            let download = item["download"].as_str().unwrap();
            let receipt = item["receipt"].as_str().unwrap();
            assert!(issued.insert(download) && issued.insert(receipt));
            assert!(get(&mut phone, download, None).await == data(i));
            get(
                &mut phone,
                receipt,
                Some(if Some(i) == fail { "failed" } else { "saved" }),
            )
            .await;
        }
    };
    let mut starts = Vec::new();
    let mut progress = |report: UploadProgress| {
        let index = report
            .item
            .expect("each batch event has its original item number");
        if starts.last() != Some(&index) {
            assert_eq!(report.acknowledged, 0);
            starts.push(index);
        }
    };
    timeout(Duration::from_secs(30), async {
        tokio::join!(session.run(7, &mut progress), client)
            .0
            .unwrap();
    })
    .await
    .unwrap();
    assert_eq!(starts, batch.indices().collect::<Vec<_>>());
    batch.cancel();
}

#[tokio::test]
async fn queued_manifest_cannot_outlive_the_original_permission_window() {
    let (pc, mut phone) = tunnel();
    let listener = pc.listen_once().await.unwrap();
    let port = listener.port();
    tokio::time::pause();
    let mut task = std::pin::pin!(accept_request(&pc, listener, "/current", None));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(task.as_mut().poll(&mut cx).is_pending());
    tokio::time::advance(PERMISSION + Duration::from_secs(1)).await;
    let mut stream = phone.connect(port).await.unwrap();
    stream
        .write_all(b"GET /current HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    stream.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert!(matches!(task.await, Err(Error::AuthorizationTimeout)));
}

#[tokio::test]
async fn a_missing_file_request_after_the_manifest_is_not_a_launch_timeout() {
    for requested in [false, true] {
        let (pc, mut phone) = tunnel();
        let batch = samples(1);
        let (session, url) = prepare(&pc, &batch).await;
        let client = async {
            if requested {
                assert_eq!(manifest(&mut phone, &url).await.len(), 1);
            }
            tokio::time::pause();
        };
        let mut progress = |_| panic!("unexpected file send");
        let (result, ()) = tokio::join!(session.run(1, &mut progress), client);
        tokio::time::resume();
        assert_eq!(
            result,
            Err(if requested {
                Error::DownloadTimeout
            } else {
                Error::AuthorizationTimeout
            })
        );
        assert_eq!(batch.items[0].result(), ItemResult::Pending);
    }
}

#[tokio::test]
async fn a_stale_request_cannot_start_or_consume_a_new_batch_item() {
    let batch = samples(2);
    let (pc, mut phone) = tunnel();
    let (session, url) = prepare(&pc, &batch).await;
    let client = async {
        let items = manifest(&mut phone, &url).await;
        let download = items[0]["download"].as_str().unwrap();
        let port = download
            .split("]:")
            .nth(1)
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let mut old = phone.connect(port.parse().unwrap()).await.unwrap();
        old.write_all(b"GET /old HTTP/1.1\r\nHost: test\r\n\r\n")
            .await
            .unwrap();
        old.flush().await.unwrap();
        assert!(old.read_u8().await.is_err());
        assert_eq!(batch.current(), None);
        for (i, item) in items.iter().enumerate() {
            assert_eq!(
                get(&mut phone, item["download"].as_str().unwrap(), None).await,
                data(i)
            );
            get(&mut phone, item["receipt"].as_str().unwrap(), Some("saved")).await;
        }
        Ok::<(), Error>(())
    };
    let mut progress = |_| {};
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(session.run(7, &mut progress), client)
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        batch
            .results()
            .all(|(_, result)| result == ItemResult::Saved)
    );
}

#[tokio::test]
async fn one_manifest_then_in_order_downloads_and_receipts_for_1_2_20_128() {
    for n in [1, 2, 20, 128] {
        let batch = samples(n);
        round_trip(&batch, None).await;
        assert_eq!(
            batch
                .results()
                .filter(|(_, s)| *s == ItemResult::Saved)
                .count(),
            n
        );
        assert!(batch.retry(0).is_none());
    }
}

#[tokio::test]
async fn old_shortcut_never_receives_a_manifest_or_starts_an_item() {
    let (pc, mut phone) = tunnel();
    let batch = samples(1);
    let (session, _) = prepare(&pc, &batch).await;
    let port = session.listener.port();
    let plain = format!(
        "GET {} HTTP/1.1\r\nHost: [fd11::2]:{port}\r\n\r\n",
        session.path
    );
    let client = async {
        let mut stream = phone.connect(port).await.unwrap();
        stream.write_all(plain.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        assert!(stream.read_u8().await.is_err());
    };
    let mut progress = |_| panic!("unexpected file send");
    let (result, ()) = tokio::join!(session.run(1, &mut progress), client);
    assert_eq!(result, Err(Error::ShortcutVersion));
    assert_eq!(batch.current(), None);
    let (trial, url) = prepare_mode(&pc, &samples(2), false).await;
    assert!(!url.contains("/copiago/v2/"));
    assert!(trial.uri.contains(&escape("CopiaGo逐个保存")));
}

#[tokio::test]
async fn retry_only_the_selected_failure_keeps_original_id_and_siblings() {
    let batch = samples(3);
    round_trip(&batch, Some(1)).await;
    assert!(batch.retry(0).is_none());
    assert!(batch.retry(2).is_none());
    assert!(batch.retry(3).is_none());
    assert_eq!(batch.items[1].result(), ItemResult::SaveFailed);
    assert_eq!(batch.next_retry(1, true), None);
    assert_eq!(batch.retry_selection(), Some(1));
    let next = batch.retry(1).unwrap();
    assert_eq!(next.indices(), 1..2);
    round_trip(&next, None).await;
    assert!(next.results().all(|(_, s)| s == ItemResult::Saved));
}

#[tokio::test]
async fn cancellation_or_worker_loss_after_second_ack_preserves_first_and_unstarted_tail() {
    for cancel in [true, false] {
        let batch = samples(4);
        let (pc, mut phone) = tunnel();
        let (session, url) = prepare(&pc, &batch).await;
        let client = async {
            let items = manifest(&mut phone, &url).await;
            get(&mut phone, items[0]["download"].as_str().unwrap(), None).await;
            get(
                &mut phone,
                items[0]["receipt"].as_str().unwrap(),
                Some("saved"),
            )
            .await;
            get(&mut phone, items[1]["download"].as_str().unwrap(), None).await;
            while !matches!(batch.current(), Some((1, _, true))) {
                tokio::task::yield_now().await;
            }
            if cancel {
                batch.cancel();
            }
        };
        let mut progress = |_| {};
        timeout(Duration::from_secs(5),async {
            tokio::select! { _ = client => (), _ = session.run(1,&mut progress) => panic!("expected receipt wait") }
        }).await.unwrap();
        batch.cancel();
        use ItemResult::*;
        assert_eq!(
            batch.results().map(|(_, r)| r).collect::<Vec<_>>(),
            [Saved, SaveUnconfirmed, Pending, Pending]
        );
        assert!(batch.retry(0).is_none());
        assert_eq!(batch.next_retry(1, false), Some(3));
        assert_eq!(batch.next_retry(3, true), Some(1));
        let next = batch.retry(2).unwrap();
        assert_eq!(next.rejected_source(), None);
        next.reject(2);
        assert_eq!(next.rejected_source(), Some(2));
        next.cancel();
        assert_eq!(next.retry_selection(), Some(2));
        assert_eq!(
            next.results().map(|(_, r)| r).collect::<Vec<_>>(),
            [Saved, SaveUnconfirmed, Failed, Pending]
        );
        let retry = next.retry(3).unwrap();
        round_trip(&retry, None).await;
        assert_eq!(
            retry.results().map(|(_, r)| r).collect::<Vec<_>>(),
            [Saved, SaveUnconfirmed, Failed, Saved]
        );
    }
}

#[tokio::test]
async fn another_items_token_cannot_acknowledge_the_current_file_or_advance_the_loop() {
    let batch = samples(2);
    let (pc, mut phone) = tunnel();
    let (session, url) = prepare(&pc, &batch).await;
    let client = async {
        let items = manifest(&mut phone, &url).await;
        get(&mut phone, items[0]["download"].as_str().unwrap(), None).await;
        let port = items[0]["receipt"]
            .as_str()
            .unwrap()
            .split("]:")
            .nth(1)
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let wrong = items[1]["receipt"]
            .as_str()
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap();
        let mut stream = phone.connect(port.parse().unwrap()).await.unwrap();
        stream
            .write_all(format!("GET /{wrong} HTTP/1.1\r\nX-CopiaGo-Save: saved\r\n\r\n").as_bytes())
            .await
            .unwrap();
        stream.flush().await.unwrap();
        let receipt = &batch.items[0].receipt;
        while !receipt.summary().contains("invalid=1") {
            tokio::task::yield_now().await;
        }
        assert_eq!(receipt.result(), Some(SaveResult::Unconfirmed));
        assert_eq!(batch.items[1].result(), ItemResult::Pending);
        // Rejected requests leave the receipt window open until the original
        // deadline. Advance virtual time only after all real file I/O is done.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(61)).await;
    };
    let mut progress = |_| {};
    timeout(Duration::from_secs(70), async {
        tokio::join!(session.run(1, &mut progress), client)
            .0
            .unwrap();
    })
    .await
    .unwrap();
    batch.cancel();
    let retry = batch.retry(0).unwrap();
    retry.reject(0);
    retry.cancel();
    assert_eq!(
        retry.results().map(|(_, s)| s).collect::<Vec<_>>(),
        [ItemResult::SaveUnconfirmed, ItemResult::Pending]
    );
}

#[tokio::test]
async fn cancellation_after_a_valid_save_stops_before_the_next_item() {
    let batch = samples(3);
    let (pc, mut phone) = tunnel();
    let (session, url) = prepare(&pc, &batch).await;
    let client = async {
        let items = manifest(&mut phone, &url).await;
        get(&mut phone, items[0]["download"].as_str().unwrap(), None).await;
        get(
            &mut phone,
            items[0]["receipt"].as_str().unwrap(),
            Some("saved"),
        )
        .await;
    };
    let mut progress = |report: UploadProgress| {
        assert_eq!(report.item, Some(0));
        if batch.items[0].result() == ItemResult::Saved {
            batch.cancel();
        }
    };
    let (result, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(session.run(7, &mut progress), client)
    })
    .await
    .unwrap();
    assert_eq!(result, Err(Error::Cancelled));
    assert_eq!(
        batch.results().map(|(_, r)| r).collect::<Vec<_>>(),
        [ItemResult::Saved, ItemResult::Pending, ItemResult::Pending]
    );
}

#[tokio::test]
async fn cancellation_after_adapter_ack_does_not_offer_a_known_failure_retry() {
    let (pc, mut phone) = tunnel();
    let batch = samples(2);
    let first = &batch.items[0];
    let download = pc.listen_once().await.unwrap();
    let _receipt = Endpoint::reserve(&pc, first.receipt.clone(), &download, 2)
        .await
        .unwrap();
    first.started.set(0).unwrap();
    let mut client = phone.connect(download.port()).await.unwrap();
    let (mut writer, mut acks) = download.accept().await.unwrap();
    writer.write_all(b"ok").await.unwrap();
    writer.flush().await.unwrap();
    assert_eq!(client.read_u16().await.unwrap(), u16::from_be_bytes(*b"ok"));
    acks.wait_for(|&n| n == 2).await.unwrap();
    // The adapter has processed the final ACK. The sender has not been polled.
    batch.cancel();
    assert_eq!(first.result(), ItemResult::SaveUnconfirmed);
    assert_eq!(batch.items[1].result(), ItemResult::Pending);
}

#[tokio::test]
async fn a_failed_manual_retry_cannot_rule_out_an_earlier_save() {
    let batch = samples(2);
    batch.items[0].receipt.mark_sent();
    batch.cancel();
    assert_eq!(batch.final_download_result(), None); // The second item never started.
    let retry = batch.retry(0).unwrap();
    assert_eq!(retry.final_download_result(), None);
    round_trip(&retry, Some(0)).await;
    assert_eq!(retry.final_download_result(), Some(SaveResult::Failed));
    assert_eq!(retry.items[0].result(), ItemResult::SaveUnconfirmed);
    assert_eq!(retry.items[1].result(), ItemResult::Pending);
    let confirmed = retry.retry(0).unwrap();
    round_trip(&confirmed, None).await;
    assert_eq!(confirmed.items[0].result(), ItemResult::Saved);
    assert!(confirmed.retry(0).is_none());
}

#[test]
fn a_lost_final_ack_must_warn_before_retrying_an_uncertain_item() {
    let batch = samples(3);
    batch.items[0].started.set(12).unwrap();
    assert!(batch.items[0].receipt.begin_final_write());
    batch.cancel();
    assert!(!batch.items[0].receipt.sent());
    assert_eq!(batch.items[0].result(), ItemResult::Unconfirmed);
    assert_eq!(batch.items[1].result(), ItemResult::Pending);
}

#[tokio::test]
async fn old_v2_never_saves_photos_as_files() {
    for header in ["", "X-CopiaGo-Shortcut-Version: 1.1.0\r\n"] {
        let (pc, mut phone) = tunnel();
        let batch = Batch::new(vec!["document.pdf".to_string(), "a.JPG".to_string()])
            .unwrap()
            .with_photos();
        let (session, _) = prepare(&pc, &batch).await;
        let port = session.listener.port();
        let request = format!(
            "GET {} HTTP/1.1\r\nX-CopiaGo-Protocol: 2\r\n{header}\r\n",
            session.path
        );
        let client = async {
            let mut stream = phone.connect(port).await.unwrap();
            stream.write_all(request.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            assert!(stream.read_u8().await.is_err());
        };
        let mut progress = |_| panic!("unexpected file send");
        let (result, ()) = tokio::join!(session.run(1, &mut progress), client);
        assert_eq!(result, Err(Error::PhotosUnavailable));
        assert_eq!(batch.current(), None);
        batch.cancel();
        assert!(batch.retry(1).unwrap().to_photos(1));
    }
}

#[tokio::test]
async fn photos_share_a_manifest_with_files_but_have_distinct_receipts() {
    let names = [
        "doc.PDF",
        "p.JPG",
        "p.HEIC",
        "p.png",
        "v.mov",
        "v.mp4",
        "archive.jpg.zip",
    ];
    let batch = Batch::new(names.iter().map(|s| s.to_string()).collect())
        .unwrap()
        .with_photos();
    let (pc, mut phone) = tunnel();
    let (session, url) = prepare(&pc, &batch).await;
    let client = async {
        for (i, item) in manifest(&mut phone, &url).await.iter().enumerate() {
            let photos = (1..=5).contains(&i);
            assert_eq!(item["destination"], if photos { "photos" } else { "files" });
            assert!(get(&mut phone, item["download"].as_str().unwrap(), None).await == data(i));
            get(
                &mut phone,
                item["receipt"].as_str().unwrap(),
                Some(if photos { "photos" } else { "saved" }),
            )
            .await;
        }
    };
    let mut progress = |_| {};
    let (result, ()) = tokio::join!(session.run(1, &mut progress), client);
    result.unwrap();
    assert!(batch.results().all(|(_, r)| r == ItemResult::Saved));
}

#[tokio::test]
async fn clipboard_image_can_travel_without_a_temporary_file() {
    let (pc, mut phone) = tunnel();
    let batch = Batch::new(vec!["Image.png".into()]).unwrap().with_photos();
    let bytes = b"\x89PNG\r\n\x1a\nfixture";
    let file = batch.png(0, Arc::from(&bytes[..])).unwrap();
    let session = Session::reserve(&pc, vec![file], true).await.unwrap();
    let url = format!(
        "http://[fd11::2]:{}{}",
        session.listener.port(),
        session.path
    );
    let client = async {
        let item = &manifest(&mut phone, &url).await[0];
        assert_eq!(
            get(&mut phone, item["download"].as_str().unwrap(), None).await,
            bytes
        );
        get(
            &mut phone,
            item["receipt"].as_str().unwrap(),
            Some("photos"),
        )
        .await;
    };
    let mut progress = |_| {};
    let (result, ()) = tokio::join!(session.run(1, &mut progress), client);
    result.unwrap();
    assert_eq!(batch.final_download_result(), Some(SaveResult::Saved));
}

#[tokio::test]
async fn files_override_retries_only_the_failed_photo_with_its_own_receipt() {
    let batch = Batch::new(vec![
        "clip.JPG".into(),
        "clip (2).mp4".into(),
        "doc.pdf".into(),
    ])
    .unwrap()
    .with_photos();
    for attempt in 0..2 {
        let active = if attempt == 0 {
            batch.clone()
        } else {
            assert!(batch.retry(1).unwrap().to_photos(1));
            assert!(batch.retry_as_file(0).is_none());
            assert!(batch.retry_as_file(2).is_none());
            batch.retry_as_file(1).unwrap()
        };
        let (pc, mut phone) = tunnel();
        let (session, url) = prepare(&pc, &active).await;
        let client = async {
            let items = manifest(&mut phone, &url).await;
            assert_eq!(items.len(), if attempt == 0 { 3 } else { 1 });
            for (item, index) in items.iter().zip(active.indices()) {
                assert_eq!(item["id"], index + 1);
                if attempt == 1 {
                    assert_eq!(index, 1);
                    assert_eq!(item["name"], "clip (2).mp4");
                    assert_eq!(item["destination"], "files");
                }
                assert!(
                    get(&mut phone, item["download"].as_str().unwrap(), None).await == data(index)
                );
                let report = match (attempt, index) {
                    (0, 0) => "photos",
                    (0, 1) => "failed",
                    _ => "saved",
                };
                get(&mut phone, item["receipt"].as_str().unwrap(), Some(report)).await;
            }
        };
        let mut progress = |_| {};
        tokio::join!(session.run(1, &mut progress), client)
            .0
            .unwrap();
        active.cancel();
        if attempt == 0 {
            assert_eq!(batch.items[1].result(), ItemResult::SaveFailed);
        } else {
            assert!(
                active
                    .results()
                    .all(|(_, result)| result == ItemResult::Saved)
            );
            assert!(active.to_photos(0));
            assert!(!active.to_photos(1));
            assert!(active.retry_as_file(1).is_none());
        }
    }
}

#[test]
fn only_a_confirmed_override_can_send_a_clipboard_png_to_files() {
    let batch = Batch::new(vec!["test.png".into(), "other.pdf".into()]).unwrap();
    let bytes: Arc<[u8]> = Arc::from(&b"\x89PNG\r\n\x1a\nimage"[..]);
    assert!(batch.png(0, bytes.clone()).is_none());
    let photos = batch.with_photos();
    assert!(photos.retry_as_file(0).is_none());
    assert!(photos.items[0].receipt.begin_final_write());
    photos.cancel();
    assert!(photos.retry_as_file(1).is_none());
    assert!(photos.retry_as_file(2).is_none());
    let as_file = photos.retry_as_file(0).unwrap();
    assert!(as_file.png(0, bytes.clone()).is_some());
    assert!(!as_file.to_photos(0));
    as_file.reject(0);
    as_file.cancel();
    assert_eq!(as_file.items[0].result(), ItemResult::Failed);
    assert!(as_file.has_unconfirmed_photos());
    assert!(as_file.retry_as_file(0).is_none());
    let retry = as_file.retry(0).unwrap();
    assert!(!retry.to_photos(0));
    assert!(retry.has_unconfirmed_photos());
    assert!(retry.png(0, bytes).is_some());
    assert!(retry.png(0, Arc::from(&b"non-png"[..])).is_none());
}

#[test]
fn interrupted_override_does_not_claim_the_photo_ack_for_files() {
    let album = Batch::new(vec!["photo.jpg".into()]).unwrap().with_photos();
    album.items[0].receipt.mark_sent();
    album.cancel();
    assert_eq!(album.items[0].result(), ItemResult::SaveUnconfirmed);
    let files = album.retry_as_file(0).unwrap();
    files.cancel();
    assert_eq!(files.items[0].result(), ItemResult::Pending);
    assert!(files.has_unconfirmed_photos());
    let retry = files.retry(0).unwrap();
    retry.reject(0);
    retry.cancel();
    assert_eq!(retry.items[0].result(), ItemResult::Failed);
    assert!(retry.has_unconfirmed_photos());
}
