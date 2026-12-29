//! The stream card for a send started from the panel or the tray picker.
//! History sends normally report on the source row. A recovery card adds
//! per-file retry or an update action when that row alone cannot offer it.

use super::*;
use copiago_core::files::local::LocalFile;
use copiago_core::i18n::Language;
use copiago_ui::stream::batch::{Card, Row, RowState};

/// What the card shows for the send it follows. It survives the task: a
/// finished or cancelled send keeps its last rows in the stream.
#[derive(Default)]
pub(in crate::gui) struct CardTrack {
    card: Option<Card>,
    /// Snapshot before preparation, so a reused history ID cannot adopt this send.
    pub(super) history_revision: Option<u64>,

    /// Terminal row state of a single-file send, when the result says more than the tone.
    pub(super) outcome: Option<RowState>,
    saved_zip: bool,
    save_photos: bool,
    /// A batch can fail before any particular file is requested.
    pub(super) batch_reason: Option<Message>,
    /// Only a source rejected during preparation has a known failing index.
    pub(super) rejected: Option<usize>,
    pub(super) cancelled: bool,
}

impl CardTrack {
    pub(super) fn received(&mut self, save: SaveResult, bundle: bool) {
        self.saved_zip = bundle && save == SaveResult::Saved;
        self.outcome = Some(match save {
            SaveResult::Saved => RowState::Saved,
            SaveResult::Failed => RowState::SaveFailed,
            SaveResult::Unconfirmed => RowState::SaveUnconfirmed,
        });
    }

    pub(super) fn finish_batch(
        &mut self,
        rejected: Option<usize>,
        reason: Option<Message>,
        cancelled: bool,
    ) {
        self.rejected = rejected;
        self.cancelled = cancelled;
        self.batch_reason = reason.filter(|_| !cancelled);
    }

    /// Follows a new task. A retry of the card's task keeps the card and its rows.
    pub(super) fn start(
        &mut self,
        task: u64,
        request: &Request<HistoryRowId>,
        batch: Option<&Batch>,
        previous: Option<u64>,
        language: Language,
    ) {
        self.outcome = None;
        self.saved_zip = false;
        self.save_photos = request.save_photos;
        self.batch_reason = None;
        self.rejected = None;
        self.cancelled = false;
        if let Some(card) = &mut self.card
            && previous.is_some_and(|previous| previous == card.task)
        {
            card.task = task;
            card.finished = false;
            card.retry_zip = false;
            card.update_shortcut = false;
            card.cancelled = false;
            card.note = None;
            // Keep the existing source links. Only the explicit override may
            // replace an album destination with Files on the selected row.
            if let Some(batch) = batch {
                for (i, (row, (name, _))) in card.rows.iter_mut().zip(batch.results()).enumerate() {
                    if row.photos && !batch.to_photos(i) {
                        row.photos = false;
                        row.name = message!("文件 · {name}", name = name)
                            .render(language)
                            .into_owned();
                    }
                }
            }
            return;
        }
        // A single history row cannot represent separate Photos and Files
        // receipts, even when every item succeeds on the first attempt.
        match request.row {
            None => self.build_card(task, request, batch, language, None),
            Some(row) if request.save_photos => {
                if let Some(revision) = self.history_revision {
                    self.build_card(task, request, batch, language, Some((row, revision)));
                }
            }
            _ => {}
        }
    }

    /// Never send a history batch through the row's whole-selection action
    /// to retry a single item. Keep its recovery controls tied to this revision.
    pub(super) fn recover(
        &mut self,
        task: u64,
        request: &Request<HistoryRowId>,
        batch: Option<&Batch>,
        history: &copiago_ui::history::HistoryPage,
        update_shortcut: bool,
    ) {
        if !self.follows(task)
            && let Some(row) = request.row
            && let Some(revision) = self.history_revision
            && history.file_revision(row) == Some(revision)
        {
            self.build_card(
                task,
                request,
                batch,
                history.language(),
                Some((row, revision)),
            );
        }
        if let Some(card) = self.card.as_mut().filter(|card| card.task == task) {
            card.update_shortcut = update_shortcut;
        }
    }

    pub(super) fn follows(&self, task: u64) -> bool {
        self.card.as_ref().is_some_and(|card| card.task == task)
    }

