use super::*;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicU32;

const TEST_WAIT: Duration = Duration::from_secs(5);
static NEXT_DIR: AtomicU32 = AtomicU32::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "copiago-update-download-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn digest(body: &[u8]) -> [u8; 32] {
    Sha256::digest(body).into()
}

/// Serves one response. `hold` keeps the connection open after the body until it is dropped.
fn serve(status: &'static str, body: Vec<u8>, length: usize) -> (String, mpsc::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/package.exe", listener.local_addr().unwrap());
    let (hold, released) = mpsc::channel::<()>();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
        read_headers(&mut stream);
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(&body);
        let _ = released.recv_timeout(TEST_WAIT);
    });
    (url, hold)
}

fn read_headers(stream: &mut TcpStream) {
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") {
        assert_eq!(stream.read(&mut byte).unwrap(), 1);
        request.push(byte[0]);
    }
}

fn download(
    url: String,
    size: u64,
    sha256: [u8; 32],
    destination: &Path,
) -> Result<(), DownloadError> {
    let (send, woke) = mpsc::channel();
    let mut job = UpdateDownload::start_from(
        url,
        size,
        sha256,
        destination.to_owned(),
        move || {
            let _ = send.send(());
        },
        Duration::from_millis(500),
    )
    .unwrap();
    let deadline = Instant::now() + TEST_WAIT;
    loop {
        woke.recv_timeout(deadline - Instant::now()).unwrap();
        if let Some(outcome) = job.poll() {
            if outcome.is_ok() {
                assert_eq!(job.received(), size);
            }
            return outcome;
        }
    }
}

fn no_part_files(dir: &TempDir) -> bool {
    !fs::read_dir(&dir.0)
        .unwrap()
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().ends_with(".part"))
}

#[test]
fn retry_right_after_cancel_uses_its_own_temporary_file() {
    let dir = TempDir::new();
    let destination = dir.0.join("CopiaGo-Setup-2.0.0-x64.exe");
    // The canceled job holds a connection that never finishes its body.
    let (stalled, hold) = serve("200 OK", b"part".to_vec(), 100);
    let canceled =
        UpdateDownload::start_from(stalled, 100, [0; 32], destination.clone(), || {}, TEST_WAIT)
            .unwrap();
    thread::sleep(Duration::from_millis(100));
    drop(canceled);
    let body = vec![3u8; 200 * 1024];
    let (url, _serving) = serve("200 OK", body.clone(), body.len());
    download(url, body.len() as u64, digest(&body), &destination).unwrap();
    drop(hold);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(fs::read(&destination).unwrap(), body);
    assert!(no_part_files(&dir));
    assert_ne!(part_path(&destination), part_path(&destination));
}

#[test]
fn verified_download_replaces_the_destination_and_leaves_no_part_file() {
    let dir = TempDir::new();
    let destination = dir.0.join("CopiaGo-Setup-2.0.0-x64.exe");
    fs::write(&destination, b"old").unwrap();
    let body = vec![7u8; 300 * 1024];
    let (url, _hold) = serve("200 OK", body.clone(), body.len());
    download(url, body.len() as u64, digest(&body), &destination).unwrap();
    assert_eq!(fs::read(&destination).unwrap(), body);
    assert!(no_part_files(&dir));
}

#[test]
fn rejects_wrong_digest_short_long_and_failed_responses() {
    let body = b"setup program".to_vec();
    let size = body.len() as u64;
    let good = digest(&body);
    for (status, served, length, size, sha256, expected) in [
        (
            "200 OK",
            body.clone(),
            body.len(),
            size,
            [0; 32],
            DownloadError::Verification,
        ),
        (
            "200 OK",
            body.clone(),
            body.len(),
            size - 1,
            good,
            DownloadError::Verification,
        ),
        (
            "200 OK",
            body[..4].to_vec(),
            4,
            size,
            good,
            DownloadError::Network,
        ),
        (
            "404 Not Found",
            body.clone(),
            body.len(),
            size,
            good,
            DownloadError::Network,
        ),
    ] {
        let dir = TempDir::new();
        let destination = dir.0.join("package.exe");
        let (url, _hold) = serve(status, served, length);
        assert_eq!(download(url, size, sha256, &destination), Err(expected));
        assert!(!destination.exists(), "{status} {expected:?}");
        assert!(no_part_files(&dir), "{status} {expected:?}");
    }
}

#[test]
fn stalled_download_fails_and_dropping_cancels_without_waking() {
    let dir = TempDir::new();
    let destination = dir.0.join("package.exe");
    // The server promises more bytes than it sends and keeps the connection open.
    let (url, hold) = serve("200 OK", b"part".to_vec(), 100);
    assert_eq!(
        download(url, 100, [0; 32], &destination),
        Err(DownloadError::Network)
    );
    drop(hold);
    assert!(no_part_files(&dir));

    let (url, hold) = serve("200 OK", b"part".to_vec(), 100);
    let job = UpdateDownload::start_from(
        url,
        100,
        [0; 32],
        destination.clone(),
        || panic!("a canceled download must not wake the host"),
        TEST_WAIT,
    )
    .unwrap();
    thread::sleep(Duration::from_millis(200));
    drop(job);
    thread::sleep(Duration::from_millis(300));
    drop(hold);
    assert!(!destination.exists());
}

#[test]
fn verify_checks_size_and_digest_of_a_kept_file() {
    let dir = TempDir::new();
    let path = dir.0.join("CopiaGo-Setup-2.0.0-x64.exe");
    let body = b"kept setup".to_vec();
    fs::write(&path, &body).unwrap();
    let asset = |size: u64, sha256: [u8; 32]| Asset {
        name: "CopiaGo-Setup-2.0.0-x64.exe".into(),
        url: String::new(),
        size,
        sha256,
    };
    assert!(verify(&asset(body.len() as u64, digest(&body)), &path).unwrap());
    assert!(!verify(&asset(body.len() as u64, [1; 32]), &path).unwrap());
    assert!(!verify(&asset(1, digest(&body)), &path).unwrap());
    assert!(verify(&asset(1, digest(&body)), &dir.0.join("missing")).is_err());
}

/// Downloads the real latest setup program through GitHub's redirect and checks its digest.
/// Run with `cargo test -p copiago-win live_release_download -- --ignored`.
#[test]
#[ignore = "downloads the latest release from GitHub"]
fn live_release_download() {
    let release =
        super::super::fetch_latest("0.0.1", &AtomicBool::new(false)).expect("latest release");
    let asset = release.installer().expect("setup asset with a digest");
    let dir = TempDir::new();
    let destination = dir.0.join(asset.name());
    let (send, woke) = mpsc::channel();
    let mut job = UpdateDownload::start(asset, destination.clone(), move || {
        let _ = send.send(());
    })
    .unwrap();
    let outcome = loop {
        woke.recv_timeout(Duration::from_secs(120)).unwrap();
        if let Some(outcome) = job.poll() {
            break outcome;
        }
    };
    assert_eq!(outcome, Ok(()));
    assert!(verify(asset, &destination).unwrap());
}
