//! A selection owns one queue slot and one clipboard write. A clear can
//! revoke history without changing the clipboard or the relay decision.
use super::*;
use crate::clipboard::{local_images, normalized_images};
use copiago_core::{clip::ImageItem, files::local::PinnedPath, history::ImageGroup};
use copiago_ui::history::ImageGroupAction;
use copiago_win::clipboard::PreparedImages;
use std::path::PathBuf;

pub(super) fn group_error(error: ClipboardError) -> Message {
    match error {
        ClipboardError::ImageTooLarge => message!(
            "整组图片过大，未同步。请分批复制（最多 50 张，原图和转换后的 PNG 各合计不超过 64 MB），或改用「发送文件」"
        ),
        _ => message!("部分图片无法读取或转换，整组未同步。请检查原图，或改用「发送文件」"),
    }
}

fn prepare_history(items: &[ImageItem], local: Option<&[PinnedPath]>) -> io::Result<ImageGroup> {
    ImageGroup::prepare(items, local, |bytes| {
        history_preview(bytes, history::THUMBNAIL_WIDTH, history::THUMBNAIL_HEIGHT)
    })
}

impl Host<'_> {
    pub(super) fn queue_pc_group(
        &mut self,
        paths: Vec<PathBuf>,
        record: bool,
        observed_at: Instant,
        mut targets: CopyTargets,
    ) {
        let push = !targets.keys.is_empty()
            && self.images.group_revision() == targets.group_revision
            && self.clipboard_sync.auto_push_images();
        if !push && !record {
            return;
        }
        let sequence = self.clipboard.sequence_number();
        if sequence == 0 || self.clipboard_sync.local_copy_waiting(sequence) {
            return;
        }
        let revision = self.images.history_revision(Source::Pc);
        let epoch = self.pause.control.current();
        let op = if record {
            Operation::PcGroupHistory
        } else {
            Operation::ReadWindows
        };
        self.images.submit(
            op,
            move || {
                let result = local_images(&paths).map(|(items, pins)| {
                    let history = record.then(|| prepare_history(&items, Some(&pins)));
                    let outgoing = push.then(|| normalized_images(&items));
                    (history, outgoing)
                });
                (result, paths)
            },
            move |host, (result, paths), now| {
                let current = sequence == host.clipboard.sequence_number();
                host.retain_image_targets(&mut targets.keys, observed_at);
                let push = current
                    && !host.clipboard_sync.newer_copy(observed_at)
                    && !targets.keys.is_empty()
                    && push
                    && host.pause.control.current().accepts(epoch)
                    && host.images.group_revision() == targets.group_revision
                    && host.clipboard_sync.auto_push_images();
                let record = record
                    && host.images.history_revision(Source::Pc) == revision
                    && host.phone.settings.settings().pc_history;
                let (history, outgoing) = match result {
                    Ok(pair) => pair,
                    Err(error) => {
                        // Keep ordinary file delivery possible even when a
                        // selection exceeds the clipboard image budget.
                        if record {
                            host.record_files(&paths, now);
                        }
                        if push {
                            host.report_send(group_error(error));
                        }
                        return;
                    }
                };
                if record && let Some(history) = history {
                    match history.and_then(|group| {
                        host.history
                            .clone()
                            .observed_at(observed_at)
                            .add_image_group(group)
                    }) {
                        Ok(_) if host.popup.visible() => host.refresh_entries(),
                        Ok(_) => {}
                        Err(_) => host.record_files(&paths, now),
                    }
                }
                if push && let Some(result) = outgoing {
                    match result {
                        Ok(images) => host.broadcast_pc_images(Clip::Images(images), targets),
                        Err(error) => host.report_send(group_error(error)),
                    }
                }
            },
        );
    }

    pub(super) fn hold_group(
        &mut self,
        items: Vec<ImageItem>,
        observed_at: Instant,
        stale: bool,
        trace: ImageTrace,
    ) {
        let key = self.phone.key;
        let epoch = self.phone.history_epoch;
        self.images.submit(
            Operation::HeldHistory(key),
            move || prepare_history(&items, None),
            move |host, history, _| {
                host.with_phone(key, |owner| {
                    if owner.phone.history_epoch != epoch
                        || !owner.phone.settings.settings().history
                    {
                        return;
                    }
                    let note = owner.record_group(history, observed_at);
                    owner.finish_hold(SyncKind::Image, stale, note, trace);
                })
            },
        );
    }

    fn record_group(&self, prepared: io::Result<ImageGroup>, observed_at: Instant) -> Message {
        let saved = prepared.and_then(|group| {
            self.history
                .for_phone(self.phone.key)
                .observed_at(observed_at)
                .add_image_group(group)
        });
        if saved
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::FileTooLarge)
        {
            return message!(" · 单张图片超过 32 MB，整组未加入历史");
        }
        history_note(saved)
    }

    /// A manual tray copy has no observation timestamp and must never
    /// re-record a held group or forward it a second time.
    pub(super) fn queue_phone_group(
        &mut self,
        items: Vec<ImageItem>,
        pending: PendingCopy,
        observed_at: Option<Instant>,
        mut trace: ImageTrace,
    ) {
        let key = self.phone.key;
        let history_epoch = self.phone.history_epoch;
        let record = observed_at.is_some() && self.phone.settings.settings().history;
        let revision = self.images.history_revision(Source::Phone);
        let pull_revision = self.images.pull_revision();
        let relay_revision = self.images.relay_revision();
        let op = if observed_at.is_some() {
            Operation::Phone(key)
        } else {
            self.images
                .cancel_matching(|op| matches!(op, Operation::Phone(_)));
            Operation::UseLatest(key)
        };
        let mut targets = if observed_at.is_some() && self.clipboard_sync.share_image_write() {
            self.online_keys()
        } else {
            Vec::new()
        };
        targets.retain(|other| *other != key);
        let relay = !targets.is_empty();
        let count = items.len();
        trace.queued();
        self.images.submit(
            op,
            move || {
                let start = Instant::now();
                let prepared = normalized_images(&items).map(|pngs| {
                    let staged = PreparedImages::new(&pngs);
                    let outgoing = relay.then_some(Clip::Images(pngs));
                    (staged, outgoing)
                });
                let history = record.then(|| prepare_history(&items, None));
                (prepared, history, start.elapsed())
            },
            move |host, (prepared, history, elapsed), _| {
                trace.prepared(elapsed);
                let current = host
                    .images
                    .current_copy(pending, host.clipboard.sequence_number())
                    && observed_at.is_none_or(|at| host.clipboard_sync.is_latest(at));
                let staged = match prepared {
                    Ok((staged, outgoing)) => {
                        if current
                            && let Some(clip) = outgoing
                            && relay_revision == host.images.relay_revision()
                            && host.clipboard_sync.may_relay(SyncKind::Image)
                        {
                            if let Some(at) = observed_at {
                                host.retain_image_targets(&mut targets, at);
                            }
                            host.broadcast_to(clip, SyncKind::Image, None, Some(key), targets);
                        }
                        staged
                    }
                    Err(error) => Err(error),
                };
                let mut note = Message::new("");
                if let (Some(history), Some(at)) = (history, observed_at)
                    && host.images.history_revision(Source::Phone) == revision
                {
                    host.with_phone(key, |owner| {
                        if owner.phone.history_epoch == history_epoch
                            && owner.phone.settings.settings().history
                        {
                            note = owner.record_group(history, at);
                            if owner.popup.visible() {
                                owner.refresh_entries();
                            }
                        }
                    });
                }
                if !current
                    || (observed_at.is_some() && pull_revision != host.images.pull_revision())
                {
                    return;
                }
                let start = Instant::now();
                let result =
                    staged.and_then(|group| host.clipboard.publish_images(group, pending.sequence));
                trace.published(start.elapsed());
                diagnostic::event(format_args!(
                    "event=image_batch_published count={count} ok={}{trace}",
                    matches!(result, Ok(true))
                ));
                match result {
                    Ok(true) => {
                        host.clipboard_sync
                            .mark_written(host.clipboard.sequence_number());
                        diagnostic::health::synced();
                        let notice = message!(
                            "已同步 {count} 张图片 · 可在文件夹中粘贴{note}",
                            count = count,
                            note = note
                        );
                        if !host.popup.visible() {
                            host.notify(&notice, false, NotificationKind::Standard);
                        }
                        host.set_status(notice, StatusTone::Success);
                    }
                    Ok(false) => {}
                    Err(ClipboardError::Win32(_)) => host.report_send(message!(
                        "整组图片未能放入剪贴板。请检查磁盘空间和剪贴板占用后重试"
                    )),
                    Err(error) => host.report_send(group_error(error)),
                }
            },
        );
    }
}

