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
    let session = Session::reserve(pc, files).await.unwrap();
    let url = format!(
        "http://[fd11::2]:{}{}",
        session.listener.port(),
        session.path
    );
    assert_eq!(
        session.uri,
        format!(
            "shortcuts://run-shortcut?name={}&input=text&text={}",
            escape("CopiaGo逐个保存"),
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
    stream
        .write_all(
            format!("GET /{path} HTTP/1.1\r\nHost: [fd11::2]:{port}\r\n{save}\r\n").as_bytes(),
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
async fn one_manifest_then_in_order_downloads_and_receipts_for_2_20_128() {
    for n in [2, 20, 128] {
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
async fn retry_only_the_selected_failure_keeps_original_id_and_siblings() {
    let batch = samples(3);
    round_trip(&batch, Some(1)).await;
    assert!(batch.retry(0).is_none());
    assert!(batch.retry(2).is_none());
    assert!(batch.retry(3).is_none());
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
            [Saved, Unconfirmed, Pending, Pending]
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
            [Saved, Unconfirmed, Failed, Pending]
        );
        let retry = next.retry(3).unwrap();
        round_trip(&retry, None).await;
        assert_eq!(
            retry.results().map(|(_, r)| r).collect::<Vec<_>>(),
            [Saved, Unconfirmed, Failed, Saved]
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
        [ItemResult::Unconfirmed, ItemResult::Pending]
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
    assert_eq!(first.result(), ItemResult::Unconfirmed);
    assert_eq!(batch.items[1].result(), ItemResult::Pending);
}

#[test]
fn a_lost_final_ack_must_warn_before_retrying_an_uncertain_item() {
    let batch = samples(3);
    batch.items[0].started.set(12).unwrap();
    batch.items[0].receipt.submitted();
    batch.cancel();
    assert!(!batch.items[0].receipt.sent());
    assert_eq!(batch.items[0].result(), ItemResult::Unconfirmed);
    assert_eq!(batch.items[1].result(), ItemResult::Pending);
}
