use super::*;
use serde_json::json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;

pub(super) const TEST_WAIT: Duration = Duration::from_secs(4);
const CURRENT: &str = "1.1.0";
const PAGE: &str = "https://github.com/xgod1862/CopiaGo/releases/tag/v1.2.0";

fn payload(tag: &str, page: &str) -> Value {
    json!({"tag_name": tag, "html_url": page, "draft": false, "prerelease": false})
}

fn found() -> Option<Release> {
    newer_release(CURRENT, &payload("v1.2.0", PAGE))
}

#[test]
fn validates_release_destination_before_constructing_notice() {
    for page in [
        "http://github.com/xgod1862/CopiaGo/releases/tag/v1.2.0",
        "https://github.com.example.com/xgod1862/CopiaGo/releases/tag/v1.2.0",
        "https://github.com@elsewhere.example/xgod1862/CopiaGo/releases/tag/v1.2.0",
        "https://github.com/other/CopiaGo/releases/tag/v1.2.0",
        "https://github.com/xgod1862/CopiaGo/releases-else/tag/v1.2.0",
        "https://github.com/xgod1862/CopiaGo/releases/download/v1.2.0/CopiaGo.exe",
        "https://github.com/xgod1862/CopiaGo/releases/%64ownload/v1.2.0/CopiaGo.exe",
        "https://github.com/xgod1862/CopiaGo/releases/tag/../..",
        "https://github.com/xgod1862/CopiaGo/releases/tag/.%2e/%2E./other",
        "https://github.com/xgod1862/CopiaGo/releases/tag/..%2Fother",
        "https://github.com/xgod1862/CopiaGo/releases/tag/../v1.2.0",
        "https://github.com/xgod1862/CopiaGo/releases/tag/v1.2.0\0else",
        "https://github.com/xgod1862/CopiaGo/releases/tag/..\\..\\v1.2.0",
        "https://github.com/xgod1862/CopiaGo/releases/tag/v1.2.0\"",
    ] {
        assert_eq!(
            newer_release(CURRENT, &payload("1.2.0", page)),
            None,
            "{page:?}"
        );
    }
    for page in [
        PAGE,
        "https://github.com/xgod1862/CopiaGo/releases/latest",
        "https://github.com/xgod1862/CopiaGo/releases/tag/v%EF%BC%91.2.0#assets",
    ] {
        assert!(
            newer_release(CURRENT, &payload("1.2.0", page)).is_some(),
            "{page}"
        );
    }
}

const DIGEST: &str = "9605e63a9bba65f5546eccb9d8f6bba5123111eacb3478ab13048ec4e9691e12";

fn asset(name: &str, url: &str) -> Value {
    json!({
        "name": name,
        "browser_download_url": url,
        "size": 3_767_400,
        "digest": format!("sha256:{DIGEST}"),
    })
}

fn download_url(name: &str) -> String {
    format!("https://github.com/xgod1862/CopiaGo/releases/download/v1.2.0/{name}")
}

fn with_assets(assets: Vec<Value>) -> Option<Release> {
    let mut release = payload("v1.2.0", PAGE);
    release["assets"] = Value::Array(assets);
    newer_release(CURRENT, &release)
}

#[test]
fn selects_architecture_packages_only_from_validated_release_assets() {
    let name = format!("CopiaGo-Setup-1.2.0-{PACKAGE_ARCH}.exe");
    let portable = format!("CopiaGo-Portable-1.2.0-{PACKAGE_ARCH}.zip");
    let release = with_assets(vec![
        asset(
            "CopiaGo-Setup-1.2.0-other.exe",
            &download_url("CopiaGo-Setup-1.2.0-other.exe"),
        ),
        asset(&name, &download_url(&name)),
        asset(&portable, &download_url(&portable)),
    ])
    .unwrap();
    let installer = release.installer().unwrap();
    assert_eq!(installer.name(), name);
    assert_eq!(installer.size(), 3_767_400);
    assert_eq!(installer.url, download_url(&name));
    assert_eq!(installer.sha256[..2], [0x96, 0x05]);
    assert_eq!(installer.sha256[31], 0x12);
    assert_eq!(release.portable().unwrap().name(), portable);

    // A release without assets still offers its page.
    let bare = found().unwrap();
    assert_eq!((bare.installer(), bare.portable()), (None, None));

    let url = download_url(&name);
    let mut cases = Vec::new();
    for other in [
        format!("https://github.com/other/CopiaGo/releases/download/v1.2.0/{name}"),
        format!("https://github.com/xgod1862/CopiaGo/releases/download/v1.1.0/{name}"),
        format!("https://example.com/xgod1862/CopiaGo/releases/download/v1.2.0/{name}"),
        format!("http://github.com/xgod1862/CopiaGo/releases/download/v1.2.0/{name}"),
        format!("{url}?x"),
    ] {
        cases.push(asset(&name, &other));
    }
    for (field, value) in [
        ("digest", json!(null)),
        ("digest", json!(format!("sha1:{DIGEST}"))),
        ("digest", json!("sha256:1234")),
        (
            "digest",
            json!(format!("sha256:{}", DIGEST.replace('9', "g"))),
        ),
        ("size", json!(0)),
        ("size", json!(-1)),
        ("size", json!(MAX_ASSET_BYTES + 1)),
        ("size", json!("3767400")),
    ] {
        let mut bad = asset(&name, &url);
        bad[field] = value;
        cases.push(bad);
    }
    for case in cases {
        let release = with_assets(vec![case.clone()]).unwrap();
        assert_eq!(release.installer(), None, "{case}");
    }
    // A tag with characters that change the URL path never yields a download.
    let mut release = payload("v1.2.0", PAGE);
    release["assets"] = json!([asset(&name, &url)]);
    assert!(release_asset("v1.2.0/../x", &name, release["assets"].as_array().unwrap()).is_none());
}

pub(super) fn serve_once(
    api_url: &str,
    response: impl FnOnce(TcpStream) + Send + 'static,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let path = api_url.strip_prefix("https://api.github.com/").unwrap();
    let url = format!("http://{}/{path}", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let start = Instant::now();
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(start.elapsed() < TEST_WAIT, "no connection received");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("{error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
        stream.set_write_timeout(Some(TEST_WAIT)).unwrap();
        response(stream);
    });
    (url, worker)
}

pub(super) fn request_headers(stream: &mut TcpStream) -> String {
    let mut req = Vec::new();
    let mut chunk = [0; 512];
    while !req.ends_with(b"\r\n\r\n") {
        let read = stream.read(&mut chunk).unwrap();
        assert!(read > 0 && req.len() < 16 * 1024);
        req.extend_from_slice(&chunk[..read]);
    }
    String::from_utf8(req).unwrap().to_ascii_lowercase()
}

pub(super) fn send_response(stream: &mut TcpStream, status: &str, headers: &str, body: &[u8]) {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
        body.len()
    )
    .unwrap();
    stream.write_all(body).unwrap();
}

#[test]
fn winhttp_does_not_follow_redirect() {
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let target = format!("http://{}/other", other.local_addr().unwrap());
    let (url, server) = serve_once(LATEST_URL, move |mut stream| {
        request_headers(&mut stream);
        send_response(
            &mut stream,
            "302 Found",
            &format!("Location: {target}\r\n"),
            b"",
        );
    });
    assert_eq!(
        fetch_release(CURRENT, &url, TEST_WAIT, &AtomicBool::new(false)),
        None
    );
    server.join().unwrap();
    assert_eq!(
        other.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}
