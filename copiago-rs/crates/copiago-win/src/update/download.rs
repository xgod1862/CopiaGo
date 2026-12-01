//! Background download of one release asset, checked against the size and SHA-256 that the
//! release API published before the file is given its final name.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::Asset;
use crate::http::{Client, Error as HttpError, RequestLimits};

const DEADLINE: Duration = Duration::from_secs(30 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadError {
    /// The connection failed, stalled, returned an HTTP error or ended early.
    Network,
    /// The body is larger than published or its SHA-256 differs.
    Verification,
    /// The file could not be written or renamed.
    Storage,
    Canceled,
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Network => "download failed",
            Self::Verification => "downloaded file did not match the published digest",
            Self::Storage => "could not save the downloaded file",
            Self::Canceled => "download canceled",
        })
    }
}

impl std::error::Error for DownloadError {}

/// Own on the UI thread. Dropping it cancels the transfer and removes the partial file.
#[must_use]
pub struct UpdateDownload {
    received: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    worker: Thread,
    result: Receiver<Result<(), DownloadError>>,
}

impl UpdateDownload {
    /// Downloads to `destination` through a sibling `.part` file unique to this job. The
    /// worker invokes `wake`
    /// at most every 200 ms while bytes arrive and once on completion; it should post a
    /// message and return promptly.
    pub fn start(
        asset: &Asset,
        destination: PathBuf,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_from(
            asset.url.clone(),
            asset.size,
            asset.sha256,
            destination,
            wake,
            STALL_TIMEOUT,
        )
    }

    fn start_from(
        url: String,
        size: u64,
        sha256: [u8; 32],
        destination: PathBuf,
        wake: impl Fn() + Send + 'static,
        stall_timeout: Duration,
    ) -> io::Result<Self> {
        let received = Arc::new(AtomicU64::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, result) = mpsc::channel();
        let progress = Arc::clone(&received);
        let stop = Arc::clone(&cancel);
        let worker = thread::Builder::new()
            .name("copiago-update-download".into())
            .spawn(move || {
                let target = Target {
                    url: &url,
                    size,
                    sha256: &sha256,
                    destination: &destination,
                };
                let outcome = run(target, &progress, &stop, stall_timeout, &wake);
                if !stop.load(Ordering::Relaxed) && send.send(outcome).is_ok() {
                    wake();
                }
            })?;
        Ok(Self {
            received,
            cancel,
            worker: worker.thread().clone(),
            result,
        })
    }

    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    /// Returns the outcome once; later calls return None.
    pub fn poll(&mut self) -> Option<Result<(), DownloadError>> {
        match self.result.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(DownloadError::Network)),
        }
    }
}

impl Drop for UpdateDownload {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.worker.unpark();
    }
}

/// Checks a file left from an earlier download before it is opened or run.
pub fn verify(asset: &Asset, path: &Path) -> io::Result<bool> {
    if fs::metadata(path)?.len() != asset.size {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().as_slice() == asset.sha256)
}

struct Target<'a> {
    url: &'a str,
    size: u64,
    sha256: &'a [u8; 32],
    destination: &'a Path,
}

fn run(
    target: Target<'_>,
    received: &AtomicU64,
    cancel: &AtomicBool,
    stall_timeout: Duration,
    wake: &dyn Fn(),
) -> Result<(), DownloadError> {
    let part = part_path(target.destination);
    let outcome = transfer(&target, &part, received, cancel, stall_timeout, wake)
        .and_then(|()| fs::rename(&part, target.destination).map_err(|_| DownloadError::Storage));
    if outcome.is_err() {
        let _ = fs::remove_file(&part);
    }
    outcome
}

/// A temporary name of its own for each job. Dropping a job does not wait for its worker, so
/// a retry right after a cancel can overlap with the old worker's cleanup; separate files keep
/// that cleanup from deleting or interleaving with the new download.
fn part_path(destination: &Path) -> PathBuf {
    static NEXT_JOB: AtomicU64 = AtomicU64::new(0);
    let mut part = OsString::from(destination.as_os_str());
    part.push(format!(
        ".{}-{}.part",
        std::process::id(),
        NEXT_JOB.fetch_add(1, Ordering::Relaxed)
    ));
    PathBuf::from(part)
}

fn transfer(
    target: &Target<'_>,
    part: &Path,
    received: &AtomicU64,
    cancel: &AtomicBool,
    stall_timeout: Duration,
    wake: &dyn Fn(),
) -> Result<(), DownloadError> {
    let limits = RequestLimits {
        deadline: Instant::now() + DEADLINE,
        connect_timeout: CONNECT_TIMEOUT,
        idle_timeout: stall_timeout,
        cancel,
    };
    let network = |error: HttpError| {
        if error == HttpError::Canceled {
            DownloadError::Canceled
        } else {
            DownloadError::Network
        }
    };
    let client = Client::new(concat!("CopiaGo/", env!("CARGO_PKG_VERSION"))).map_err(network)?;
    // GitHub answers release downloads with a redirect to its asset host. WinHTTP follows it
    // and refuses HTTPS-to-HTTP redirects; the digest check covers whatever host serves it.
    let mut response = client.get(target.url, &[], limits).map_err(network)?;
    if response.status() != 200 {
        return Err(DownloadError::Network);
    }
    let mut file = File::create(part).map_err(|_| DownloadError::Storage)?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut last_wake = Instant::now();
    loop {
        let chunk = response.read_chunk().map_err(network)?;
        if chunk.is_empty() {
            break;
        }
        total += chunk.len() as u64;
        if total > target.size {
            return Err(DownloadError::Verification);
        }
        file.write_all(chunk).map_err(|_| DownloadError::Storage)?;
        hasher.update(chunk);
        received.store(total, Ordering::Relaxed);
        if last_wake.elapsed() >= PROGRESS_INTERVAL {
            last_wake = Instant::now();
            wake();
        }
    }
    if total != target.size {
        return Err(DownloadError::Network);
    }
    file.sync_all().map_err(|_| DownloadError::Storage)?;
    drop(file);
    if hasher.finalize().as_slice() != target.sha256 {
        return Err(DownloadError::Verification);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Canceled);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
