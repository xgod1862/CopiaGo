use super::*;
use copiago_ui::history::SendMark;

/// Match the signed V2 shortcut's name check before launching it. A rejected
/// name would otherwise stop Shortcuts silently and look like a 90s timeout.
fn accepts_v2_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let reserved = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
    !reserved
        && !name.is_empty()
        && name.trim() == name
        && !name.ends_with('.')
        && name.chars().count() <= 255
        && !name.chars().any(|c| {
            c.is_control()
                || "/\\:*\"?<>|".contains(c)
                || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// Keep the checked handle and its write/delete protection until this item's
/// transfer completes. A retry never opens siblings, including missing ones.
pub(super) fn prepare(
    request: &Request<HistoryRowId>,
    batch: &Batch,
    cancelled: impl Fn() -> bool,
) -> Prepared {
    let paths = &request.paths;
    if request.mode == Mode::Unified {
        let indices = batch.indices();
        for (i, (name, _)) in batch.results().enumerate() {
            if indices.contains(&i) && !accepts_v2_name(name) {
                batch.reject(i);
                return Err(PrepareError::InvalidShortcutName);
            }
        }
    }
    if let Some(images) = &request.images {
        let files = batch
            .indices()
            .map(|i| {
                if cancelled() {
                    return Err(PrepareError::Cancelled);
                }
                let bytes = images.get(i).ok_or(PrepareError::Unsupported)?;
                batch.png(i, bytes.clone()).ok_or(PrepareError::Unsupported)
            })
            .collect::<Result<_, _>>()?;
        return Ok(Payload::Batch(files));
    }
    let mut stamps = Vec::new();
    let mut files = Vec::new();
    for i in batch.indices() {
        if cancelled() {
            return Err(PrepareError::Cancelled);
        }
        let (file, stamp) = open_local(&paths[i], 0, true).inspect_err(|_| batch.reject(i))?;
        stamps.push(stamp);
        files.push(
            batch
                .file(i, file, stamp.size)
                .ok_or(PrepareError::Changed)?,
        );
    }
    if let Err(index) = request.verify_batch(batch.indices(), stamps) {
        batch.reject(index);
        return Err(PrepareError::Changed);
    }
    Ok(Payload::Batch(files))
}

/// A whole-batch claim like “sent, save unconfirmed” requires every item
/// to agree. A confirmed save still takes precedence in a mixed batch.
fn batch_mark(results: impl IntoIterator<Item = ItemResult>) -> SendMark {
    results
        .into_iter()
        .map(|result| match result {
            ItemResult::Saved => SendMark::Saved,
            ItemResult::Failed | ItemResult::Pending => SendMark::Failed,
            ItemResult::SaveFailed => SendMark::SaveFailed,
            ItemResult::Unconfirmed => SendMark::DeliveryUnconfirmed,
            ItemResult::SaveUnconfirmed => SendMark::SaveUnconfirmed,
        })
        .reduce(|a, b| {
            if a == b {
                a
            } else if matches!(a, SendMark::Saved | SendMark::PartiallySaved)
                || b == SendMark::Saved
            {
                SendMark::PartiallySaved
            } else {
                SendMark::CheckBatch
            }
        })
        .unwrap_or(SendMark::Failed)
}

#[test]
fn history_only_claims_a_whole_batch_was_sent_for_matching_results() {
    use ItemResult::*;
    for other in [Pending, Failed, Unconfirmed, SaveFailed] {
        assert_eq!(batch_mark([SaveUnconfirmed, other]), SendMark::CheckBatch);
        assert_eq!(batch_mark([other, SaveUnconfirmed]), SendMark::CheckBatch);
    }
    assert_eq!(batch_mark([SaveFailed, Pending]), SendMark::CheckBatch);
    assert_eq!(batch_mark([SaveUnconfirmed; 2]), SendMark::SaveUnconfirmed);
    assert_eq!(batch_mark([SaveFailed; 2]), SendMark::SaveFailed);
    assert_eq!(batch_mark([Saved; 2]), SendMark::Saved);
    assert_eq!(
        batch_mark([Saved, SaveUnconfirmed, Pending]),
        SendMark::PartiallySaved
    );
}

impl Host<'_> {
    pub(in crate::gui) fn retry_batch_item(&mut self, id: u64, index: usize, as_file: bool) {
        if self.phone.settings.settings().file_shortcut
            // Any unsaved row of the finished batch can be retried, not only the first failure.
            && matches!(&self.phone.sender.task, Task::Finished {retry: Some((Retry::Item(_), _)), ..})
            && let Some(mut request) = self.phone.sender.task.retry(id)
            && let Some(batch) = self.phone.sender.batch.as_ref().and_then(|b| {
                if as_file {
                    b.retry_as_file(index)
                } else {
                    b.retry(index)
                }
            })
        {
            // A manual retry is independent of later automatic sync changes.
            request.auto_photos = false;
            diagnostic::event(format_args!(
                "event=file_batch id={id} stage=retry as_file={as_file} item={}",
                index + 1
            ));
            self.start_file(request, Some(batch), SendStart::Retry(id));
        }
    }

    pub(super) fn finish_batch(&mut self, id: u64, reason: Option<Message>, cause: &'static str) {
        let Task::Active {
            id: current,
            request,
            phase,
        } = &mut self.phone.sender.task
        else {
            return;
        };
        if *current != id {
            return;
        }
        let Some(batch) = &self.phone.sender.batch else {
            return;
        };
        // Wake the device before formatting results or writing diagnostics.
        if let Phase::Upload(task) = phase
            && let Some(stop) = task.cancel.take()
        {
            let _ = stop.send(());
        }
        if let Some(revision) = batch.observed_revision() {
            self.phone.settings.observe_shortcut(revision);
        }
        batch.cancel();
        let (stage, started) = match phase {
            Phase::Preparing(job) => ("prepare", job.started),
            Phase::Upload(task) => ("upload", task.started),
            Phase::Inline(_) => unreachable!(),
        };
        let photos = batch
            .results()
            .enumerate()
            .filter(|(i, (_, r))| batch.to_photos(*i) && *r == ItemResult::Saved)
            .count();
        let mut saved = 0;
        let mut failed = 0;
        let final_download = batch.final_download_result();
        let mut save_failed = final_download == Some(SaveResult::Failed);
        let mut unknown = 0;
        let mark = batch_mark(batch.results().map(|(_, result)| result));
        let mut pending = 0;
        let paths = std::sync::Arc::make_mut(&mut request.paths);
        for (i, (_, result)) in batch.results().enumerate() {
            match result {
                ItemResult::Saved => {
                    saved += 1;
                    paths[i] = PathBuf::new();
                }
                ItemResult::Failed | ItemResult::SaveFailed => {
                    failed += 1;
                    save_failed |= result == ItemResult::SaveFailed;
                }
                ItemResult::Unconfirmed | ItemResult::SaveUnconfirmed => unknown += 1,
                ItemResult::Pending => pending += 1,
            }
        }
        let retry = batch.retry_selection().map(Retry::Item);
        if retry.is_some()
            && matches!(phase, Phase::Upload(_))
            && !self.phone.sender.track.follows(id)
            && !matches!(cause, "history_removed" | "target_or_mode_changed")
        {
            self.phone
                .sender
                .track
                .recover(id, request, Some(batch), &self.history_page, false);
        }
        let mut notice = message!(
            "已保存 {saved} · 失败 {failed} · 未确认 {unknown} · 未开始 {pending}",
            saved = saved,
            failed = failed,
            unknown = unknown,
            pending = pending
        );
        if photos > 0 {
            notice = message!(
                "{a} · {b}",
                a = message!("其中 {count} 项已存入相册", count = photos),
                b = notice
            );
        }
        // A batch can stop on a different item from the earliest retryable
        // failure. Only a rejected local source has a known failing index.
        if unknown > 0 {
            notice = message!(
                "{a} · {b}",
                a = upload::unconfirmed(mark == SendMark::SaveUnconfirmed),
                b = notice
            );
        }
        // A dropped receipt exchange does not mean the file transfer failed.
        // Other items may still have an explicit negative save report.
        let reason = reason.filter(|_| {
            !(cause == "disconnected"
                && (final_download.is_some() || batch.current().is_some_and(|(_, _, sent)| sent)))
        });
        let reason = if save_failed {
            Some(match reason {
                Some(reason) => message!("{a} · {b}", a = reason, b = upload::save_failed()),
                None => upload::save_failed(),
            })
        } else {
            reason
        };
        let rejected = matches!(phase, Phase::Preparing(_))
            .then(|| batch.rejected_source())
            .flatten();
        self.phone.sender.track.finish_batch(
            rejected,
            reason.clone().filter(|_| retry.is_some()),
            cause == "cancelled",
        );
        if batch.has_unconfirmed_photos() {
            let warning = message!("之前的相册保存未确认，请另行核对「照片」。");
            let note = &mut self.phone.sender.track.batch_reason;
            *note = Some(match note.take() {
                Some(reason) => message!("{a} · {b}", a = reason, b = warning.clone()),
                None => warning.clone(),
            });
            notice = message!("{a} · {b}", a = notice, b = warning);
        }
        if let Some(reason) = reason
            && retry.is_some()
            && (unknown == 0 || cause != "cancelled")
        {
            notice = if let Some(i) = rejected {
                message!(
                    "第 {item} 项 · {reason} · {summary}",
                    item = i + 1,
                    reason = reason,
                    summary = notice
                )
            } else {
                message!("{reason} · {summary}", reason = reason, summary = notice)
            };
        }
        diagnostic::event(format_args!(
            "event=file_batch id={id} stage=finished phase={stage} reason={cause} saved={saved} failed={failed} unconfirmed={unknown} pending={pending} duration_ms={} rejected_item={:?}",
            started.elapsed().as_millis(),
            rejected.map(|i| i + 1)
        ));
        let tone = if retry.is_none() {
            StatusTone::Success
        } else {
            StatusTone::Warning
        };
        if let Some(row) = request.row {
            if retry.is_some() && cause != "cancelled" && !self.phone.sender.track.follows(id) {
                self.history_page.file_warning(row, mark, notice.clone());
            } else {
                self.history_page.mark_send(row, mark);
            }
        }
        self.phone
            .sender
            .task
            .finish(id, retry, (notice.clone(), tone));
        // Seal the card's rows now: callers may drop the batch right after this.
        self.publish_card();
        if matches!(self.phone.sender.task, Task::Finished { retry: None, .. }) {
            self.phone.sender.batch = None;
        }
        if !self.popup.visible() {
            self.notify(
                &notice,
                false,
                copiago_win::tray::NotificationKind::Standard,
            );
        }
    }
}
