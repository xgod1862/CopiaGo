//! The file card: one card per send, whether it holds one file or many.
//!
//! Every file has its own row with progress, result and action, all visible
//! at once. The application maps device results onto [`RowState`]; this
//! module only decides wording and which actions are offered. "Saved" is
//! shown only for a row whose save receipt arrived.

use copiago_core::i18n::{Message, message};

use super::text::human_size;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowState {
    /// Not reached yet in an active send.
    Queued,
    /// Opening and checking the source file.
    Preparing,
    Sending {
        acknowledged: u64,
        bytes_per_second: u64,
    },
    /// Every byte arrived; waiting for the save receipt.
    Waiting,
    Saved,
    /// Handed to the iPhone by a mode without save receipts, such as a
    /// clipboard paste. Never shown as saved.
    Delivered,
    Failed,
    /// The shortcut explicitly reported that saving failed.
    SaveFailed,
    /// The final write or launch may have succeeded, but delivery is uncertain.
    Unconfirmed,
    /// All bytes were acknowledged, but not the save.
    SaveUnconfirmed,
    /// The send ended before this file started.
    NotStarted,
    /// The source was refused before sending. Retrying it unchanged would fail
    /// again, so the user picks the file again instead.
    Rejected,
}

impl RowState {
    /// Still in progress: queued, preparing, sending or waiting for a receipt.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Preparing | Self::Sending { .. } | Self::Waiting
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// A session-only reference, independent of retry state and delivery name.
    #[cfg(windows)]
    pub local_file: Option<copiago_core::files::local::LocalFile>,
    pub name: String,
    /// The destination for this item, independent of its extension or translated name.
    pub photos: bool,
    pub size: u64,
    pub state: RowState,
    /// Why this row failed or was rejected, when the application knows.
    pub reason: Option<Message>,
}

/// The action a row offers in its status slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowAction {
    Retry,
    /// The original was delivered, but iOS may not offer Paste for this file type.
    RetryZip,
    /// Retry a row whose save is unconfirmed. It may create a duplicate.
    RetryAnyway,
    Reselect,
}

impl RowAction {
    pub fn label(self) -> Message {
        match self {
            Self::Retry => message!("重试"),
            Self::RetryZip => message!("改发 ZIP"),
            Self::RetryAnyway => message!("仍要重试"),
            Self::Reselect => message!("重新选择"),
        }
    }
}

/// What the fixed-width slot at the end of a row shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Slot {
    Text(Message),
    Saved,
    Percent(u8),
    /// A spinner with a short caption.
    Busy(Message),
    Action(RowAction),
}

/// The action offered in the card header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CardAction {
    Cancel,
    /// Everything was sent; only the receipt is outstanding.
    StopWaiting,
    /// Only offered when this task's manifest request failed the protocol check.
    UpdateShortcut,
}

