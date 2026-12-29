use super::*;
use copiago_ui::{history::SendMark, stream::batch::RowState};

impl FileSender {
    pub(in crate::gui) fn update_upload(&mut self, id: u64, progress: UploadProgress) {
        if let Task::Active {
            id: active,
            phase: Phase::Upload(task),
            ..
        } = &mut self.task
            && *active == id
        {
            task.progress = Some(progress);
        }
    }

    pub(in crate::gui) fn delivery_possible(&self) -> bool {
        matches!(&self.task, Task::Active { phase: Phase::Upload(task), .. } if task.receipt.as_ref().is_some_and(SaveReceipt::may_have_arrived))
    }

    pub(in crate::gui) fn awaiting_receipt(&self) -> bool {
        let Task::Active {
            phase: Phase::Upload(task),
            ..
        } = &self.task
        else {
            return false;
        };
        // While more files are queued the same action cancels those files too.
        if let Some(batch) = &self.batch {
            return batch
                .current()
                .is_some_and(|(index, _, sent)| sent && index + 1 == batch.indices().end);
        }
        task.receipt
            .as_ref()
            .is_some_and(|r| r.requested() && r.sent())
    }

    pub(in crate::gui) fn upload_status(&self) -> Option<(Option<u64>, Message, Option<f32>)> {
        let (cancel, detail, percent) = self.progress()?;
        let detail = if self.show_busy {
            message!("文件正在发送，请稍候 · {progress}", progress = detail)
        } else {
            detail
        };
        Some((cancel, detail, percent))
    }

    fn progress(&self) -> Option<(Option<u64>, Message, Option<f32>)> {
        let Task::Active { id, phase, .. } = &self.task else {
            return None;
        };
        let task = match phase {
            Phase::Inline(inline) => {
                return Some((
                    inline.write.queued().then_some(*id),
                    message!("正在发送到 iPhone…"),
                    None,
                ));
            }
            Phase::Preparing(job) => {
                let Some((done, total)) = job.packing.filter(|&(_, total)| total > 0) else {
                    return Some((Some(*id), message!("正在准备文件…"), None));
                };
                return Some((
                    Some(*id),
                    message!(
                        "正在打包 ZIP · {done} / {total}",
                        done = human_size(done),
                        total = human_size(total)
                    ),
                    Some(done as f32 / total as f32),
                ));
            }
            Phase::Upload(task) => task,
        };
        if let Some(batch) = &self.batch {
            let total = batch.results().len();
            let Some((i, size, sent)) = batch.current() else {
                // Between items keep the previous result visible instead of
                // flashing the initial permission prompt after every receipt.
                if let Some(i) = task.progress.and_then(|p| p.item)
                    && let Some((_, result)) = batch.results().nth(i)
                {
                    let status = match result {
                        ItemResult::Saved => message!("已保存到 iPhone"),
                        ItemResult::SaveFailed => message!("保存失败"),
                        ItemResult::Failed => message!("发送失败"),
                        _ => message!("正在处理…"),
                    };
                    return Some((
                        Some(*id),
                        message!(
                            "第 {item}/{total} 项 · {status}",
                            item = i + 1,
                            total = total,
                            status = status
                        ),
                        None,
                    ));
                }
                return Some((
                    Some(*id),
                    message!("等待 iPhone 下载。请解锁手机，如提示连接，请点「允许」"),
                    None,
                ));
            };
            let (status, fraction) = if sent {
                (message!("已发送，等待 iPhone 确认保存"), None)
            } else {
                upload_detail(
                    size,
                    task.progress
                        .filter(|p| p.item == Some(i))
                        .unwrap_or(UploadProgress {
                            item: None,
                            acknowledged: 0,
                            bytes_per_second: 0,
                        }),
                )
            };
            return Some((
                Some(*id),
                message!(
                    "第 {item}/{total} 项 · {status}",
                    item = i + 1,
                    total = total,
                    status = status
                ),
                fraction,
            ));
        }
        if let Some(receipt) = &task.receipt
            && receipt.sent()
        {
            if !receipt.requested() {
                return Some((None, message!("已发送，保存未确认"), None));
            }
            return Some((
                Some(*id),
                if receipt.is_probe() {
                    message!("已发送，等待快捷指令回调")
                } else {
                    message!("已发送，等待 iPhone 确认保存")
                },
                None,
            ));
        }
        let Some(progress) = task.progress else {
            return Some((
                Some(*id),
                message!("等待 iPhone 下载。请解锁手机，如提示连接，请点「允许」"),
                None,
            ));
        };
        let (detail, fraction) = upload_detail(task.size, progress);
        Some((Some(*id), detail, fraction))
    }
}