enum GroupUse {
    Copy(PreparedImages),
    Send(Clip),
    Originals(crate::file_task::Request<HistoryRowId>),
}

fn restore_group(
    history: &history::History,
    ids: &[i64],
    action: ImageGroupAction,
    origin: Option<crate::file_task::HistoryOrigin<HistoryRowId>>,
) -> Result<GroupUse, ClipboardError> {
    let mut items = Vec::with_capacity(ids.len());
    let mut pins = Vec::with_capacity(ids.len());
    let mut remaining = copiago_core::clip::MAX_IMAGE_BATCH_BYTES;
    for &id in ids {
        let bytes = match (history.get(id)?, action) {
            (Some(StoredClip::Image(bytes)), ImageGroupAction::Copy) => bytes,
            (Some(StoredClip::Saved(file)), ImageGroupAction::Send) => {
                crate::clipboard::read_local_image(&file.pin()?, remaining)?
            }
            (Some(StoredClip::Saved(file)), ImageGroupAction::Originals) => {
                pins.push(file.pin()?);
                continue;
            }
            _ => return Err(ClipboardError::InvalidImage),
        };
        remaining = remaining
            .checked_sub(bytes.len())
            .ok_or(ClipboardError::ImageTooLarge)?;
        items.push(ImageItem {
            bytes,
            uti: String::new(),
        });
    }
    match action {
        ImageGroupAction::Copy => Ok(GroupUse::Copy(PreparedImages::new(&normalized_images(
            &items,
        )?)?)),
        ImageGroupAction::Send => Ok(GroupUse::Send(Clip::Images(normalized_images(&items)?))),
        ImageGroupAction::Originals => Ok(GroupUse::Originals(
            crate::gui::file_send::pinned_files(pins, origin.ok_or(ClipboardError::InvalidImage)?)?,
        )),
    }
}

