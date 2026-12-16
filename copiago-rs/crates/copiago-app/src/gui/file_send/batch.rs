use super::*;

/// Keep the checked handle and its write/delete protection until this item's
/// transfer completes. A retry never opens siblings, including missing ones.
pub(super) fn prepare(
    request: &Request<HistoryRowId>,
    batch: &Batch,
    cancelled: impl Fn() -> bool,
) -> Prepared {
    let paths = &request.paths;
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
    if !request.verify_batch(batch.indices(), stamps) {
        batch.reject(batch.indices().start);
        return Err(PrepareError::Changed);
    }
    Ok(Payload::Batch(files))
}

impl FileSender {
    /// The selected filename stays in the panel, never in diagnostics or notifications.
    pub(super) fn batch_notice(&self, summary: &Message, retry: Option<Retry>) -> Message {
        if let Some(batch) = &self.batch
            && let Some(Retry::Item(i)) = retry
            && let Some((name, result)) = batch.results().nth(i)
        {
            let status = match result {
                ItemResult::Saved => return summary.clone(),
                ItemResult::Failed => message!("失败"),
                ItemResult::Pending => message!("未开始"),
                ItemResult::Unconfirmed => message!("保存未确认，重试可能产生副本"),
            };
            return message!(
                "{summary} · 第 {item} 项（{status}）{name}",
                summary = summary.clone(),
                item = i + 1,
                status = status,
                name = name
            );
        }
        summary.clone()
    }
}

impl Host<'_> {
    pub(in crate::gui) fn select_batch_item(&mut self, id: u64, forward: bool) {
        if let Some(batch) = &self.sender.batch
            && let Task::Finished {
                id: current,
                retry: Some((Retry::Item(index), _)),
                ..
            } = &mut self.sender.task
            && *current == id
            && let Some(i) = batch.next_retry(*index, forward)
        {
            *index = i;
        }
    }

    pub(in crate::gui) fn retry_batch_item(&mut self, id: u64, index: usize) {
        if self.settings.settings().file_shortcut
            && matches!(&self.sender.task, Task::Finished {retry: Some((Retry::Item(i), _)), ..} if *i == index)
            && let Some(request) = self.sender.task.retry(id)
            && let Some(batch) = self.sender.batch.as_ref().and_then(|b| b.retry(index))
        {
            diagnostic::event(format_args!(
                "event=file_batch id={id} stage=retry item={}",
                index + 1
            ));
            self.start_file(request, Some(batch), Some(id));
        }
    }

    pub(super) fn finish_batch(&mut self, id: u64, reason: Option<Message>, cause: &'static str) {
        let Task::Active {
            id: current,
            request,
            phase,
        } = &mut self.sender.task
        else {
            return;
        };
        if *current != id {
            return;
        }
        let Some(batch) = &self.sender.batch else {
            return;
        };
        // Wake the device before formatting results or writing diagnostics.
        if let Phase::Upload(task) = phase
            && let Some(stop) = task.cancel.take()
        {
            let _ = stop.send(());
        }
        batch.cancel();
        let (stage, started) = match phase {
            Phase::Preparing(job) => ("prepare", job.started),
            Phase::Upload(task) => ("upload", task.started),
            Phase::Inline(_) => unreachable!(),
        };
        let mut saved = 0;
        let mut failed = 0;
        let mut unknown = 0;
        let mut pending = 0;
        let paths = std::sync::Arc::make_mut(&mut request.paths);
        for (i, (_, result)) in batch.results().enumerate() {
            match result {
                ItemResult::Saved => {
                    saved += 1;
                    paths[i] = PathBuf::new();
                }
                ItemResult::Failed => failed += 1,
                ItemResult::Unconfirmed => unknown += 1,
                ItemResult::Pending => pending += 1,
            }
        }
        let retry = batch.retry_selection().map(Retry::Item);
        let mut notice = message!(
            "已保存 {saved} · 失败 {failed} · 未确认 {unknown} · 未开始 {pending}",
            saved = saved,
            failed = failed,
            unknown = unknown,
            pending = pending
        );
        // A batch can stop on a different item from the earliest retryable
        // failure. Only a rejected local source has a known failing index.
        if let Some(reason) = reason
            && retry.is_some()
        {
            let rejected = matches!(phase, Phase::Preparing(_))
                .then(|| batch.rejected_source())
                .flatten();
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
            "event=file_batch id={id} stage=finished phase={stage} reason={cause} saved={saved} failed={failed} unconfirmed={unknown} pending={pending} duration_ms={}",
            started.elapsed().as_millis()
        ));
        let tone = if retry.is_none() {
            self.sender.batch = None;
            StatusTone::Success
        } else {
            StatusTone::Warning
        };
        self.sender.task.finish(id, retry, (notice.clone(), tone));
        if matches!(self.sender.task, Task::Finished { retry: None, .. }) {
            self.sender.batch = None;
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
