//! One-shot GitHub release checks, verified package downloads and the shell actions that
//! hand a downloaded package to the user.

mod download;
mod shortcut;
mod version;

pub use download::{DownloadError, UpdateDownload, verify};
pub use shortcut::ShortcutCheck;

use std::io;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use serde_json::Value;
use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
use windows_sys::w;

use crate::http::{Client, RequestLimits};

pub const STARTUP_DELAY: Duration = Duration::from_secs(15);
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const LATEST_URL: &str = "https://api.github.com/repos/xgod1862/CopiaGo/releases/latest";
const RELEASE_PAGE_PREFIX: &str = "https://github.com/xgod1862/CopiaGo/releases/";
/// Larger assets are not CopiaGo packages; refusing them bounds disk use and download time.
const MAX_ASSET_BYTES: u64 = 256 * 1024 * 1024;
#[cfg(target_arch = "aarch64")]
const PACKAGE_ARCH: &str = "arm64";
#[cfg(not(target_arch = "aarch64"))]
const PACKAGE_ARCH: &str = "x64";
const HEADERS: &[(&str, &str)] = &[("Accept", "application/vnd.github+json")];

/// A verified release for this repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    version: String,
    page: String,
    installer: Option<Asset>,
    portable: Option<Asset>,
}

impl Release {
    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn page(&self) -> &str {
        &self.page
    }

    /// The setup program for this architecture, when the release publishes one with a digest.
    pub fn installer(&self) -> Option<&Asset> {
        self.installer.as_ref()
    }

    /// The portable ZIP for this architecture, when the release publishes one with a digest.
    pub fn portable(&self) -> Option<&Asset> {
        self.portable.as_ref()
    }

    /// Opens the verified page in the default browser. Call on the COM-initialized UI thread.
    pub fn open(&self) -> io::Result<()> {
        let page: Vec<_> = self.page.encode_utf16().chain([0]).collect();
        // SAFETY: The URL is validated before storing it and the string is NUL-terminated.
        unsafe { shell_execute(page.as_ptr(), null()) }
    }
}

/// A release file whose download URL, size and SHA-256 come from the GitHub release API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    name: String,
    url: String,
    size: u64,
    sha256: [u8; 32],
}

impl Asset {
    /// A plain file name such as `CopiaGo-Setup-1.4.0-x64.exe`, safe to join to a directory.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn size(&self) -> u64 {
        self.size
    }
}

/// Whether `candidate` is a plain version newer than `current`, for pruning old downloads.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    version::parse(candidate)
        .zip(version::parse(current))
        .is_some_and(|(candidate, current)| candidate > current)
}

/// Starts a verified setup program. Call on the COM-initialized UI thread.
pub fn launch_installer(path: &Path) -> io::Result<()> {
    let path = wide_path(path)?;
    // SAFETY: The path is NUL-terminated and lives through this call.
    unsafe { shell_execute(path.as_ptr(), null()) }
}

/// Opens File Explorer with the file selected. Call on the COM-initialized UI thread.
pub fn reveal_in_folder(path: &Path) -> io::Result<()> {
    let path = path.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    if path.contains(['"', '\0']) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let parameters: Vec<_> = format!("/select,\"{path}\"")
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: Both strings are NUL-terminated and live through this call.
    unsafe { shell_execute(w!("explorer.exe"), parameters.as_ptr()) }
}

fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<_> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(wide.into_iter().chain([0]).collect())
}

/// # Safety
/// `file` must be NUL-terminated and `parameters` must be null or NUL-terminated.
unsafe fn shell_execute(file: *const u16, parameters: *const u16) -> io::Result<()> {
    // SAFETY: The caller supplies valid strings. Other arguments are optional.
    let status = unsafe {
        ShellExecuteW(
            null_mut(),
            w!("open"),
            file,
            parameters,
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    if status > 32 {
        Ok(())
    } else {
        Err(io::Error::other(format!("ShellExecuteW returned {status}")))
    }
}

/// Own on the UI thread. Dropping the check cancels scheduled or in-flight work.
#[must_use]
pub struct UpdateCheck {
    check: Check<Release>,
    release: Option<Release>,
}

impl UpdateCheck {
    /// Schedules a single check after 15 seconds when enabled. The worker invokes the callback
    /// on completion so the host can read [Self::release] on the UI thread.
    /// The callback should post a message or send an event and return promptly.
    pub fn start(current: &str, enabled: bool, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let current = current.to_owned();
        Self {
            check: Check::start(enabled, wake, move |stop| {
                fetch_release(&current, LATEST_URL, TIMEOUT, stop)
            }),
            release: None,
        }
    }

    /// After saving the setting, call this and read [Self::release] to refresh the UI.
    /// Disabling cancels pending work and clears the notice. Enabling starts a check immediately.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.check.set_enabled(enabled);
        if !enabled {
            self.release = None;
        }
    }

    /// Reads the current notice without blocking. Read again on click before calling
    /// [Release::open], so an old UI event cannot open a page after the setting was disabled.
    pub fn release(&mut self) -> Option<&Release> {
        if let Some(release) = self.check.poll() {
            self.release = Some(release);
        }
        self.release.as_ref()
    }
}

// Share the scheduling and cancellation policy, but give each request its own
// deadline and worker: a slow or missing manifest must not delay app updates.
type Fetch<T> = dyn Fn(&AtomicBool) -> Option<T> + Send + Sync;

struct Check<T> {
    enabled: bool,
    wake: Arc<dyn Fn() + Send + Sync>,
    fetch: Arc<Fetch<T>>,
    pending: Option<Pending<T>>,
}

impl<T: Send + 'static> Check<T> {
    fn start(
        enabled: bool,
        wake: impl Fn() + Send + Sync + 'static,
        fetch: impl Fn(&AtomicBool) -> Option<T> + Send + Sync + 'static,
    ) -> Self {
        let mut check = Self {
            enabled,
            wake: Arc::new(wake),
            fetch: Arc::new(fetch),
            pending: None,
        };
        if enabled {
            check.schedule(STARTUP_DELAY);
        }
        check
    }

    fn poll(&mut self) -> Option<T> {
        let result = match self.pending.as_ref()?.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => return None,
        };
        self.pending = None;
        result
    }

    fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            self.schedule(Duration::ZERO);
        } else {
            self.pending = None;
        }
    }

    fn schedule(&mut self, delay: Duration) {
        let fetch = Arc::clone(&self.fetch);
        let start_at = Instant::now() + delay;
        let wake = Arc::clone(&self.wake);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        let (send, result) = mpsc::channel();

        if let Ok(worker) = thread::Builder::new()
            .name("copiago-update".into())
            .spawn(move || {
                if wait_for_start(start_at, &stop) {
                    let result = fetch(&stop);
                    if !stop.load(Ordering::Relaxed) && send.send(result).is_ok() {
                        wake();
                    }
                }
            })
        {
            self.pending = Some(Pending {
                cancel,
                worker: worker.thread().clone(),
                result,
            });
        }
    }
}

