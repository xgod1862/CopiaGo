//! A completed user-owned receipt is independent of clipboard arbitration.
use super::*;

impl Host<'_> {
    pub(super) fn prepare_saved(&mut self, id: u64, file: ReceivedFile) {
        let active = self.phone.offer.active.as_mut().expect("matched offer");
        let local = file.saved_file().cloned();
        if self.phone.settings.settings().receive_folder.as_deref() == file.path().parent() {
            self.last_saved = local.clone();
        }
        active.saved = Some(file);
        if !active.replaced
            && self
                .images
                .current_copy(active.copy.pending, self.clipboard.sequence_number())
            && let Some(local) = local
        {
            let key = self.phone.key;
            self.images.submit(
                Operation::File(key, id),
                move || PreparedFiles::saved(local).ok(),
                move |host, prepared, _| {
                    host.with_phone(key, |owner| owner.finish_saved(id, prepared))
                },
            );
        } else {
            self.finish_saved(id, None);
        }
    }

    pub(super) fn finish_saved(&mut self, id: u64, prepared: Option<PreparedFiles>) {
        let Some(active) = self.phone.offer.active.take_if(|offer| offer.id == id) else {
            return;
        };
        let file = active.saved.expect("completed receipt");
        let name = file
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&active.name);
        let copied = !active.replaced
            && self
                .images
                .current_copy(active.copy.pending, self.clipboard.sequence_number())
            && prepared.is_some_and(|files| {
                self.publish_files(files, active.copy.pending.sequence)
                    .is_ok()
            });
        let note =
            if !self.pause.control.current().paused() && active.copy.record(self.file_history()) {
                let note = history_note(
                    self.history
                        .for_phone(self.phone.key)
                        .add_received(name.to_owned(), &file),
                );
                if self.popup.visible() {
                    self.refresh_entries();
                }
                note
            } else {
                Message::new("")
            };
        let notice =
            if self.phone.settings.settings().receive_folder.as_deref() != file.path().parent() {
                message!(
                    "已保存到接收时的文件夹：{path}{note}",
                    path = file.path().display(),
                    note = note
                )
            } else if copied {
                message!(
                    "已保存「{name}」· 可直接粘贴{note}",
                    name = name,
                    note = note
                )
            } else {
                message!(
                    "已保存「{name}」，未写入剪贴板。可在设置 → 接收文件夹中查看{note}",
                    name = name,
                    note = note
                )
            };
        if !self.popup.visible() {
            self.notify(&notice, false, NotificationKind::Standard);
        }
        self.explain(notice);
        diagnostic::event(format_args!(
            "event=file_saved bytes={} id={id} clipboard={copied}",
            file.bytes()
        ));
        self.resume_auto_offer();
    }
}