    fn build_card(
        &mut self,
        task: u64,
        request: &Request<HistoryRowId>,
        batch: Option<&Batch>,
        language: Language,
        origin: Option<(HistoryRowId, u64)>,
    ) {
        let rows = match batch.filter(|b| b.results().len() > 1) {
            Some(batch) => batch
                .results()
                .enumerate()
                .map(|(index, (name, _))| Row {
                    local_file: request
                        .paths
                        .get(index)
                        .filter(|_| origin.is_none() && request.images.is_none())
                        .and_then(|path| LocalFile::capture(path)),
                    name: album::display_name(name, batch.to_photos(index), language),
                    photos: batch.to_photos(index),
                    size: 0,
                    state: RowState::Queued,
                    reason: None,
                })
                .collect(),
            None => vec![Row {
                // A bundled ZIP has no single local file corresponding to its status.
                local_file: match request.paths.as_ref() {
                    [path] if origin.is_none() && request.images.is_none() => {
                        request.saved.clone().or_else(|| LocalFile::capture(path))
                    }
                    _ => None,
                },
                name: album::display_name(
                    &single_name(&request.paths, language),
                    request.save_photos,
                    language,
                ),
                photos: request.save_photos,
                size: 0,
                state: RowState::Preparing,
                reason: None,
            }],
        };

        self.card = Some(Card {
            id: task,
            task,
            per_item: rows.len() > 1 || (request.save_photos && batch.is_some()),
            retry_zip: false,
            update_shortcut: false,
            origin,
            rows,
            note: None,
            finished: false,
            cancelled: false,
            can_act: false,
        });
    }
}

/// One row for a single file or for several files bundled into one ZIP.
fn single_name(paths: &[PathBuf], language: Language) -> String {
    let name = |path: &PathBuf| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    match paths {
        [] => String::new(),
        [path] => name(path),
        [path, ..] => message!(
            "{name} 等 {count} 个文件",
            name = name(path),
            count = paths.len()
        )
        .render(language)
        .into_owned(),
    }
}

impl FileSender {
    pub(in crate::gui) fn batch_open(&self) -> Option<&Batch> {
        self.batch.as_ref()
    }

    /// Recomputes the card from the task, batch and receipts. Returns it only
    /// when it changed, so an unchanged send does not repaint.
    pub(in crate::gui) fn refresh_card(&mut self, can_retry: bool) -> Option<Card> {
        let mut card = self.track.card.clone()?;
        match &self.task {
            Task::Active { id, request, phase } if *id == card.task => {
                card.finished = false;
                card.can_act = false;
                card.note = None;
                let sizes = request.source_sizes();
                for (i, row) in card.rows.iter_mut().enumerate() {
                    if let Some(size) = sizes.as_ref().and_then(|sizes| sizes.get(i)) {
                        row.size = *size;
                    }
                }
                match &self.batch {
                    Some(batch) => {
                        self.batch_rows(&mut card, batch, Some(phase));
                    }
                    None => {
                        if let Some(size) = sizes.map(|s| s.iter().sum()) {
                            card.rows[0].size = size;
                        }
                        self.single_row(&mut card, phase);
                    }
                }
            }
            Task::Finished {
                id, notice, retry, ..
            } if *id == card.task => {
                card.finished = true;
                card.cancelled = self.track.cancelled;
                match &self.batch {
                    Some(batch) => {
                        // The footer already summarizes the per-file results.
                        card.note = self.track.batch_reason.clone();
                        self.batch_rows(&mut card, batch, None);
                        card.can_act = can_retry && retry.is_some();
                    }
                    // The batch is dropped once every item is saved, or when the send
                    // can no longer be retried; the rows were sealed when it finished.
                    None if card.per_item => {
                        // Keep the sealed receipt results and any rejection note.
                        // A generic success message cannot stand in for a receipt.
                        card.can_act = false;
                    }
                    None => {
                        let (message, tone) = notice;
                        // A ZIP fallback only exists after a successful clipboard write.
                        // Replacing the clipboard changes the note, not that delivery.
                        card.retry_zip = matches!(retry, Some((Retry::Zip, _)));
                        let state = self.track.outcome.unwrap_or(
                            if card.retry_zip || *tone == StatusTone::Success {
                                RowState::Delivered
                            } else {
                                RowState::Failed
                            },
                        );
                        let row = &mut card.rows[0];
                        row.state = state;
                        row.reason =
                            (state == RowState::Rejected).then(|| message!("文件名不受支持"));
                        // The row has room for one short status. Put the full recovery
                        // steps in the wrapping note, including missing receipts.
                        card.note = (self.track.saved_zip
                            || self.track.save_photos
                            || state != RowState::Saved)
                            .then(|| message.clone());
                        card.can_act = can_retry && retry.is_some();
                    }
                }
            }
            // Cancelled before any result, or replaced by another send.
            _ if !card.finished => {
                card.update_shortcut = false;
                card.finished = true;
                card.cancelled = true;
                card.can_act = false;
                card.note = None;
                for row in &mut card.rows {
                    if row.state.is_active() {
                        row.state = RowState::NotStarted;
                    }
                }
            }
            _ => {
                card.update_shortcut = false;
                card.can_act = false;
            }
        }
        if self.track.card.as_ref() == Some(&card) {
            return None;
        }
        self.track.card = Some(card.clone());
        Some(card)
    }