impl Host<'_> {
    pub(in crate::gui) fn use_image_group(&mut self, row: HistoryRowId, action: ImageGroupAction) {
        let Some(group) = self.history_page.entry(row).map(|entry| entry.image_group) else {
            return;
        };
        let ids = self.history_page.image_group(row);
        if group == 0 || ids.is_empty() || self.broadcasts.busy(row) {
            return;
        }
        let mut targets = self.online_keys();
        let photos = self.history_photo_targets();
        let file_targets = (action == ImageGroupAction::Originals).then(|| self.file_targets());
        let (op, pending) = if action == ImageGroupAction::Copy {
            let pending = self
                .images
                .begin_manual_copy(&mut self.clipboard_sync, self.clipboard.sequence_number());
            (Operation::CopyHistory, Some(pending))
        } else {
            if targets.is_empty() && action != ImageGroupAction::Originals {
                self.report_send(message!("iPhone 未连接，无法发送"));
                return;
            }
            self.images.cancel(Operation::SelectFiles);
            self.images.cancel(Operation::SendHistory);
            let op = if action == ImageGroupAction::Originals {
                Operation::SelectFiles
            } else {
                Operation::SendHistory
            };
            (op, None)
        };
        let history = self.history.clone();
        let origin = if action == ImageGroupAction::Originals {
            self.file_origin(ids.iter().map(|&id| HistoryRowId { id, ..row }))
        } else {
            None
        };
        let requested = Instant::now();
        let sequence = self.clipboard.sequence_number();
        self.images.submit(
            op,
            move || (restore_group(&history, &ids, action, origin), ids),
            move |host, (result, ids), now| {
                // Clear, deletion and SQLite row-ID reuse all invalidate the
                // original selection. Never resurrect a removed sibling.
                if host
                    .history_page
                    .entry(row)
                    .is_none_or(|entry| entry.image_group != group)
                    || host.history_page.image_group(row) != ids
                {
                    if action == ImageGroupAction::Originals {
                        host.report_send(message!("历史记录已变化，请重新选择文件"));
                    }
                    return;
                }
                match result {
                    Ok(GroupUse::Copy(images)) => {
                        let Some(copy) = pending else {
                            return;
                        };
                        if !host
                            .images
                            .current_copy(copy, host.clipboard.sequence_number())
                        {
                            return;
                        }
                        let copied = host
                            .clipboard
                            .publish_images(images, copy.sequence)
                            .unwrap_or(false);
                        if copied {
                            host.clipboard_sync
                                .mark_written(host.clipboard.sequence_number());
                        }
                        host.finish_history_copy(row, copied, false, now);
                    }
                    Ok(GroupUse::Send(clip)) => {
                        host.retain_image_targets(&mut targets, requested);
                        if targets.is_empty()
                            || superseded(sequence, host.clipboard.sequence_number())
                            || host.clipboard_sync.newer_copy(requested)
                        {
                            host.report_send(message!("已有更新的复制内容，整组图片未发送"));
                            return;
                        }
                        host.send_history_clip(row, Ok(clip), targets, &photos);
                    }
                    Ok(GroupUse::Originals(request)) => {
                        if targets.is_empty()
                            || file_targets.is_none_or(|original| original != host.file_targets())
                        {
                            host.confirm_local_request(request);
                        } else if let [key] = targets.as_slice() {
                            host.with_phone(*key, |owner| owner.send_request(request));
                        } else {
                            let title = message!("{count} 个原文件", count = ids.len())
                                .render(host.phone.settings.language())
                                .into_owned();
                            host.history_page.pick_recipients(title, targets);
                            host.pending_send =
                                Some(crate::gui::phones::PendingSend::Local(request));
                        }
                    }
                    Err(error) => host.report_send(group_error(error)),
                }
            },
        );
    }
}
