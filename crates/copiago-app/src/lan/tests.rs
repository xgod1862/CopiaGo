use super::*;
use std::{io::Cursor, sync::mpsc};

fn network() -> Network {
    Network {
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
    assert!(run(network(), payload(), ctrl, mpsc::channel().0, false).is_err());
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
