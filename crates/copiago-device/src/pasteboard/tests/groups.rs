use super::*;
use copiago_core::clip::ImageItem;

fn group(count: i64, parts: &[Option<&[u8]>]) -> Snapshot {
    board(
        metadata("nonce".into(), count),
        parts
            .iter()
            .map(|bytes| {
                item(
                    &[PNG, JPEG],
                    match bytes {
                        Some(bytes) => {
                            dictionary([(PNG, inline(bytes)), (JPEG, inline(b"same-photo"))])
                        }
                        None => dictionary([(PNG, promised(100))]),
                    },
                )
            })
            .collect(),
    )
}

fn batch(parts: &[&[u8]]) -> Clip {
    Clip::Images(
        parts
            .iter()
            .map(|bytes| ImageItem {
                bytes: bytes.to_vec(),
                uti: PNG.to_owned(),
            })
            .collect(),
    )
}

#[tokio::test]
async fn reads_one_representation_per_photo_in_wire_order_including_duplicates() {
    for count in [2, 3, 10] {
        let values: Vec<_> = (0..count)
            .map(|index| {
                if index % 2 == 0 {
                    b"A".as_slice()
                } else {
                    b"B".as_slice()
                }
            })
            .collect();
        let backend = FakeBackend::new()
            .answer(PullPolicy::AllPromised, group(1, &vec![None; count]))
            .answer(
                PullPolicy::PromiseSecondary,
                group(1, &values.iter().copied().map(Some).collect::<Vec<_>>()),
            );
        assert_clip(next_update(backend).await.event, batch(&values));
    }
}

#[tokio::test]
async fn partial_group_must_be_resolved_without_mixing_snapshots_or_sending_only_the_first() {
    let backend = || {
        FakeBackend::new()
            .answer(PullPolicy::AllPromised, group(7, &[None, None]))
            .answer(
                PullPolicy::PromiseSecondary,
                group(7, &[Some(b"old"), None]),
            )
    };
    let complete =
        next_update(backend().answer(PullPolicy::AllResolved, group(7, &[Some(b"A"), Some(b"B")])))
            .await;
    assert_clip(complete.event, batch(&[b"A", b"B"]));
    let failed =
        next_update(backend().answer(PullPolicy::AllResolved, group(7, &[Some(b"A"), None]))).await;
    assert!(matches!(
        failed.event,
        Some(DeviceEvent::ReadFailed { image: true, .. })
    ));
    let changed =
        next_update(backend().answer(PullPolicy::AllResolved, group(8, &[Some(b"A"), Some(b"B")])))
            .await;
    assert!(changed.skipped && changed.event.is_none());
}

#[tokio::test]
async fn mismatching_count_cannot_silently_collapse_to_one_picture() {
    let backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, group(7, &[None, None, None]))
        .answer(PullPolicy::PromiseSecondary, group(7, &[Some(b"first")]));
    assert!(matches!(
        next_update(backend).await.event,
        Some(DeviceEvent::ReadFailed { image: true, .. })
    ));
}

#[test]
fn push_refuses_partial_groups_and_suppresses_only_the_exact_group_echo() {
    let mut state = PasteboardState::default();
    assert!(state.begin_push(batch(&[b"x", b""]), None).is_err());
    let a = batch(&[b"x", b"x", b"y"]);
    let prepared = state.begin_push(a.clone(), None).unwrap();
    assert!(matches!(prepared.item, SetItem::Images(items, _) if items == [b"x", b"x", b"y"]));
    assert!(state.is_echo(&a));
    assert!(!state.is_echo(&batch(&[b"x", b"y"])));
    assert!(!state.is_echo(&batch(&[b"x", b"y", b"x"])));
}

#[tokio::test]
async fn group_set_checks_count_and_revision_before_reporting_success() {
    for (received, version, success) in [(1, 4, false), (2, 5, false), (2, 4, true)] {
        let clip = batch(&[b"one", b"two"]);
        let mut backend = FakeBackend::new()
            .expect_set(
                SetItem::Images(vec![b"one".to_vec(), b"two".to_vec()], clip.fingerprint()),
                Duration::ZERO,
                Ok(group(4, &[None, None]).change),
            )
            .answer(
                PullPolicy::AllPromised,
                group(version, &vec![None; received]),
            );
        let mut state = PasteboardState::default();
        let result = state.push(&mut backend, clip).await;
        assert_eq!(result.is_ok(), success);
        if !success {
            assert_eq!(result, Err(PasteboardError::ImageGroupUnconfirmed));
        }
        backend.verify();
    }
}

