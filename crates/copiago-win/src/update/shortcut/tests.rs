use super::*;
use crate::update::tests::{TEST_WAIT, request_headers, send_response, serve_once};
use std::{fs, sync::mpsc};

const GOOD: &[u8] = br#"{"version":"1.1.0","minimumVersion":"1.0.0","shortcutId":"0123456789abcdef0123456789abcdef","changelog":"test"}"#;

const NEWER: &[u8] = br#"{"version":"1.2.0","minimumVersion":"1.0.0","shortcutId":"abcdef0123456789abcdef0123456789","changelog":"next"}"#;

#[test]
fn shortcut_refresh_uses_raw_contents_and_preserves_last_good_cache() {
    let dir = std::env::temp_dir().join(format!("copiago-shortcut-check-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut expected: Option<ShortcutConfig> = None;
    let bad_id = std::str::from_utf8(GOOD)
        .unwrap()
        .replace("0123456789abcdef0123456789abcdef", "https://example.org");
    let mut oversized = GOOD.to_vec();
    oversized.resize(ShortcutConfig::MAX_BYTES + 1, b' ');
    for (status, body, valid) in [
        ("404 Not Found", GOOD, false),
        ("200 OK", GOOD, true),
        ("404 Not Found", b"", false),
        ("200 OK", bad_id.as_bytes(), false),
        ("200 OK", b"{", false),
        ("200 OK", &oversized[..], false),
        ("200 OK", NEWER, true),
        ("404 Not Found", b"", false),
    ] {
        let response = body.to_vec();
        let (url, server) = serve_once(URL, move |mut stream| {
            let headers = request_headers(&mut stream);
            assert!(headers.starts_with(
                "get /repos/xgod1862/copiago/contents/shortcut/latest.json?ref=main "
            ));
            assert!(headers.contains("accept: application/vnd.github.raw+json"));
            send_response(&mut stream, status, "", &response);
        });
        let (wake, ready) = mpsc::channel();
        let mut check = ShortcutCheck::start_with(&dir, false, move || wake.send(()).unwrap(), url);
        assert_eq!(
            check.id(),
            expected
                .as_ref()
                .map_or(ShortcutId::BUILTIN, ShortcutConfig::id)
        );
        assert!(check.check.pending.is_none());
        check.set_enabled(true);
        ready.recv_timeout(TEST_WAIT).unwrap();
        server.join().unwrap();
        if valid {
            expected = Some(ShortcutConfig::parse(body.to_vec()).unwrap());
        }
        let id = expected
            .as_ref()
            .map_or(ShortcutId::BUILTIN, ShortcutConfig::id);
        // The user may disable the check before its wake-up has been handled.
        if body != NEWER {
            check.poll();
            assert_eq!(check.offer().is_some(), valid);
            assert_eq!(check.id(), id);
        }
        check.set_enabled(false);
        assert_eq!(check.id(), id);
        assert_eq!(ShortcutConfig::load(&dir), expected);
    }
    fs::remove_file(dir.join("shortcut-latest.json")).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn disabling_during_cache_replacement_keeps_the_committed_qr() {
    let original = ShortcutConfig::parse(GOOD.to_vec()).unwrap().id();
    let next = ShortcutConfig::parse(NEWER.to_vec()).unwrap().id();
    let mut check = ShortcutCheck {
        check: Check::start(true, || {}, |_| None),
        id: Arc::new(Mutex::new(original)),
        offer: None,
    };
    let stop = check.check.pending.as_ref().unwrap().cancel.clone();
    // The worker accepted a valid configuration but hasn't returned from IO.
    publish(&check.id, &stop, next).unwrap();
    check.set_enabled(false);
    assert_eq!(check.id(), next);
    // A worker still before the commit point must not change either target.
    assert!(publish(&check.id, &stop, original).is_none());
    check.poll();
    assert_eq!(check.id(), next);
}

#[test]
fn disabling_cancels_delayed_worker_before_network_access() {
    let mut check = Check::start(true, || {}, |_| Some(42));
    let stop = check.pending.as_ref().unwrap().cancel.clone();
    check.set_enabled(false);
    assert!(stop.load(Ordering::Relaxed));
    assert!(check.poll().is_none());
}
