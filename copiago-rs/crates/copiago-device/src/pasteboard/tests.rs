use std::future::pending;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

use base64::{Engine, engine::general_purpose::STANDARD};
use copiago_core::clip::{Clip, FileOffer};
use plist::Value;
use tokio::{
    sync::mpsc,
    time::{advance, sleep},
};

use super::content::{ALTERNATE_TIMEOUT, RESOLVE_TIMEOUT, Snapshot};
use super::file_offer::{FILE_DESCRIPTOR, FINODE_DESCRIPTOR};
use super::*;

const TEXT: &str = "public.utf8-plain-text";
const URL: &str = "public.url";
const PNG: &str = "public.png";
const JPEG: &str = "public.jpeg";
const HEIC: &str = "public.heic";
const WEB_ARCHIVE: &str = "com.apple.webarchive";
pub(super) const PUSH_TEXT: &str = "你好😀";

pub(super) fn push_png() -> Vec<u8> {
    // Synthetic 1×1 RGBA PNG with a translucent pixel.
    STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGMQOKDQAAADRQFx69dJcgAAAABJRU5ErkJggg==").unwrap()
}

enum Request {
    Pull {
        policy: PullPolicy,
        delay: Duration,
        result: Result<PullReply, PasteboardError>,
    },
    AlternateListing {
        delay: Duration,
        reply: Snapshot,
    },
    Resolve {
        index: usize,
        uti: &'static str,
        delay: Duration,
        data: Option<Vec<u8>>,
    },
    Set {
        item: SetItem,
        delay: Duration,
        result: Result<Option<PasteboardChange>, PasteboardError>,
    },
    Fetch {
        offer: FileOffer,
        delay: Duration,
        error: FileTransferError,
    },
}

/// Scripted pasteboard. Forks share one script, so requests from concurrent lanes
/// must arrive in the scripted order; a test that overlaps lanes scripts the order
/// the lanes reach the phone.
struct FakeBackend(Rc<RefCell<VecDeque<Request>>>);

impl FakeBackend {
    fn new() -> Self {
        Self(Rc::default())
    }

    fn push_back(self, request: Request) -> Self {
        self.0.borrow_mut().push_back(request);
        self
    }

    fn pop_front(&self) -> Option<Request> {
        self.0.borrow_mut().pop_front()
    }

    fn answer(self, policy: PullPolicy, snapshot: Snapshot) -> Self {
        self.push_back(Request::Pull {
            policy,
            delay: Duration::ZERO,
            result: Ok(PullReply::Snapshot(snapshot)),
        })
    }

    fn delay(self, policy: PullPolicy, seconds: u64, snapshot: Snapshot) -> Self {
        self.push_back(Request::Pull {
            policy,
            delay: Duration::from_secs(seconds),
            result: Ok(PullReply::Snapshot(snapshot)),
        })
    }

    fn too_large(self, policy: PullPolicy) -> Self {
        self.push_back(Request::Pull {
            policy,
            delay: Duration::ZERO,
            result: Ok(PullReply::TooLarge),
        })
    }

    fn error(self, policy: PullPolicy) -> Self {
        self.push_back(Request::Pull {
            policy,
            delay: Duration::ZERO,
            result: Err(PasteboardError::RequestFailed),
        })
    }

    fn alternate_listing(self, reply: Snapshot) -> Self {
        self.delay_alternate_listing(Duration::ZERO, reply)
    }

    fn delay_alternate_listing(self, delay: Duration, reply: Snapshot) -> Self {
        self.push_back(Request::AlternateListing { delay, reply })
    }

    fn resolve(self, index: usize, uti: &'static str, data: Option<&[u8]>) -> Self {
        self.delay_resolve(index, uti, Duration::ZERO, data)
    }

    fn delay_resolve(
        self,
        index: usize,
        uti: &'static str,
        delay: Duration,
        data: Option<&[u8]>,
    ) -> Self {
        self.push_back(Request::Resolve {
            index,
            uti,
            delay,
            data: data.map(<[u8]>::to_vec),
        })
    }

    fn expect_set(
        self,
        item: SetItem,
        delay: Duration,
        result: Result<Option<PasteboardChange>, PasteboardError>,
    ) -> Self {
        self.push_back(Request::Set {
            item,
            delay,
            result,
        })
    }

    fn expect_fetch(self, offer: FileOffer, delay: Duration, error: FileTransferError) -> Self {
        self.push_back(Request::Fetch {
            offer,
            delay,
            error,
        })
    }

    fn verify(&self) {
        assert!(self.0.borrow().is_empty(), "expected more requests");
    }
}

impl PasteboardBackend for FakeBackend {
    fn fork(&self) -> Self {
        Self(Rc::clone(&self.0))
    }

    async fn pull(&mut self, policy: PullPolicy) -> Result<PullReply, PasteboardError> {
        let Some(Request::Pull {
            policy: expected,
            delay,
            result,
        }) = self.pop_front()
        else {
            panic!("unexpected PULL");
        };
        assert_eq!(policy, expected);
        if !delay.is_zero() {
            sleep(delay).await;
        }
        result
    }

    async fn alternate_listing(&mut self) -> Result<Snapshot, PasteboardError> {
        let Some(Request::AlternateListing { delay, reply }) = self.pop_front() else {
            panic!("unexpected alternate metadata request");
        };
        if !delay.is_zero() {
            sleep(delay).await;
        }
        Ok(reply)
    }

    async fn resolve_alternate(
        &mut self,
        item_index: usize,
        uti: &str,
    ) -> Result<Vec<u8>, PasteboardError> {
        let Some(Request::Resolve {
            index,
            uti: expected,
            delay,
            data,
        }) = self.pop_front()
        else {
            panic!("unexpected RESOLVE");
        };
        assert_eq!((item_index, uti), (index, expected));
        if !delay.is_zero() {
            sleep(delay).await;
        }
        data.ok_or(PasteboardError::RequestFailed)
    }

    async fn set(&mut self, item: SetItem) -> Result<Option<PasteboardChange>, PasteboardError> {
        let Some(Request::Set {
            item: expected,
            delay,
            result,
        }) = self.pop_front()
        else {
            panic!("unexpected SET");
        };
        assert!(item == expected, "unexpected SET payload");
        if !delay.is_zero() {
            sleep(delay).await;
        }
        result
    }

    async fn fetch_file(
        &mut self,
        offer: FileOffer,
        _progress: &mut dyn FnMut(FileProgress),
    ) -> Result<ReceivedFile, FileTransferError> {
        let Some(Request::Fetch {
            offer: expected,
            delay,
            error,
        }) = self.pop_front()
        else {
            panic!("unexpected fetch");
        };
        assert!(offer == expected, "unexpected offer");
        if !delay.is_zero() {
            sleep(delay).await;
        }
        Err(error)
    }
}

