//! Bounded history for the selected phone in this run. A tunnel alone does
//! not count as a usable connection until the clipboard session is ready.
use std::{
    fmt,
    time::{Duration, Instant},
};

pub(crate) enum WifiOutcome {
    NoEndpoint,
    Failed,
    TunnelReady,
}

#[derive(Default)]
pub(crate) struct ConnectionHistory {
    latest: Option<String>,
    completed: u64,
    failures: u64,
    missing_since: Option<Instant>,
    last_success: Option<&'static str>,
    wifi_sessions: u64,
}

impl ConnectionHistory {
    pub fn attempt(&mut self, summary: String, outcome: WifiOutcome, now: Instant) {
        self.latest = Some(summary);
        self.completed += 1;
        if matches!(outcome, WifiOutcome::NoEndpoint) {
            self.missing_since.get_or_insert(now);
        } else {
            self.missing_since = None;
        }
        if matches!(outcome, WifiOutcome::TunnelReady) {
            self.failures = 0;
        } else {
            self.failures += 1;
        }
    }

    pub fn connected(&mut self, wireless: bool) {
        self.last_success = Some(if wireless { "wifi" } else { "usb" });
        self.missing_since = None;
        self.failures = 0;
        self.wifi_sessions += u64::from(wireless);
    }

    pub fn repeated_failure(&self) -> bool {
        self.failures >= 2
    }

    pub fn prolonged_search(&self, now: Instant) -> bool {
        self.missing_since
            .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(60))
    }
}

impl fmt::Display for ConnectionHistory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "connection_summary scope=selected_phone_this_run last_success={} wifi_sessions={} wifi_attempts={}",
            self.last_success.unwrap_or("none"),
            self.wifi_sessions,
            self.completed
        )?;
        if let Some(latest) = &self.latest {
            write!(f, "\nlast_wifi_attempt {latest}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_continuous_discovery_failures_suggest_switching_networks() {
        let start = Instant::now();
        let later = start + Duration::from_secs(60);
        let mut history = ConnectionHistory::default();
        history.attempt("first".into(), WifiOutcome::NoEndpoint, start);
        assert!(!history.repeated_failure());
        assert!(!history.prolonged_search(later - Duration::from_millis(1)));
        history.attempt("second".into(), WifiOutcome::NoEndpoint, later);
        assert!(history.repeated_failure());
        assert!(history.prolonged_search(later));
        history.attempt("tcp".into(), WifiOutcome::Failed, later);
        assert!(!history.prolonged_search(later));
        history.connected(false);
        assert!(!history.repeated_failure());
        assert!(
            history
                .to_string()
                .contains("last_success=usb wifi_sessions=0 wifi_attempts=3")
        );
    }

    #[test]
    fn a_tunnel_is_not_a_sync_session_and_phones_do_not_share_history() {
        let mut history = ConnectionHistory::default();
        history.attempt("matched".into(), WifiOutcome::TunnelReady, Instant::now());
        assert!(
            history
                .to_string()
                .contains("last_success=none wifi_sessions=0")
        );
        history.connected(true);
        history.connected(false);
        history.attempt("missing".into(), WifiOutcome::NoEndpoint, Instant::now());
        let summary = history.to_string();
        assert!(summary.contains("last_success=usb wifi_sessions=1 wifi_attempts=2"));
        assert!(summary.ends_with("last_wifi_attempt missing"));
        assert!(!summary.contains("matched"));
        assert!(
            !ConnectionHistory::default()
                .to_string()
                .contains("last_wifi_attempt")
        );
    }
}
