use std::future::pending;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

use base64::{Engine, engine::general_purpose::STANDARD};
use copiago_core::clip::{Clip, FileOffer};
use plist::Value;
use tokio::{sync::mpsc, time::sleep};

use super::content::{RESOLVE_TIMEOUT, Snapshot};
use super::file_offer::FILE_DESCRIPTOR;
use super::*;

mod groups;
mod text;

const TEXT: &str = "public.utf8-plain-text";
const PNG: &str = "public.png";
const JPEG: &str = "public.jpeg";
const HEIC: &str = "public.heic";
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
        accepted: Option<PasteboardChange>,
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
            accepted: None,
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
    async fn upload(
        &mut self,
        mut file: crate::Upload,
        _: u64,
        progress: &mut dyn FnMut(crate::UploadProgress),
    ) -> Result<(), crate::UploadError> {
        progress(crate::UploadProgress {
            item: None,
            acknowledged: 0,
            bytes_per_second: 0,
        });
        let _ = (&mut file.cancel).await;
        Err(crate::UploadError::Cancelled)
    }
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

    async fn set(
        &mut self,
        item: SetItem,
        accepted: &mut Option<PasteboardChange>,
        image: Option<&ImageFence>,
    ) -> Result<(), PasteboardError> {
        if let Some(fence) = image {
            fence.check(self).await?;
        }
        let Some(Request::Set {
            item: expected,
            accepted: early,
            delay,
            result,
        }) = self.pop_front()
        else {
            panic!("unexpected SET");
        };
        assert!(item == expected, "unexpected SET payload");
        *accepted = early;
        if !delay.is_zero() {
            sleep(delay).await;
        }
        *accepted = result?;
        Ok(())
    }

    async fn fetch_file(
        &mut self,
        offer: FileOffer,
        _folder: Option<&std::path::Path>,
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
        async |_| pending().await,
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

pub(super) fn snapshot<const N: usize>(
    count: i64,
    types: &[&str],
    entries: [(&str, Value); N],
) -> Snapshot {
    board(
        metadata("nonce".into(), count),
        vec![item(types, dictionary(entries))],
    )
}

pub(super) fn inline(bytes: &[u8]) -> Value {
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
        ..
    }) = event
    else {
        panic!("expected a clipboard event");
    };
    assert!(clip == expected);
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
        let Some(DeviceEvent::Clip { image_trace, .. }) = &update.event else {
            panic!()
        };
        let trace = image_trace.to_string();
        let jpeg = if !delay.is_zero() {
            "Timeout"
        } else if data.is_some() {
            "Invalid"
        } else {
            "Failed"
        };
        assert!(
            trace.contains(&format!(
                "heic=true jpeg={jpeg} png=Selected fallback=selected format=image/png"
            )),
            "{trace}"
        );
        assert_clip(update.event, test_image(PNG, &png));
    }
}

#[tokio::test]
async fn newer_phone_copy_during_heic_resolution_drops_the_original_and_the_alternate() {
    for before in [true, false] {
        let mut backend = heic_with_promised_alternatives();
        if !before {
            backend = backend.alternate_listing(heic_listing(128)).resolve(
                0,
                JPEG,
                Some(b"\xff\xd8\xff\x01"),
            );
        }
        let update = next_update(backend.alternate_listing(text_at(2, "newer"))).await;
        assert!(update.skipped && update.event.is_none());
        // Leave the new count visible to the next device poll.
        assert!(update.change == heic_listing(128).change);
    }
}