struct Pending<T> {
    cancel: Arc<AtomicBool>,
    worker: Thread,
    result: Receiver<Option<T>>,
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.worker.unpark();
    }
}

fn wait_for_start(start_at: Instant, cancel: &AtomicBool) -> bool {
    while !cancel.load(Ordering::Relaxed) {
        let remaining = start_at.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        thread::park_timeout(remaining);
    }
    false
}

fn fetch_release(
    current: &str,
    url: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<Release> {
    let body = fetch_body(current, url, HEADERS, MAX_RESPONSE_BYTES, timeout, cancel)?;
    newer_release(current, &serde_json::from_slice(&body).ok()?)
}

fn fetch_body(
    current: &str,
    url: &str,
    headers: &[(&str, &str)],
    max_bytes: usize,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<Vec<u8>> {
    if current.contains(['\r', '\n', '\0']) {
        return None;
    }
    let limits = RequestLimits {
        deadline: Instant::now() + timeout,
        connect_timeout: timeout,
        idle_timeout: timeout,
        cancel,
    };
    limits.check().ok()?;
    let client = Client::new(&format!("CopiaGo/{current}")).ok()?;
    let mut response = client.get_without_redirects(url, headers, limits).ok()?;
    if response.status() != 200 {
        return None;
    }
    let mut body = Vec::new();
    loop {
        let chunk = response.read_chunk().ok()?;
        if chunk.is_empty() {
            break;
        }
        if chunk.len() > max_bytes - body.len() {
            return None;
        }
        body.extend_from_slice(chunk);
    }
    limits.check().ok()?;
    Some(body)
}

fn newer_release(current: &str, payload: &Value) -> Option<Release> {
    let release = payload.as_object()?;
    if ["draft", "prerelease"]
        .into_iter()
        .any(|flag| release.get(flag).is_some_and(truthy))
    {
        return None;
    }
    let tag = release.get("tag_name")?.as_str()?;
    let latest = version::parse(tag)?;
    if latest <= version::parse(current)? {
        return None;
    }
    let page = release.get("html_url")?.as_str()?;
    if !allowed_release_page(page) {
        return None;
    }
    let [(_, major), (_, minor), (_, patch)] = latest;
    let version = format!("{major}.{minor}.{patch}");
    let assets = release.get("assets").and_then(Value::as_array);
    let asset = |kind: &str, extension: &str| {
        let name = format!("CopiaGo-{kind}-{version}-{PACKAGE_ARCH}.{extension}");
        release_asset(tag, &name, assets?)
    };
    Some(Release {
        installer: asset("Setup", "exe"),
        portable: asset("Portable", "zip"),
        page: page.to_owned(),
        version,
    })
}

/// Accepts only the exact download URL GitHub uses for this tag and file name, so the
/// payload cannot point the download at another repository or host.
fn release_asset(tag: &str, name: &str, assets: &[Value]) -> Option<Asset> {
    if !tag
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.')
    {
        return None;
    }
    let asset = assets
        .iter()
        .filter_map(Value::as_object)
        .find(|asset| asset.get("name").and_then(Value::as_str) == Some(name))?;
    let url = asset.get("browser_download_url")?.as_str()?;
    if url != format!("{RELEASE_PAGE_PREFIX}download/{tag}/{name}") {
        return None;
    }
    let size = asset
        .get("size")?
        .as_u64()
        .filter(|size| (1..=MAX_ASSET_BYTES).contains(size))?;
    let digest = asset.get("digest")?.as_str()?.strip_prefix("sha256:")?;
    Some(Asset {
        name: name.to_owned(),
        url: url.to_owned(),
        size,
        sha256: parse_sha256(digest)?,
    })
}

fn parse_sha256(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut digest = [0; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(digest)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

fn allowed_release_page(page: &str) -> bool {
    let Some(suffix) = page.strip_prefix(RELEASE_PAGE_PREFIX) else {
        return false;
    };
    if page.contains(['\\', '"']) || page.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }

    // Reject path separators and dot segments that a browser or server could normalize.
    let path = suffix
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let first = path.split('/').next().unwrap_or_default();
    if first == "download" || first.contains('%') || path.starts_with('/') {
        return false;
    }
    !path.split('/').any(|segment| {
        matches!(segment.replace("%2e", ".").as_str(), "." | "..")
            || ["%2f", "%5c", "%25", "%00"]
                .iter()
                .any(|escape| segment.contains(escape))
    })
}

#[cfg(test)]
mod tests;