async fn watch_read_only(
    backend: &mut FakeBackend,
    receive: impl AsyncFnMut() -> Result<String, PasteboardError>,
    wireless: bool,
    language: Language,
    emit: impl FnMut(DeviceEvent) -> ControlFlow<()>,
) -> Result<(), PasteboardError> {
    watch(
        backend,
        receive,
        wireless,
        || language,
        &mut PasteboardState::default(),
        async || pending().await,
        emit,
    )
    .await
    .map(|_| ())
}

fn dictionary<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Dictionary(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn item(types: &[&str], data: Value) -> Value {
    dictionary([
        (
            "types",
            Value::Array(types.iter().map(|&uti| uti.into()).collect()),
        ),
        ("data", data),
    ])
}

fn board(metadata: Value, items: Vec<Value>) -> Snapshot {
    Snapshot::from_reply(dictionary([
        ("command", "PULL_REPLY".into()),
        (
            "pasteboard",
            dictionary([("metadata", metadata), ("items", Value::Array(items))]),
        ),
    ]))
    .unwrap()
}

fn metadata(nonce: Value, count: i64) -> Value {
    dictionary([("nonce", nonce), ("changeCount", count.into())])
}

fn snapshot<const N: usize>(count: i64, types: &[&str], entries: [(&str, Value); N]) -> Snapshot {
    board(
        metadata("nonce".into(), count),
        vec![item(types, dictionary(entries))],
    )
}

fn inline(bytes: &[u8]) -> Value {
    dictionary([("data", Value::Data(bytes.to_vec()))])
}

fn promised(size: i64) -> Value {
    dictionary([("isPromised", true.into()), ("size", size.into())])
}

fn text_at(count: i64, value: &str) -> Snapshot {
    snapshot(count, &[TEXT], [(TEXT, inline(value.as_bytes()))])
}

async fn next_update(mut backend: FakeBackend) -> Update {
    let listing = pull_snapshot(&mut backend, PullPolicy::AllPromised)
        .await
        .unwrap();
    let update = read_clip(&mut backend, listing, || Language::ZhCn)
        .await
        .unwrap();
    backend.verify();
    update
}

fn assert_clip(event: Option<DeviceEvent>, expected: Clip) {
    let Some(DeviceEvent::Clip {
        clip,
        while_disconnected: false,
    }) = event
    else {
        panic!("expected a clipboard event");
    };
    assert!(clip == expected);
}

fn assert_unsupported(event: Option<DeviceEvent>, expected: &str) {
    let Some(DeviceEvent::Unsupported { kind }) = event else {
        panic!("expected an unsupported-type event");
    };
    assert_eq!(kind.render(Language::ZhCn), expected);
}

#[tokio::test]
async fn text_preserves_unicode_and_surrounding_characters() {
    let text = " \u{fffc}你好😀\r\n";
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
            .answer(PullPolicy::PromiseSecondary, text_at(2, text)),
    )
    .await;
    assert_clip(update.event, Clip::Text(text.to_owned()));
    assert_eq!(update.change.unwrap().count, 2);
}

#[tokio::test]
async fn text_placeholder_and_whitespace_are_unsupported() {
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
            .answer(PullPolicy::PromiseSecondary, text_at(1, "\u{fffc} \t\r\n")),
    )
    .await;
    assert_unsupported(update.event, "文件或其他内容");
}

#[tokio::test]
async fn url_accepts_inline_secondary_text() {
    let url = "https://example.test/";
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[URL, TEXT], []))
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(
                    1,
                    &[URL, TEXT],
                    [
                        (URL, inline(b"opaque URL representation")),
                        (TEXT, inline(url.as_bytes())),
                    ],
                ),
            ),
    )
    .await;
    assert_clip(update.event, Clip::Text(url.to_owned()));
}

#[tokio::test]
async fn url_with_only_promised_text_is_classified_as_a_file() {
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[URL, TEXT], []))
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(
                    1,
                    &[URL, TEXT],
                    [
                        (URL, inline(b"opaque URL representation")),
                        (TEXT, promised(20)),
                    ],
                ),
            ),
    )
    .await;
    assert_unsupported(update.event, "文件");
}

#[tokio::test]
async fn png_is_returned_from_the_lightweight_pull() {
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[PNG, TEXT], []))
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(
                    1,
                    &[PNG, TEXT],
                    [(PNG, inline(b"png")), (TEXT, inline(b"optional text"))],
                ),
            ),
    )
    .await;
    assert_clip(
        update.event,
        Clip::Image {
            bytes: b"png".to_vec(),
            uti: PNG.to_owned(),
        },
    );
}

#[tokio::test]
async fn jpeg_wins_when_both_heic_and_jpeg_are_inline() {
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[HEIC, JPEG], []))
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(
                    1,
                    &[HEIC, JPEG],
                    [(HEIC, inline(b"heic")), (JPEG, inline(b"jpeg"))],
                ),
            ),
    )
    .await;
    assert_clip(
        update.event,
        Clip::Image {
            bytes: b"jpeg".to_vec(),
            uti: JPEG.to_owned(),
        },
    );
}

#[tokio::test]
async fn heic_only_skips_the_alternative_request() {
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[HEIC], []))
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(1, &[HEIC], [(HEIC, inline(b"heic"))]),
            ),
    )
    .await;
    assert_clip(update.event, test_image(HEIC, b"heic"));
}

const JPEG_DATA: &[u8] = b"\xff\xd8\xff\xe0synthetic bytes";

#[tokio::test]
async fn resolves_jpeg_first_at_the_original_wire_index() {
    let image_types = &[HEIC, JPEG, PNG];
    let secondary = board(
        metadata("nonce".into(), 1),
        vec![
            "malformed earlier item".into(),
            item(image_types, dictionary([(HEIC, inline(b"heic"))])),
        ],
    );
    let listed = || {
        board(
            metadata("nonce".into(), 1),
            vec![
                "malformed earlier item".into(),
                item(image_types, dictionary([])),
            ],
        )
    };
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, listed())
            .answer(PullPolicy::PromiseSecondary, secondary)
            .alternate_listing(listed())
            .resolve(1, JPEG, Some(JPEG_DATA))
            .alternate_listing(listed()),
    )
    .await;
    assert_clip(update.event, test_image(JPEG, JPEG_DATA));
}

#[tokio::test(start_paused = true)]
async fn unavailable_wrong_format_or_slow_jpeg_falls_back_to_png() {
    let png = push_png();
    for (data, delay) in [
        (None, Duration::ZERO),
        (Some(png.as_slice()), Duration::ZERO),
        (None, RESOLVE_TIMEOUT + Duration::from_secs(1)),
    ] {
        let update = next_update(
            heic_with_promised_alternatives()
                .alternate_listing(heic_listing(128))
                .delay_resolve(0, JPEG, delay, data)
                .alternate_listing(heic_listing(128))
                .resolve(0, PNG, Some(&png))
                .alternate_listing(heic_listing(128)),
        )
        .await;
        assert_clip(update.event, test_image(PNG, &png));
    }
}