#[tokio::test]
async fn final_failed_alternate_still_rechecks_before_falling_back_to_heic() {
    for changed in [true, false] {
        let backend = heic_with_promised_alternatives()
            .alternate_listing(heic_listing(128))
            .resolve(0, JPEG, None)
            .alternate_listing(heic_listing(128))
            .resolve(0, PNG, None)
            .alternate_listing(if changed {
                text_at(2, "newer")
            } else {
                heic_listing(128)
            });
        let update = next_update(backend).await;
        if changed {
            assert!(update.skipped && update.event.is_none());
        } else {
            assert_clip(update.event, test_image(HEIC, b"heic"));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn heic_never_falls_back_when_the_final_change_check_times_out() {
    let update = next_update(
        heic_with_promised_alternatives()
            .alternate_listing(heic_listing(128))
            .resolve(0, JPEG, Some(b"\xff\xd8\xff\x01"))
            .delay_alternate_listing(Duration::from_secs(16), heic_listing(128)),
    )
    .await;
    assert!(matches!(
        update.event,
        Some(DeviceEvent::ReadFailed {
            image: true,
            timed_out: true,
            ..
        })
    ));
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
        let Some(DeviceEvent::FileOffer(offer, _)) = update.event else {
            panic!("expected a file offer");
        };
        assert_eq!(offer.uti, PDF);
        assert_eq!(offer.name, "报告_草稿.PDF");
        assert_eq!(offer.size, expected_size);
        assert!(offer.data == inline_data);
        assert!(offer.change == offer_change && update.change == offer_change);
    }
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
                DeviceEvent::FileOffer(offer, _) => {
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
        let mut pushed = Some(clip.clone());
        let mut state = PasteboardState::default();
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
            &mut state,
            async |upload_only| {
                if upload_only {
                    pending().await
                } else {
                    commands.recv().await
                }
            },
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
        assert!(
            !state.is_echo(&clip),
            "a newer phone copy supersedes the PC push"
        );
        backend.verify();
    }
}

/// Commands delivered at fixed times after `started`, then none. Never reports a
/// closed queue. Like the real queue it is cancellation-safe: a command leaves the
/// list only when it is returned, so a dropped wait loses nothing.
fn timed_commands(
    started: Instant,
    commands: Vec<(u64, DeviceCommand)>,
) -> impl AsyncFnMut(bool) -> Option<DeviceCommand> {
    let mut commands = VecDeque::from(commands);
    async move |upload_only| {
        let Some(&(millis, ref command)) = commands.front() else {
            return pending().await;
        };
        if upload_only && !matches!(command, DeviceCommand::Upload(..)) {
            return pending().await;
        }
        sleep_until(started + Duration::from_millis(millis)).await;
        commands.pop_front().map(|(_, command)| command)
    }
}

#[tokio::test(start_paused = true)]
async fn pause_cancels_slow_read_and_rebases_before_draining_deferred_notifications() {
    let mut state = PasteboardState::default();
    let sync = state.sync.clone();
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
        .answer(PullPolicy::AllPromised, snapshot(2, &[TEXT], []))
        .delay(PullPolicy::PromiseSecondary, 10, text_at(2, "late"))
        .answer(PullPolicy::AllPromised, text_at(3, "paused"))
        // Resume plus a pending notification: never request a file description.
        .answer(PullPolicy::AllPromised, snapshot(4, &[FILE_DESCRIPTOR], []))
        .answer(PullPolicy::AllPromised, snapshot(4, &[FILE_DESCRIPTOR], []))
        .answer(PullPolicy::AllPromised, snapshot(5, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(5, "next"));
    let started = Instant::now();
    let mut times = VecDeque::from([10, 50, 100, 150]);
    let mut ready = false;
    watch(
        &mut backend,
        async || {
            let Some(ms) = times.pop_front() else {
                return pending().await;
            };
            sleep_until(started + Duration::from_millis(ms)).await;
            match ms {
                50 => sync.set_paused(true),
                100 => sync.set_paused(false),
                _ => (),
            }
            Ok(NOTIFICATIONS[0].into())
        },
        false,
        || Language::ZhCn,
        &mut state,
        async |_| pending().await,
        |event| {
            match event {
                DeviceEvent::Status(..) => (),
                DeviceEvent::SyncBoundary(epoch) => {
                    assert!(sync.current().accepts(epoch));
                    ready = true;
                }
                event => {
                    assert!(ready);
                    assert_clip(Some(event), Clip::Text("next".into()));
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn late_file_verification_cannot_rewind_the_resume_baseline() {
    let mut state = PasteboardState::default();
    let sync = state.sync.clone();
    sync.set_paused(true);
    let write = copiago_core::clip::FileWrite::default();
    let clip = Clip::OutboundFile {
        write: write.clone(),
        delivery: FileDelivery::Shortcut,
        bytes: vec![1, 2],
    };
    let accepted = snapshot(2, &["public.zip-archive"], []).change;
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "initial"))
        .push_back(Request::Set {
            item: SetItem::File {
                write,
                delivery: FileDelivery::Shortcut,
                bytes: vec![1, 2],
                id: 11,
                digest: clip.fingerprint(),
            },
            accepted: accepted.clone(),
            delay: Duration::from_millis(200),
            result: Err(PasteboardError::ShortcutUnconfirmed),
        })
        .answer(PullPolicy::AllPromised, text_at(3, "private"))
        // A pending notification must not even resolve the private item.
        .answer(PullPolicy::AllPromised, snapshot(3, &[TEXT], []))
        .answer(PullPolicy::AllPromised, snapshot(4, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(4, "next"));
    let started = Instant::now();
    let mut times = VecDeque::from([50, 300]);
    let mut ready = false;
    let mut finished = false;
    watch(
        &mut backend,
        async || {
            let Some(ms) = times.pop_front() else {
                return pending().await;
            };
            sleep_until(started + Duration::from_millis(ms)).await;
            if ms == 50 {
                sync.set_paused(false);
            }
            Ok(NOTIFICATIONS[0].into())
        },
        false,
        || Language::ZhCn,
        &mut state,
        timed_commands(started, vec![(10, DeviceCommand::Push(clip, Some(11)))]),
        |event| {
            match event {
                DeviceEvent::Status(..) | DeviceEvent::FileWriteStarted(11) => (),
                DeviceEvent::SyncBoundary(epoch) => ready = sync.current().accepts(epoch),
                DeviceEvent::PushResult(Some(11), Err(PasteboardError::ShortcutUnconfirmed)) => {
                    assert!(ready);
                    finished = true;
                }
                event => {
                    assert!(finished);
                    assert_clip(Some(event), Clip::Text("next".into()));
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert!(state.wrote_change(accepted.as_ref()));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn manual_image_crossing_resume_suppresses_echo_before_and_after_set_reply() {
    let mut state = PasteboardState::default();
    let sync = state.sync.clone();
    sync.set_paused(true);
    let clip = Clip::Image {
        bytes: push_png(),
        uti: PNG.into(),
    };
    let image = || snapshot(3, &[PNG], [(PNG, inline(&push_png()))]);
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "initial"))
        .expect_set(
            SetItem::Png(push_png()),
            Duration::from_millis(200),
            Ok(image().change),
        )
        .answer(PullPolicy::AllPromised, text_at(2, "private"))
        .answer(PullPolicy::AllPromised, snapshot(2, &[TEXT], []))
        .answer(PullPolicy::AllPromised, snapshot(3, &[PNG], []))
        .answer(PullPolicy::PromiseSecondary, image())
        .answer(PullPolicy::AllPromised, snapshot(4, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(4, "next"));
    let started = Instant::now();
    let mut times = VecDeque::from([50, 100, 300]);
    let mut finished = false;
    watch(
        &mut backend,
        async || {
            let Some(ms) = times.pop_front() else {
                return pending().await;
            };
            sleep_until(started + Duration::from_millis(ms)).await;
            if ms == 50 {
                sync.set_paused(false);
            }
            Ok(NOTIFICATIONS[0].into())
        },
        false,
        || Language::ZhCn,
        &mut state,
        timed_commands(started, vec![(10, DeviceCommand::Push(clip, Some(11)))]),
        |event| {
            match event {
                DeviceEvent::Status(..) | DeviceEvent::SyncBoundary(_) => (),
                DeviceEvent::PushResult(Some(11), Ok(())) => finished = true,
                event => {
                    assert!(
                        finished,
                        "in-flight image bounced back before SET completed"
                    );
                    assert_clip(Some(event), Clip::Text("next".into()));
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert!(state.wrote_change(image().change.as_ref()));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn pause_while_offline_ignores_old_commands_and_reconnect_snapshot_but_allows_manual_io() {
    let mut state = PasteboardState {
        last_change: text_at(1, "before").change,
        ..Default::default()
    };
    let before = state.sync.current();
    state.sync.set_paused(true);
    state.sync.set_paused(false);
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(2, "private"))
        .expect_set(SetItem::Text("manual".into()), Duration::ZERO, Ok(None))
        .answer(PullPolicy::AllPromised, snapshot(3, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(3, "next"));
    let started = Instant::now();
    let mut results = Vec::new();
    watch(
        &mut backend,
        async || {
            sleep(Duration::from_millis(100)).await;
            Ok(NOTIFICATIONS[0].into())
        },
        true,
        || Language::ZhCn,
        &mut state,
        timed_commands(
            started,
            vec![
                (
                    10,
                    DeviceCommand::GuardedPush(
                        Clip::Text("old".into()),
                        Some(1),
                        crate::PushGuard::automatic(before),
                    ),
                ),
                (
                    20,
                    DeviceCommand::Push(Clip::Text("manual".into()), Some(2)),
                ),
            ],
        ),
        |event| {
            match event {
                DeviceEvent::Status(..) | DeviceEvent::SyncBoundary(_) => (),
                DeviceEvent::PushResult(Some(id), result) => results.push((id, result.is_ok())),
                event => {
                    assert_clip(Some(event), Clip::Text("next".into()));
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert_eq!(results, [(1, false), (2, true)]);
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn paused_worker_only_downloads_confirmed_files() {
    let sync = SyncControl::default();
    let before = sync.current();
    sync.set_paused(true);
    let offer = FileOffer {
        name: "sample.pdf".into(),
        uti: "com.adobe.pdf".into(),
        size: 1,
        change: None,
        data: None,
    };
    let backend = FakeBackend::new().expect_fetch(
        offer.clone(),
        Duration::ZERO,
        FileTransferError::Truncated,
    );
    let (tx, _) = mpsc::unbounded_channel();
    let (backend, _, result) = fetch_lane(
        backend,
        offer.clone(),
        1,
        None,
        tx.clone(),
        &sync,
        Some(before),
    )
    .await;
    assert!(matches!(result, Err(FileTransferError::OfferExpired)));
    let (backend, _, result) = fetch_lane(backend, offer, 2, None, tx, &sync, None).await;
    assert!(matches!(result, Err(FileTransferError::Truncated)));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn notification_loss_keeps_polling_and_resumes_delivery_on_the_same_session() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
        .answer(PullPolicy::AllPromised, text_at(1, "healthy"))
        .answer(PullPolicy::AllPromised, text_at(2, "poll"))
        .answer(PullPolicy::AllPromised, text_at(2, "poll"))
        .answer(PullPolicy::PromiseSecondary, text_at(2, "poll"))
        .answer(PullPolicy::AllPromised, text_at(3, "notification"))
        .answer(PullPolicy::PromiseSecondary, text_at(3, "notification"));
    let started = Instant::now();
    let mut attempts = 0;
    let mut connected = 0;
    let mut received = Vec::new();
    watch_read_only(
        &mut backend,
        async || {
            attempts += 1;
            match attempts {
                1 => {
                    sleep(Duration::from_millis(50)).await;
                    Err(PasteboardError::NotificationsClosed)
                }
                2 => Err(PasteboardError::NotificationsUnavailable),
                3 => Ok(NOTIFICATIONS[0].into()),
                _ => pending().await,
            }
        },
        true,
        Language::ZhCn,
        |event| {
            match event {
                DeviceEvent::Status(ConnState::Connected { .. }, _) => connected += 1,
                DeviceEvent::Clip {
                    clip: Clip::Text(text),
                    while_disconnected: false,
                    ..
                } => received.push(text),
                _ => panic!("unexpected event"),
            }
            if received.len() == 2 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        },
    )
    .await
    .unwrap();
    assert_eq!(connected, 1);
    assert_eq!(received, ["poll", "notification"]);
    assert!(started.elapsed() < Duration::from_secs(4));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn a_dead_tunnel_after_notification_loss_reconnects_without_waiting_for_periodic_polls() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "before"))
        .push_back(Request::Pull {
            policy: PullPolicy::AllPromised,
            delay: Duration::ZERO,
            result: Err(PasteboardError::RequestFailed),
        });
    let started = Instant::now();
    let result = watch_read_only(
        &mut backend,
        async || {
            sleep(Duration::from_millis(50)).await;
            Err(PasteboardError::NotificationsClosed)
        },
        true,
        Language::ZhCn,
        |_| ControlFlow::Continue(()),
    )
    .await;
    assert_eq!(result, Err(PasteboardError::MetadataUnresponsive));
    assert!(started.elapsed() < Duration::from_secs(1));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn a_proxy_outage_does_not_cancel_an_inflight_push() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "before"))
        .expect_set(
            SetItem::Text("copy".into()),
            Duration::from_millis(500),
            Ok(None),
        )
        .answer(PullPolicy::AllPromised, text_at(1, "healthy"));
    let mut done = false;
    watch(
        &mut backend,
        async || {
            sleep(Duration::from_millis(100)).await;
            Err(PasteboardError::NotificationsClosed)
        },
        true,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(
            Instant::now(),
            vec![(10, DeviceCommand::Push(Clip::Text("copy".into()), Some(7)))],
        ),
        |event| match event {
            DeviceEvent::Status(..) => ControlFlow::Continue(()),
            DeviceEvent::PushResult(Some(7), Ok(())) => {
                done = true;
                ControlFlow::Break(())
            }
            _ => panic!("unexpected event"),
        },
    )
    .await
    .unwrap();
    assert!(done);
    backend.verify();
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
async fn an_upload_can_be_cancelled_while_text_pushes_continue() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "before"))
        .expect_set(SetItem::Text(PUSH_TEXT.into()), Duration::ZERO, Ok(None));
    let (cancel, token) = tokio::sync::oneshot::channel();
    let mut cancel = Some(cancel);
    let file = crate::Upload {
        target_epoch: 0,
        source: crate::UploadSource::Single {
            file: std::fs::File::open(std::env::current_exe().unwrap()).unwrap(),
            name: "sample".into(),
            size: 123,
            receipt: None,
        },
        cancel: token,
    };
    let mut started = false;
    let mut finished = false;
    watch(
        &mut backend,
        async || pending().await,
        true,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(
            Instant::now(),
            vec![
                (0, DeviceCommand::Upload(file, 1)),
                (
                    500,
                    DeviceCommand::Push(Clip::Text(PUSH_TEXT.into()), Some(2)),
                ),
            ],
        ),
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::UploadProgress(1, _) => started = true,
                DeviceEvent::PushResult(Some(2), Ok(())) => {
                    assert!(started);
                    cancel.take().unwrap().send(()).unwrap();
                }
                DeviceEvent::UploadResult(1, Err(crate::UploadError::Cancelled)) => {
                    finished = true;
                    return ControlFlow::Break(());
                }
                _ => panic!("unexpected event"),
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert!(finished);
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
                (
                    0,
                    DeviceCommand::FetchOffer {
                        offer,
                        id: 3,
                        target: 0,
                        folder: None,
                        auto: None,
                    },
                ),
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

fn remote_refusal(domain: &str, code: i64) -> Value {
    dictionary([(
        "error",
        dictionary([
            ("domain", domain.into()),
            ("code", code.into()),
            (
                "userInfo",
                dictionary([(
                    "NSLocalizedDescription",
                    "The pasteboard contains type 'com.apple.is-remote-clipboard'".into(),
                )]),
            ),
        ]),
    )])
}

#[test]
fn only_the_core_device_remote_clipboard_error_counts_as_a_refusal() {
    assert!(content::is_remote_refusal(&remote_refusal(
        "com.apple.dt.CoreDeviceError",
        26006
    )));
    assert!(!content::is_remote_refusal(&remote_refusal(
        "com.apple.dt.CoreDeviceError",
        26005
    )));
    assert!(!content::is_remote_refusal(&remote_refusal(
        "NSCocoaErrorDomain",
        26006
    )));
    assert!(!content::is_remote_refusal(&dictionary([(
        "command",
        "PULL_REPLY".into()
    )])));
}

#[tokio::test(start_paused = true)]
async fn universal_clipboard_content_keeps_the_connection_and_is_reported_once() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .answer(PullPolicy::AllPromised, Snapshot::remote()) // copied on a Mac
        .answer(PullPolicy::AllPromised, Snapshot::remote()) // periodic poll
        .answer(PullPolicy::AllPromised, Snapshot::remote()) // unlocked
        .answer(PullPolicy::AllPromised, Snapshot::remote()) // periodic poll
        .answer(PullPolicy::AllPromised, snapshot(3, &[TEXT], [])) // copied on the iPhone
        .answer(PullPolicy::PromiseSecondary, text_at(3, "copied on iPhone"));
    let started = Instant::now();
    let mut signals = VecDeque::from([
        (50, NOTIFICATIONS[0]),
        (2_500, NOTIFICATIONS[1]),
        (5_000, NOTIFICATIONS[0]),
    ]);
    let mut notices = 0;
    watch_read_only(
        &mut backend,
        async || {
            if let Some((millis, name)) = signals.pop_front() {
                sleep_until(started + Duration::from_millis(millis)).await;
                Ok(name.to_owned())
            } else {
                pending().await
            }
        },
        true,
        Language::ZhCn,
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::RemoteClipboard => notices += 1,
                event => {
                    assert_clip(Some(event), Clip::Text("copied on iPhone".to_owned()));
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert_eq!(notices, 1);
    backend.verify();
}

#[test]
fn accepted_file_write_rearms_remote_clipboard_notice() {
    let mut state = PasteboardState::default();
    assert!(state.note_remote(true));
    assert!(!state.note_remote(true));
    state.finish_push(snapshot(2, &[PNG], []).change, true, state.baseline);
    assert!(state.note_remote(true));
    assert!(!state.note_remote(true));
}

/// Runs a watch with notifications at the given times and counts remote notices
/// until the first clip, which must be `expected`.
async fn count_remote_notices(
    mut backend: FakeBackend,
    notifications: &[u64],
    expected: &str,
) -> usize {
    let started = Instant::now();
    let mut signals: VecDeque<u64> = notifications.iter().copied().collect();
    let mut notices = 0;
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
        true,
        Language::ZhCn,
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::RemoteClipboard => notices += 1,
                event => {
                    assert_clip(Some(event), Clip::Text(expected.to_owned()));
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    backend.verify();
    notices
}

#[tokio::test(start_paused = true)]
async fn universal_clipboard_content_found_without_a_notification_is_reported_once() {
    // Already on the pasteboard when CopiaGo connects.
    let at_connect = FakeBackend::new()
        .answer(PullPolicy::AllPromised, Snapshot::remote())
        .answer(PullPolicy::AllPromised, Snapshot::remote()) // periodic poll
        .answer(PullPolicy::AllPromised, snapshot(2, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(2, "after connect"));
    assert_eq!(
        count_remote_notices(at_connect, &[3_000], "after connect").await,
        1
    );

    // Arrived while the change notification was missed: only polls see it.
    let missed = FakeBackend::new()
        .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
        .answer(PullPolicy::AllPromised, Snapshot::remote()) // periodic poll
        .answer(PullPolicy::AllPromised, Snapshot::remote()) // periodic poll
        .answer(PullPolicy::AllPromised, snapshot(3, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(3, "after missed"));
    assert_eq!(
        count_remote_notices(missed, &[5_000], "after missed").await,
        1
    );
}

#[tokio::test]
async fn universal_clipboard_content_arriving_between_requests_is_reported_not_parsed() {
    let file_types = &[FILE_DESCRIPTOR, "public.file-url", "com.adobe.pdf"];
    for backend in [
        // Files copy, replaced before its description is read.
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, file_types, []))
            .answer(PullPolicy::Threshold(256 * 1024), Snapshot::remote()),
        // Text copy, replaced before its content is read.
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[TEXT], []))
            .answer(PullPolicy::PromiseSecondary, Snapshot::remote()),
        // Image copy, replaced before its promised bytes are resolved.
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, snapshot(1, &[PNG], []))
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(1, &[PNG], [(PNG, promised(3))]),
            )
            .answer(PullPolicy::AllResolved, Snapshot::remote()),
    ] {
        let update = next_update(backend).await;
        assert!(update.change.is_none() && !update.skipped);
        assert!(matches!(update.event, Some(DeviceEvent::RemoteClipboard)));
    }
}

#[tokio::test]
async fn a_new_empty_pasteboard_invalidates_paste_without_copying_content() {
    let update =
        next_update(FakeBackend::new().answer(PullPolicy::AllPromised, snapshot(2, &[], []))).await;
    assert!(matches!(update.event, Some(DeviceEvent::ClipboardCleared)));
    assert!(!update.skipped);
}

#[tokio::test(start_paused = true)]
async fn a_failed_readback_keeps_the_accepted_file_change_out_of_phone_copies() {
    let mut state = PasteboardState::default();
    let write = copiago_core::clip::FileWrite::default();
    let clip = Clip::OutboundFile {
        write: write.clone(),
        delivery: FileDelivery::Direct(TEXT),
        bytes: b"file".to_vec(),
    };
    let mut backend = FakeBackend::new().push_back(Request::Set {
        item: SetItem::File {
            write,
            bytes: b"file".to_vec(),
            delivery: FileDelivery::Direct(TEXT),
            digest: clip.fingerprint(),
            id: 0,
        },
        accepted: text_at(2, "file").change,
        delay: Duration::ZERO,
        result: Err(PasteboardError::FileVerificationFailed),
    });
    assert_eq!(
        state.push(&mut backend, clip).await,
        Err(PasteboardError::FileVerificationFailed)
    );
    assert!(already_seen(
        text_at(2, "file").change.as_ref(),
        state.last_change.as_ref()
    ));
    assert!(!already_seen(
        text_at(3, "new").change.as_ref(),
        state.last_change.as_ref()
    ));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn outbound_zip_does_not_report_its_own_notification_as_unsupported() {
    let uti = "public.zip-archive";
    let write = copiago_core::clip::FileWrite::default();
    let clip = Clip::OutboundFile {
        write: write.clone(),
        delivery: FileDelivery::Shortcut,
        bytes: vec![1, 2],
    };
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
        .expect_set(
            SetItem::File {
                write: write.clone(),
                delivery: FileDelivery::Shortcut,
                bytes: vec![1, 2],
                id: 11,
                digest: clip.fingerprint(),
            },
            Duration::from_millis(200),
            Ok(snapshot(2, &[uti], []).change),
        )
        .answer(PullPolicy::AllPromised, snapshot(2, &[uti], []))
        .answer(PullPolicy::AllPromised, snapshot(3, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(3, "new copy"));
    let started = Instant::now();
    let mut signals = VecDeque::from([100, 500]);
    // A phone copy matching text sent before the file is no longer an echo.
    let mut state = PasteboardState::default();
    state
        .begin_push(Clip::Text("new copy".into()), None)
        .unwrap();
    let mut complete = false;
    watch(
        &mut backend,
        async || match signals.pop_front() {
            Some(ms) => {
                sleep_until(started + Duration::from_millis(ms)).await;
                Ok(NOTIFICATIONS[0].to_owned())
            }
            None => pending().await,
        },
        true,
        || Language::ZhCn,
        &mut state,
        timed_commands(started, vec![(10, DeviceCommand::Push(clip, Some(11)))]),
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::FileWriteStarted(11) => assert!(!write.cancel()),
                DeviceEvent::PushResult(Some(11), Ok(())) => complete = true,
                other => {
                    assert!(complete);
                    assert_clip(Some(other), Clip::Text("new copy".into()));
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
async fn queued_text_behind_a_slow_write_does_not_block_upload_cancellation() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "before"))
        .expect_set(
            SetItem::Text(PUSH_TEXT.into()),
            Duration::from_secs(9),
            Ok(None),
        );
    let (cancel, token) = tokio::sync::oneshot::channel();
    let mut cancel = Some(cancel);
    let start = Instant::now();
    let file = crate::Upload {
        target_epoch: 0,
        source: crate::UploadSource::Single {
            file: std::fs::File::open(std::env::current_exe().unwrap()).unwrap(),
            name: "sample".into(),
            size: 123,
            receipt: None,
        },
        cancel: token,
    };
    let mut cancelled = false;
    watch(
        &mut backend,
        async || pending().await,
        true,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(
            start,
            vec![
                (
                    0,
                    DeviceCommand::Push(Clip::Text(PUSH_TEXT.into()), Some(1)),
                ),
                (20, DeviceCommand::Push(Clip::Text("next".into()), Some(2))),
                (40, DeviceCommand::Upload(file, 3)),
            ],
        ),
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::UploadProgress(3, _) => cancel.take().unwrap().send(()).unwrap(),
                DeviceEvent::UploadResult(3, Err(crate::UploadError::Cancelled)) => {
                    cancelled = true;
                    return ControlFlow::Break(());
                }
                _ => panic!("unexpected event"),
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert!(cancelled && start.elapsed() < Duration::from_secs(1));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_deferred_file_skips_set_and_preserves_push_order() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
        .expect_set(
            SetItem::Text("first".into()),
            Duration::from_millis(300),
            Ok(None),
        )
        .expect_set(SetItem::Text("last".into()), Duration::ZERO, Ok(None));
    let write = copiago_core::clip::FileWrite::default();
    let clip = Clip::OutboundFile {
        delivery: FileDelivery::Shortcut,
        bytes: vec![1, 2],
        write: write.clone(),
    };
    let mut replies = Vec::new();
    let started = Instant::now();
    watch(
        &mut backend,
        async || {
            sleep_until(started + Duration::from_millis(100)).await;
            assert!(write.cancel());
            pending().await
        },
        true,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(
            started,
            vec![
                (10, DeviceCommand::Push(Clip::Text("first".into()), Some(1))),
                (20, DeviceCommand::Push(clip, Some(2))),
                (30, DeviceCommand::Push(Clip::Text("last".into()), Some(3))),
            ],
        ),
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::PushResult(Some(id), result) => {
                    replies.push((id, result));
                    if id == 3 {
                        return ControlFlow::Break(());
                    }
                }
                _ => panic!("cancelled file must not start a write"),
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert_eq!(
        replies,
        [
            (1, Ok(())),
            (2, Err(PasteboardError::FileCancelled)),
            (3, Ok(()))
        ]
    );
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn multi_device_recent_writes_stay_on_their_phone_and_allow_later_recopies() {
    let mut a = PasteboardState::default();
    let b = PasteboardState::default();
    let value = Clip::Text("same".into());
    let first = snapshot(3, &[TEXT], []).change.unwrap();
    a.begin_push(value.clone(), None).unwrap();
    a.finish_push(Some(first.clone()), false, a.baseline);
    a.begin_push(value.clone(), None).unwrap();
    a.finish_push(snapshot(4, &[TEXT], []).change, false, a.baseline);
    assert!(a.wrote_change(Some(&first)));
    assert!(!b.wrote_change(Some(&first)));
    assert!(a.is_echo(&value));
    tokio::time::advance(POLL_INTERVAL + Duration::from_secs(1)).await;
    assert!(!a.is_echo(&value));
    assert!(a.wrote_change(Some(&first)));
    assert!(!a.wrote_change(snapshot(5, &[TEXT], []).change.as_ref()));
    a.begin_push(value.clone(), None).unwrap();
    a.finish_push(None, false, a.baseline);
    tokio::time::advance(POLL_INTERVAL + Duration::from_secs(1)).await;
    assert!(a.is_echo(&value));
}
