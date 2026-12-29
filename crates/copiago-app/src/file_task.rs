//! A send outlives the selection and can run without any clipboard history.
//! Platform handles live only in the active phase, never in a retry.
use std::collections::HashSet;
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Manual,
    Zip,
    Shortcut,
    Unified,
}

impl Mode {
    pub fn new(shortcut: bool, zip_single: bool) -> Self {
        if shortcut {
            Self::Shortcut
        } else if zip_single {
            Self::Zip
        } else {
            Self::Manual
        }
    }
}

/// File identity and version observed on a validated handle. Never persisted or logged.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SourceStamp {
    pub volume: u32,
    pub index: u64,
    pub created: u64,
    pub modified: u64,
    pub changed: Option<i64>,
    pub size: u64,
}

/// A standalone transfer card can still refer to history. Keep the exact
/// selection and its revisions through destination choices, reconnect and retry.
#[derive(Clone)]
pub struct HistoryOrigin<R>(Arc<[(R, u64)]>);

impl<R: Copy + Eq> HistoryOrigin<R> {
    pub fn capture(
        rows: impl IntoIterator<Item = R>,
        revision: impl Fn(R) -> Option<u64>,
    ) -> Option<Self> {
        let rows = rows
            .into_iter()
            .map(|row| Some((row, revision(row)?)))
            .collect::<Option<Vec<_>>>()?;
        (!rows.is_empty()).then(|| Self(rows.into()))
    }

    pub fn current(&self, revision: impl Fn(R) -> Option<u64>) -> bool {
        self.0.iter().all(|&(row, rev)| revision(row) == Some(rev))
    }

    pub fn affected(&self, deleted: Option<R>) -> bool {
        deleted.is_none_or(|deleted| self.0.iter().any(|&(row, _)| row == deleted))
    }
}

#[derive(Clone)]
pub struct Request<R> {
    /// Optional inline status row, independent of the source of the files.
    pub row: Option<R>,
    pub origin: Option<HistoryOrigin<R>>,
    pub paths: Arc<[PathBuf]>,
    /// Saved receipts carry only the display name in `paths` until the send
    /// worker resolves this identity. Never recapture a card link by name.
    #[cfg(windows)]
    pub saved: Option<copiago_core::files::local::LocalFile>,
    pub mode: Mode,
    #[cfg(windows)]
    pub save_photos: bool,
    #[cfg(windows)]
    pub auto_photos: bool,
    /// Synthetic PNG names in paths label the card only. Never resolve them on disk.
    #[cfg(windows)]
    pub images: Option<Arc<[Arc<[u8]>]>>,
    sources: Arc<OnceLock<Vec<SourceStamp>>>,
    /// Pin the direct paste's content for a later ZIP retry without keeping the bytes.
    pub direct_digest: Arc<OnceLock<[u8; 32]>>,
}

impl<R> Request<R> {
    pub fn new(row: Option<R>, paths: Vec<PathBuf>, mode: Mode) -> Self {
        Self {
            row,
            origin: None,
            paths: paths.into(),
            #[cfg(windows)]
            saved: None,
            #[cfg(windows)]
            save_photos: false,
            #[cfg(windows)]
            auto_photos: false,
            #[cfg(windows)]
            images: None,
            mode,
            sources: Arc::default(),
            direct_digest: Arc::default(),
        }
    }

    #[cfg(windows)]
    pub fn from_saved(file: copiago_core::files::local::LocalFile) -> Self {
        let mut request = Self::new(None, vec![file.file_name().into()], Mode::Manual);
        request.saved = Some(file);
        request
    }