#[tokio::test]
async fn missing_set_identity_requires_exact_ordered_group_readback() {
    for order in [[b"one", b"two"], [b"two", b"one"]] {
        let clip = batch(&[b"one", b"two"]);
        let mut backend = FakeBackend::new()
            .expect_set(
                SetItem::Images(vec![b"one".to_vec(), b"two".to_vec()], clip.fingerprint()),
                Duration::ZERO,
                Ok(None),
            )
            .answer(PullPolicy::AllPromised, group(5, &[None, None]))
            .answer(
                PullPolicy::PromiseSecondary,
                group(5, &[Some(order[0]), Some(order[1])]),
            );
        let mut state = PasteboardState::default();
        assert_eq!(
            state.push(&mut backend, clip).await.is_ok(),
            order[0] == b"one"
        );
        backend.verify();
    }
}

#[tokio::test(start_paused = true)]
async fn delayed_batch_check_does_not_echo_a_collapsed_first_image() {
    let clip = batch(&[b"first", b"second"]);
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
        .expect_set(
            SetItem::Images(
                vec![b"first".to_vec(), b"second".to_vec()],
                clip.fingerprint(),
            ),
            Duration::ZERO,
            Ok(group(2, &[None]).change),
        )
        .delay(PullPolicy::AllPromised, 1, group(2, &[None]))
        .answer(PullPolicy::AllPromised, group(2, &[None]))
        .answer(PullPolicy::AllPromised, snapshot(3, &[TEXT], []))
        .answer(PullPolicy::PromiseSecondary, text_at(3, "new copy"));
    let started = Instant::now();
    let mut notices = VecDeque::from([200, 1500]);
    let mut failed = false;
    watch(
        &mut backend,
        async || match notices.pop_front() {
            Some(ms) => {
                sleep_until(started + Duration::from_millis(ms)).await;
                Ok(NOTIFICATIONS[0].to_owned())
            }
            None => pending().await,
        },
        true,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(started, vec![(100, DeviceCommand::Push(clip, Some(8)))]),
        |event| {
            match event {
                DeviceEvent::Status(..) => {}
                DeviceEvent::PushResult(Some(8), Err(PasteboardError::ImageGroupUnconfirmed)) => {
                    failed = true
                }
                other => {
                    assert!(failed, "echo before readback");
                    assert_clip(Some(other), Clip::Text("new copy".into()));
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert!(failed);
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn queued_images_never_replace_a_new_phone_copy_while_the_first_set_was_busy() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
        .expect_set(
            SetItem::Text("first".into()),
            Duration::from_millis(350),
            Ok(text_at(2, "first").change),
        )
        // No notification yet. Only a pre-SET metadata check can catch this.
        .answer(PullPolicy::AllPromised, text_at(3, "new copy"));
    let started = Instant::now();
    let mut replies = Vec::new();
    watch(
        &mut backend,
        pending,
        false,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(
            started,
            vec![
                (10, DeviceCommand::Push(Clip::Text("first".into()), Some(1))),
                (
                    20,
                    DeviceCommand::GuardedPush(
                        batch(&[b"one", b"two"]),
                        Some(2),
                        crate::PushGuard::image(Some(SyncEpoch::default())),
                    ),
                ),
            ],
        ),
        |event| {
            if let DeviceEvent::PushResult(id, result) = event {
                replies.push((id, result));
                if id == Some(2) {
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    )
    .await
    .unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0], (Some(1), Ok(())));
    assert_eq!(replies[1], (Some(2), Err(PasteboardError::ImageSuperseded)));
    backend.verify();
}

#[tokio::test(start_paused = true)]
async fn a_copy_already_read_by_the_worker_still_supersedes_a_queued_manual_group() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
        .expect_set(
            SetItem::Text("first".into()),
            Duration::from_millis(450),
            Ok(text_at(2, "first").change),
        )
        .answer(PullPolicy::AllPromised, text_at(3, "new copy"))
        .answer(PullPolicy::PromiseSecondary, text_at(3, "new copy"));
    let started = Instant::now();
    let mut notify = Some(started + Duration::from_millis(100));
    let mut seen = false;
    watch(
        &mut backend,
        async || {
            if let Some(at) = notify.take() {
                sleep_until(at).await;
                Ok(NOTIFICATIONS[0].to_owned())
            } else {
                pending().await
            }
        },
        false,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(
            started,
            vec![
                (10, DeviceCommand::Push(Clip::Text("first".into()), Some(1))),
                (
                    20,
                    DeviceCommand::GuardedPush(
                        batch(&[b"one", b"two"]),
                        Some(2),
                        crate::PushGuard::image(None),
                    ),
                ),
            ],
        ),
        |event| {
            match event {
                DeviceEvent::Status(..) | DeviceEvent::PushResult(Some(1), Ok(())) => {}
                DeviceEvent::PushResult(Some(2), Err(PasteboardError::ImageSuperseded)) => {
                    assert!(seen);
                    return ControlFlow::Break(());
                }
                other => {
                    assert_clip(Some(other), Clip::Text("new copy".into()));
                    seen = true;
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
async fn preflight_rechecks_host_cancellation_and_does_not_write_unidentified_content() {
    for cancelled in [true, false] {
        let mut backend = FakeBackend::new().delay(
            PullPolicy::AllPromised,
            1,
            if cancelled {
                text_at(1, "before")
            } else {
                Snapshot::remote()
            },
        );
        let guard = crate::PushGuard::image(None);
        let fence = ImageFence {
            guard: guard.clone(),
            expected: if cancelled {
                text_at(1, "before").change
            } else {
                None
            },
        };
        let (result, ()) = tokio::join!(fence.check(&mut backend), async {
            sleep(Duration::from_millis(500)).await;
            if cancelled {
                guard.cancel_image();
            }
        });
        assert_eq!(
            result,
            Err(if cancelled {
                PasteboardError::ImageSuperseded
            } else {
                PasteboardError::ImageCheckFailed
            })
        );
        backend.verify();
    }
}

#[tokio::test(start_paused = true)]
async fn preflight_accepts_our_previous_set_and_still_checks_the_written_group() {
    let clip = batch(&[b"one", b"two"]);
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
        .expect_set(
            SetItem::Text("first".into()),
            Duration::from_millis(450),
            Ok(text_at(2, "first").change),
        )
        .answer(PullPolicy::AllPromised, text_at(2, "first"))
        .expect_set(
            SetItem::Images(vec![b"one".to_vec(), b"two".to_vec()], clip.fingerprint()),
            Duration::ZERO,
            Ok(group(3, &[None, None]).change),
        )
        .answer(PullPolicy::AllPromised, group(3, &[None, None]));
    let started = Instant::now();
    watch(
        &mut backend,
        pending,
        false,
        || Language::ZhCn,
        &mut PasteboardState::default(),
        timed_commands(
            started,
            vec![
                (10, DeviceCommand::Push(Clip::Text("first".into()), Some(1))),
                (
                    20,
                    DeviceCommand::GuardedPush(clip, Some(2), crate::PushGuard::image(None)),
                ),
            ],
        ),
        |event| match event {
            DeviceEvent::Status(..) | DeviceEvent::PushResult(Some(1), Ok(())) => {
                ControlFlow::Continue(())
            }
            DeviceEvent::PushResult(Some(2), Ok(())) => ControlFlow::Break(()),
            _ => panic!("unexpected push result"),
        },
    )
    .await
    .unwrap();
    backend.verify();
}

#[tokio::test]
async fn a_single_image_read_must_not_consume_an_intervening_copy_or_take_a_partial_group() {
    let backend = || FakeBackend::new().answer(PullPolicy::AllPromised, snapshot(1, &[HEIC], []));
    let update =
        next_update(backend().answer(PullPolicy::PromiseSecondary, text_at(2, "later"))).await;
    assert!(update.skipped && update.event.is_none());
    let update = next_update(
        backend()
            .answer(PullPolicy::PromiseSecondary, snapshot(1, &[HEIC], []))
            .answer(
                PullPolicy::AllResolved,
                group(1, &[Some(b"one"), Some(b"two")]),
            ),
    )
    .await;
    assert!(matches!(
        update.event,
        Some(DeviceEvent::ReadFailed { image: true, .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn missing_set_id_filters_only_a_verified_prefix_echo_and_keeps_the_next_copy() {
    let cases: &[(&[&[u8]], i64, bool)] = &[
        (&[b"A", b"B"], 2, true),
        (&[b"A", b"C"], 2, false),
        (&[b"B", b"A"], 2, false),
        (&[b"A", b"B"], 3, false),
        (&[b"A"], 2, true),
        (&[b"X"], 2, false),
        (&[b"A"], 3, false),
    ];
    for &(observed, readback_count, echo) in cases {
        let clip = batch(&[b"A", b"B", b"C"]);
        let listing = |revision| group(revision, &vec![None; observed.len()]);
        let contents = |revision| {
            group(
                revision,
                &observed.iter().copied().map(Some).collect::<Vec<_>>(),
            )
        };
        let mut backend = FakeBackend::new()
            .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
            .expect_set(
                SetItem::Images(
                    vec![b"A".to_vec(), b"B".to_vec(), b"C".to_vec()],
                    clip.fingerprint(),
                ),
                Duration::ZERO,
                Ok(None),
            )
            .answer(PullPolicy::AllPromised, listing(2))
            .answer(PullPolicy::PromiseSecondary, contents(readback_count))
            .answer(PullPolicy::AllPromised, listing(readback_count));
        if !echo {
            backend = backend.answer(PullPolicy::PromiseSecondary, contents(readback_count));
        }
        // A later deliberate copy of the same images has its own ID.
        backend = backend
            .answer(PullPolicy::AllPromised, listing(4))
            .answer(PullPolicy::PromiseSecondary, contents(4));
        let started = Instant::now();
        let mut notices = VecDeque::from([200, 800]);
        let mut failed = false;
        let mut received = 0;
        watch(
            &mut backend,
            async || match notices.pop_front() {
                Some(ms) => {
                    sleep_until(started + Duration::from_millis(ms)).await;
                    Ok(NOTIFICATIONS[0].to_owned())
                }
                None => pending().await,
            },
            true,
            || Language::ZhCn,
            &mut PasteboardState::default(),
            timed_commands(started, vec![(10, DeviceCommand::Push(clip, Some(17)))]),
            |event| {
                match event {
                    DeviceEvent::Status(..) => {}
                    DeviceEvent::PushResult(
                        Some(17),
                        Err(PasteboardError::ImageGroupUnconfirmed),
                    ) => failed = true,
                    DeviceEvent::Clip { clip, .. } => {
                        assert!(failed);
                        if let [first] = observed {
                            assert!(matches!(clip, Clip::Image { bytes, .. } if bytes == *first));
                        } else {
                            assert!(clip == batch(observed));
                        }
                        received += 1;
                        if received == if echo { 1 } else { 2 } {
                            return ControlFlow::Break(());
                        }
                    }
                    _ => panic!("unexpected event"),
                }
                ControlFlow::Continue(())
            },
        )
        .await
        .unwrap();
        assert_eq!(received, if echo { 1 } else { 2 });
        backend.verify();
    }
}

#[tokio::test]
async fn a_truncated_group_needs_a_stable_id_and_every_png_including_duplicates() {
    let prefix = || group(5, &[Some(b"A"), Some(b"A"), Some(b"B")]);
    let mut unidentified = prefix();
    unidentified.change = None;
    let different_format = board(
        metadata("nonce".into(), 5),
        vec![
            item(&[PNG], dictionary([(PNG, inline(b"A"))])),
            item(&[JPEG], dictionary([(JPEG, inline(b"A"))])),
            item(&[PNG], dictionary([(PNG, inline(b"B"))])),
        ],
    );
    for (contents, echo) in [
        (prefix(), true),
        (unidentified, false),
        (different_format, false),
    ] {
        let parts: &[&[u8]] = &[b"A", b"A", b"B", b"C", b"D"];
        let clip = batch(parts);
        let mut backend = FakeBackend::new()
            .expect_set(
                SetItem::Images(
                    parts.iter().map(|bytes| bytes.to_vec()).collect(),
                    clip.fingerprint(),
                ),
                Duration::ZERO,
                Ok(None),
            )
            .answer(PullPolicy::AllPromised, group(5, &[None; 3]))
            .answer(PullPolicy::PromiseSecondary, contents);
        let mut state = PasteboardState::default();
        assert_eq!(
            state.push(&mut backend, clip).await,
            Err(PasteboardError::ImageGroupUnconfirmed)
        );
        assert_eq!(state.last_change == prefix().change, echo);
        assert_eq!(state.wrote_change(prefix().change.as_ref()), echo);
        backend.verify();
    }
}

#[tokio::test(start_paused = true)]
async fn withdrawal_during_the_last_metadata_check_prevents_any_set() {
    let mut backend = FakeBackend::new()
        .answer(PullPolicy::AllPromised, text_at(1, "baseline"))
        .delay(PullPolicy::AllPromised, 1, text_at(1, "baseline"));
    let started = Instant::now();
    let guard = crate::PushGuard::image(Some(SyncEpoch::default()));
    let queued = guard.clone();
    let mut cancelled = false;
    let watch_task = async {
        watch(
            &mut backend,
            pending,
            false,
            || Language::ZhCn,
            &mut PasteboardState::default(),
            timed_commands(
                started,
                vec![(
                    10,
                    DeviceCommand::GuardedPush(batch(&[b"one", b"two"]), Some(2), queued),
                )],
            ),
            |event| match event {
                DeviceEvent::Status(..) => ControlFlow::Continue(()),
                DeviceEvent::PushResult(Some(2), Err(PasteboardError::FileCancelled)) => {
                    cancelled = true;
                    ControlFlow::Break(())
                }
                _ => panic!("withdrawn image must not reach SET"),
            },
        )
        .await
        .unwrap();
    };
    tokio::join!(watch_task, async {
        sleep(Duration::from_millis(300)).await;
        guard.withdraw_image();
    });
    assert!(cancelled);
    backend.verify();
}
