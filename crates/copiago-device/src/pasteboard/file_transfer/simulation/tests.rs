use super::super::finish_offer;
use super::*;
use copiago_core::clip::PasteboardChange;
use std::time::Duration;
use tokio::{io::AsyncWriteExt, time::timeout};

#[tokio::test]
async fn streams_over_both_flow_control_windows_with_destination_backpressure() {
    for method in [Method::Threshold, Method::Resolve] {
        let size = 3 * u64::from(INITIAL_WINDOW) + 3;
        let (mut writer, mut reader) = duplex(113);
        let verify = async {
            let mut sha = Sha256::new();
            let mut block = [0; 513];
            let mut remaining = size;
            while remaining != 0 {
                let count = remaining.min(block.len() as u64) as usize;
                reader.read_exact(&mut block[..count]).await.unwrap();
                sha.update(&block[..count]);
                remaining -= count as u64;
                tokio::task::yield_now().await;
            }
            <[u8; 32]>::from(sha.finalize())
        };
        let mut progress = |_| {};
        let (result, digest) = timeout(Duration::from_secs(10), async {
            tokio::join!(run(method, size, &mut writer, &mut progress), verify)
        })
        .await
        .expect("flow-control windows or sink stalled");
        assert_eq!(result, Ok((size, digest)));
    }
}

#[tokio::test]
async fn rejects_oversized_mismatched_or_truncated_file_transfers() {
    use super::super::{MAX_FILE_BYTES, MAX_METADATA_BODY, check_size};

    // Every container around the file has a 32-bit length too. The largest file, padded
    // to four bytes, still fits in one beside the metadata the receiver accepts.
    assert!(MAX_FILE_BYTES.next_multiple_of(4) + MAX_METADATA_BODY <= u64::from(u32::MAX));
    assert_eq!(
        check_size(MAX_FILE_BYTES + 1, MAX_FILE_BYTES, None),
        Err(Error::TooLarge)
    );
    for method in [Method::Threshold, Method::Resolve] {
        let (wire, _) = envelope(method, 10);
        let (result, staged) = receive_wire(method, &wire, Some(9), true).await;
        assert_eq!(result, Err(Error::SizeMismatch));
        assert!(staged.is_empty());

        let bytes = b"synthetic";
        let (mut wire, _) = envelope(method, bytes.len() as u64);
        wire.extend_from_slice(bytes);
        for end_stream in [true, false] {
            let (result, staged) =
                receive_wire(method, &wire, Some(bytes.len() as u64), end_stream).await;
            assert_eq!(result, Err(Error::Truncated));
            assert_eq!(staged, bytes);
        }
    }
}

#[tokio::test]
async fn matching_threshold_reply_is_discarded_if_another_copy_arrived_during_download() {
    let change = PasteboardChange {
        count: 41,
        nonce: None,
    };
    let wire = threshold_wire(Some(idevice::xpc!({ "changeCount": 41i64 })));
    let (result, staged) =
        receive_wire_with_change(Method::Threshold, &wire, Some(3), true, Some(&change)).await;
    let newer = PasteboardChange {
        count: 42,
        nonce: None,
    };
    let bytes = finish_offer(result, Some(&change), async || Ok(Some(newer))).await;
    assert_eq!(bytes, Err(Error::OfferExpired));
    assert_eq!(staged, [1, 2, 3]);
}

fn threshold_wire(metadata: Option<XPCObject>) -> Vec<u8> {
    let mut board = idevice::xpc!({
        "items": XPCObject::Array(vec![idevice::xpc!({
            "data": { "public.zip-archive": { "data": XPCObject::Data(vec![1, 2, 3]) } },
        })]),
    })
    .to_dictionary()
    .unwrap();
    if let Some(metadata) = metadata {
        board.insert("metadata".to_owned(), metadata);
    }
    XPCMessage {
        flags: 0x0002_0101,
        message: Some(idevice::xpc!({
            "command": "PULL_REPLY",
            "pasteboard": XPCObject::Dictionary(board),
        })),
        message_id: Some(1),
    }
    .encode(1)
    .unwrap()
}

async fn receive_wire(
    method: Method,
    wire: &[u8],
    size: Option<u64>,
    end_stream: bool,
) -> (Result<u64, Error>, Vec<u8>) {
    let (result, staged) = receive_wire_with_change(method, wire, size, end_stream, None).await;
    (result, staged)
}

