//! History data and actions for the popup. The application owns persistence,
//! clipboard writes, and device commands.

mod text;
mod view;

pub use view::{HistoryControl, HistoryLayout, HistoryView, ThumbnailPixels, ThumbnailRequest};

use std::time::{Duration, Instant};

use copiago_core::{
    history::{Entry, Source},
    i18n::{Language, Message},
};

use crate::components::{ProgressState, Status};
use crate::settings_page::{UpdateStage, UpdateState};

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);

/// The footer link for the current update step.
fn update_note(language: Language, update: &UpdateState) -> std::borrow::Cow<'static, str> {
    let version = update.version.as_str();
    match update.stage {
        UpdateStage::Downloading { .. } => copiago_core::i18n::tr!(
            language,
            "正在下载新版本 {version}，点击查看",
            version = version
        ),
        UpdateStage::Ready | UpdateStage::Confirming => copiago_core::i18n::tr!(
            language,
            "新版本 {version} 已下载，点击安装",
            version = version
        ),
        UpdateStage::Saved { .. } => copiago_core::i18n::tr!(
            language,
            "新版本 {version} 已保存，点击查看",
            version = version
        ),
        UpdateStage::Installing => copiago_core::i18n::tr!(language, "正在启动安装程序…"),
        UpdateStage::Available | UpdateStage::Choosing | UpdateStage::Failed(_) => {
            copiago_core::i18n::tr!(
                language,
                "发现新版本 {version}，点击查看",
                version = version
            )
        }
    }
}