#[tokio::test]
async fn skips_png_advertised_as_oversized() {
    let listing = || heic_listing(MAX_ALTERNATE_IMAGE_BYTES as i64 + 1);
    // JPEG is unavailable; the oversized PNG is never requested, so HEIC stays.
    let update = next_update(
        heic_with_promised_alternatives()
            .alternate_listing(listing())
            .resolve(0, JPEG, None)
            .alternate_listing(listing()),
    )
    .await;
    assert_clip(update.event, test_image(HEIC, b"heic"));
}

#[tokio::test(start_paused = true)]
async fn preserves_original_heic_after_both_attempts_or_at_the_total_deadline() {
    let unavailable = heic_with_promised_alternatives()
        .alternate_listing(heic_listing(128))
        .resolve(0, JPEG, None)
        .alternate_listing(heic_listing(128))
        .resolve(0, PNG, None);
    // Each resolve runs past its own limit, so the total budget ends the second one.
    let stalled = RESOLVE_TIMEOUT + Duration::from_secs(2);
    let slow = heic_with_promised_alternatives()
        .delay_alternate_listing(Duration::from_millis(1_500), heic_listing(128))
        .delay_resolve(0, JPEG, stalled, None)
        .delay_alternate_listing(Duration::from_millis(1_500), heic_listing(128))
        .delay_resolve(0, PNG, stalled, None);
    for (backend, elapsed) in [(unavailable, Duration::ZERO), (slow, ALTERNATE_TIMEOUT)] {
        let started = Instant::now();
        let update = next_update(backend).await;
        assert_eq!(started.elapsed(), elapsed);
        assert!(!update.skipped);
        assert_clip(update.event, test_image(HEIC, b"heic"));
    }
}

#[tokio::test]
async fn confirms_change_and_item_before_trying_alternatives() {
    for before in [
        snapshot(2, &[HEIC, JPEG, PNG], []),
        board(
            metadata("other nonce".into(), 1),
            vec![item(&[HEIC, JPEG, PNG], dictionary([]))],
        ),
        board(
            dictionary([]),
            vec![item(&[HEIC, JPEG, PNG], dictionary([]))],
        ),
        board(
            metadata("nonce".into(), 1),
            vec![
                item(&[HEIC], dictionary([])),
                item(&[JPEG, PNG], dictionary([])),
            ],
        ),
    ] {
        let update = next_update(heic_with_promised_alternatives().alternate_listing(before)).await;
        assert_eq!(update.change.unwrap().count, 1);
        assert_clip(update.event, test_image(HEIC, b"heic"));
    }
}

#[tokio::test]
async fn drops_resolved_bytes_when_the_change_cannot_be_confirmed() {
    for after in [snapshot(2, &[HEIC, JPEG, PNG], []), Snapshot::default()] {
        let update = next_update(
            heic_with_promised_alternatives()
                .alternate_listing(heic_listing(128))
                .resolve(0, JPEG, Some(JPEG_DATA))
                .alternate_listing(after),
        )
        .await;
        assert_eq!(update.change.unwrap().count, 1);
        assert_clip(update.event, test_image(HEIC, b"heic"));
    }
}

#[tokio::test]
async fn a_different_items_jpeg_does_not_trigger_the_heic_alternative_request() {
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[HEIC, JPEG], []))
            .answer(
                PullPolicy::PromiseSecondary,
                board(
                    metadata("nonce".into(), 1),
                    vec![
                        item(&[HEIC], dictionary([(HEIC, inline(b"heic"))])),
                        item(&[JPEG], dictionary([(JPEG, promised(4))])),
                    ],
                ),
            ),
    )
    .await;
    assert_clip(update.event, test_image(HEIC, b"heic"));
}

fn heic_with_promised_alternatives() -> FakeBackend {
    let types = &[HEIC, JPEG, PNG];
    FakeBackend::new()
        .answer(PullPolicy::AllPromised, snapshot(1, types, []))
        .answer(
            PullPolicy::PromiseSecondary,
            snapshot(
                1,
                types,
                [
                    (HEIC, inline(b"heic")),
                    (JPEG, promised(4)),
                    (PNG, promised(3)),
                ],
            ),
        )
}

fn heic_listing(png_size: i64) -> Snapshot {
    snapshot(1, &[HEIC, JPEG, PNG], [(PNG, promised(png_size))])
}

fn test_image(uti: &str, bytes: &[u8]) -> Clip {
    Clip::Image {
        bytes: bytes.to_vec(),
        uti: uti.to_owned(),
    }
}

#[test]
fn metadata_probe_groups_utis_in_item_order() {
    let listing = board(
        metadata("nonce".into(), 1),
        vec![
            item(&[HEIC, JPEG], dictionary([(HEIC, promised(4096))])),
            item(&[URL, WEB_ARCHIVE], dictionary([])),
        ],
    );
    assert_eq!(
        listing.into_item_types(),
        [vec![HEIC, JPEG], vec![URL, WEB_ARCHIVE]]
    );
}

#[tokio::test]
async fn promised_image_gets_an_all_resolved_request() {
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT, PNG], []))
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(
                    1,
                    &[TEXT, PNG],
                    [(TEXT, inline(b"accompanying text")), (PNG, promised(3))],
                ),
            )
            .answer(
                PullPolicy::AllResolved,
                snapshot(1, &[TEXT, PNG], [(PNG, inline(b"png"))]),
            ),
    )
    .await;
    assert_clip(
        update.event,
        Clip::Image {
            bytes: b"png".to_vec(),
            uti: PNG.to_owned(),
        },
    );
}

#[tokio::test]
async fn web_archive_uses_first_supported_image_subresource() {
    let resource = |mime: &str, bytes: &[u8]| {
        dictionary([
            ("WebResourceMIMEType", mime.into()),
            ("WebResourceData", Value::Data(bytes.to_vec())),
        ])
    };
    let archive = dictionary([
        ("WebMainResource", resource("text/html", b"html")),
        (
            "WebSubresources",
            Value::Array(vec![
                resource("text/css", b"styles"),
                resource("image/jpeg", b"first image"),
                resource("image/png", b"second image"),
            ]),
        ),
    ]);
    let mut raw = Vec::new();
    archive.to_writer_binary(&mut raw).unwrap();

    let update = next_update(
        FakeBackend::new()
            .answer(
                PullPolicy::AllPromised,
                snapshot(1, &[WEB_ARCHIVE, TEXT], []),
            )
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(
                    1,
                    &[WEB_ARCHIVE, TEXT],
                    [
                        (WEB_ARCHIVE, inline(&raw)),
                        (TEXT, inline("\u{fffc}".as_bytes())),
                    ],
                ),
            ),
    )
    .await;
    assert_clip(
        update.event,
        Clip::Image {
            bytes: b"first image".to_vec(),
            uti: JPEG.to_owned(),
        },
    );

    let update = next_update(
        FakeBackend::new().answer(PullPolicy::AllPromised, snapshot(1, &[WEB_ARCHIVE], [])),
    )
    .await;
    assert_unsupported(update.event, "文件或其他内容");
}

