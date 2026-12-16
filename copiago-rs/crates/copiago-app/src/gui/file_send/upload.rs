use super::*;

impl FileSender {
    pub(in crate::gui) fn update_upload(&mut self, id: u64, progress: UploadProgress) {
        if let Some(task) = self.upload.as_mut().filter(|t| t.id == id) {
            task.progress = Some(progress);
        }
    }

    pub(in crate::gui) fn upload_status(&self) -> Option<(u64, Message, Option<f32>)> {
        if let Some(job) = &self.job
            && let Some((done, total)) = job.packing
        {
            return Some((
                job.id,
                message!(
                    "正在打包 ZIP · {done} / {total}",
                    done = human_size(done),
                    total = human_size(total)
                ),
                Some(done as f32 / total as f32),
            ));
        }
        let task = self.upload.as_ref()?;
        let Some(progress) = task.progress else {
            return Some((
                task.id,
                message!("等待 iPhone 下载。请解锁手机，如提示连接，请点「允许」"),
                None,
            ));
        };
        // An empty body reports zero bytes while the response header awaits its ACK.
        if task.size == 0 {
            return Some((task.id, message!("正在发送到 iPhone…"), None));
        }
        let n = progress.acknowledged.min(task.size);
        let percent = (u128::from(n) * 100 / u128::from(task.size)) as u8;
        let detail = message!(
            "发送中 {percent}% · {sent} / {total} · {speed}/秒",
            percent = percent,
            sent = human_size(n),
            total = human_size(task.size),
            speed = human_size(progress.bytes_per_second)
        );
        Some((task.id, detail, Some(n as f32 / task.size as f32)))
    }
}

impl Host<'_> {
    pub(in crate::gui) fn cancel_upload(&mut self, id: u64) {
        if self.sender.upload.as_ref().is_some_and(|t| t.id == id)
            || self.sender.job.as_ref().is_some_and(|j| j.id == id)
        {
            self.sender.cancel("user");
            self.history_page.cancel_sending();
            self.set_status(message!("已取消发送"), StatusTone::Muted);
        }
    }

    pub(in crate::gui) fn upload_finished(&mut self, id: u64, result: Result<(), UploadError>) {
        let Some(task) = self.sender.upload.take_if(|t| t.id == id) else {
            return;
        };
        let row = task.row;
        diagnostic::event(format_args!(
            "event=file_upload id={id} stage=finished result={result:?} bundle={} queue_to_result_ms={} total={} acknowledged={} save=unconfirmed",
            task.bundle,
            task.started.elapsed().as_millis(),
            task.size,
            task.progress.map_or(0, |p| p.acknowledged)
        ));
        match result {
            Ok(()) => {
                self.history_page.sent(row);
                self.history_page.show_file_hint(
                    row,
                    if task.bundle {
                        FileHint::BundleSent
                    } else {
                        FileHint::Sent
                    },
                );
                let notice = if task.bundle {
                    message!(
                        "已发送 ZIP，请在 iPhone「文件」→ 我的 iPhone → 下载 → CopiaGo 中轻点解压"
                    )
                } else {
                    message!("电脑已发送，请在 iPhone「文件」→ 我的 iPhone → 下载 → CopiaGo 中确认")
                };
                if !self.popup.visible() {
                    self.notify(
                        &notice,
                        false,
                        copiago_win::tray::NotificationKind::Standard,
                    );
                }
                self.set_status(
                    if task.bundle {
                        message!("已发送 ZIP，请在 iPhone 上轻点解压")
                    } else {
                        message!("电脑已发送，请在 iPhone 上确认保存")
                    },
                    StatusTone::Success,
                );
            }
            Err(error) => {
                self.history_page.send_failed(row);
                if matches!(
                    error,
                    UploadError::Shortcut | UploadError::AuthorizationTimeout
                ) {
                    self.history_page.show_file_hint(row, FileHint::Help);
                }
                self.report_send(match error {
                    UploadError::Shortcut => {
                        message!("无法启动「CopiaGo传文件」，请在 CopiaGo 设置中重新添加快捷指令")
                    }
                    UploadError::AuthorizationTimeout => {
                        message!("未收到下载请求。请解锁 iPhone，确认已添加快捷指令后重发")
                    }
                    UploadError::ShortcutVersion | UploadError::InvalidRequest => {
                        message!("下载请求无效，请重新发送文件")
                    }
                    UploadError::Disconnected => {
                        message!("文件发送中断，请在 iPhone 连接后重新发送")
                    }
                    UploadError::Stalled => message!("文件发送超时，请检查连接后重新发送"),
                    UploadError::Busy => message!("文件正在发送，请稍候"),
                    UploadError::Read => message!("无法读取文件，请在电脑上重新复制"),
                    UploadError::Cancelled => message!("已取消发送"),
                });
            }
        }
    }
}