/// Newest-first entries from one source. Disabling recording keeps old entries visible.
#[derive(Default)]
pub struct HistoryList {
    pub enabled: bool,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryRowId {
    pub source: Source,
    pub id: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryAction {
    ChooseFiles,
    RetryFile(u64),
    SelectItem(u64, bool),
    RetryItem(u64, usize),
    DismissFile(u64),
    FileHint(FileHintAction),
    Copy(HistoryRowId),
    Send(HistoryRowId),
    Delete(HistoryRowId),
    Clear(Source),
    Enable(Source),
    RespondToOffer { id: u64, accept: bool },
    Retry,
    CancelUpload(u64),
    OpenSettings,
    OpenUpdate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileHintAction {
    Setup,
    RetryZip,
    Enable,
    Help,
    Manual,
    Dismiss,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileHint {
    BundleSent,
    Paste,
    Unzip,
    Setup,
    Enabled,
    FirstSave,
    Sent,
    Help,
    Failed,
}

impl FileHint {
    pub(crate) fn height(self) -> f32 {
        match self {
            Self::Setup | Self::Help => 136.0,
            Self::FirstSave | Self::Sent | Self::Failed => 92.0,
            Self::BundleSent | Self::Enabled | Self::Unzip | Self::Paste => 78.0,
        }
    }

    pub(crate) fn action(self) -> FileHintAction {
        match self {
            Self::Paste | Self::Unzip => FileHintAction::Setup,
            Self::Setup | Self::Help => FileHintAction::Enable,
            Self::Enabled | Self::BundleSent => FileHintAction::Dismiss,
            Self::FirstSave | Self::Sent | Self::Failed => FileHintAction::Help,
        }
    }
}

/// A target can change the selection or tab locally, or produce an application action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryTarget {
    Row(HistoryRowId),
    Tab(Source),
    Action(HistoryAction),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StatusTone {
    #[default]
    Muted,
    Success,
    Warning,
}

/// A completed file task can still offer actions without a selected history row.
#[derive(Clone, PartialEq)]
pub struct FileResult {
    pub id: u64,
    pub notice: Message,
    pub tone: StatusTone,
    pub retry: Option<FileRetry>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum FileRetry {
    Item(usize, bool),
    Same,
    Zip,
}

#[derive(Clone, PartialEq)]
pub struct HistoryStatus {
    pub connection: Status,
    pub device_name: String,
    pub detail: Option<Message>,
    pub retry_hint: Option<Message>,
    pub tone: StatusTone,
    pub progress: ProgressState,
    pub upload_id: Option<u64>,
    pub awaiting_receipt: bool,
    pub file_result: Option<FileResult>,
    pub can_retry: bool,
    pub copied: bool,
}

impl Default for HistoryStatus {
    fn default() -> Self {
        Self {
            connection: Status::Connecting,
            device_name: String::new(),
            detail: None,
            retry_hint: None,
            tone: StatusTone::Muted,
            progress: ProgressState::Hidden,
            upload_id: None,
            awaiting_receipt: false,
            file_result: None,
            can_retry: false,
            copied: false,
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct HistoryOffer {
    /// Assigned by the host when a new offer arrives. Keep it the same while receiving.
    pub id: u64,
    pub name: String,
    pub metadata: String,
    pub reason: Message,
    pub busy: bool,
    /// A missing percentage on an active transfer means its total is unknown.
    pub percent: Option<u8>,
}

#[derive(Default)]
struct List {
    enabled: bool,
    records: Vec<Record>,
}

struct Record {
    entry: Entry,
    revision: u64,
}

/// Progress of a PC row's manual send, shown on that row until it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendMark {
    /// Queued or waiting for the phone to confirm; the send button is disabled.
    Sending,
    Sent,
    ShortcutRequested,
    Saved,
    PartiallySaved,
    SaveFailed,
    SaveUnconfirmed,
    DeliveryUnconfirmed,
    Failed,
}

/// History state independent of a Composition scene, held only by the UI thread.
pub struct HistoryPage {
    language: Language,
    phone: List,
    pc: List,
    tab: Source,
    selected: usize,
    hovered: Option<HistoryRowId>,
    user_selected: bool,
    revision: u64,
    clear_until: Option<Instant>,
    copied: Option<(HistoryRowId, u64)>,
    sent: Option<(HistoryRowId, u64, SendMark)>,
    status: HistoryStatus,
    file_hint: Option<(HistoryRowId, u64, FileHint)>,
    offer: Option<HistoryOffer>,
    update: Option<UpdateState>,
}

impl HistoryPage {
    pub fn new(language: Language) -> Self {
        Self {
            language,
            phone: List::default(),
            pc: List::default(),
            tab: Source::Phone,
            selected: 0,
            hovered: None,
            user_selected: false,
            revision: 0,
            clear_until: None,
            copied: None,
            sent: None,
            status: HistoryStatus::default(),
            file_hint: None,
            offer: None,
            update: None,
        }
    }

    /// Reset when opening from the tray. Retain the last tab like the Python popup.
    pub fn reset_for_show(&mut self) {
        self.selected = 0;
        self.hovered = None;
        self.user_selected = false;
        self.clear_until = None;
        self.copied = None;
    }

    pub fn set_language(&mut self, language: Language) {
        self.language = language;
    }

    pub fn set_status(&mut self, status: HistoryStatus) {
        self.status = status;
    }

    pub fn set_offer(&mut self, offer: Option<HistoryOffer>) {
        if let Some(offer) = &offer
            && !offer.busy
            && self.offer.as_ref().is_none_or(|prior| prior.id != offer.id)
        {
            self.switch_tab(Source::Phone);
        }
        self.offer = offer;
    }

    /// The footer names the update step; clicking it opens the update card in Settings.
    pub fn set_update(&mut self, update: Option<&UpdateState>) {
        // The footer does not show byte counts, so progress must not rebuild the page.
        self.update = update.map(UpdateState::layout_key);
    }

    pub fn set_entries(&mut self, phone: HistoryList, pc: HistoryList) {
        let selected = self
            .list(self.tab)
            .records
            .get(self.selected)
            .map(|record| record.revision);
        replace(&mut self.phone, phone, &mut self.revision);
        replace(&mut self.pc, pc, &mut self.revision);
        self.hovered = self.hovered.filter(|id| self.record(*id).is_some());
        let active = &self.list(self.tab).records;
        let count = active.len();
        self.selected = if self.user_selected {
            active
                .iter()
                .position(|record| Some(record.revision) == selected)
                .unwrap_or_else(|| self.selected.min(count.saturating_sub(1)))
        } else {
            0
        };
        if count == 0 {
            self.clear_until = None;
        }
        self.copied = self.copied.filter(|&(id, revision)| {
            self.record(id)
                .is_some_and(|item| item.revision == revision)
        });
        self.sent = self.sent.filter(|&(id, revision, _)| {
            self.record(id)
                .is_some_and(|item| item.revision == revision)
        });
    }

    pub fn tab(&self) -> Source {
        self.tab
    }

    pub fn selected(&self) -> Option<HistoryRowId> {
        self.list(self.tab)
            .records
            .get(self.selected)
            .map(|record| self.row_id(record))
    }

    /// Hover exposes actions only. A keyboard selection, expanded preview or
    /// file prompt must not move when the pointer crosses an adjacent row.
    pub fn hover(&mut self, target: Option<HistoryTarget>) -> bool {
        let next = match target {
            Some(
                HistoryTarget::Row(id)
                | HistoryTarget::Action(
                    HistoryAction::Copy(id) | HistoryAction::Send(id) | HistoryAction::Delete(id),
                ),
            ) if id.source == self.tab => Some(id),
            _ => None,
        };
        if self.hovered == next {
            return false;
        }
        let changed = self.hovered.or_else(|| self.selected()) != next.or_else(|| self.selected());
        self.hovered = next;
        changed
    }

    pub fn move_selection(&mut self, step: isize) {
        self.hovered = None;
        let count = self.list(self.tab).records.len();
        if count != 0 {
            self.selected = self.selected.saturating_add_signed(step).min(count - 1);
            self.user_selected = true;
        }
    }

    pub fn clear_deadline(&self) -> Option<Instant> {
        self.clear_until
    }

    /// Call on the deadline and render again when this returns true.
    pub fn cancel_confirmation(&mut self) {
        self.clear_until = None;
    }

    pub fn expire_confirmation(&mut self, now: Instant) -> bool {
        if self.clear_until.is_some_and(|deadline| now >= deadline) {
            self.clear_until = None;
            return true;
        }
        false
    }

    pub fn copied(&mut self, id: HistoryRowId) {
        self.copied = self.record(id).map(|item| (id, item.revision));
    }

    /// Marks a manual send as waiting for the phone. Only one row carries a mark.
    pub fn sending(&mut self, id: HistoryRowId) {
        self.file_hint = None;
        self.copied = None;
        self.mark_send(id, SendMark::Sending);
    }

    pub fn sent(&mut self, id: HistoryRowId) {
        self.mark_send(id, SendMark::Sent);
    }

    pub fn shortcut_requested(&mut self, id: HistoryRowId) {
        self.mark_send(id, SendMark::ShortcutRequested);
    }

    pub fn send_failed(&mut self, id: HistoryRowId) {
        self.mark_send(id, SendMark::Failed);
    }

    /// Ends a send whose result will never arrive, such as one interrupted by
    /// forgetting the phone, so its row can be sent again.
    pub fn cancel_sending(&mut self) {
        self.sent = self.sent.filter(|&(_, _, mark)| mark != SendMark::Sending);
    }

    /// Completed marks and paste instructions describe only the previous phone.
    pub fn clear_send_target(&mut self) {
        self.sent = None;
        self.file_hint = None;
    }

    /// A cancelled file must not clear a concurrent text or image send mark.
    pub fn cancel_send(&mut self, row: HistoryRowId) {
        if matches!(self.sent, Some((id, _, SendMark::Sending)) if id == row) {
            self.sent = None;
        }
    }

    /// Bind the outcome to this row revision only.
    pub fn mark_send(&mut self, id: HistoryRowId, mark: SendMark) {
        self.sent = self.record(id).map(|item| (id, item.revision, mark));
    }

    pub(crate) fn send_mark(&self, id: HistoryRowId, revision: u64) -> Option<SendMark> {
        self.sent
            .filter(|&(sent, sent_revision, _)| sent == id && sent_revision == revision)
            .map(|(_, _, mark)| mark)
    }

    /// A row click selects it. A double click or its copy button copies it.
    pub fn activate(&mut self, target: HistoryTarget, now: Instant) -> Option<HistoryAction> {
        match target {
            HistoryTarget::Tab(source) => self.switch_tab(source),
            HistoryTarget::Row(id) if id.source == self.tab => {
                if let Some(index) = self.index(id) {
                    self.selected = index;
                    self.user_selected = true;
                }
            }
            HistoryTarget::Action(HistoryAction::Clear(source))
                if source == self.tab && self.selected().is_some() =>
            {
                if self.clear_until.take().is_some_and(|limit| now < limit) {
                    return Some(HistoryAction::Clear(source));
                }
                self.clear_until = Some(now + CONFIRM_TIMEOUT);
            }
            HistoryTarget::Action(action) if self.can_activate(action) => {
                // Clicking a send button on a hovered row anchors feedback to it.
                if let HistoryAction::Send(id) = action
                    && let Some(index) = self.index(id)
                {
                    self.selected = index;
                    self.user_selected = true;
                }
                return Some(action);
            }
            _ => {}
        }
        None
    }

    pub fn show_file_hint(&mut self, id: HistoryRowId, hint: FileHint) {
        self.file_hint = self
            .record(id)
            .filter(|record| id.source == Source::Pc && record.entry.kind == "pc_files")
            .map(|rec| (id, rec.revision, hint));
    }
    /// Retire only the superseded paste. Keep any other row's live status.
    pub fn invalidate_paste(&mut self, row: Option<HistoryRowId>) {
        let Some(row) = row else {
            return;
        };
        if matches!(self.file_hint, Some((id, _, FileHint::Paste | FileHint::Unzip)) if id == row) {
            self.clear_file_hint();
        }
        if matches!(self.sent, Some((id, _, SendMark::Sent)) if id == row) {
            self.sent = None;
        }
    }

    pub fn clear_file_hint(&mut self) {
        self.file_hint = None;
    }
    pub fn current_file_hint(&self) -> Option<FileHint> {
        let (id, revision, hint) = self.file_hint?;
        (self.selected() == Some(id) && self.record(id)?.revision == revision).then_some(hint)
    }

    fn can_activate(&self, action: HistoryAction) -> bool {
        match action {
            HistoryAction::Copy(id) | HistoryAction::Delete(id) => {
                id.source == self.tab && self.record(id).is_some()
            }
            // A second click while the phone has not answered would queue a duplicate.
            HistoryAction::Send(id) => {
                id.source == Source::Pc
                    && self.tab == Source::Pc
                    && self.record(id).is_some()
                    && !matches!(self.sent, Some((sent, _, SendMark::Sending)) if sent == id)
            }
            HistoryAction::Enable(source) => {
                let list = self.list(source);
                source == self.tab && !list.enabled && list.records.is_empty()
            }
            HistoryAction::RespondToOffer { id, .. } => self
                .current_offer()
                .is_some_and(|offer| offer.id == id && !offer.busy),
            HistoryAction::FileHint(a) => self.current_file_hint().is_some_and(|hint| {
                hint.action() == a
                    || a == FileHintAction::Dismiss
                    || (a == FileHintAction::RetryZip && hint == FileHint::Paste)
                    || (a == FileHintAction::Manual && hint == FileHint::Help)
            }),
            HistoryAction::ChooseFiles => true,
            HistoryAction::RetryFile(id) => self.status.file_result.as_ref().is_some_and(|r| {
                r.id == id && matches!(r.retry, Some(FileRetry::Same | FileRetry::Zip))
            }),
            HistoryAction::SelectItem(id, _) => {
                self.status.file_result.as_ref().is_some_and(|r| {
                    r.id == id && matches!(r.retry, Some(FileRetry::Item(_, true)))
                })
            }
            HistoryAction::RetryItem(id, i) => self.status.file_result.as_ref().is_some_and(|r| {
                r.id == id && matches!(r.retry, Some(FileRetry::Item(item, _)) if item == i)
            }),
            HistoryAction::DismissFile(id) => {
                self.status.file_result.as_ref().is_some_and(|r| r.id == id)
            }
            HistoryAction::CancelUpload(id) => self.status.upload_id == Some(id),
            HistoryAction::Retry => self.status.can_retry,
            HistoryAction::OpenSettings => true,
            HistoryAction::OpenUpdate => self.update.is_some(),
            HistoryAction::Clear(_) => false,
        }
    }

    fn switch_tab(&mut self, tab: Source) {
        if self.tab != tab {
            self.tab = tab;
            self.hovered = None;
            self.selected = 0;
            self.user_selected = false;
            self.clear_until = None;
        }
    }

    fn list(&self, source: Source) -> &List {
        match source {
            Source::Phone => &self.phone,
            Source::Pc => &self.pc,
        }
    }

    fn row_id(&self, record: &Record) -> HistoryRowId {
        HistoryRowId {
            source: self.tab,
            id: record.entry.id,
        }
    }

    fn index(&self, id: HistoryRowId) -> Option<usize> {
        self.list(id.source)
            .records
            .iter()
            .position(|record| record.entry.id == id.id)
    }

    fn record(&self, id: HistoryRowId) -> Option<&Record> {
        self.index(id)
            .map(|index| &self.list(id.source).records[index])
    }

    fn current_offer(&self) -> Option<&HistoryOffer> {
        self.offer.as_ref().filter(|_| self.tab == Source::Phone)
    }
}

fn replace(list: &mut List, snapshot: HistoryList, revision: &mut u64) {
    let previous = std::mem::take(&mut list.records);
    list.enabled = snapshot.enabled;
    list.records = snapshot
        .entries
        .into_iter()
        .map(|entry| {
            let revision = previous
                .iter()
                .find(|old| {
                    old.entry.id == entry.id
                        && old.entry.created == entry.created
                        && old.entry.kind == entry.kind
                        && old.entry.preview == entry.preview
                })
                .map_or_else(
                    || {
                        *revision += 1;
                        *revision
                    },
                    |old| old.revision,
                );
            Record { entry, revision }
        })
        .collect();
}

#[cfg(test)]
mod tests;