#[tokio::test]
async fn unsupported_types_do_not_pull_payloads() {
    for (types, expected) in [
        (
            &["public.file-url", "com.apple.quicktime-movie"][..],
            Some("视频"),
        ),
        (&["public.mpeg-4"][..], Some("视频")),
        (&["public.zip-archive"][..], Some("文件")),
        (&["com.adobe.pdf"][..], Some("文件")),
        (&["public.rtf"][..], Some("文件或其他内容")),
        (&[][..], None),
    ] {
        let update =
            next_update(FakeBackend::new().answer(PullPolicy::AllPromised, snapshot(1, types, [])))
                .await;
        match expected {
            Some(kind) => assert_unsupported(update.event, kind),
            None => assert!(update.event.is_none()),
        }
    }
}

#[tokio::test]
async fn file_description_supplies_identity_when_listing_omits_it() {
    let mut listing = snapshot(10, &[FILE_DESCRIPTOR, "public.data"], []);
    listing.change = None;
    let described = snapshot(
        10,
        &[FILE_DESCRIPTOR, "public.data"],
        [("public.data", promised(42))],
    );
    let expected = described.change.clone();
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, listing)
            .answer(PullPolicy::Threshold(256 * 1024), described),
    )
    .await;
    let Some(DeviceEvent::FileOffer(offer)) = update.event else {
        panic!("expected file offer");
    };
    assert!(expected.is_some() && offer.change == expected && update.change == expected);
}

#[tokio::test]
async fn files_use_threshold_and_keep_offer_identity() {
    const PDF: &str = "com.adobe.pdf";
    let mut descriptor = Vec::new();
    dictionary([(
        "$objects",
        Value::Array(vec![
            "other.txt".into(),
            "/private/wrong.pdf".into(),
            "报告:草稿.PDF".into(),
        ]),
    )])
    .to_writer_binary(&mut descriptor)
    .unwrap();
    let types = &[FILE_DESCRIPTOR, "public.file-url", PDF];
    for (payload, expected_size, inline_data) in [
        (inline(b"pdf"), 3, Some(b"pdf".to_vec())),
        (promised(300_000), 300_000, None),
    ] {
        let listing = snapshot(10, types, []);
        let offer_change = listing.change.clone();
        let update = next_update(
            FakeBackend::new()
                .answer(PullPolicy::AllPromised, listing)
                .answer(
                    PullPolicy::Threshold(256 * 1024),
                    snapshot(
                        10,
                        types,
                        [(FILE_DESCRIPTOR, inline(&descriptor)), (PDF, payload)],
                    ),
                ),
        )
        .await;
        let Some(DeviceEvent::FileOffer(offer)) = update.event else {
            panic!("expected a file offer");
        };
        assert_eq!(offer.uti, PDF);
        assert_eq!(offer.name, "报告_草稿.PDF");
        assert_eq!(offer.size, expected_size);
        assert!(offer.data == inline_data);
        assert!(offer.change == offer_change && update.change == offer_change);
    }
}

#[tokio::test]
async fn finode_offers_follow_the_archived_url_and_keep_the_file_payload() {
    const BIN: &str = "com.apple.macbinary-archive";
    let uid = |i| Value::Uid(plist::Uid::new(i));
    let mut descriptor = Vec::new();
    dictionary([
        ("$top", dictionary([("root", uid(2))])),
        (
            "$objects",
            Value::Array(vec![
                "$null".into(),
                "unrelated.bin".into(),
                dictionary([("FI URL", uid(3))]),
                dictionary([("NS.base", uid(0)), ("NS.relative", uid(4))]),
                "file:///private/Downloads/%E6%B5%8B%E8%AF%95%20a+b%23%25.bin".into(),
            ]),
        ),
    ])
    .to_writer_binary(&mut descriptor)
    .unwrap();

    for types in [
        vec![FINODE_DESCRIPTOR, BIN],
        vec![FILE_DESCRIPTOR, FINODE_DESCRIPTOR, BIN],
    ] {
        let listing = snapshot(10, &types, []);
        let change = listing.change.clone();
        let update = next_update(
            FakeBackend::new()
                .answer(PullPolicy::AllPromised, listing)
                .answer(
                    PullPolicy::Threshold(256 * 1024),
                    snapshot(
                        10,
                        &types,
                        [
                            (FINODE_DESCRIPTOR, inline(&descriptor)),
                            (BIN, promised(100 * 1024 * 1024)),
                        ],
                    ),
                ),
        )
        .await;
        let Some(DeviceEvent::FileOffer(offer)) = update.event else {
            panic!("expected Files offer")
        };
        assert_eq!(offer.name, "测试 a+b#%.bin");
        assert_eq!(offer.uti, BIN);
        assert_eq!(offer.size, 100 * 1024 * 1024);
        assert!(offer.change == change);
        assert!(offer.data.is_none());
    }
}

#[tokio::test]
async fn finode_with_an_invalid_reference_still_offers_the_inline_file() {
    const BIN: &str = "com.apple.macbinary-archive";
    let mut invalid = Vec::new();
    dictionary([
        (
            "$top",
            dictionary([("root", Value::Uid(plist::Uid::new(99)))]),
        ),
        ("$objects", Value::Array(vec!["unrelated.bin".into()])),
    ])
    .to_writer_binary(&mut invalid)
    .unwrap();
    let types = &[FINODE_DESCRIPTOR, BIN];
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(42, types, []))
            .answer(
                PullPolicy::Threshold(256 * 1024),
                snapshot(
                    42,
                    types,
                    [
                        (FINODE_DESCRIPTOR, inline(&invalid)),
                        (BIN, inline(b"file")),
                    ],
                ),
            ),
    )
    .await;
    let Some(DeviceEvent::FileOffer(offer)) = update.event else {
        panic!("expected Files offer")
    };
    assert!(offer.name.ends_with(".bin"));
    assert_ne!(offer.name, "unrelated.bin");
    assert_eq!(offer.size, 4);
    assert_eq!(offer.data.as_deref(), Some(b"file".as_slice()));
}

#[tokio::test]
async fn skips_a_description_from_a_newer_clipboard_change() {
    let types = &[FILE_DESCRIPTOR, "com.adobe.pdf"];
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(10, types, []))
            .answer(
                PullPolicy::Threshold(256 * 1024),
                snapshot(11, types, [("com.adobe.pdf", inline(b"newer"))]),
            ),
    )
    .await;
    assert!(update.event.is_none());
    assert_eq!(update.change.unwrap().count, 10);
}

