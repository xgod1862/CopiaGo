//! Background refresh of the installation QR. No request ever goes to the phone.

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use copiago_core::shortcut::{ShortcutConfig, ShortcutId};

use super::{Check, TIMEOUT, fetch_body};

const URL: &str =
    "https://api.github.com/repos/xgod1862/CopiaGo/contents/shortcut/latest.json?ref=main";
// Request the file itself, not a base64 envelope or a download_url to follow.
const HEADERS: &[(&str, &str)] = &[("Accept", "application/vnd.github.raw+json")];

/// Lives with the app update checker, never with an individual paired phone.
#[must_use]
pub struct ShortcutCheck {
    check: Check<([u32; 3], [u32; 3])>,
    offer: Option<([u32; 3], [u32; 3])>,
    id: Arc<Mutex<ShortcutId>>,
}

impl ShortcutCheck {
    /// Read the bounded local cache once, even with startup checks disabled.
    pub fn start(data_dir: &Path, enabled: bool, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self::start_with(data_dir, enabled, wake, URL.to_owned())
    }

    fn start_with(
        data_dir: &Path,
        enabled: bool,
        wake: impl Fn() + Send + Sync + 'static,
        url: String,
    ) -> Self {
        let id = ShortcutConfig::load(data_dir)
            .as_ref()
            .map_or(ShortcutId::BUILTIN, ShortcutConfig::id);
        let id = Arc::new(Mutex::new(id));
        let published = Arc::clone(&id);
        let dir = data_dir.to_owned();
        // Serialize only worker-side cache replacements across rapid off/on cycles.
        // Neither the HTTP request nor any UI operation holds this lock.
        let cache = Mutex::new(());
        let check = Check::start(enabled, wake, move |stop| {
            let config = fetch_config(&url, stop)?;
            let _guard = cache.lock().ok()?;
            let cached = ShortcutConfig::load(&dir);
            // Disabling a check drops its result receiver. Commit the live ID
            // before starting the replacement so even that race cannot leave
            // a new cache with an old QR. Never hold the ID lock over disk IO.
            publish(&published, stop, config.id())?;
            if cached.as_ref() != Some(&config) {
                // A read-only data directory need not prevent a live QR refresh.
                let _ = config.save(&dir);
            }
            Some((config.available, config.minimum))
        });
        Self {
            check,
            id,
            offer: None,
        }
    }

    /// Turning checks off cancels pending work, but keeps the last usable QR.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.check.set_enabled(enabled);
        if !enabled {
            self.offer = None;
        }
    }

    /// Consume any completed refresh without waiting for network or disk.
    pub fn poll(&mut self) {
        if let Some(offer) = self.check.poll() {
            self.offer = Some(offer);
        }
    }

    /// Do not present the offline installation target as an online release.
    pub fn offer(&self) -> Option<([u32; 3], [u32; 3])> {
        self.offer
    }

    /// An installation target only, not proof of freshness or installation.
    pub fn id(&self) -> ShortcutId {
        *self.id.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn publish(id: &Mutex<ShortcutId>, stop: &AtomicBool, next: ShortcutId) -> Option<()> {
    let mut current = id.lock().ok()?;
    if stop.load(Ordering::Relaxed) {
        return None;
    }
    *current = next;
    Some(())
}

fn fetch_config(url: &str, cancel: &AtomicBool) -> Option<ShortcutConfig> {
    let bytes = fetch_body(
        env!("CARGO_PKG_VERSION"),
        url,
        HEADERS,
        ShortcutConfig::MAX_BYTES,
        TIMEOUT,
        cancel,
    )?;
    ShortcutConfig::parse(bytes)
}

#[cfg(test)]
mod tests;
