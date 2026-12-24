use super::*;

const LIMIT: i64 = 256 * 1024;
const WEB: &str = "com.apple.webarchive";
const LINK: &[&str] = &["public.url", TEXT];
const SAFARI: &[&str] = &[
    "iOS rich content paste pasteboard type",
    "Apple Web Archive pasteboard type",
    WEB,
    "public.html",
    TEXT,
    "com.apple.WebKit.custom-pasteboard-data",
];
const SHORTCUT: &[&str] = &[
    "link.contentkit.name",
    "link.contentkit.itemclass.identifier",
    TEXT,
    "link.contentkit.contentattributionset",
    "link.contentkit.cachingidentifier",
];

fn listed(types: &[&str]) -> FakeBackend {
    FakeBackend::new().answer(PullPolicy::AllPromised, snapshot(1, types, []))
}

fn large_link(size: i64) -> FakeBackend {
    listed(LINK).answer(
        PullPolicy::Threshold(LIMIT),
        snapshot(1, LINK, [(TEXT, dictionary([("size", size.into())]))]),
    )
}

#[tokio::test]
async fn safari_and_shortcuts_read_the_plain_representation_in_one_content_pull() {
    for types in [
        SAFARI,
        SHORTCUT,
        &["com.apple.linkpresentation.metadata", "public.url", TEXT],
        LINK,
    ] {
        let expected = "标题\n链接 https://example.org/ 😀";
        let update = next_update(listed(types).answer(
            PullPolicy::Threshold(LIMIT),
            snapshot(
                1,
                types,
                [
                    (types[0], inline(b"opaque metadata")),
                    (TEXT, inline(expected.as_bytes())),
                ],
            ),
        ))
        .await;
        assert_clip(update.event, Clip::Text(expected.into()));
    }
}

#[tokio::test]
async fn primary_text_and_mixed_images_retain_their_original_policies() {
    let notes = &[TEXT, "com.apple.notes.richtext", WEB, "public.html"];
    let update = next_update(listed(notes).answer(
        PullPolicy::PromiseSecondary,
        snapshot(1, notes, [(TEXT, inline(b"notes"))]),
    ))
    .await;
    assert_clip(update.event, Clip::Text("notes".into()));

    let types = &[WEB, "public.html", PNG, TEXT];
    let png = push_png();
    let update = next_update(
        listed(types)
            .answer(
                PullPolicy::PromiseSecondary,
                snapshot(1, types, [(PNG, promised(70)), (TEXT, inline(b"caption"))]),
            )
            .answer(
                PullPolicy::AllResolved,
                snapshot(1, types, [(PNG, inline(&png)), (TEXT, inline(b"caption"))]),
            ),
    )
    .await;
    assert_clip(update.event, test_image(PNG, &png));

    let types = &[FILE_DESCRIPTOR, TEXT];
    let update = next_update(listed(types).answer(
        PullPolicy::Threshold(LIMIT),
        snapshot(1, types, [(TEXT, inline(b"file contents"))]),
    ))
    .await;
    let Some(DeviceEvent::FileOffer(offer, _)) = update.event else {
        panic!("text file must stay a file offer");
    };
    assert_eq!(offer.uti, TEXT);
    assert_eq!(offer.data.unwrap(), b"file contents");
}

#[tokio::test]
async fn file_urls_movies_and_binary_urls_do_not_trigger_text_refetch() {
    for types in [
        &["public.file-url", TEXT][..],
        &["public.mpeg-4", TEXT],
        &["public.url"],
    ] {
        let update = next_update(listed(types).answer(
            PullPolicy::PromiseSecondary,
            snapshot(1, types, [(types[0], inline(b"opaque"))]),
        ))
        .await;
        assert!(matches!(
            update.event,
            Some(DeviceEvent::Unsupported { .. })
        ));
    }
}

#[tokio::test]
async fn archive_primary_preserves_images_and_can_fall_back_to_secondary_text() {
    let types = &[WEB, "public.html", TEXT];
    let png = push_png();
    for with_image in [true, false] {
        let mut archive = Vec::new();
        let resources = if with_image {
            vec![dictionary([
                ("WebResourceMIMEType", "image/png".into()),
                ("WebResourceData", Value::Data(png.clone())),
            ])]
        } else {
            vec![]
        };
        dictionary([("WebSubresources", Value::Array(resources))])
            .to_writer_binary(&mut archive)
            .unwrap();
        let mut backend = listed(types).answer(
            PullPolicy::PromiseSecondary,
            snapshot(1, types, [(WEB, inline(&archive))]),
        );
        if !with_image {
            backend = backend.answer(
                PullPolicy::Threshold(LIMIT),
                snapshot(1, types, [(TEXT, inline(b"body"))]),
            );
        }
        let expected = if with_image {
            test_image(PNG, &png)
        } else {
            Clip::Text("body".into())
        };
        assert_clip(next_update(backend).await.event, expected);
    }
}

