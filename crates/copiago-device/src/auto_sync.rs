//! A desktop-wide barrier for automatic clipboard work. The watch channel
//! wakes every phone independently of the bounded command queues.
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SyncEpoch {
    generation: u64,
    paused: bool,
}

impl SyncEpoch {
    pub fn paused(self) -> bool {
        self.paused
    }

    /// Queued and deferred work must belong to this exact running interval.
    pub fn accepts(self, started: Self) -> bool {
        !self.paused && self == started
    }
}

#[derive(Clone, Debug, Default)]
pub struct SyncControl(watch::Sender<SyncEpoch>);

impl SyncControl {
    pub fn current(&self) -> SyncEpoch {
        *self.0.borrow()
    }

    pub fn set_paused(&self, paused: bool) {
        self.0.send_if_modified(|state| {
            if state.paused == paused {
                return false;
            }
            state.paused = paused;
            state.generation = state.generation.wrapping_add(1);
            true
        });
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<SyncEpoch> {
        self.0.subscribe()
    }

    /// Cancel even a request waiting on the service handshake. A SET already
    /// delivered to iOS cannot be recalled. Explicit operations have no epoch.
    pub(crate) async fn run<T>(
        &self,
        epoch: Option<SyncEpoch>,
        operation: impl Future<Output = T>,
    ) -> Option<T> {
        let Some(epoch) = epoch else {
            return Some(operation.await);
        };
        let mut updates = self.subscribe();
        if !updates.borrow_and_update().accepts(epoch) {
            return None;
        }
        tokio::select! {
            biased;
            _ = updates.changed() => None,
            result = operation => Some(result),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rapid_pause_resume_revokes_every_workers_old_queue_and_inflight_io() {
        let sync = SyncControl::default();
        let before = sync.current();
        let peer = sync.clone();
        let mut in_flight = std::pin::pin!(peer.run(Some(before), std::future::pending::<()>()));
        tokio::select! {
            biased;
            _ = &mut in_flight => panic!("cancelled before pause"),
            _ = std::future::ready(()) => (),
        }
        sync.set_paused(true);
        let paused = peer.current();
        assert!(paused.paused());
        assert_eq!(peer.run(Some(paused), async { 1 }).await, None);
        assert_eq!(peer.run(None, async { 2 }).await, Some(2));
        sync.set_paused(false);
        assert!(in_flight.await.is_none());
        for old in [before, paused] {
            assert_eq!(
                peer.run(Some(old), async { panic!("stale SET") }).await,
                None::<()>
            );
        }
        assert_eq!(peer.run(Some(sync.current()), async { 3 }).await, Some(3));
    }
}
