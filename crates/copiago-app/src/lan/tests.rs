use super::*;
use std::{io::Cursor, sync::mpsc};

fn network() -> Network {
    Network {
        luid: 13,
        address: Ipv4Addr::new(192, 168, 22, 1),
        prefix: 24,
    }
}

#[test]
fn only_confirmed_private_subnet_is_allowed() {
    assert!(network().allows(Ipv4Addr::new(192, 168, 22, 23)));
    assert!(!network().allows(Ipv4Addr::new(192, 168, 23, 23)));
    for address in [
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(8, 8, 8, 8),
    ] {
        assert!(
            !Network {
                address,
                ..network()
            }
            .allows(address)
        );
    }
    let ctrl = Control::default();
    ctrl.cancel();
    assert!(
        run(network(), payload(), ctrl, mpsc::channel().0, false, || {
            true
        })
        .is_err()
    );
}

#[test]
fn shared_address_must_belong_only_to_the_selected_interface() {
    let selected = network();
    let other = Network {
        luid: 18,
        ..selected
    };
    let current = |candidates| {
        Network::unambiguous(candidates)
            .into_iter()
            .any(|(_, n)| n == selected)
    };
    let wifi = (Some("Wi-Fi".to_owned()), selected);
    assert!(current(vec![wifi.clone()]));
    assert!(!current(vec![(Some("Wi-Fi".to_owned()), other)]));
    assert!(!current(vec![
        wifi.clone(),
        (Some("Ethernet".to_owned()), other)
    ]));
    assert!(!current(vec![
        wifi.clone(),
        (
            None,
            Network {
                prefix: 32,
                ..other
            }
        )
    ]));
    assert!(current(vec![
        wifi,
        (
            None,
            Network {
                address: Ipv4Addr::new(10, 0, 0, 1),
                ..other
            }
        )
    ]));
}

fn payload() -> Download<Cursor<Vec<u8>>> {
    Download {
        name: "项目 filename.txt".into(),
        file: Cursor::new(b"abcdefgh".to_vec()),
        size: 8,
    }
}

fn round_trip(session: &mut Session, peer: Ipv4Addr, request: &str) -> String {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    client.write_all(request.as_bytes()).unwrap();
    let socket = listener.accept().unwrap().0;
    session.serve(peer, socket, &mut payload()).unwrap();
    let mut result = String::new();
    client.read_to_string(&mut result).unwrap();
    result
}