    /// Maps every batch item, including siblings of a single-item retry,
    /// which keep the result of their last attempt. `phase` is `None` once finished.
    fn batch_rows(&self, card: &mut Card, batch: &Batch, phase: Option<&Phase>) {
        if card.rows.len() != batch.results().len() {
            return;
        }
        // Results describe what to keep if interrupted *now*. Read them before
        // current so a download starting between the reads can't look failed.
        let results: Vec<_> = batch.results().map(|(_, result)| result).collect();
        let current = batch.current();
        let progress = match phase {
            Some(Phase::Upload(task)) => task.progress,
            _ => None,
        };
        let attempted = batch.indices();
        for (i, (row, result)) in card.rows.iter_mut().zip(results).enumerate() {
            row.reason = None;
            if matches!(phase, Some(Phase::Upload(_)))
                && let Some((index, size, sent)) = current
                && index == i
            {
                row.size = size;
                row.state = if sent {
                    RowState::Waiting
                } else {
                    let progress = progress.filter(|p| p.item == Some(i));
                    RowState::Sending {
                        acknowledged: progress.map_or(0, |p| p.acknowledged),
                        bytes_per_second: progress.map_or(0, |p| p.bytes_per_second),
                    }
                };
                continue;
            }
            // A retry retains its old failure until a fresh receipt arrives.
            // During preparation only the selected item is being retried.
            if matches!(phase, Some(Phase::Preparing(_) | Phase::Inline(_)))
                && attempted.contains(&i)
            {
                row.state = RowState::Preparing;
                continue;
            }
            if matches!(phase, Some(Phase::Upload(_)))
                && attempted.len() == 1
                && attempted.contains(&i)
                && current.is_none()
                && progress.is_none()
                && result != ItemResult::Saved
            {
                row.state = RowState::Queued;
                continue;
            }
            row.state = match result {
                ItemResult::Saved => RowState::Saved,
                ItemResult::Failed if self.track.rejected == Some(i) => {
                    row.reason = Some(message!("文件未发送"));
                    RowState::Rejected
                }
                ItemResult::Failed => RowState::Failed,
                ItemResult::SaveFailed => RowState::SaveFailed,
                ItemResult::Unconfirmed => RowState::Unconfirmed,
                ItemResult::SaveUnconfirmed => RowState::SaveUnconfirmed,
                ItemResult::Pending if phase.is_some() && attempted.contains(&i) => {
                    RowState::Queued
                }
                ItemResult::Pending => RowState::NotStarted,
            };
        }
        if matches!(phase, Some(Phase::Upload(_))) && current.is_none() && progress.is_none() {
            card.note = Some(message!(
                "等待 iPhone 下载。请解锁手机，如提示连接，请点「允许」"
            ));
        }
    }

    fn single_row(&self, card: &mut Card, phase: &Phase) {
        let row = &mut card.rows[0];
        row.reason = None;
        row.state = match phase {
            Phase::Preparing(job) => {
                if let Some((done, total)) = job.packing.filter(|&(_, total)| total > 0) {
                    card.note = Some(message!(
                        "正在打包 ZIP · {done} / {total}",
                        done = human_size(done),
                        total = human_size(total)
                    ));
                }
                RowState::Preparing
            }
            Phase::Inline(_) => RowState::Preparing,
            Phase::Upload(task) => {
                row.size = task.size;
                match (&task.receipt, task.progress) {
                    (Some(receipt), _) if receipt.sent() => RowState::Waiting,
                    (_, Some(progress)) => RowState::Sending {
                        acknowledged: progress.acknowledged,
                        bytes_per_second: progress.bytes_per_second,
                    },
                    (_, None) => {
                        card.note = Some(message!(
                            "等待 iPhone 下载。请解锁手机，如提示连接，请点「允许」"
                        ));
                        RowState::Queued
                    }
                }
            }
        };
    }
}