    /// A direct paste can fit while its Stored ZIP exceeds the clipboard limit.
    pub fn zip_fits(&self, limit: u64) -> bool {
        let Some([source]) = self.sources.get().map(Vec::as_slice) else {
            return false;
        };
        self.paths[0]
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| source.size <= limit.saturating_sub(22 + zip_entry_overhead(name)))
    }

    /// File sizes recorded when the selection was first opened, in path order.
    #[cfg(windows)]
    pub fn source_sizes(&self) -> Option<Vec<u64>> {
        if let Some(images) = &self.images {
            return Some(images.iter().map(|image| image.len() as u64).collect());
        }
        self.sources
            .get()
            .map(|stamps| stamps.iter().map(|stamp| stamp.size).collect())
    }

    /// Disk retries require the original identities. In-memory Photos
    /// transfers instead retain immutable PNGs, never paths to reopen.
    fn pinned_for_retry(&self) -> bool {
        #[cfg(windows)]
        if let Some(images) = &self.images {
            return self.mode == Mode::Unified
                && self.save_photos
                && !images.is_empty()
                && images.len() == self.paths.len();
        }
        self.sources.get().is_some()
    }

    /// An individual retry may only reopen the item pinned at that index.
    /// Return the original index of the first mismatched file, including
    /// when the entire selection was pinned before a confirmation dialog.
    pub fn verify_batch(
        &self,
        indices: std::ops::Range<usize>,
        stamps: Vec<SourceStamp>,
    ) -> Result<(), usize> {
        if stamps.len() != indices.len() || indices.is_empty() || indices.end > self.paths.len() {
            return Err(indices.start);
        }
        let stamps = if indices == (0..self.paths.len()) {
            match self.sources.set(stamps) {
                Ok(()) => return Ok(()),
                Err(stamps) => stamps,
            }
        } else {
            stamps
        };
        let expected = self.sources.get().ok_or(indices.start)?;
        for (index, actual) in indices.zip(stamps) {
            if expected.get(index) != Some(&actual) {
                return Err(index);
            }
        }
        Ok(())
    }

    /// First preparation pins the ordered selection. A retry must reopen those
    /// same files, even if a different file now occupies one of the paths.
    pub fn verify_sources(&self, stamps: Vec<SourceStamp>) -> bool {
        if stamps.len() != self.paths.len() {
            return false;
        }
        match self.sources.set(stamps) {
            Ok(()) => true,
            Err(stamps) => self.sources.get() == Some(&stamps),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retry {
    Same,
    Item(usize),
    Zip,
}

#[derive(Default)]
pub enum Task<R, P, M> {
    #[default]
    Idle,
    Active {
        id: u64,
        request: Request<R>,
        phase: P,
    },
    Finished {
        id: u64,
        row: Option<R>,
        retry: Option<(Retry, Request<R>)>,
        notice: M,
    },
}

impl<R: Copy + Eq, P, M> Task<R, P, M> {
    pub fn busy(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    /// Keep an irrevocable write observable, but drop all retry data.
    pub fn detach_source(&mut self) {
        if let Self::Active { request, .. } = self {
            *request = Request::new(None, Vec::new(), request.mode);
        }
    }

    pub fn belongs_to_history(&self, deleted: Option<R>) -> bool {
        let (row, request) = match self {
            Self::Active { request, .. } => (request.row, Some(request)),
            Self::Finished { row, retry, .. } => (*row, retry.as_ref().map(|(_, request)| request)),
            Self::Idle => return false,
        };
        (row.is_some() && (deleted.is_none() || row == deleted))
            || request
                .and_then(|r| r.origin.as_ref())
                .is_some_and(|o| o.affected(deleted))
    }

    /// Invalidate both active work and completed retries when the user changes
    /// delivery mode, forgets a device, or removes the originating history.
    pub fn retire(&mut self) -> Self {
        std::mem::take(self)
    }

    /// A late result must not clear a newer task or restore a dismissed retry.
    pub fn finish(&mut self, id: u64, retry: Option<Retry>, notice: M) -> bool {
        if !matches!(self, Self::Active { id: active, .. } if *active == id) {
            return false;
        }
        let Self::Active { request, .. } = self.retire() else {
            unreachable!()
        };
        // A disconnect can interrupt the very first pass before all files opened.
        let retry = retry.filter(|_| request.pinned_for_retry());
        *self = Self::Finished {
            id,
            row: request.row,
            retry: retry.map(|how| (how, request)),
            notice,
        };
        true
    }

    /// Retry reopens the original paths through the same preparation pipeline.
    pub fn retry(&self, id: u64) -> Option<Request<R>> {
        let Self::Finished {
            id: previous,
            retry: Some((how, request)),
            ..
        } = self
        else {
            return None;
        };
        if *previous != id {
            return None;
        }
        let mut request = request.clone();
        if *how == Retry::Zip {
            request.mode = Mode::Zip;
        }
        Some(request)
    }

    pub fn dismiss(&mut self, id: u64) -> bool {
        if matches!(self, Self::Finished { id: previous, .. } if *previous == id) {
            *self = Self::Idle;
            return true;
        }
        false
    }
}

/// The original experiment only supported tray multi-selection. The unified
/// shortcut accepts every explicit file selection. Allocate names once so
/// selecting a single item later never changes its original collision suffix.
pub fn batch_names(
    paths: &[PathBuf],
    mode: Mode,
    tray: bool,
    enabled: bool,
) -> Option<Vec<String>> {
    let eligible = match mode {
        Mode::Unified => (1..=128).contains(&paths.len()),
        Mode::Shortcut => enabled && tray && (2..=128).contains(&paths.len()),
        Mode::Manual | Mode::Zip => false,
    };
    if !eligible {
        return None;
    }
    let mut names = HashSet::new();
    paths
        .iter()
        .map(|p| Some(unique_name(p.file_name()?.to_str()?, &mut names)))
        .collect()
}

/// Local and central headers of a Stored entry with the UTF-8 name in both.
pub fn zip_entry_overhead(name: &str) -> u64 {
    30 + 46 + 2 * name.len() as u64
}

pub fn unique_name(name: &str, names: &mut HashSet<String>) -> String {
    let mut unique = name.to_owned();
    let mut n = 2;
    while !names.insert(unique.to_lowercase()) {
        unique = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{name} ({n})"),
        };
        n += 1;
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    type SendTask = Task<u64, Arc<()>, &'static str>;

    const SAMPLE: SourceStamp = SourceStamp {
        volume: 1,
        index: 2,
        created: 3,
        modified: 4,
        changed: None,
        size: 5,
    };

    #[test]
    fn standalone_history_sends_revoke_the_full_selection_including_retries() {
        for (rows, retry) in [(vec![5], Retry::Same), (vec![5, 6, 7], Retry::Item(2))] {
            let mut files = Request::new(None, vec!["file".into(); rows.len()], Mode::Unified);
            assert!(files.verify_sources(vec![SAMPLE; rows.len()]));
            files.origin = HistoryOrigin::capture(rows.iter().copied(), |row| Some(row + 50));
            let mut task = SendTask::Active {
                id: 9,
                request: files.clone(),
                phase: Arc::new(()),
            };
            for row in &rows {
                assert!(task.belongs_to_history(Some(*row)));
            }
            assert!(task.finish(9, Some(retry), "disconnected"));
            assert!(task.belongs_to_history(None));
            assert!(!task.belongs_to_history(Some(8)));
            let retry = task.retry(9).unwrap();
            assert!(retry.row.is_none());
            // Each confirmation or individual retry must reject even a missing
            // sibling and a newly inserted entry with the same SQLite ID.
            for row in rows {
                assert!(task.belongs_to_history(Some(row)));
                for request in [&files, &retry] {
                    let origin = request.origin.as_ref().unwrap();
                    assert!(origin.current(|id| Some(id + 50)));
                    assert!(!origin.current(|id| (id != row).then_some(id + 50)));
                    assert!(!origin.current(|id| Some(id + 50 + u64::from(id == row))));
                }
            }
            task.retire();
            assert!(task.retry(9).is_none());
        }
    }

    #[test]
    fn individual_retry_cannot_send_a_replacement_or_unchecked_source() {
        let request = Request::new(None::<u64>, vec!["a".into(), "b".into()], Mode::Shortcut);
        let other = SourceStamp {
            index: SAMPLE.index + 1,
            ..SAMPLE
        };
        assert_eq!(request.verify_batch(1..2, vec![other]), Err(1));
        assert_eq!(request.verify_batch(0..2, vec![SAMPLE, other]), Ok(()));
        assert_eq!(request.verify_batch(1..2, vec![SAMPLE]), Err(1));
        assert_eq!(request.verify_batch(1..2, vec![other]), Ok(()));
        assert_eq!(request.verify_batch(0..2, vec![SAMPLE, SAMPLE]), Err(1));
    }

    #[test]
    fn manual_retry_includes_both_utf8_names_and_zip_trailer() {
        for name in ["a.pdf", "文档.pdf"] {
            let limit = 32 << 20;
            let max_size = limit - 98 - 2 * name.len() as u64;
            for size in [max_size - 1, max_size, max_size + 1, limit] {
                let request = Request::new(None::<u64>, vec![name.into()], Mode::Manual);
                assert!(request.verify_sources(vec![SourceStamp { size, ..SAMPLE }]));
                assert_eq!(request.zip_fits(limit), size <= max_size);
            }
        }
    }

    #[test]
    fn irrevocable_writes_keep_the_result_without_reviving_a_retry() {
        for mode in [Mode::Manual, Mode::Shortcut] {
            let mut task = active(7, Some(3), mode);
            task.detach_source();
            assert!(!task.belongs_to_history(None));
            assert!(task.finish(7, Some(Retry::Same), "result"));
            assert!(task.retry(7).is_none());
        }
    }

    fn active(id: u64, row: Option<u64>, mode: Mode) -> SendTask {
        let request = Request::new(row, vec!["sample.pdf".into()], mode);
        assert!(request.verify_sources(vec![SAMPLE]));
        Task::Active {
            id,
            phase: Arc::new(()),
            request,
        }
    }

    #[test]
    fn a_disconnect_before_opening_all_sources_does_not_enable_unsound_retry() {
        let mut task = SendTask::Active {
            id: 1,
            request: Request::new(None, vec!["a.pdf".into(), "b.pdf".into()], Mode::Manual),
            phase: Arc::new(()),
        };
        assert!(task.finish(1, Some(Retry::Same), "disconnected"));
        assert!(task.retry(1).is_none());
    }

    #[test]
    fn direct_retry_is_manual_zip_with_or_without_history() {
        for row in [None, Some(42)] {
            let mut task = active(1, row, Mode::new(false, false));
            assert!(task.busy());
            assert_eq!(task.belongs_to_history(None), row.is_some());
            assert!(!task.belongs_to_history(Some(43)));
            let Task::Active { phase, request, .. } = &task else {
                unreachable!()
            };
            request.direct_digest.set([42; 32]).unwrap();
            let handle = Arc::downgrade(phase);
            assert!(task.finish(1, Some(Retry::Zip), "paste"));
            assert!(handle.upgrade().is_none());
            assert_eq!(task.belongs_to_history(Some(42)), row.is_some());
            let request = task.retry(1).unwrap();
            assert_eq!(request.mode, Mode::new(false, true));
            assert_eq!(request.direct_digest.get(), Some(&[42; 32]));
            assert_eq!(request.row, row);
            assert!(!request.verify_sources(vec![SourceStamp {
                index: 99,
                ..SAMPLE
            }]));
            assert!(!request.verify_sources(vec![SourceStamp {
                modified: 10,
                ..SAMPLE
            }]));
            assert!(request.verify_sources(vec![SAMPLE]));
            assert_eq!(&*request.paths, &[PathBuf::from("sample.pdf")]);
            let paths = Arc::downgrade(&request.paths);
            drop(request);
            assert!(!task.dismiss(2));
            assert!(task.dismiss(1));
            assert!(paths.upgrade().is_none());
            assert!(task.retry(1).is_none());
            assert!(!task.finish(1, Some(Retry::Same), "late"));
        }
    }

    #[test]
    fn retiring_on_cancel_or_mode_change_forgets_both_paths_and_progress() {
        for finished in [false, true] {
            let mut task = active(3, None, Mode::Manual);
            let Task::Active { request, phase, .. } = &task else {
                unreachable!()
            };
            let paths = Arc::downgrade(&request.paths);
            let handle = Arc::downgrade(phase);
            if finished {
                assert!(task.finish(3, Some(Retry::Zip), "paste"));
            }
            drop(task.retire());
            assert!(paths.upgrade().is_none());
            assert!(handle.upgrade().is_none());
            assert!(!task.busy());
            assert!(task.retry(3).is_none());
            assert!(!task.finish(3, Some(Retry::Same), "late"));
        }
    }

    #[test]
    fn replacement_and_terminal_results_release_paths_and_reject_stale_actions() {
        let mut task = active(1, None, Mode::new(true, true));
        assert!(task.finish(1, Some(Retry::Same), "disconnected"));
        assert!(matches!(
            task,
            Task::Finished {
                notice: "disconnected",
                ..
            }
        ));
        let request = task.retry(1).unwrap();
        assert_eq!(request.mode, Mode::Shortcut);
        let paths = Arc::downgrade(&request.paths);
        drop(request);
        task = active(2, Some(7), Mode::Zip);
        assert!(paths.upgrade().is_none());
        assert!(!task.finish(1, None, "late"));
        assert!(task.busy());
        let Task::Active { request, .. } = &task else {
            unreachable!()
        };
        let paths = Arc::downgrade(&request.paths);
        assert!(task.finish(2, None, "reselect"));
        assert!(paths.upgrade().is_none());
        assert!(task.retry(2).is_none());
        assert!(!task.dismiss(1));
    }

    #[test]
    fn only_opted_in_tray_multiselect_gets_stable_unique_names() {
        let paths = ["a/样本.pdf", "b/样本.PDF", "c/样本 (2).pdf"].map(PathBuf::from);
        assert_eq!(
            batch_names(&paths, Mode::Shortcut, true, true).unwrap(),
            ["样本.pdf", "样本 (2).PDF", "样本 (2) (2).pdf"]
        );
        assert!(batch_names(&paths, Mode::Manual, true, true).is_none());
        assert!(batch_names(&paths, Mode::Zip, true, true).is_none());
        assert!(batch_names(&paths, Mode::Shortcut, false, true).is_none());
        assert!(batch_names(&paths, Mode::Shortcut, true, false).is_none());
        assert!(batch_names(&paths[..1], Mode::Shortcut, true, true).is_none());
        for tray in [true, false] {
            assert_eq!(
                batch_names(&paths[..1], Mode::Unified, tray, false).unwrap(),
                ["样本.pdf"]
            );
            assert_eq!(
                batch_names(&paths, Mode::Unified, tray, false),
                batch_names(&paths, Mode::Shortcut, true, true)
            );
        }
        assert!(batch_names(&vec![paths[0].clone(); 129], Mode::Shortcut, true, true).is_none());
        let mut task = active(4, None, Mode::Shortcut);
        assert!(task.finish(4, Some(Retry::Item(0)), "partial"));
        let paths = Arc::downgrade(&task.retry(4).unwrap().paths);
        assert!(task.dismiss(4));
        assert!(paths.upgrade().is_none());
    }
}
