//! Process-local counters. A poll only touches memory, never the log writer.
use std::{fmt, sync::Mutex, time::Instant};

static HEALTH: Mutex<Option<Health>> = Mutex::new(None);

#[derive(Clone, Copy, Default)]
struct Health {
    transport: Option<bool>,
    sessions: u64,
    ok: u64,
    failed: u64,
    retries: u64,
    last_poll: Option<Instant>,
    last_notice: Option<Instant>,
    last_sync: Option<Instant>,
    retrying: bool,
}

fn update<T>(f: impl FnOnce(&mut Health) -> T) -> T {
    let mut guard = HEALTH.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_default())
}

/// Dropped on all exits, including selection of a competing transport.
#[must_use]
pub struct Session;

pub fn connected(wireless: bool) -> Session {
    update(|h| {
        h.transport = Some(wireless);
        h.sessions += 1;
    });
    Session
}

impl Drop for Session {
    fn drop(&mut self) {
        update(|h| {
            h.transport = None;
            h.retrying = false;
        });
    }
}

pub fn poll(ok: bool) {
    update(|h| h.polled(ok, Instant::now()));
}

pub fn notice() {
    super::context::mark(super::context::Step::Notice);
    update(|h| h.last_notice = Some(Instant::now()));
}

pub fn retry() {
    update(|h| {
        h.retries += 1;
        h.retrying = true;
    });
}

pub fn subscribed() {
    update(|h| h.retrying = false);
}

pub fn synced() {
    update(|h| h.last_sync = Some(Instant::now()));
}

struct Age(Option<u64>);

impl fmt::Display for Age {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(s) => write!(f, "{s}"),
            None => f.write_str("-"),
        }
    }
}

impl Health {
    fn polled(&mut self, ok: bool, now: Instant) {
        if ok {
            self.ok += 1;
            self.last_poll = Some(now);
        } else {
            self.failed += 1;
        }
    }

    fn summary(&self, now: Instant, uptime: u64) -> String {
        let age = |at: Option<Instant>| Age(at.map(|t| now.saturating_duration_since(t).as_secs()));
        let transport = match self.transport {
            Some(true) => "wifi",
            Some(false) => "usb",
            None => "offline",
        };
        format!(
            "event=sync_health uptime_s={uptime} transport={transport} sessions={} reconnects={} poll_ok={} poll_failed={} last_poll_ok_s={} last_notification_s={} last_sync_s={} retries={} retrying={}",
            self.sessions,
            self.sessions.saturating_sub(1),
            self.ok,
            self.failed,
            age(self.last_poll),
            age(self.last_notice),
            age(self.last_sync),
            self.retries,
            self.retrying
        )
    }
}

/// All counts and elapsed ages refer to this process, even across reconnects.
/// Copy the fixed-size state before formatting or taking the disk writer lock.
pub fn snapshot() -> String {
    let h = update(|h| *h);
    let uptime = super::DIAGNOSTIC
        .get()
        .map_or(0, |log| log.start.elapsed().as_secs());
    h.summary(Instant::now(), uptime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_day_of_polls_uses_constant_state_and_keeps_last_success_on_error() {
        let start = Instant::now();
        let mut h = Health::default();
        assert!(h.summary(start, 0).contains("last_poll_ok_s=-"));
        for second in (0..86400).step_by(2) {
            h.polled(true, start + Duration::from_secs(second));
        }
        let now = start + Duration::from_secs(86400);
        h.polled(false, now);
        let line = h.summary(now, 86400);
        assert!(line.contains("poll_ok=43200 poll_failed=1 last_poll_ok_s=2"));
        assert!(line.len() < 240);
    }
}
