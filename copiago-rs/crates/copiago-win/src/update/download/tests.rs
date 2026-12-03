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
fn retry_after_cancel_replaces_the_old_package_and_cleans_up() {
    let dir = TempDir::new();
    let destination = dir.0.join("CopiaGo-Setup-2.0.0-x64.exe");
    fs::write(&destination, b"old").unwrap();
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