impl CardAction {
    pub fn label(self) -> Message {
        match self {
            Self::Cancel => message!("取消发送"),
            Self::StopWaiting => message!("停止等待"),
            Self::UpdateShortcut => message!("扫码更新"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    /// Stream identity. A retry keeps the card of the send it repeats.
    pub id: u64,
    /// The send task that row and card actions address.
    pub task: u64,
    pub rows: Vec<Row>,
    /// Instructions under the header, such as waiting for permission or pasting.
    pub note: Option<Message>,
    /// Rows can be retried one by one. Otherwise the whole send is retried.
    pub per_item: bool,
    /// The original single file can still be repacked within the clipboard limit.
    pub retry_zip: bool,
    pub update_shortcut: bool,
    /// A recovery card for a history send must not outlive the original files.
    #[cfg(windows)]
    pub origin: Option<(crate::history::HistoryRowId, u64)>,
    pub finished: bool,
    /// The user cancelled this send.
    pub cancelled: bool,
    /// Row actions need a connected iPhone and no other send in progress.
    pub can_act: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Counts {
    pub saved: usize,
    pub failed: usize,
    pub unconfirmed: usize,
    pub not_started: usize,
}

impl Card {
    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for row in &self.rows {
            match row.state {
                RowState::Saved => counts.saved += 1,
                RowState::Failed | RowState::SaveFailed | RowState::Rejected => counts.failed += 1,
                RowState::Unconfirmed | RowState::SaveUnconfirmed => counts.unconfirmed += 1,
                RowState::NotStarted => counts.not_started += 1,
                _ => {}
            }
        }
        counts
    }

    /// Prefer the live transfer, then the first row being prepared or queued.
    pub(crate) fn current(&self) -> Option<usize> {
        self.rows
            .iter()
            .rposition(|row| matches!(row.state, RowState::Sending { .. } | RowState::Waiting))
            .or_else(|| {
                self.rows
                    .iter()
                    .position(|row| row.state == RowState::Preparing)
            })
            .or_else(|| self.rows.iter().position(|row| row.state.is_active()))
    }

    pub fn header(&self) -> Message {
        let total = self.rows.len();
        if !self.finished {
            if total > 1 {
                let item = self.current().map_or(total, |i| i + 1);
                return message!(
                    "逐个存到 iPhone · 第 {item} / {total} 个",
                    item = item,
                    total = total
                );
            }
            return match self.rows.first().map(|row| row.state) {
                Some(RowState::Waiting) => message!("已发送，等待 iPhone 确认保存"),
                Some(RowState::Sending { .. }) => message!("正在存到 iPhone"),
                _ => message!("正在准备文件…"),
            };
        }
        let counts = self.counts();
        if self.rows.iter().all(|row| row.state == RowState::Delivered) {
            message!("已发送到 iPhone")
        } else if counts.saved == total {
            if total == 1 && self.rows[0].photos {
                message!("已存入相册")
            } else if total == 1 {
                message!("已保存到 iPhone")
            } else {
                message!("全部已保存 · {count} 个", count = total)
            }
        } else if self.cancelled && counts.saved == 0 && counts.unconfirmed == 0 {
            message!("已取消发送")
        } else if counts.saved > 0 {
            message!("部分已保存，请核对后重试")
        } else if self
            .rows
            .iter()
            .all(|r| r.state == RowState::SaveUnconfirmed)
        {
            message!("已发送，保存未确认")
        } else if counts.unconfirmed > 0 {
            message!("发送结果未确认")
        } else if self.rows.iter().any(|r| r.state == RowState::SaveFailed) {
            message!("保存失败")
        } else {
            message!("发送失败")
        }
    }

    /// A single Photos item can be retried just like a multi-file batch.
    /// Keep the warning even when there is no summary count to show.
    pub fn summary(&self) -> Option<Message> {
        let counts = self.counts();
        if self.finished && self.per_item && self.rows.len() == 1 && counts.unconfirmed > 0 {
            return Some(check_before_retry());
        }
        if !self.finished || self.rows.len() < 2 || counts.saved == self.rows.len() {
            return None;
        }
        let parts: Vec<Message> = [
            (
                counts.saved,
                message!("已保存 {count}", count = counts.saved),
            ),
            (
                counts.failed,
                message!("失败 {count}", count = counts.failed),
            ),
            (
                counts.unconfirmed,
                message!("未确认 {count}", count = counts.unconfirmed),
            ),
            (
                counts.not_started,
                message!("未开始 {count}", count = counts.not_started),
            ),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(_, part)| part)
        .collect();
        // An unfinished row left in a finished card has nothing to count.
        let (first, rest) = parts.split_first()?;
        let mut summary = first.clone();
        for part in rest {
            summary = message!("{a} · {b}", a = summary, b = part.clone());
        }
        Some(if counts.unconfirmed > 0 {
            message!("{a} · {b}", a = check_before_retry(), b = summary)
        } else {
            summary
        })
    }

    pub fn action(&self) -> Option<CardAction> {
        if self.finished {
            return self.update_shortcut.then_some(CardAction::UpdateShortcut);
        }
        let waiting_only = self
            .rows
            .iter()
            .filter(|row| row.state.is_active())
            .all(|row| row.state == RowState::Waiting);
        Some(if waiting_only {
            CardAction::StopWaiting
        } else {
            CardAction::Cancel
        })
    }

    pub fn slot(&self, row: &Row) -> Slot {
        match row.state {
            RowState::Queued => Slot::Text(message!("排队中")),
            RowState::Preparing => Slot::Busy(message!("准备中")),
            RowState::Sending { acknowledged, .. } => {
                Slot::Percent(percent(acknowledged, row.size))
            }
            RowState::Waiting => Slot::Busy(message!("确认中")),
            RowState::Saved => Slot::Saved,
            RowState::Delivered if self.retry_zip => Slot::Action(RowAction::RetryZip),
            RowState::Delivered => Slot::Text(message!("已发送")),
            RowState::Failed | RowState::SaveFailed | RowState::NotStarted => {
                Slot::Action(RowAction::Retry)
            }
            // Single sends release the source on an uncertain result. Ask for a
            // fresh selection rather than offering to retry a whole ZIP blindly.
            RowState::Unconfirmed | RowState::SaveUnconfirmed if !self.per_item => {
                Slot::Action(RowAction::Reselect)
            }
            RowState::Unconfirmed | RowState::SaveUnconfirmed => {
                Slot::Action(RowAction::RetryAnyway)
            }
            RowState::Rejected => Slot::Action(RowAction::Reselect),
        }
    }

    /// Row actions stay visible but disabled while they cannot run, so the
    /// row keeps its shape when the connection drops and comes back.
    pub fn action_enabled(&self, action: RowAction) -> bool {
        self.finished && (action == RowAction::Reselect || self.can_act)
    }

    /// Without per-item retry only the first row carries the action.
    pub fn row_action(&self, index: usize) -> Option<RowAction> {
        let row = self.rows.get(index)?;
        match self.slot(row) {
            Slot::Action(action)
                if self.per_item || index == 0 || action == RowAction::Reselect =>
            {
                Some(action)
            }
            _ => None,
        }
    }

    /// Files is an explicit alternative to retrying Photos, never an automatic
    /// fallback. Leave the button disabled alongside retry while disconnected.
    pub fn offers_file_retry(&self, index: usize) -> bool {
        self.finished
            && self.per_item
            && self.rows.get(index).is_some_and(|row| row.photos)
            && matches!(
                self.row_action(index),
                Some(RowAction::Retry | RowAction::RetryAnyway)
            )
    }

    /// The second line of a row. Progress text uses only digits, so it can be
    /// drawn with tabular figures without shifting.
    pub fn detail(&self, row: &Row) -> Message {
        match row.state {
            // The size is known only once the file has been opened.
            RowState::Queued | RowState::Saved | RowState::Delivered if row.size == 0 => {
                message!("{text}", text = "")
            }
            RowState::Queued | RowState::Saved | RowState::Delivered => {
                message!("{text}", text = human_size(row.size))
            }
            RowState::Preparing => message!("正在准备文件…"),
            RowState::Sending {
                acknowledged,
                bytes_per_second,
            } => message!(
                "{done} / {total} · {speed}/s",
                done = human_size(acknowledged.min(row.size)),
                total = human_size(row.size),
                speed = human_size(bytes_per_second)
            ),
            RowState::Waiting => message!("已发送，等待 iPhone 确认保存"),
            RowState::Failed => row.reason.clone().unwrap_or_else(|| message!("发送失败")),
            RowState::SaveFailed => message!("保存失败"),
            RowState::Unconfirmed => message!("发送结果未确认"),
            RowState::SaveUnconfirmed => message!("已发送，保存未确认"),
            RowState::NotStarted if self.cancelled => message!("已取消发送"),
            RowState::NotStarted => message!("未开始"),
            RowState::Rejected => row
                .reason
                .clone()
                .unwrap_or_else(|| message!("无法读取文件，请重新选择文件")),
        }
    }
}

/// Shared by the card and notifications for both kinds of uncertain delivery.
pub fn check_before_retry() -> Message {
    message!("先核对「照片」或「我的 iPhone → 下载 → CopiaGo」，只重试缺失项，以免重复保存。")
}

/// Whole percent, held at 99 until every byte is acknowledged.
fn percent(done: u64, total: u64) -> u8 {
    if total == 0 || done >= total {
        return 100;
    }
    ((done as u128 * 100 / total as u128) as u8).min(99)
}
