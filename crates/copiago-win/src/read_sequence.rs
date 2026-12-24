use std::sync::{Arc, RwLock, TryLockError};

/// One copy can acquire several sequence numbers as GetClipboardData renders
/// delayed formats. Only changes inside a single OpenClipboard are equivalent.
#[derive(Clone)]
pub struct ReadSequence {
    first: u32,
    last: Arc<RwLock<u32>>,
}

impl ReadSequence {
    pub fn new(first: u32) -> Self {
        Self {
            first,
            last: Arc::new(RwLock::new(first)),
        }
    }

    /// Never block the message loop on a rendering owner. While the reader
    /// holds this lock, Windows also excludes any other clipboard writer.
    pub fn matches(&self, sequence: u32) -> bool {
        match self.last.try_read() {
            Ok(last) => sequence.wrapping_sub(self.first) <= last.wrapping_sub(self.first),
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Poisoned(_)) => false,
        }
    }

    /// Call only with the clipboard open, including on each format fallback.
    /// A queued reader must not consume a newer copy, even from the same owner.
    pub(crate) fn track<T>(
        &self,
        current: impl Fn() -> u32,
        read: impl FnOnce() -> T,
    ) -> Option<T> {
        let before = current();
        if before == 0 || !self.matches(before) {
            return None;
        }
        let mut last = self.last.write().ok()?;
        let result = read();
        // Zero means the sequence is unavailable, not a jump through u32::MAX.
        let after = current();
        if after != 0 {
            *last = after;
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn unavailable_sequence_does_not_mask_subsequent_copies() {
        let observed = ReadSequence::new(11);
        let sequence = Cell::new(11);
        observed
            .track(|| sequence.get(), || sequence.set(0))
            .unwrap();
        assert!(!observed.matches(12));
    }

    #[test]
    fn render_notifications_belong_to_the_read_but_a_copy_during_decode_does_not() {
        let observed = ReadSequence::new(11);
        let worker = observed.clone();
        let sequence = Cell::new(11);
        worker
            .track(
                || sequence.get(),
                || {
                    sequence.set(12);
                    assert!(observed.matches(12)); // notification while the owner renders
                    sequence.set(13);
                },
            )
            .unwrap();
        assert!(observed.matches(12));
        assert!(observed.matches(13)); // notification before the worker returns
        sequence.set(14);
        assert!(!observed.matches(14));
        assert!(
            worker
                .track(|| sequence.get(), || panic!("stale fallback"))
                .is_none()
        );
        assert!(!observed.matches(14));
    }
}
