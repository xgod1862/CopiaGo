//! Coalesce failures per subscription lane, never across phone sessions.
use std::time::Duration;

use copiago_core::diagnostic;
use idevice::IdeviceError;
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct Notifications {
    burst: Option<Burst>,
}

struct Burst {
    started: Instant,
    reported: Instant,
    count: u64,
    pending: u64,
    last: Failure,
}

// Do not retain an IdeviceError. It may carry a full device response.
#[derive(Clone, Copy)]
struct Failure {
    step: &'static str,
    reason: &'static str,
    code: i32,
}

impl Burst {
    fn report(&mut self, now: Instant) {
        let Failure { step, reason, code } = self.last;
        diagnostic::event(format_args!(
            "event=notification_error step={step} reason={reason} code={code} failures={} total={} duration_ms={}",
            self.pending,
            self.count,
            now.duration_since(self.started).as_millis()
        ));
        self.pending = 0;
        self.reported = now;
    }
}

impl Notifications {
    pub(super) fn failure(&mut self, step: &'static str, error: Option<&IdeviceError>) {
        let reason = match error {
            Some(IdeviceError::NotificationProxyDeath) => "proxy_death",
            Some(IdeviceError::UnexpectedResponse(_)) => "unexpected_response",
            Some(IdeviceError::Timeout) | None => "timeout",
            Some(IdeviceError::Socket(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => "eof",
            Some(IdeviceError::Socket(_)) => "socket",
            _ => "device",
        };
        self.note(
            Instant::now(),
            Failure {
                step,
                reason,
                code: error.map_or(0, IdeviceError::code),
            },
        );
    }

    fn note(&mut self, now: Instant, last: Failure) {
        let burst = self.burst.get_or_insert(Burst {
            started: now,
            reported: now,
            count: 0,
            pending: 0,
            last,
        });
        burst.count += 1;
        burst.pending += 1;
        burst.last = last;
        if burst.count == 1 || now.duration_since(burst.reported) >= Duration::from_secs(60) {
            burst.report(now);
        }
    }

    pub(super) fn subscribed(&self) {
        diagnostic::health::subscribed();
        if self.burst.is_none() {
            diagnostic::event(format_args!("event=notification_ready"));
        }
    }

    pub(super) fn recovering(&self) -> bool {
        self.burst.is_some()
    }

    pub(super) fn recovered(&mut self) {
        if let Some(mut burst) = self.burst.take() {
            if burst.pending > 0 {
                burst.report(Instant::now());
            }
            diagnostic::event(format_args!(
                "event=notification_ready recovered=true retries={} duration_ms={}",
                burst.count,
                burst.started.elapsed().as_millis()
            ));
        }
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        if let Some(burst) = &mut self.burst
            && burst.pending > 0
        {
            burst.report(Instant::now());
        }
        diagnostic::health::subscribed();
    }
}

#[tokio::test(start_paused = true)]
async fn one_failure_summary_per_minute_keeps_latest_reason_and_total() {
    let mut n = Notifications::default();
    for i in 0..1200 {
        let failure = Failure {
            step: "connect",
            reason: "timeout",
            code: i,
        };
        n.note(Instant::now(), failure);
        tokio::time::advance(Duration::from_millis(100)).await;
        let b = n.burst.as_ref().unwrap();
        assert_eq!(b.count, i as u64 + 1);
        assert_eq!(b.pending, i as u64 % 600);
        assert_eq!(b.last.code, i);
    }
    assert_eq!(
        n.burst.as_ref().unwrap().started.elapsed(),
        Duration::from_secs(120)
    );
    n.recovered();
    assert!(!n.recovering());
}
