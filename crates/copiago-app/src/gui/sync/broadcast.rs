//! One explicit history send has one result, even across several phone workers.
use super::*;
use copiago_ui::history::SendMark;

#[derive(Default)]
pub(in crate::gui) struct Broadcasts(HashMap<u64, Broadcast>);

struct Broadcast {
    row: HistoryRowId,
    kind: SyncKind,
    images: usize,
    waiting: Vec<i64>,
    sent: usize,
    failed: usize,
    first_error: Option<Message>,
}

impl Broadcasts {
    pub(super) fn busy(&self, row: HistoryRowId) -> bool {
        self.0.values().any(|send| send.row == row)
    }

    pub(super) fn begin(
        &mut self,
        row: HistoryRowId,
        kind: SyncKind,
        images: usize,
        targets: &[i64],
    ) -> u64 {
        let id = crate::gui::phones::next_task();
        self.0.insert(
            id,
            Broadcast {
                row,
                kind,
                images,
                waiting: targets.to_vec(),
                sent: 0,
                failed: 0,
                first_error: None,
            },
        );
        id
    }

    fn complete(&mut self, id: u64, phone: i64, error: Option<Message>) -> Option<Broadcast> {
        let send = self.0.get_mut(&id)?;
        let index = send.waiting.iter().position(|key| *key == phone)?;
        send.waiting.swap_remove(index);
        if let Some(error) = error {
            send.failed += 1;
            send.first_error.get_or_insert(error);
        } else {
            send.sent += 1;
        }
        if !send.waiting.is_empty() {
            return None;
        }
        self.0.remove(&id)
    }
}

impl Host<'_> {
    pub(super) fn recipient_result(&mut self, id: u64, phone: i64, error: Option<Message>) {
        let Some(send) = self.broadcasts.complete(id, phone, error) else {
            return;
        };
        let row = send.row;
        let failed = send.failed != 0;
        let notice = match (send.sent, send.first_error) {
            (0, Some(error)) => error,
            (sent, Some(_)) => message!(
                "已发送到 {sent} 台 iPhone，{failed} 台发送失败",
                sent = sent,
                failed = send.failed
            ),
            (sent, None) if sent > 1 => message!(
                "已发送{kind}到 {sent} 台 iPhone",
                kind = push_name(send.kind, send.images),
                sent = sent
            ),
            _ => message!(
                "已发送{kind}到 iPhone",
                kind = push_name(send.kind, send.images)
            ),
        };
        // A cleared row ID may already refer to a different revision.
        if self.history_page.send_mark_for(row) == Some(SendMark::Sending) {
            self.history_page.mark_send(
                row,
                if failed {
                    SendMark::Failed
                } else {
                    SendMark::Sent
                },
            );
            self.preview_send_feedback(Some(row), &notice);
        }
        if failed || !self.popup.visible() {
            self.notify(&notice, failed, NotificationKind::Standard);
        }
        self.set_status(
            notice,
            if failed {
                StatusTone::Warning
            } else {
                StatusTone::Success
            },
        );
    }

    pub(in crate::gui) fn interrupt_broadcasts(&mut self) {
        let pending: Vec<_> = self
            .phone
            .pushes
            .pending
            .iter()
            .filter_map(|(&id, push)| push.row.map(|_| id))
            .collect();
        for id in pending {
            self.phone.pushes.pending.remove(&id);
            self.recipient_result(
                id,
                self.phone.key,
                Some(message!("iPhone 未连接，无法发送")),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_every_recipient_and_ignores_duplicates_and_previous_attempts() {
        let mut sends = Broadcasts::default();
        let row = HistoryRowId {
            source: Source::Pc,
            id: 5,
        };
        for (a, b) in [(false, true), (true, false), (true, true), (false, false)] {
            let id = sends.begin(row, SyncKind::Image, 3, &[1, 2]);
            let err = |ok: bool| (!ok).then(|| message!("iPhone 未连接，无法发送"));
            assert!(sends.complete(id, 1, err(a)).is_none());
            assert!(sends.complete(id, 1, None).is_none());
            assert!(sends.complete(id, 3, None).is_none());
            assert!(sends.busy(row));
            let result = sends.complete(id, 2, err(b)).unwrap();
            assert_eq!(result.sent, usize::from(a) + usize::from(b));
            assert_eq!(result.failed, 2 - result.sent);
            assert_eq!(result.first_error.is_some(), !a || !b);
            assert!(!sends.busy(row));
            assert!(sends.complete(id, 2, None).is_none());
        }
    }
}