#[tokio::test]
async fn watcher_dispatches_fetch_offer_and_emits_the_result() {
    let offer = FileOffer {
        name: "sample.pdf".to_owned(),
        uti: "com.adobe.pdf".to_owned(),
        size: 1,
        change: None,
        data: None,
    };
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, snapshot(1, &[], []))
        .expect_fetch(
            offer.clone(),
            Duration::ZERO,
            FileTransferError::OfferExpired,
        );
    let mut command = Some(DeviceCommand::FetchOffer(offer, 1));
    let mut expired = false;
    watch(
        &mut backend,
        async || pending().await,
        true,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        // A real queue waits for the next command; `None` would mean it closed.
        async || match command.take() {
            Some(command) => Some(command),
            None => pending().await,
        },
        |event| {
            if matches!(
                event,
                DeviceEvent::FileResult(1, Err(FileTransferError::OfferExpired))
            ) {
                expired = true;
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        },
    )
    .await
    .unwrap();
    backend.verify();
    assert!(expired);
}

#[tokio::test(start_paused = true)]
async fn file_description_races_leave_newer_changes_visible_to_the_next_poll() {
    const PDF: &str = "com.adobe.pdf";
    let types = &[FILE_DESCRIPTOR, PDF];
    let listing = |nonce: &str, count| {
        board(
            metadata(nonce.into(), count),
            vec![item(types, dictionary([]))],
        )
    };
    let described = |nonce: &str, count, data: &[u8]| {
        board(
            metadata(nonce.into(), count),
            vec![item(types, dictionary([(PDF, inline(data))]))],
        )
    };
    for changes in [1, 2] {
        let mut backend = FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(9, &[TEXT], []))
            .answer(PullPolicy::AllPromised, listing("nonce", 10))
            .answer(PullPolicy::AllPromised, listing("nonce", 10))
            .answer(
                PullPolicy::Threshold(256 * 1024),
                described("nonce", 11, b"too early"),
            );
        let nonce = if changes == 2 {
            backend = backend
                .answer(PullPolicy::AllPromised, listing("nonce", 11))
                .answer(PullPolicy::AllPromised, listing("nonce", 11))
                .answer(
                    PullPolicy::Threshold(256 * 1024),
                    described("new nonce", 11, b"also too early"),
                );
            "new nonce"
        } else {
            "nonce"
        };
        let expected_change = listing(nonce, 11).change;
        let mut backend = backend
            .answer(PullPolicy::AllPromised, listing(nonce, 11))
            .answer(PullPolicy::AllPromised, listing(nonce, 11))
            .answer(
                PullPolicy::Threshold(256 * 1024),
                described(nonce, 11, b"matching"),
            );
        watch_read_only(
            &mut backend,
            pending,
            false,
            Language::ZhCn,
            |event| match event {
                DeviceEvent::Status(..) => ControlFlow::Continue(()),
                DeviceEvent::FileOffer(offer) => {
                    assert!(offer.change == expected_change);
                    assert_eq!(offer.data.as_deref(), Some(b"matching".as_slice()));
                    ControlFlow::Break(())
                }
                _ => panic!("unexpected clipboard event"),
            },
        )
        .await
        .unwrap();
        backend.verify();
    }
}

#[test]
fn nonce_bytes_and_text_are_distinct_and_count_is_required() {
    let string = board(metadata("same".into(), 4), vec![]);
    let binary = board(metadata(Value::Data(b"same".to_vec()), 4), vec![]);
    let no_nonce = board(dictionary([("changeCount", 4i64.into())]), vec![]);
    let no_count = board(dictionary([("nonce", "same".into())]), vec![]);
    assert!(string.change != binary.change);
    assert!(no_nonce.change.unwrap().nonce.is_none());
    assert!(no_count.change.is_none());
}

#[tokio::test(start_paused = true)]
async fn notifications_trigger_a_pull_before_the_poll_interval() {
    for &notification in &NOTIFICATIONS {
        let mut backend = FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
            .answer(PullPolicy::AllPromised, snapshot(2, &[TEXT], []))
            .answer(PullPolicy::PromiseSecondary, text_at(2, "new"));
        let started = Instant::now();
        let mut names = VecDeque::from(["unrelated notification", notification]);
        let mut ready = false;
        watch_read_only(
            &mut backend,
            async || match names.pop_front() {
                Some(name) => {
                    sleep(Duration::from_millis(50)).await;
                    Ok(name.to_owned())
                }
                None => pending().await,
            },
            false,
            Language::ZhCn,
            |event| {
                if matches!(
                    &event,
                    DeviceEvent::Status(ConnState::Connected { wireless: false }, _)
                ) {
                    ready = true;
                    return ControlFlow::Continue(());
                }
                assert!(ready);
                assert_clip(Some(event), Clip::Text("new".to_owned()));
                assert!(started.elapsed() >= Duration::from_millis(100));
                assert!(started.elapsed() < Duration::from_secs(1));
                ControlFlow::Break(())
            },
        )
        .await
        .unwrap();
        backend.verify();
    }
}

