//! A pause belongs to the desktop, not to a phone or a direction setting.
//! Persist an absolute timestamp: neither restart nor sleep extends the timer.
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Pause {
    #[default]
    Off,
    Until(u64),
    Manual,
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Pause {
    pub fn timed(now: SystemTime, minutes: u64) -> Self {
        Self::Until(millis(now + Duration::from_secs(60 * minutes)))
    }

    fn encode(self) -> String {
        match self {
            Self::Off => "off".into(),
            Self::Manual => "manual".into(),
            Self::Until(ms) => ms.to_string(),
        }
    }

    fn decode(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "manual" => Some(Self::Manual),
            _ => value
                .parse::<u64>()
                .ok()
                .filter(|ms| *ms <= 253402300799999)
                .map(Self::Until),
        }
    }

    pub fn expired(self, now: SystemTime) -> bool {
        matches!(self, Self::Until(end) if millis(now) >= end)
    }

    /// Recheck the wall clock after a clock adjustment even on an idle desktop.
    pub fn deadline(self) -> Option<Instant> {
        let Self::Until(end) = self else { return None };
        let remaining = end.saturating_sub(millis(SystemTime::now()));
        Some(Instant::now() + Duration::from_millis(remaining.min(30_000)))
    }
}

#[cfg(windows)]
pub(super) struct SyncPause {
    pub policy: Pause,
    pub control: copiago_device::SyncControl,
    path: std::path::PathBuf,
    pub storage_error: bool,
}

#[cfg(windows)]
impl SyncPause {
    pub fn load(root: &std::path::Path) -> Self {
        use std::io::ErrorKind;
        let path = root.join("sync-pause");
        let saved = match std::fs::read_to_string(&path) {
            Ok(value) => Pause::decode(&value),
            Err(e) if e.kind() == ErrorKind::NotFound => Some(Pause::Off),
            Err(_) => None,
        };
        // Never silently start syncing if we cannot determine the saved state.
        let mut pause = Self {
            policy: saved.unwrap_or(Pause::Manual),
            storage_error: saved.is_none(),
            control: Default::default(),
            path,
        };
        // Even an expired pause needs a fresh phone baseline before the first
        // observation. Preserve that transition when starting after the deadline.
        pause.control.set_paused(pause.policy != Pause::Off);
        if pause.policy.expired(SystemTime::now()) {
            pause.set(Pause::Off);
        }
        pause
    }

    pub fn set(&mut self, policy: Pause) {
        // Revoke queued IO before touching disk, even if persistence fails.
        self.control.set_paused(policy != Pause::Off);
        self.policy = policy;
        self.storage_error =
            copiago_core::atomic::write(&self.path, policy.encode().as_bytes()).is_err();
    }

    pub fn banner(&self, pc_history: bool) -> Option<copiago_core::i18n::Message> {
        use copiago_core::i18n::message;
        let status = match self.policy {
            Pause::Off => return None,
            Pause::Manual => message!("自动同步已暂停，直到手动恢复"),
            Pause::Until(ms) => {
                let time =
                    chrono::DateTime::<chrono::Local>::from(UNIX_EPOCH + Duration::from_millis(ms));
                message!(
                    "自动同步已暂停 · {time} 恢复",
                    time = time.format("%H:%M:%S").to_string()
                )
            }
        };
        Some(if pc_history {
            message!("{status} · 电脑历史仍会记录", status = status)
        } else {
            status
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timers_survive_restart_and_use_wall_time_across_sleep() {
        let start = UNIX_EPOCH + Duration::from_millis(1_700_000_000_999);
        for minutes in [15, 60] {
            let end = start + Duration::from_secs(minutes * 60);
            let saved = Pause::timed(start, minutes).encode();
            let restored = Pause::decode(&saved).unwrap();
            assert!(!restored.expired(end - Duration::from_millis(1)));
            assert!(restored.expired(end));
            assert!(restored.expired(end + Duration::from_secs(3600)));
            assert!(restored.deadline().is_some());
        }
    }

    #[test]
    fn manual_pause_never_expires_and_corrupt_state_is_not_off() {
        for policy in [Pause::Manual, Pause::Off] {
            assert_eq!(Pause::decode(&policy.encode()), Some(policy));
            assert!(policy.deadline().is_none());
            assert!(!policy.expired(SystemTime::now()));
        }
        assert_eq!(Pause::decode(""), None);
        assert_eq!(Pause::decode(&u64::MAX.to_string()), None);
    }
}
