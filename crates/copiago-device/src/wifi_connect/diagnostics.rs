//! One DNS-SD search, including callbacks which produced no usable address.
//! Only counts and OS codes cross the callback boundary into diagnostics.

use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub(crate) struct ScanLog(Arc<Mutex<Discovery>>);

impl ScanLog {
    pub fn record(&self, update: impl FnOnce(&mut Discovery)) {
        update(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub fn snapshot(&self) -> Discovery {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Discovery {
    pub interfaces: usize,
    pub browsers: usize,
    pub browse_error: Option<i32>,
    pub announcements: usize,
    pub dropped: usize,
    pub resolving: usize,
    pub resolved: usize,
    pub failed: usize,
    pub resolve_error: Option<i32>,
    pub no_address: usize,
    pub missing_tag: usize,
    pub mismatch: usize,
    pub matched: usize,
}

impl Discovery {
    /// The furthest observed discovery stage, never a guess about network policy.
    pub fn stage(&self) -> &'static str {
        if self.matched > 0 {
            "matched"
        } else if self.mismatch + self.missing_tag > 0 {
            "no_match"
        } else if self.resolved > 0 {
            "resolved"
        } else if self.no_address > 0 {
            "no_address"
        } else if self.failed > 0 {
            "resolve_failed"
        } else if self.resolving > 0 {
            "resolving"
        } else if self.announcements > 0 {
            "announced"
        } else if self.browse_error.is_some() {
            "browse_error"
        } else if self.interfaces == 0 {
            "no_interface"
        } else {
            "no_announcement"
        }
    }
}

impl std::fmt::Display for Discovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "discovery_stage={} interfaces={} browsers={} ptr={} resolves={} resolved={} resolve_failed={} no_address={} tag_missing={} mismatch={} matched={}",
            self.stage(),
            self.interfaces,
            self.browsers,
            self.announcements,
            self.resolving,
            self.resolved,
            self.failed,
            self.no_address,
            self.missing_tag,
            self.mismatch,
            self.matched
        )?;
        if self.dropped > 0 {
            write!(f, " dropped={}", self.dropped)?;
        }
        if let Some(code) = self.browse_error {
            write!(f, " browse_code={code}")?;
        }
        if let Some(code) = self.resolve_error {
            write!(f, " resolve_code={code}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks_distinguish_silence_resolution_errors_and_unmatched_services() {
        let log = ScanLog::default();
        let callback = log.clone();
        assert_eq!(log.snapshot().stage(), "no_interface");
        log.record(|d| {
            d.interfaces = 2;
            d.browsers = 1;
        });
        assert_eq!(log.snapshot().stage(), "no_announcement");
        callback.record(|d| {
            d.announcements += 1;
            d.resolving += 1;
        });
        assert_eq!(log.snapshot().stage(), "resolving");
        callback.record(|d| {
            d.failed += 1;
            d.resolve_error = Some(9003);
        });
        let failed = log.snapshot();
        assert_eq!(failed.stage(), "resolve_failed");
        assert!(failed.to_string().contains("resolve_code=9003"));
        callback.record(|d| {
            d.resolved += 1;
            d.mismatch += 1;
        });
        assert_eq!(log.snapshot().stage(), "no_match");
        callback.record(|d| d.matched += 1);
        assert_eq!(log.snapshot().stage(), "matched");
        assert_eq!(failed.stage(), "resolve_failed");
    }
}
