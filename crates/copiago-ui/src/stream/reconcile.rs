//! Keyed diff between two stream snapshots.
//!
//! The view applies these changes to retained visuals: kept items move to
//! their new position, inserted items fade in, removed items collapse, and an
//! item is repainted only when its revision changed.

use std::collections::{HashMap, HashSet};

use super::{Item, Key};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    /// The item exists in both snapshots. `repaint` is set when its revision changed.
    Keep {
        key: Key,
        to: usize,
        repaint: bool,
    },
    Insert {
        key: Key,
        at: usize,
    },
    Remove {
        key: Key,
        from: usize,
    },
}

/// Diffs two snapshots by key. Removals come first, in old order; the rest
/// follow the new order, so applying them top to bottom rebuilds `new`.
/// A key repeated in a snapshot is treated as the same item, last one wins.
pub fn reconcile(old: &[Item], new: &[Item]) -> Vec<Change> {
    let before: HashMap<Key, u64> = old.iter().map(|item| (item.key, item.revision)).collect();
    let after: HashSet<Key> = new.iter().map(|item| item.key).collect();
    let mut changes: Vec<_> = old
        .iter()
        .enumerate()
        .filter(|(_, item)| !after.contains(&item.key))
        .map(|(from, item)| Change::Remove {
            key: item.key,
            from,
        })
        .collect();
    changes.extend(
        new.iter()
            .enumerate()
            .map(|(to, item)| match before.get(&item.key) {
                Some(&revision) => Change::Keep {
                    key: item.key,
                    to,
                    repaint: revision != item.revision,
                },
                None => Change::Insert {
                    key: item.key,
                    at: to,
                },
            }),
    );
    changes
}