#[tokio::test]
async fn retries_with_exclusive_threshold_then_uses_bounded_content_for_large_text() {
    for (size, policy) in [
        (LIMIT, PullPolicy::Threshold(LIMIT + 1)),
        (1024 * 1024, PullPolicy::Threshold(1024 * 1024 + 1)),
        (4 * 1024 * 1024, PullPolicy::AllResolved),
    ] {
        let text = "x".repeat(size as usize);
        let update = next_update(
            large_link(size).answer(policy, snapshot(1, LINK, [(TEXT, inline(text.as_bytes()))])),
        )
        .await;
        assert_clip(update.event, Clip::Text(text));
    }
}

#[tokio::test]
async fn refetch_never_accepts_a_different_copy_or_wrong_item() {
    let second = PullPolicy::Threshold(LIMIT + 1);
    for replacement in [
        snapshot(2, LINK, [(TEXT, inline(b"new"))]),
        board(
            metadata("new nonce".into(), 1),
            vec![item(LINK, dictionary([(TEXT, inline(b"new"))]))],
        ),
        snapshot(1, &[FILE_DESCRIPTOR, TEXT], [(TEXT, inline(b"file"))]),
        snapshot(1, &[PNG, TEXT], [(TEXT, inline(b"caption"))]),
        board(
            metadata("nonce".into(), 1),
            vec![
                item(&["public.url"], dictionary([])),
                item(&[TEXT], dictionary([(TEXT, inline(b"other"))])),
            ],
        ),
    ] {
        let update = next_update(large_link(LIMIT).answer(second, replacement)).await;
        assert!(update.skipped && update.event.is_none());
        assert!(update.change == snapshot(1, LINK, []).change);
    }
    let remote = next_update(large_link(LIMIT).answer(second, Snapshot::remote())).await;
    assert!(matches!(remote.event, Some(DeviceEvent::RemoteClipboard)));
}

#[tokio::test(start_paused = true)]
async fn missing_oversized_or_slow_text_is_not_delivered() {
    for backend in [
        large_link(i64::MAX),
        large_link(-1),
        large_link(LIMIT).answer(
            PullPolicy::Threshold(LIMIT + 1),
            snapshot(1, LINK, [(TEXT, promised(LIMIT))]),
        ),
        large_link(LIMIT).answer(
            PullPolicy::Threshold(LIMIT + 1),
            snapshot(1, LINK, [(TEXT, inline(b"short"))]),
        ),
        listed(SHORTCUT).delay(PullPolicy::Threshold(LIMIT), 64, snapshot(1, SHORTCUT, [])),
        listed(SAFARI).push_back(Request::Pull {
            policy: PullPolicy::Threshold(LIMIT),
            delay: Duration::ZERO,
            result: Ok(PullReply::TooLarge),
        }),
    ] {
        let update = next_update(backend).await;
        assert!(matches!(
            update.event,
            Some(DeviceEvent::ReadFailed { image: false, .. })
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn all_text_requests_share_a_single_deadline() {
    let start = tokio::time::Instant::now();
    let update = next_update(
        listed(LINK)
            .delay(
                PullPolicy::Threshold(LIMIT),
                9,
                snapshot(1, LINK, [(TEXT, promised(LIMIT))]),
            )
            .delay(PullPolicy::Threshold(LIMIT + 1), 9, snapshot(1, LINK, [])),
    )
    .await;
    assert!(matches!(
        update.event,
        Some(DeviceEvent::ReadFailed {
            timed_out: true,
            ..
        })
    ));
    assert_eq!(start.elapsed(), Duration::from_secs(15));
}

#[tokio::test]
async fn invalid_secondary_text_never_replaces_the_clipboard() {
    for bytes in [
        b"before\0after".as_slice(),
        b"\xff",
        " \u{fffc}\n".as_bytes(),
    ] {
        let update = next_update(listed(LINK).answer(
            PullPolicy::Threshold(LIMIT),
            snapshot(1, LINK, [(TEXT, inline(bytes))]),
        ))
        .await;
        assert!(update.skipped && matches!(update.event, Some(DeviceEvent::ReadFailed { .. })));
    }
}