fn upload_detail(size: u64, progress: UploadProgress) -> (Message, Option<f32>) {
    if size == 0 {
        return (message!("正在发送到 iPhone…"), None);
    }
    let n = progress.acknowledged.min(size);
    let percent = (u128::from(n) * 100 / u128::from(size)) as u8;
    let detail = message!(
        "发送中 {percent}% · {sent} / {total} · {speed}/秒",
        percent = percent,
        sent = human_size(n),
        total = human_size(size),
        speed = human_size(progress.bytes_per_second)
    );
    (detail, Some(n as f32 / size as f32))
}

impl Host<'_> {
    /// Changing settings or forgetting the phone cannot undo a delivered file.
    pub(in crate::gui) fn stop_receipt_wait(&mut self) -> bool {
        if let Task::Active { id, .. } = self.phone.sender.task
            && self.phone.sender.batch.is_some()
        {
            self.finish_batch(id, None, "target_or_mode_changed");
            self.phone.sender.batch = None;
        } else if let Task::Active {
            id,
            phase: Phase::Upload(task),
            ..
        } = &self.phone.sender.task
            && let Some(receipt) = &task.receipt
            && !receipt.prevent_final_write()
        {
            self.cancel_upload(*id);
        } else {
            return false;
        }
        // A failed save can become visible during cancellation. Neither a
        // single nor a batch retry may outlive a target or protocol change.
        if let Task::Finished { retry, .. } = &mut self.phone.sender.task {
            *retry = None;
        }
        true
    }

    pub(in crate::gui) fn cancel_upload(&mut self, id: u64) {
        if self.phone.sender.batch.is_some() {
            self.finish_batch(id, Some(message!("已取消发送")), "cancelled");
            return;
        }
        if let Task::Active {
            id: active,
            phase: Phase::Upload(task),
            ..
        } = &self.phone.sender.task
            && *active == id
            && let Some(receipt) = &task.receipt
            && !receipt.prevent_final_write()
        {
            receipt.cancel();
            self.upload_finished(id, Err(UploadError::Cancelled));
            return;
        }
        if matches!(self.phone.sender.task, Task::Active { id: active, .. } if active == id) {
            if !self.phone.sender.cancel_before_write() {
                diagnostic::event(format_args!(
                    "event=file_push id={id} stage=cancel result=already_writing"
                ));
                return;
            }
            if let Some(row) = self.phone.sender.cancel("user") {
                self.history_page.cancel_send(row);
            }
            self.set_status(message!("已取消发送"), StatusTone::Muted);
        }
    }

    pub(in crate::gui) fn upload_finished(&mut self, id: u64, result: Result<(), UploadError>) {
        let Task::Active {
            id: active,
            phase: Phase::Upload(task),
            request,
        } = &self.phone.sender.task
        else {
            return;
        };
        if *active != id {
            return;
        }
        if let Some(revision) = task
            .receipt
            .as_ref()
            .and_then(SaveReceipt::observed_revision)
        {
            self.phone.settings.observe_shortcut(revision);
        }
        // Only offer an installation link that can actually add Photos.
        let photo_upgrade = result == Err(UploadError::PhotosUnavailable)
            && self
                .updater
                .shortcut
                .offer()
                .is_some_and(|(available, _)| available >= [1, 2, 0]);
        if result == Err(UploadError::ShortcutVersion) || photo_upgrade {
            self.phone.sender.track.recover(
                id,
                request,
                self.phone.sender.batch.as_ref(),
                &self.history_page,
                true,
            );
        }
        if self.phone.sender.batch.is_some() {
            let reason = if photo_upgrade {
                Some(message!(
                    "未发送。请扫码更新「CopiaGo传文件」以存入相册，或点「改发文件」。"
                ))
            } else {
                result.err().map(upload_error)
            };
            let cause = match result {
                Ok(()) => "finished",
                Err(UploadError::Disconnected) => "disconnected",
                Err(UploadError::Cancelled) => "cancelled",
                Err(UploadError::AuthorizationTimeout) => "no_request",
                Err(UploadError::DownloadTimeout) => "no_download",
                Err(UploadError::ShortcutVersion) => "protocol",
                Err(_) => "failed",
            };
            self.finish_batch(id, reason, cause);
            return;
        }
        // The worker may be dropped during receipt I/O, even before its last
        // queued progress report arrives. The task's ACK boundary survives.
        if result.is_err()
            && let Some(receipt) = &task.receipt
        {
            // A connection event can race the worker's final write. Close that
            // boundary before deciding it is safe to offer a retry.
            receipt.cancel();
        }
        let possible = self.phone.sender.delivery_possible();
        let save = task.receipt.as_ref().and_then(SaveReceipt::result);
        let uncertain = possible && save.is_none() && result.is_err();
        let label = match save {
            Some(SaveResult::Saved) => "saved",
            Some(SaveResult::Failed) => "failed",
            _ => "unconfirmed",
        };
        diagnostic::event(format_args!(
            "event=file_upload id={id} stage=finished transport_result={result:?} bundle={} queue_to_result_ms={} total={} acknowledged={} delivery_uncertain={uncertain} save={label}",
            task.bundle,
            task.started.elapsed().as_millis(),
            task.size,
            if save.is_some() {
                task.size
            } else {
                task.progress.map_or(0, |p| p.acknowledged)
            }
        ));
        if uncertain {
            let row = request.row;
            let notice = unconfirmed(false);
            self.phone.sender.track.outcome = Some(RowState::Unconfirmed);
            self.phone
                .sender
                .task
                .finish(id, None, (notice.clone(), StatusTone::Warning));
            if let Some(row) = row {
                self.history_page
                    .file_warning(row, SendMark::DeliveryUnconfirmed, notice.clone());
            }
            if !self.popup.visible() {
                self.notify(
                    &notice,
                    false,
                    copiago_win::tray::NotificationKind::Standard,
                );
            }
            return;
        }
        if let Some(save) = save
            && task.receipt.as_ref().is_some_and(SaveReceipt::requested)
        {
            let (mark, notice, tone) = match save {
                SaveResult::Saved => (
                    SendMark::Saved,
                    if request.save_photos {
                        message!("已存入相册")
                    } else if task.bundle {
                        message!("ZIP 已保存，请在 iPhone 上轻点解压")
                    } else {
                        message!("已保存到 iPhone")
                    },
                    StatusTone::Success,
                ),
                SaveResult::Failed => (SendMark::SaveFailed, save_failed(), StatusTone::Warning),
                SaveResult::Unconfirmed => (
                    SendMark::SaveUnconfirmed,
                    unconfirmed(true),
                    StatusTone::Warning,
                ),
            };
            let row = request.row;
            let retry = (save == SaveResult::Failed).then_some(Retry::Same);
            let bundle = task.bundle;
            self.phone.sender.track.received(save, bundle);
            self.phone
                .sender
                .task
                .finish(id, retry, (notice.clone(), tone));
            if let Some(row) = row {
                if tone == StatusTone::Warning {
                    self.history_page.file_warning(row, mark, notice.clone());
                } else {
                    self.history_page.mark_send(row, mark);
                    if bundle {
                        self.explain(notice.clone());
                    }
                }
            }
            if !self.popup.visible() {
                self.notify(
                    &notice,
                    false,
                    copiago_win::tray::NotificationKind::Standard,
                );
            }
            return;
        }
        // A stale cancellation or disconnect event cannot undo a fully ACKed download.
        let result = if save.is_some() { Ok(()) } else { result };
        match result {
            Ok(()) => {
                let hint = if task.bundle {
                    FileHint::BundleSent
                } else {
                    FileHint::Sent
                };
                // Legacy GET has transport ACKs but no save receipt by design.
                let notice = if task.bundle {
                    message!(
                        "已发送，保存未确认。请到「我的 iPhone → 下载 → CopiaGo」轻点 ZIP 解压，找不到 ZIP 再重试。"
                    )
                } else {
                    unconfirmed(true)
                };
                self.phone.sender.track.outcome = Some(RowState::SaveUnconfirmed);
                self.complete_file(id, hint, notice, false);
            }
            Err(error) => {
                let notice = upload_error(error);
                let retry = (!matches!(error, UploadError::Cancelled | UploadError::Read))
                    .then_some(Retry::Same);
                self.fail_file(id, notice, retry);
            }
        }
    }
}