#[test]
fn full_get_interrupted_after_one_block_then_range_resume_reports_sent() {
    let (tx, rx) = mpsc::channel();
    let mut session =
        Session::new("192.168.22.1:38721".into(), Control::default(), tx, false).unwrap();
    let peer = Ipv4Addr::new(192, 168, 22, 23);
    session.owner = Some(peer);
    session.approved = true;
    let mut file = Download {
        name: "large.bin".to_owned(),
        size: 131072,
        // Stop the source after one block for a deterministic interruption
        // independent of the OS's TCP send buffer and close timing.
        file: Cursor::new(vec![b'a'; 65536]),
    };
    for resume in [false, true] {
        let range = if resume {
            "Range: bytes=65536-\r\n"
        } else {
            ""
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        write!(
            client,
            "GET {}/file HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\n{range}\r\n",
            session.root, session.host, session.cookie
        )
        .unwrap();
        let received = std::thread::spawn(move || {
            let mut reply = String::new();
            client.read_to_string(&mut reply).unwrap();
            reply
        });
        let result = session.serve(peer, listener.accept().unwrap().0, &mut file);
        let reply = received.join().unwrap();
        let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
        assert_eq!(rx.try_recv(), Ok(Event::Sending));
        if !resume {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
            assert!(headers.starts_with("HTTP/1.1 200"));
            assert_eq!(body, "a".repeat(65536));
            assert_eq!(rx.try_recv(), Ok(Event::Waiting));
            assert!(session.accept_until.is_none());
            file.file.get_mut().resize(131072, b'b');
        } else {
            result.unwrap();
            assert!(headers.contains("Content-Range: bytes 65536-131071/131072"));
            assert_eq!(body, "b".repeat(65536));
            assert_eq!(rx.try_recv(), Ok(Event::Sent));
            assert!(session.accept_until.unwrap() <= Instant::now() + RETRY_GRACE);
        }
    }
}

#[test]
fn interrupted_full_download_can_finish_with_a_suffix_over_tcp() {
    let (tx, rx) = mpsc::channel();
    let mut session =
        Session::new("192.168.22.1:38721".into(), Control::default(), tx, false).unwrap();
    let peer = Ipv4Addr::new(192, 168, 22, 23);
    session.owner = Some(peer);
    session.approved = true;
    // The first socket accepts four bytes from a larger write, then closes.
    let mut partial = [0; 4];
    assert!(
        session
            .send_body(&mut &mut partial[..], &mut payload(), 0..8)
            .is_err()
    );
    assert_eq!(&partial, b"abcd");
    assert!(!session.sent && session.accept_until.is_none());
    assert!(rx.try_recv().is_err());
    let request = format!(
        "GET {}/file HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\nRange: bytes=4-\r\n\r\n",
        session.root, session.host, session.cookie
    );
    let reply = round_trip(&mut session, peer, &request);
    assert!(reply.contains("Content-Range: bytes 4-7/8") && reply.ends_with("efgh"));
    assert_eq!(rx.try_recv(), Ok(Event::Sending));
    assert_eq!(rx.try_recv(), Ok(Event::Sent));
    assert!(session.accept_until.unwrap() <= Instant::now() + RETRY_GRACE);
}

#[test]
fn interrupted_writes_never_count_missing_bytes_or_announce_completion() {
    let (tx, rx) = mpsc::channel();
    let mut session = Session::new("test".into(), Control::default(), tx, false).unwrap();
    let mut partial = [0; 3];
    assert!(
        session
            .send_body(&mut &mut partial[..], &mut payload(), 0..8)
            .is_err()
    );
    session
        .send_body(&mut io::sink(), &mut payload(), 4..8)
        .unwrap();
    assert!(!session.sent && session.accept_until.is_none()); // byte 3 still missing
    // The next interrupted request overlaps the complete suffix. It must
    // not start the retry grace while a browser still needs to reconnect.
    let mut partial = [0; 5];
    assert!(
        session
            .send_body(&mut &mut partial[..], &mut payload(), 0..8)
            .is_err()
    );
    assert!(rx.try_recv().is_err());
    session
        .send_body(&mut io::sink(), &mut payload(), 5..8)
        .unwrap();
    assert_eq!(rx.try_recv(), Ok(Event::Sent));
}

#[test]
fn approved_page_points_to_files_without_claiming_download_success() {
    for (english, guide) in [(true, "Files app"), (false, "「文件」App")] {
        let mut response = Vec::new();
        http::page(
            &mut response,
            "/demo",
            english,
            Some("123456"),
            false,
            false,
        )
        .unwrap();
        let waiting = std::str::from_utf8(&response).unwrap();
        assert!(waiting.contains(r#"href="/demo""#));
        assert!(waiting.contains(if english {
            "Refresh status"
        } else {
            "刷新状态"
        }));
        assert!(!waiting.contains("/file"));
        response.clear();
        http::page(&mut response, "/demo", english, None, true, false).unwrap();
        let html = String::from_utf8(response).unwrap();
        assert!(html.contains(guide) && html.contains("Safari"));
        assert!(!html.contains("已保存") && !html.contains("was saved"));
    }
}

#[test]
fn browser_claim_approval_resume_and_cancellation_over_tcp() {
    let (tx, rx) = mpsc::channel();
    let control = Control::default();
    let mut session =
        Session::new("192.168.22.1:38721".into(), control.clone(), tx, false).unwrap();
    let peer = Ipv4Addr::new(192, 168, 22, 23);
    let host = session.host.clone();
    let root = session.root.clone();
    let req = |method: &str, path: &str, extra: &str| {
        format!("{method} {root}{path} HTTP/1.1\r\nHost: {host}\r\n{extra}\r\n")
    };
    let send = |s: &mut Session, request: String| round_trip(s, peer, &request);
    let landing = send(&mut session, req("GET", "", ""));
    // no-referrer causes browsers to send Origin: null on this same-origin form.
    assert!(landing.contains("Referrer-Policy: same-origin\r\n"));
    assert!(landing.contains("请求下载") && !landing.contains("filename"));
    assert!(send(&mut session, req("HEAD", "", "")).ends_with("\r\n\r\n"));
    assert!(send(&mut session, req("GET", "/file", "")).starts_with("HTTP/1.1 404"));
    assert!(rx.try_recv().is_err());
    let reply = send(
        &mut session,
        req(
            "POST",
            "/claim",
            &format!("Content-Length: 0\r\nOrigin: http://{host}\r\n"),
        ),
    );
    let cookie = reply
        .lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let auth = format!("Cookie: {cookie}\r\n");
    let Event::Confirm(addr, code) = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(addr, peer);
    assert!(send(&mut session, req("GET", "", &auth)).contains(&code));
    assert!(send(&mut session, req("GET", "/file", &auth)).starts_with("HTTP/1.1 404"));
    control.approve();
    assert!(send(&mut session, req("GET", "/file", "")).starts_with("HTTP/1.1 404"));
    assert!(send(&mut session, req("POST", "/claim", "")).starts_with("HTTP/1.1 404"));
    assert!(
        round_trip(
            &mut session,
            Ipv4Addr::new(192, 168, 22, 24),
            &req("GET", "/file", &auth)
        )
        .starts_with("HTTP/1.1 404")
    );
    assert!(send(&mut session, req("GET", "", &auth)).contains("下载文件"));
    let head = send(&mut session, req("HEAD", "/file", &auth));
    assert!(head.contains("%E9%A1%B9%E7%9B%AE%20filename.txt") && head.ends_with("\r\n\r\n"));
    let slice = |s: &mut Session, r: &str| {
        round_trip(
            s,
            peer,
            &req("GET", "/file", &format!("{auth}Range: bytes={r}\r\n")),
        )
    };
    assert!(slice(&mut session, "8-").contains("416 Range"));
    assert!(rx.try_recv().is_err());
    for _ in 0..2 {
        let reply = slice(&mut session, "-4");
        assert!(reply.contains("Content-Range: bytes 4-7/8") && reply.ends_with("efgh"));
        assert_eq!(rx.try_recv(), Ok(Event::Sending));
        assert_eq!(rx.try_recv(), Ok(Event::Waiting));
        assert!(rx.try_recv().is_err());
    }
    assert!(slice(&mut session, "0-3").ends_with("abcd"));
    assert_eq!(rx.try_recv(), Ok(Event::Sending));
    assert_eq!(rx.try_recv(), Ok(Event::Sent));
    assert!(send(&mut session, req("GET", "/file", &auth)).ends_with("abcdefgh"));
    assert!(rx.try_recv().is_err());
    // A response admitted just before the grace period ended can finish,
    // but a new request cannot start. A manual stop still takes effect.
    session.accept_until = Some(Instant::now());
    assert!(!session.active());
    assert!(session.transfer_active());
    control.cancel();
    assert!(!session.transfer_active());
    assert!(!session.active());
}

#[test]
fn invalid_headers_methods_origins_and_ranges_are_refused() {
    let root = "/claim-id";
    for header in [
        "Host: different\r\n",
        "Range: bytes=1-\r\nRange: bytes=2-\r\n",
        "Content-Length: 1\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Origin: null\r\n",
        "Origin: http://another.test\r\n",
    ] {
        let req = format!("POST {root}/claim HTTP/1.1\r\nHost: local\r\n{header}\r\n");
        assert!(http::parse(req.as_bytes(), "local", root).is_none());
    }
    for request in [
        "GET /claim-id/claim",
        "GET /claim-id-x/file",
        "GET /claim-id/../file",
        "POST /claim-id/file",
    ] {
        let req = format!("{request} HTTP/1.1\r\nHost: local\r\n\r\n");
        assert!(http::parse(req.as_bytes(), "local", root).is_none());
    }
    for value in [
        "bytes=1-0",
        "bytes=0-1,3-4",
        "bytes=-0",
        "bytes=-",
        "bytes=+1-2",
        "bits=1-2",
        "bytes=2-18446744073709551617",
    ] {
        assert!(http::range(Some(value), 8).is_err());
    }
    assert_eq!(http::range(None, 0), Ok(0..0));
    assert_eq!(http::range(Some("bytes=1-"), 8), Ok(1..8));
    assert_eq!(http::range(Some("bytes=1-9"), 8), Ok(1..8));
    assert_eq!(http::range(Some("bytes=-9"), 8), Ok(0..8));
}

#[test]
fn expiry_does_not_restart_on_late_approval_or_refresh() {
    let (tx, _rx) = mpsc::channel();
    let mut s = Session::new("test".into(), Control::default(), tx, true).unwrap();
    s.owner = Some(network().address);
    s.until = Instant::now();
    s.control.approve();
    s.update();
    assert!(!s.active() && !s.approved);
    let mut out = vec![];
    http::headers(&mut out, "bad\r\nname.txt", 0, &(0..0), false).unwrap();
    assert!(!String::from_utf8(out).unwrap().contains("bad\r\nname"));
}