#[tokio::test(start_paused = true)]
async fn two_second_poll_detects_nonce_change_at_the_same_count() {
    let next = || {
        board(
            metadata("new daemon".into(), 1),
            vec![item(&[TEXT], dictionary([]))],
        )
    };
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .answer(PullPolicy::AllPromised, next())
        .answer(PullPolicy::AllPromised, next())
        .answer(
            PullPolicy::PromiseSecondary,
            board(
                metadata("new daemon".into(), 1),
                vec![item(
                    &[TEXT],
                    dictionary([(TEXT, inline(b"after restart"))]),
                )],
            ),
        );
    let started = Instant::now();
    watch_read_only(&mut backend, pending, false, Language::ZhCn, |event| {
        if matches!(event, DeviceEvent::Status(..)) {
            return ControlFlow::Continue(());
        }
        assert_clip(Some(event), Clip::Text("after restart".to_owned()));
        assert!(started.elapsed() >= POLL_INTERVAL && started.elapsed() < Duration::from_secs(3));
        ControlFlow::Break(())
    })
    .await
    .unwrap();
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn notes_64_second_response_times_out_and_next_copy_arrives() {
    let note_types = &[TEXT, PNG, "public.rtf"];
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .answer(PullPolicy::AllPromised, snapshot(2, note_types, []))
        .answer(
            PullPolicy::PromiseSecondary,
            snapshot(
                2,
                note_types,
                [
                    (
                        TEXT,
                        inline(b"Notes text does not replace the clipboard on failure"),
                    ),
                    (PNG, promised(3)),
                ],
            ),
        )
        .delay(
            PullPolicy::AllResolved,
            64,
            snapshot(2, note_types, [(PNG, inline(b"png"))]),
        )
        .answer(PullPolicy::AllPromised, snapshot(2, note_types, [])) // overdue periodic poll
        .answer(PullPolicy::AllPromised, snapshot(2, note_types, [])) // duplicate notification
        .answer(PullPolicy::AllPromised, snapshot(3, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(3, "after Notes"));
    let started = Instant::now();
    let mut signals = VecDeque::from([50, 30_500, 31_000]);
    let mut saw_timeout = false;
    watch_read_only(
        &mut backend,
        async || {
            if let Some(millis) = signals.pop_front() {
                sleep_until(started + Duration::from_millis(millis)).await;
                Ok(NOTIFICATIONS[0].to_owned())
            } else {
                pending().await
            }
        },
        false,
        Language::ZhCn,
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::ReadFailed {
                    timed_out: true, ..
                } => {
                    assert!(!saw_timeout);
                    assert!(started.elapsed() >= Duration::from_secs(30));
                    assert!(started.elapsed() < Duration::from_secs(31));
                    saw_timeout = true;
                }
                event => {
                    assert!(saw_timeout);
                    assert!(started.elapsed() < Duration::from_secs(32));
                    assert_clip(Some(event), Clip::Text("after Notes".to_owned()));
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn lightweight_timeout_keeps_listing_id_and_reports_the_timeout() {
    let listing = snapshot(1, &[TEXT], []);
    let change = listing.change.clone();
    let started = Instant::now();
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, listing)
            .delay(PullPolicy::PromiseSecondary, 64, text_at(2, "slow answer")),
    )
    .await;
    assert!(update.change == change);
    assert!(update.skipped);
    let Some(DeviceEvent::ReadFailed {
        kind,
        image: false,
        timed_out: true,
    }) = update.event
    else {
        panic!("expected a timed-out read");
    };
    assert_eq!(kind.render(Language::ZhCn), "文本");
    assert!(started.elapsed() >= Duration::from_secs(15));
    assert!(started.elapsed() < Duration::from_secs(16));
}

#[tokio::test(start_paused = true)]
async fn listing_timeout_retries_after_five_seconds() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .delay(PullPolicy::AllPromised, 64, snapshot(1, &[TEXT], []))
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .answer(PullPolicy::AllPromised, snapshot(2, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(2, "after retry"));
    let started = Instant::now();
    let mut triggered = false;
    watch_read_only(
        &mut backend,
        async || {
            if triggered {
                return pending().await;
            }
            triggered = true;
            sleep(Duration::from_millis(50)).await;
            Ok(NOTIFICATIONS[0].to_owned())
        },
        false,
        Language::ZhCn,
        |event| {
            if matches!(event, DeviceEvent::Status(..)) {
                return ControlFlow::Continue(());
            }
            assert!(started.elapsed() >= METADATA_TIMEOUT + LISTING_RETRY);
            assert!(started.elapsed() < Duration::from_secs(14));
            assert_clip(Some(event), Clip::Text("after retry".to_owned()));
            ControlFlow::Break(())
        },
    )
    .await
    .unwrap();
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn three_consecutive_failed_polls_end_the_watch() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .error(PullPolicy::AllPromised)
        .error(PullPolicy::AllPromised)
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .error(PullPolicy::AllPromised)
        .error(PullPolicy::AllPromised)
        .error(PullPolicy::AllPromised);
    let result = watch_read_only(&mut backend, pending, false, Language::ZhCn, |event| {
        assert!(matches!(event, DeviceEvent::Status(..)));
        ControlFlow::Continue(())
    })
    .await;
    assert_eq!(result, Err(PasteboardError::MetadataUnresponsive));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn notification_stream_end_is_reported() {
    let mut backend = FakeBackend::new().answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []));
    let result = watch_read_only(
        &mut backend,
        async || {
            sleep(Duration::from_millis(50)).await;
            Err(PasteboardError::NotificationsClosed)
        },
        false,
        Language::ZhCn,
        |event| {
            assert!(matches!(event, DeviceEvent::Status(..)));
            ControlFlow::Continue(())
        },
    )
    .await;
    assert_eq!(result, Err(PasteboardError::NotificationsClosed));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn reconnect_baseline_marks_only_the_disconnected_clip() {
    for (previous, initial, marked) in [
        (None, Some(2), false),
        (Some(2), Some(2), false),
        (Some(1), Some(2), true),
        (Some(1), None, true),
    ] {
        let mut state = PasteboardState {
            last_change: previous.map(|count| text_at(count, "previous").change.unwrap()),
            ..PasteboardState::default()
        };
        let mut backend = FakeBackend::new().answer(
            PullPolicy::AllPromised,
            initial.map_or_else(Snapshot::default, |count| text_at(count, "initial")),
        );
        if marked {
            backend = backend
                .answer(PullPolicy::AllPromised, text_at(2, "offline"))
                .answer(PullPolicy::PromiseSecondary, text_at(2, "offline"));
        }
        let mut events = Vec::new();
        let mut notification = true;
        let mut backend = backend
            .answer(PullPolicy::AllPromised, text_at(3, "fresh"))
            .answer(PullPolicy::PromiseSecondary, text_at(3, "fresh"));
        watch(
            &mut backend,
            async || {
                if std::mem::take(&mut notification) {
                    sleep(Duration::from_secs(1)).await;
                    return Ok(NOTIFICATIONS[0].to_owned());
                }
                pending().await
            },
            true,
            || Language::ZhCn,
            &mut state,
            async || pending().await,
            |event| {
                if let DeviceEvent::Clip {
                    clip: Clip::Text(text),
                    while_disconnected,
                } = event
                {
                    let live = text == "fresh";
                    events.push((text, while_disconnected));
                    if live {
                        return ControlFlow::Break(());
                    }
                }
                ControlFlow::Continue(())
            },
        )
        .await
        .unwrap();
        backend.verify();
        let mut expected = vec![("fresh".to_owned(), false)];
        if marked {
            expected.insert(0, ("offline".to_owned(), true));
        }
        assert_eq!(events, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn reconnect_preserves_the_echo_window() {
    let mut state = PasteboardState {
        last_change: text_at(1, "before").change,
        last_push: Some((Clip::Text("echo".into()).fingerprint(), Instant::now())),
    };
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(2, "echo"))
        .answer(PullPolicy::AllPromised, text_at(2, "echo"))
        .answer(PullPolicy::PromiseSecondary, text_at(2, "echo"))
        .answer(PullPolicy::AllPromised, text_at(3, "fresh"))
        .answer(PullPolicy::PromiseSecondary, text_at(3, "fresh"));
    let mut notification = true;
    watch(
        &mut backend,
        async || {
            if std::mem::take(&mut notification) {
                sleep(Duration::from_secs(1)).await;
                return Ok(NOTIFICATIONS[0].to_owned());
            }
            pending().await
        },
        true,
        || Language::ZhCn,
        &mut state,
        async || pending().await,
        |event| {
            if let DeviceEvent::Clip {
                clip: Clip::Text(text),
                while_disconnected,
            } = event
            {
                assert_eq!(text, "fresh");
                assert!(!while_disconnected);
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn push_and_pull_round_trip_while_suppressing_both_kinds_of_echo() {
    for (uti, bytes, clip, payload) in [
        (
            TEXT,
            PUSH_TEXT.as_bytes().to_vec(),
            Clip::Text(PUSH_TEXT.to_owned()),
            SetItem::Text(PUSH_TEXT.to_owned()),
        ),
        (
            PNG,
            push_png(),
            Clip::Image {
                bytes: push_png(),
                uti: PNG.to_owned(),
            },
            SetItem::Png(push_png()),
        ),
    ] {
        let read_back = || snapshot(3, &[uti], [(uti, inline(&bytes))]);
        let decoded = next_update(
            FakeBackend::new()
                .answer(PullPolicy::AllPromised, snapshot(3, &[uti], []))
                .answer(PullPolicy::PromiseSecondary, read_back()),
        )
        .await;
        assert_clip(decoded.event, clip.clone());
        let different_nonce = |entries| {
            board(
                metadata("new daemon".into(), 3),
                vec![item(&[TEXT], entries)],
            )
        };
        let mut backend = FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
            .expect_set(
                payload,
                Duration::from_millis(200),
                Ok(snapshot(2, &[uti], []).change),
            )
            // Reading runs beside the SET: the phone's copy of the pushed item is
            // read while the SET still awaits its reply, and dropped as an echo.
            .answer(PullPolicy::AllPromised, snapshot(2, &[uti], []))
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(2, &[uti], [(uti, inline(&bytes))]),
            )
            .answer(PullPolicy::AllPromised, snapshot(3, &[uti], []))
            .answer(PullPolicy::PromiseSecondary, read_back())
            .answer(PullPolicy::AllPromised, different_nonce(dictionary([])))
            .answer(
                PullPolicy::PromiseSecondary,
                different_nonce(dictionary([(TEXT, inline(b"new phone content"))])),
            );
        let (sender, mut commands) = mpsc::channel(1);
        let started = Instant::now();
        // The first notification arrives while SET is still awaiting its reply.
        let mut signals = VecDeque::from([10, 300, 400]);
        let mut pushed = Some(clip);
        let mut successful_set = false;
        let result = watch(
            &mut backend,
            async || match signals.pop_front() {
                Some(millis) => {
                    sleep_until(started + Duration::from_millis(millis)).await;
                    Ok(NOTIFICATIONS[0].to_owned())
                }
                None => pending().await,
            },
            false,
            || Language::ZhCn,
            &mut PasteboardState::default(),
            async || commands.recv().await,
            |event| {
                match event {
                    DeviceEvent::Status(..) => {
                        assert!(
                            sender
                                .try_send(DeviceCommand::Push(pushed.take().unwrap(), None))
                                .is_ok()
                        );
                    }
                    DeviceEvent::PushResult(None, Ok(())) => successful_set = true,
                    event => {
                        assert!(successful_set);
                        assert_clip(Some(event), Clip::Text("new phone content".to_owned()));
                        return ControlFlow::Break(());
                    }
                }
                ControlFlow::Continue(())
            },
        )
        .await;
        assert!(matches!(result, Ok(None)));
        backend.verify();
    }
}

#[tokio::test(start_paused = true)]
async fn echo_window_ends_at_120_seconds_from_set_start() {
    let clip = Clip::Text(PUSH_TEXT.to_owned());
    let mut state = PasteboardState::default();
    let mut backend = FakeBackend::new().expect_set(
        SetItem::Text(PUSH_TEXT.to_owned()),
        Duration::from_secs(1),
        Ok(None),
    );
    assert!(!state.is_echo(&clip));
    let started = Instant::now();
    state.push(&mut backend, clip.clone()).await.unwrap();
    assert!(state.is_echo(&clip));
    assert!(!state.is_echo(&Clip::Text("other text".to_owned())));
    let before_expiry = ECHO_WINDOW - Duration::from_millis(1);
    advance(before_expiry - started.elapsed()).await;
    assert!(state.is_echo(&clip));
    advance(Duration::from_millis(1)).await;
    assert!(!state.is_echo(&clip));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn set_timeout_and_missing_count_keep_the_previous_change() {
    let mut state = PasteboardState {
        last_change: snapshot(4, &[TEXT], []).change,
        ..PasteboardState::default()
    };
    let initial = state.last_change.clone();
    let mut backend = FakeBackend::new()
        .expect_set(SetItem::Text("first".to_owned()), Duration::ZERO, Ok(None))
        .expect_set(
            SetItem::Text("second".to_owned()),
            Duration::from_secs(64),
            Ok(snapshot(5, &[TEXT], []).change),
        );
    let first = Clip::Text("first".to_owned());
    state.push(&mut backend, first.clone()).await.unwrap();
    assert!(state.last_change == initial);
    assert!(state.is_echo(&first));

    let second = Clip::Text("second".to_owned());
    let started = Instant::now();
    assert_eq!(
        state.push(&mut backend, second.clone()).await,
        Err(PasteboardError::RequestTimeout),
    );
    assert!(started.elapsed() >= SET_TIMEOUT);
    assert!(started.elapsed() < SET_TIMEOUT + Duration::from_millis(100));
    assert!(state.last_change == initial);
    assert!(!state.is_echo(&first));
    assert!(state.is_echo(&second));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn failed_push_reports_an_error_and_leaves_the_session_available() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .expect_set(
            SetItem::Text(PUSH_TEXT.to_owned()),
            Duration::ZERO,
            Err(PasteboardError::RequestFailed),
        )
        .answer(PullPolicy::AllPromised, snapshot(2, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(2, "a phone copy"));
    let (sender, mut commands) = mpsc::channel(1);
    let mut signaled = false;
    let mut saw_error = false;
    let result = watch(
        &mut backend,
        async || {
            if signaled {
                return pending().await;
            }
            signaled = true;
            sleep(Duration::from_millis(50)).await;
            Ok(NOTIFICATIONS[0].to_owned())
        },
        false,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        async || commands.recv().await,
        |event| {
            match event {
                DeviceEvent::Status(..) => {
                    let push = DeviceCommand::Push(Clip::Text(PUSH_TEXT.to_owned()), None);
                    assert!(sender.try_send(push).is_ok());
                }
                DeviceEvent::PushResult(None, Err(PasteboardError::RequestFailed)) => {
                    saw_error = true
                }
                event => {
                    assert!(saw_error);
                    assert_clip(Some(event), Clip::Text("a phone copy".to_owned()));
                    assert!(sender.try_send(DeviceCommand::Retry).is_ok());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await;
    assert!(matches!(result, Ok(Some(DeviceCommand::Retry))));
    backend.verify();
}

#[tokio::test]
async fn an_offer_and_unprepared_images_never_reach_set() {
    let mut backend = FakeBackend::new();
    let mut state = PasteboardState::default();
    for clip in [
        Clip::File(FileOffer {
            name: "sample.txt".to_owned(),
            uti: TEXT.to_owned(),
            size: 4,
            change: None,
            data: Some(b"test".to_vec()),
        }),
        Clip::Image {
            bytes: vec![1],
            uti: JPEG.to_owned(),
        },
        Clip::Image {
            bytes: Vec::new(),
            uti: PNG.to_owned(),
        },
    ] {
        assert_eq!(
            state.push(&mut backend, clip).await,
            Err(PasteboardError::UnsupportedPush),
        );
    }
    assert!(state.last_push.is_none());
    backend.verify();
}

/// Commands delivered at fixed times after `started`, then none. Never reports a
/// closed queue. Like the real queue it is cancellation-safe: a command leaves the
/// list only when it is returned, so a dropped wait loses nothing.
fn timed_commands(
    started: Instant,
    commands: Vec<(u64, DeviceCommand)>,
) -> impl AsyncFnMut() -> Option<DeviceCommand> {
    let mut commands = VecDeque::from(commands);
    async move || {
        let Some(&(millis, _)) = commands.front() else {
            return pending().await;
        };
        sleep_until(started + Duration::from_millis(millis)).await;
        commands.pop_front().map(|(_, command)| command)
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_read_does_not_hold_up_a_push_and_is_dropped_once_superseded() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "before"))
        // A phone change whose content takes ten seconds to arrive.
        .answer(PullPolicy::AllPromised, snapshot(2, &[TEXT], []))
        .delay(
            PullPolicy::PromiseSecondary,
            10,
            text_at(2, "slow phone copy"),
        )
        .expect_set(
            SetItem::Text(PUSH_TEXT.to_owned()),
            Duration::ZERO,
            Ok(snapshot(3, &[TEXT], []).change),
        )
        // The overdue poll after the slow read sees the push as the latest change.
        .answer(PullPolicy::AllPromised, snapshot(3, &[TEXT], []))
        // A later phone copy still syncs.
        .answer(PullPolicy::AllPromised, snapshot(4, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(4, "newer phone copy"));
    let started = Instant::now();
    let mut signals = VecDeque::from([500, 12_000]);
    let mut pushed_at = None;
    watch(
        &mut backend,
        async || match signals.pop_front() {
            Some(millis) => {
                sleep_until(started + Duration::from_millis(millis)).await;
                Ok(NOTIFICATIONS[0].to_owned())
            }
            None => pending().await,
        },
        true,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(
            started,
            vec![(
                1_000,
                DeviceCommand::Push(Clip::Text(PUSH_TEXT.to_owned()), Some(7)),
            )],
        ),
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::PushResult(Some(7), Ok(())) => pushed_at = Some(started.elapsed()),
                event => {
                    // The slow read began before the push replaced the phone's
                    // clipboard, so writing it to the PC would undo the user's copy.
                    assert_clip(Some(event), Clip::Text("newer phone copy".to_owned()));
                    assert_eq!(started.elapsed(), Duration::from_secs(12));
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert_eq!(pushed_at, Some(Duration::from_secs(1)));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn a_download_does_not_hold_up_polls_or_pushes() {
    let offer = FileOffer {
        name: "large.zip".to_owned(),
        uti: "public.zip-archive".to_owned(),
        size: 1,
        change: None,
        data: None,
    };
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "before"))
        .expect_fetch(
            offer.clone(),
            Duration::from_secs(5),
            FileTransferError::OfferExpired,
        )
        .expect_set(
            SetItem::Text(PUSH_TEXT.to_owned()),
            Duration::ZERO,
            Ok(None),
        )
        // Periodic polls keep running at 2 s and 4 s during the download.
        .answer(PullPolicy::AllPromised, text_at(1, "before"))
        .answer(PullPolicy::AllPromised, text_at(1, "before"));
    let started = Instant::now();
    let mut pushed_at = None;
    watch(
        &mut backend,
        async || pending().await,
        true,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(
            started,
            vec![
                (0, DeviceCommand::FetchOffer(offer, 3)),
                (
                    1_000,
                    DeviceCommand::Push(Clip::Text(PUSH_TEXT.to_owned()), None),
                ),
            ],
        ),
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::PushResult(None, Ok(())) => pushed_at = Some(started.elapsed()),
                DeviceEvent::FileResult(3, Err(FileTransferError::OfferExpired)) => {
                    assert_eq!(started.elapsed(), Duration::from_secs(5));
                    return ControlFlow::Break(());
                }
                _ => panic!("unexpected event"),
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert_eq!(pushed_at, Some(Duration::from_secs(1)));
    backend.verify();
}

#[tokio::test]
async fn secondary_pull_becoming_a_file_offer_is_skipped_and_picked_up_next_poll() {
    use super::content::DESCRIPTION_BYTES;

    let file_snapshot = || {
        snapshot(
            2,
            &[FILE_DESCRIPTOR, "com.adobe.pdf"],
            [
                (FILE_DESCRIPTOR, inline(b"not-a-plist")),
                ("com.adobe.pdf", promised(1024)),
            ],
        )
    };
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
            .answer(PullPolicy::PromiseSecondary, file_snapshot()),
    )
    .await;
    assert!(update.skipped);
    assert!(update.event.is_none());
    assert_eq!(update.change.unwrap().count, 1);

    let follow_up = next_update(
        FakeBackend::new()
            .answer(
                PullPolicy::AllPromised,
                snapshot(2, &[FILE_DESCRIPTOR, "com.adobe.pdf"], []),
            )
            .answer(PullPolicy::Threshold(DESCRIPTION_BYTES), file_snapshot()),
    )
    .await;
    assert!(!follow_up.skipped);
    assert!(matches!(follow_up.event, Some(DeviceEvent::FileOffer(_))));
}

#[tokio::test]
async fn all_resolved_change_mid_read_skips_instead_of_reporting_unavailable_image() {
    let update = next_update(
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[PNG], []))
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(1, &[PNG], [(PNG, promised(16))]),
            )
            .answer(PullPolicy::AllResolved, text_at(2, "newer text")),
    )
    .await;
    assert!(update.skipped);
    assert!(update.event.is_none());
    assert_eq!(update.change.unwrap().count, 1);
}

#[tokio::test]
async fn oversized_pull_reply_reports_read_failed_without_dropping_session() {
    for (policy, listing, extra) in [
        (PullPolicy::PromiseSecondary, snapshot(1, &[TEXT], []), None),
        (
            PullPolicy::AllResolved,
            snapshot(1, &[PNG], []),
            Some(snapshot(1, &[PNG], [(PNG, promised(16))])),
        ),
    ] {
        let mut backend = FakeBackend::new().answer(PullPolicy::AllPromised, listing);
        if let Some(secondary) = extra {
            backend = backend.answer(PullPolicy::PromiseSecondary, secondary);
        }
        let update = next_update(backend.too_large(policy)).await;
        assert!(update.skipped);
        assert_eq!(update.change.unwrap().count, 1);
        assert!(matches!(
            update.event,
            Some(DeviceEvent::ReadFailed {
                timed_out: false,
                ..
            })
        ));
    }
}
