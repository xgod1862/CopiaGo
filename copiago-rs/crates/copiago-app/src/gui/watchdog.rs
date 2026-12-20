//! Only time active handlers. The UI never has to send heartbeats or wake from idle.
use std::{
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use copiago_core::diagnostic;
use windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;

const STALL_MS: u64 = 5_000;

fn awake_ms() -> u64 {
    let mut ticks = 0;
    // SAFETY: The output points to one writable u64. This clock excludes sleep and hibernation.
    unsafe { QueryUnbiasedInterruptTime(&mut ticks) };
    ticks / 10_000
}

#[derive(Clone, Copy)]
struct Active {
    stage: &'static str,
    start: u64,
    reported: bool,
}

#[derive(Default)]
pub(super) struct Watchdog(Mutex<Option<Active>>);

pub(super) struct Handler<'a>(&'a Watchdog);

impl Watchdog {
    pub fn start() -> Arc<Self> {
        let monitor = Arc::new(Self::default());
        // Independent of both the UI and the single-thread device runtime. No queue of
        // work to drain, and no join on the shutdown path.
        let weak = Arc::downgrade(&monitor);
        let result = thread::Builder::new()
            .name("copiago-watchdog".into())
            .spawn(move || {
                loop {
                    thread::sleep(Duration::from_secs(1));
                    let Some(monitor) = weak.upgrade() else { break };
                    if let Some((stage, ms)) = monitor.check(awake_ms()) {
                        diagnostic::event(format_args!(
                            "event=ui_stall stage={stage} duration_ms={ms}"
                        ));
                    }
                }
            });
        if result.is_err() {
            diagnostic::event(format_args!("event=watchdog_start_failed"));
        }
        monitor
    }

    pub fn begin(&self, stage: &'static str) -> Handler<'_> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Active {
            stage,
            start: awake_ms(),
            reported: false,
        });
        Handler(self)
    }

    fn check(&self, now: u64) -> Option<(&'static str, u64)> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_mut()?;
        let ms = now.saturating_sub(active.start);
        if active.reported || ms < STALL_MS {
            return None;
        }
        active.reported = true;
        Some((active.stage, ms))
    }
}

impl Drop for Handler<'_> {
    fn drop(&mut self) {
        let Some(active) = self.0.0.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let stage = active.stage;
        let ms = awake_ms().saturating_sub(active.start);
        // A stall can end between two samples. Preserve its full duration even then.
        if active.reported || ms >= STALL_MS {
            diagnostic::event(format_args!(
                "event=ui_recovered stage={stage} duration_ms={ms} reported={}",
                active.reported
            ));
        } else if ms >= 250 {
            diagnostic::event(format_args!("event=ui_slow stage={stage} duration_ms={ms}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_is_quiet_and_a_running_handler_is_reported_once_until_return() {
        let monitor = Watchdog::default();
        assert!(monitor.check(u64::MAX).is_none());
        for stage in ["input", "device"] {
            let guard = monitor.begin(stage);
            let start = monitor.0.lock().unwrap().unwrap().start;
            assert_eq!(monitor.check(start + 4_999), None);
            assert_eq!(monitor.check(start + 5_000), Some((stage, 5_000)));
            assert_eq!(monitor.check(start + 60_000), None);
            drop(guard);
            assert!(monitor.check(u64::MAX).is_none());
        }
    }
}
