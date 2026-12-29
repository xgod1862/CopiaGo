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
    assert!(
        matches!(state.begin_push(a.clone(),None), Ok(SetItem::Images(items, _)) if items == [b"x", b"x", b"y"])
    );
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