pub(super) fn unconfirmed(sent: bool) -> Message {
    let status = if sent {
        message!("已发送，保存未确认")
    } else {
        message!("发送结果未确认")
    };
    message!(
        "{a} · {b}",
        a = status,
        b = copiago_ui::stream::batch::check_before_retry()
    )
}

pub(super) fn save_failed() -> Message {
    message!(
        "iPhone 保存失败。请检查「照片」或「我的 iPhone → 下载 → CopiaGo」及对应的授权，再重试失败项。"
    )
}

pub(super) fn upload_error(error: UploadError) -> Message {
    match error {
        UploadError::PhotosUnavailable => message!(
            "未发送。存入相册需「CopiaGo传文件」1.2.0 或以上，当前未查到可用更新。可点「改发文件」。"
        ),
        UploadError::ShortcutVersion => {
            message!(
                "逐项保存并确认结果需要新版「CopiaGo传文件」。请扫码更新，或选择「使用旧版」。"
            )
        }
        UploadError::Shortcut => {
            message!("未能确认快捷指令启动。请解锁 iPhone，检查指令名称、报错和授权提示。")
        }
        UploadError::AuthorizationTimeout => {
            message!(
                "未收到快捷指令的有效请求。请解锁 iPhone，查看报错和授权提示。找不到文件夹时，在「文件 → 我的 iPhone」新建「下载」。重选步骤见设备设置的「目录与授权帮助」。"
            )
        }
        UploadError::DownloadTimeout => {
            message!("已发送清单，未收到本项的下载请求。请在 iPhone 上查看快捷指令报错和授权提示。")
        }
        UploadError::InvalidRequest => message!("下载请求无效，请重新发送文件"),
        UploadError::Disconnected => {
            message!("传输中断。请检查无线连接或数据线，重新连接后重试未发送项。")
        }
        UploadError::Stalled => message!("传输超时。请检查无线连接或数据线，再重试未发送项。"),
        UploadError::Busy => message!("文件正在发送，请稍候"),
        UploadError::Read => message!("无法读取文件，请重新选择文件"),
        UploadError::Cancelled => message!("已取消发送"),
    }
}

#[test]
fn empty_upload_shows_only_a_stage_until_the_result() {
    let progress = UploadProgress {
        item: None,
        acknowledged: 0,
        bytes_per_second: 0,
    };
    assert_eq!(
        upload_detail(0, progress),
        (message!("正在发送到 iPhone…"), None)
    );
    let half = UploadProgress {
        item: None,
        acknowledged: 1,
        ..progress
    };
    assert_eq!(upload_detail(2, half).1, Some(0.5));
}