async fn receive_wire_with_change(
    method: Method,
    wire: &[u8],
    size: Option<u64>,
    end_stream: bool,
    change: Option<&PasteboardChange>,
) -> (Result<u64, Error>, Vec<u8>) {
    let (mut client, mut server) = duplex(4096);
    let mut output = Vec::new();
    let mut progress = |_| {};
    let client = receive(
        &mut client,
        method,
        SAMPLE_UTI,
        SAMPLE_ITEM,
        change,
        FileOutput {
            output: &mut output,
            expected: size,
            progress: &mut progress,
        },
    );
    let server = async {
        let request = fetch_request(method, SAMPLE_UTI, SAMPLE_ITEM, size);
        Peer::handshake(&mut server, request).await.unwrap();
        let mut padded = vec![2];
        padded.extend_from_slice(wire);
        padded.extend_from_slice(&[0; 2]);
        write_frame(&mut server, 0, 8 | u8::from(end_stream), REPLY, &padded)
            .await
            .unwrap();
        server.shutdown().await.unwrap();
    };
    let (result, ()) = tokio::join!(client, server);
    (result, output)
}

#[tokio::test]
async fn targeted_image_checks_payload_and_wrapper_limits_before_reading_data() {
    use super::super::{MAX_METADATA_BODY, resolve_image_on_stream};
    use crate::pasteboard::{MAX_ALTERNATE_IMAGE_BYTES, PNG_UTI};

    let sample = b"targeted bytes";
    let (mut valid, suffix) = envelope(Method::Resolve, sample.len() as u64);
    valid.extend_from_slice(sample);
    valid.extend_from_slice(&suffix);

    // Neither oversized reply carries image bytes. The bounds must be checked
    // at the indicated length field rather than when reading to EOF.
    let max_payload = MAX_ALTERNATE_IMAGE_BYTES as u64;
    let (oversized_payload, _) = envelope(Method::Resolve, max_payload + 1);
    let mut oversized_wrapper = oversized_payload[..24].to_vec();
    let max_wrapper = max_payload + MAX_METADATA_BODY;
    oversized_wrapper[8..16].copy_from_slice(&(max_wrapper + 1).to_le_bytes());

    for (wire, expected) in [
        (valid, Ok(sample.to_vec())),
        (oversized_payload, Err(Error::TooLarge)),
        (oversized_wrapper, Err(Error::TooLarge)),
    ] {
        let (mut client, mut server) = duplex(4096);
        let client = resolve_image_on_stream(&mut client, 3, PNG_UTI);
        let server = async {
            let request = idevice::xpc!({
                "command": "RESOLVE", "pasteboardName": "general", "itemIndex": 3i64, "type": "public.png",
            });
            Peer::handshake(&mut server, request).await.unwrap();
            write_frame(&mut server, 0, 1, REPLY, &wire).await.unwrap();
        };
        let (result, ()) = tokio::join!(client, server);
        assert_eq!(result, expected);
    }
}

#[tokio::test]
async fn universal_clipboard_refusal_reads_as_an_empty_remote_listing() {
    use super::super::{MAX_METADATA_BODY, pull_on_stream};
    use crate::pasteboard::{PullPolicy, rsd::pull_request};

    for (code, remote) in [(26006_i64, true), (26005, false)] {
        let wire = XPCMessage {
            flags: 0x0002_0101,
            message: Some(idevice::xpc!({
                "error": {
                    "domain": "com.apple.dt.CoreDeviceError",
                    "code": XPCObject::Int64(code),
                    "userInfo": {
                        "NSLocalizedDescription": "The pasteboard contains type 'com.apple.is-remote-clipboard'",
                    },
                },
            })),
            message_id: Some(1),
        }
        .encode(1)
        .unwrap();
        let (mut client, mut server) = duplex(4096);
        let client = pull_on_stream(&mut client, PullPolicy::AllPromised, MAX_METADATA_BODY);
        let server = async {
            Peer::handshake(&mut server, pull_request(PullPolicy::AllPromised))
                .await
                .unwrap();
            let mut padded = vec![2];
            padded.extend_from_slice(&wire);
            padded.extend_from_slice(&[0; 2]);
            write_frame(&mut server, 0, 8, REPLY, &padded)
                .await
                .unwrap();
            server.shutdown().await.unwrap();
        };
        let (result, ()) = tokio::join!(client, server);
        match result {
            Ok(snapshot) => {
                assert!(remote && snapshot.remote && snapshot.change.is_none());
                assert_eq!(snapshot.types().count(), 0);
            }
            Err(error) => assert!(!remote && error == Error::InvalidReply),
        }
    }
}
