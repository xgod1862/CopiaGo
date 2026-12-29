//! History data and actions for the popup. The application owns persistence,
//! clipboard writes, and device commands.

use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use copiago_core::{
    history::{Entry, Source},
    i18n::{Language, Message, message},
};

use crate::components::Status;
use crate::settings_page::{UpdateStage, UpdateState};
use crate::stream::{
    self, Banner, EntryRef, EventRef, Filter, Key, Tip, TipAction, Tone,
    batch::{Card, CardAction, RowAction},
};

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(3);

/// The update tip's sentence for the current step. Clicking it opens settings.
fn update_note(update: &UpdateState) -> Message {
    let version = update.version.as_str();
    match update.stage {
        UpdateStage::Available | UpdateStage::Choosing | UpdateStage::Failed(_) => {
            message!("发现新版本 {version}，点击查看", version = version)
        }
        UpdateStage::Downloading { .. } => {
            message!("正在下载新版本 {version}，点击查看", version = version)
        }
        UpdateStage::Ready | UpdateStage::Confirming => {
            message!("新版本 {version} 已下载，点击安装", version = version)
        }
        UpdateStage::Saved { .. } => {
            message!("新版本 {version} 已保存，点击查看", version = version)
        }
        UpdateStage::Installing => message!("正在启动安装程序…"),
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
pub enum FileTarget {
    History {
        row: HistoryRowId,
        revision: u64,
        index: usize,
    },
    Card {
        card: u64,
        index: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageGroupAction {
    Copy,
    Send,
    Originals,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryAction {
    ImageGroup(HistoryRowId, ImageGroupAction),
    ConfirmRecipients,
    OpenFile(FileTarget),
    LoadText(HistoryRowId),
    ChooseFiles,
    /// Pick new sources for the original task's phone, never a new recipient.
    ReselectFiles(u64, usize),
    RetryFile(u64),
    RetryItem(u64, usize),
    RetryAsFile(u64, usize),
    FileHint(FileHintAction),
    Copy(HistoryRowId),
    RevealFile(HistoryRowId),
    /// DirectWrite UTF-16 boundaries within the visible preview or expanded page.
    CopySelection {
        row: HistoryRowId,
        start: u32,
        end: u32,
    },
    Send(HistoryRowId),
    Delete(HistoryRowId),
    Clear(Source),
    Enable(Source),
    RespondToOffer {
        id: u64,
        accept: bool,
    },
    Retry,
    ResumeSync,
    CancelUpload(u64),
    UpdateShortcut(u64),
    OpenSettings,
    OpenGitHub,
    ChangeReceiveFolder,
    OpenUpdate,
}

impl FileHintAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Setup => "设置自动保存",
            Self::RetryZip => "改发 ZIP",
            Self::Enable => "已添加",
            Self::Help => "重新添加快捷指令",
            Self::Manual => "改用手动粘贴",
            Self::Dismiss => "关闭",
        }
    }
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
#[repr(u8)]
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
    /// Title, note and an optional third line, all Chinese sources.
    pub(crate) fn lines(self) -> [&'static str; 3] {
        use crate::shortcut::ADD_STEPS;
        match self {
            Self::BundleSent => [
                "多个文件已打包发送",
                "打开「文件」，点「浏览」› 我的 iPhone › 下载 › CopiaGo",
                "轻点 ZIP 解压，找不到 ZIP 再重试",
            ],
            Self::Paste => [
                "在 iPhone 的「文件」里长按空白处粘贴",
                "文件名可能会变",
                "没有「粘贴」？改发 ZIP",
            ],
            Self::Unzip => [
                "已把文件打包成 ZIP",
                "在 iPhone 的「文件」里长按空白处粘贴",
                "再轻点 ZIP 压缩包解压",
            ],
            Self::Setup => ADD_STEPS,
            Self::Enabled => [
                "下次发送时，iPhone 会自动保存文件",
                "如果 iPhone 询问能否保存文件，",
                "点「允许一次」或「始终允许」",
            ],
            Self::FirstSave => [
                "iPhone 提示保存文件时，点「允许一次」或「始终允许」",
                "打开「文件」，点「浏览」› 我的 iPhone › 下载 › CopiaGo",
                "只重试缺失项，以免重复保存",
            ],
            Self::Sent => [
                "请在 iPhone 上确认文件是否已保存",
                "打开「文件」，点「浏览」› 我的 iPhone › 下载 › CopiaGo",
                "只重试缺失项，以免重复保存",
            ],
            Self::Help => [ADD_STEPS[0], ADD_STEPS[1], "添加后，回电脑重新发送文件"],
            Self::Failed => [
                "无法启动 iPhone 上的「CopiaGo传文件」",
                "请解锁 iPhone 后重新发送",
                "还没添加「CopiaGo传文件」？",
            ],
        }
    }

    /// Setup steps come with the QR code that adds the shortcut.
    pub(crate) fn shows_qr(self) -> bool {
        matches!(self, Self::Setup | Self::Help)
    }

    /// The optional second button beside the main action.
    pub(crate) fn secondary(self) -> Option<FileHintAction> {
        match self {
            Self::Paste => Some(FileHintAction::RetryZip),
            Self::Help => Some(FileHintAction::Manual),
            Self::Setup => Some(FileHintAction::Dismiss),
            _ => None,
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

/// The optional second filter is independent of the source selector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentFilter {
    Text,
    Image,
    File,
}

impl ContentFilter {
    fn matches(self, kind: &str) -> bool {
        match self {
            Self::Text => kind == "text",
            Self::Image => kind == "image",
            Self::File => matches!(kind, "file" | "pc_files"),
        }
    }
}

/// A target can change the filter, selection or folding locally, or
/// produce an application action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryTarget {
    Sources,
    Device(i64),
    Recipient(i64),
    DismissOverlay,
    OverlayBody,
    PageOverlay(bool),
    Row(HistoryRowId),
    /// A read-only target handled by the popup, independent of row activation.
    Preview(HistoryRowId),
    /// Fold or unfold a long text.
    Expand(HistoryRowId),
    /// Change pages without re-reading or copying a large clipboard entry.
    TextPage {
        row: HistoryRowId,
        forward: bool,
    },
    Filter(Filter),
    Content(ContentFilter),
    /// The single action of a centered tip.
    Tip(u64),
    /// A row action inside a file card: card id and row index.
    CardRow(u64, usize),
    /// Pinned duplicate of the card action for a batch taller than the panel.
    CancelBatch(u64),
    Action(HistoryAction),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StatusTone {
    #[default]
    Muted,
    Success,
    Warning,
}

/// Desktop-wide sync state, independent of the connection pill and transfers.
#[derive(Clone, PartialEq)]
pub enum SyncBanner {
    Paused(Message),
    Resuming,
}

impl SyncBanner {
    /// Only online phones participate. A disconnect must not leave a permanent
    /// wait, and one phone's acknowledgement cannot stand in for another's.
    pub fn for_phones(
        pause: Option<Message>,
        mut online_ready: impl Iterator<Item = bool>,
    ) -> Option<Self> {
        pause
            .map(Self::Paused)
            .or_else(|| online_ready.any(|ready| !ready).then_some(Self::Resuming))
    }

    pub fn message(&self) -> Message {
        match self {
            Self::Paused(text) => text.clone(),
            Self::Resuming => message!("自动同步恢复中，请等提示消失后再复制"),
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct HistoryStatus {
    pub sync_banner: Option<SyncBanner>,
    pub connection: Status,
    pub device_name: String,
    pub detail: Option<Message>,
    pub upload_id: Option<u64>,
    pub upload_detail: Option<Message>,
    pub awaiting_receipt: bool,
    pub can_retry: bool,
}

impl Default for HistoryStatus {
    fn default() -> Self {
        Self {
            connection: Status::Connecting,
            device_name: String::new(),
            detail: None,
            upload_id: None,
            upload_detail: None,
            awaiting_receipt: false,
            can_retry: false,
            sync_banner: None,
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
    /// Copy a completed local download instead of requesting another transfer.
    pub downloaded: bool,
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
    expanded: Option<ExpandedText>,
}

/// Limit the work and texture size of a single paint, not the readable text.
/// Keep UTF-8 offsets only for pages already visited.
struct ExpandedText {
    text: String,
    offsets: Vec<usize>,
}

impl ExpandedText {
    fn offset(&self) -> usize {
        self.offsets.last().copied().unwrap_or_default()
    }

    fn end(&self) -> usize {
        let start = self.offset();
        let mut breaks = 0;
        for (n, (i, ch)) in self.text[start..].char_indices().enumerate() {
            if (n >= 320 || breaks >= 16) && !(ch == '\n' && self.text[..start + i].ends_with('\r'))
            {
                return start + i;
            }
            if matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                breaks += 1;
            }
        }
        self.text.len()
    }
}

/// Progress of a PC row's manual send, shown on that row until it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SendMark {
    /// Queued or waiting for the phone to confirm; the send button is disabled.
    Sending,
    Sent,
    Saved,
    PartiallySaved,
    CheckBatch,
    SaveFailed,
    SaveUnconfirmed,
    DeliveryUnconfirmed,
    Failed,
}

/// How many finished file cards and tips stay in the stream for this session.
const SESSION_EVENTS: usize = 24;

/// A file card with the time it was first shown and a revision for repaints.
struct CardEntry {
    owner: i64,
    card: Card,
    at: NaiveDateTime,
    revision: u64,
}

struct TipEntry {
    tip: Tip,
    at: NaiveDateTime,
    revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Recipients {
    pub title: String,
    pub keys: Vec<i64>,
    pub checked: Vec<i64>,
}

/// History state independent of a Composition scene, held only by the UI thread.
pub struct HistoryPage {
    pub phones: Vec<crate::settings_page::PhoneView>,
    device: Option<i64>,
    pub(crate) sources_open: bool,
    pub(crate) recipients: Option<Recipients>,
    pub(crate) overlay_page: usize,
    names_revision: u64,

    language: Language,
    phone: List,
    pc: List,
    /// The first-run PC view is not a permanent filter for a newly paired phone.
    local_only: bool,
    filter: Filter,
    content: Option<ContentFilter>,
    /// The keyboard row. Pointer hover never moves it.
    selected: Option<HistoryRowId>,
    hovered: Option<HistoryRowId>,
    revision: u64,
    clear_until: Option<Instant>,
    copied: Option<(HistoryRowId, u64)>,
    sent: Vec<(HistoryRowId, u64, SendMark)>,
    status: HistoryStatus,
    /// When the phone dropped, for the banner's grace period and minute count.
    disconnected_at: Option<Instant>,
    // A saved pairing may fail before the first connection. It has no disconnect tip.
    initial_wait: Option<Instant>,
    file_hint: Option<(HistoryRowId, u64, FileHint)>,
    pub(crate) shortcut_id: copiago_core::shortcut::ShortcutId,
    shortcut_revision: u64,
    offers: Vec<(HistoryOffer, NaiveDateTime)>,
    update: Option<UpdateState>,
    update_tip: Option<u64>,
    last_banner: Option<Banner>,
    cards: Vec<CardEntry>,
    tips: Vec<TipEntry>,
    next_event: u64,
}

impl HistoryPage {
    pub fn new(language: Language) -> Self {
        Self {
            language,
            phones: vec![],
            device: None,
            sources_open: false,
            recipients: None,
            overlay_page: 0,
            names_revision: 0,
            phone: List::default(),
            pc: List::default(),
            local_only: false,
            filter: Filter::All,
            content: None,
            selected: None,
            hovered: None,
            revision: 0,
            clear_until: None,
            copied: None,
            sent: Vec::new(),
            status: HistoryStatus::default(),
            disconnected_at: None,
            initial_wait: None,
            file_hint: None,
            shortcut_id: copiago_core::shortcut::ShortcutId::BUILTIN,
            shortcut_revision: 0,
            offers: Vec::new(),
            update: None,
            update_tip: None,
            last_banner: None,
            cards: Vec::new(),
            tips: Vec::new(),
            next_event: 0,
        }
    }

    /// Reset when opening from the tray. Both filters survive reopening.
    pub fn reset_for_show(&mut self) {
        self.dismiss_overlay();
        self.selected = None;
        self.hovered = None;
        self.clear_until = None;
        self.copied = None;
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn set_language(&mut self, language: Language) {
        self.language = language;
    }

    /// Open the PC tab without enabling recording. A stale phone or content
    /// filter must not hide the opt-in or existing entries on explicit entry.
    pub fn open_pc_history(&mut self) {
        self.local_only = true;
        self.dismiss_overlay();
        self.device = None;
        self.set_filters(Filter::Pc, None);
    }

    /// An explicit send must show its task even when the tray was
    /// last filtered to another phone or to text. Leave compatible filters alone.
    pub fn show_file_tasks(&mut self) {
        if !self.shows_files_from(Source::Pc) {
            self.device = None;
            self.set_filters(Filter::All, None);
        }
    }

    pub fn local_only(&self) -> bool {
        self.local_only
    }

    /// Unattributed legacy rows and forgotten phones remain browsable, but
    /// never become eligible recipients or entries in the paired device list.
    pub fn set_phones(&mut self, mut phones: Vec<crate::settings_page::PhoneView>) {
        if self.local_only && !phones.is_empty() {
            self.local_only = false;
            if self.filter == Filter::Pc {
                self.set_filters(Filter::All, self.content);
            }
        }
        let mut old: Vec<i64> = self
            .phone
            .records
            .iter()
            .map(|r| r.entry.device_key)
            .filter(|key| !phones.iter().any(|v| v.key == *key))
            .collect();
        old.sort_unstable();
        old.dedup();
        for (i, key) in old.iter().enumerate() {
            let label = copiago_core::i18n::tr!(self.language, "历史 iPhone");
            let title = if old.len() > 1 {
                format!("{label} · {}", i + 1)
            } else {
                label.into_owned()
            };
            phones.push(crate::settings_page::PhoneView {
                key: *key,
                title,
                detail: String::new(),
                online: false,
                file_busy: false,
            });
        }
        if self.phones == phones {
            return;
        }
        if let Some(pick) = self.recipients.as_mut() {
            pick.checked
                .retain(|key| phones.iter().any(|p| p.key == *key && p.can_receive_file()));
        }
        self.phones = phones;
        self.names_revision += 1;
        if self
            .device
            .is_some_and(|key| !self.phones.iter().any(|p| p.key == key))
        {
            self.device = None;
            self.set_filters(Filter::All, self.content);
        }
    }
    pub fn device_filter(&self) -> Option<i64> {
        self.device
    }
    pub fn dismiss_overlay(&mut self) {
        self.sources_open = false;
        self.recipients = None;
        self.overlay_page = 0;
    }
    pub fn picking(&self) -> bool {
        self.recipients.is_some()
    }
    pub fn overlay_open(&self) -> bool {
        self.sources_open || self.picking()
    }
    pub fn pick_recipients(&mut self, title: String, keys: Vec<i64>) {
        self.dismiss_overlay();
        self.recipients = Some(Recipients {
            title,
            keys,
            checked: vec![],
        });
    }
    /// Newly connected phones were never offered in this chooser.
    pub fn recipient_keys(&self) -> Option<&[i64]> {
        self.recipients.as_ref().map(|pick| pick.keys.as_slice())
    }

    pub fn take_recipients(&mut self) -> Vec<i64> {
        self.recipients
            .take()
            .map(|r| r.checked)
            .unwrap_or_default()
    }
    pub(crate) fn phone_title(&self, key: i64) -> Option<&str> {
        self.phones
            .iter()
            .find(|p| p.key == key)
            .map(|p| p.title.as_str())
    }
    pub fn set_status(&mut self, status: HistoryStatus) {
        self.set_status_at(status, Instant::now(), local_now());
    }

    fn set_status_at(&mut self, status: HistoryStatus, now: Instant, at: NaiveDateTime) {
        let was = self.status.connection;
        let is = status.connection;
        if was == Status::Connected && is != Status::Connected {
            self.disconnected_at = Some(now);
            let id = self.event_id();
            self.push_tip(Tip::disconnected(id), at);
        } else if is == Status::Connected && self.disconnected_at.take().is_some() {
            let id = self.event_id();
            self.push_tip(Tip::reconnected(id), at);
        }
        // A saved device can also stop at a prompt that needs a manual retry.
        if self.disconnected_at.is_none()
            && (is == Status::Reconnecting || (is == Status::Disconnected && status.can_retry))
        {
            self.initial_wait.get_or_insert(now);
        } else {
            self.initial_wait = None;
        }
        self.status = status;
    }

    pub fn status(&self) -> &HistoryStatus {
        &self.status
    }

    /// The blocking strip under the header, if any.
    pub fn banner(&self, now: Instant) -> Option<Banner> {
        if let Some(sync) = &self.status.sync_banner {
            return Some(Banner {
                text: sync.message(),
                tone: Tone::Info,
            });
        }
        if let Some(since) = self.initial_wait {
            return (now.saturating_duration_since(since).as_secs()
                >= stream::BANNER_GRACE_SECONDS)
                .then(|| Banner {
                    text: self
                        .status
                        .detail
                        .clone()
                        .unwrap_or_else(|| message!("等待 iPhone 连接")),
                    tone: Tone::Warning,
                });
        }
        let since = self.disconnected_at?;
        Banner::with_detail(
            now.saturating_duration_since(since).as_secs(),
            self.status.detail.as_ref(),
        )
    }

    /// True once when the banner's text changes with time alone, so the
    /// host redraws on its timer. Status changes redraw anyway.
    pub fn banner_changed(&mut self, now: Instant) -> bool {
        let banner = self.banner(now);
        if banner == self.last_banner {
            return false;
        }
        self.last_banner = banner;
        true
    }

    /// When the banner first appears or its minute count changes.
    pub fn banner_deadline(&self, now: Instant) -> Option<Instant> {
        if self.status.sync_banner.is_some() {
            return None;
        }
        if let Some(since) = self.initial_wait {
            let due = since + Duration::from_secs(stream::BANNER_GRACE_SECONDS);
            return (now < due).then_some(due);
        }
        let since = self.disconnected_at?;
        let elapsed = now.saturating_duration_since(since).as_secs();
        let next = if elapsed < stream::BANNER_GRACE_SECONDS {
            stream::BANNER_GRACE_SECONDS
        } else {
            (elapsed / 60 + 1) * 60
        };
        Some(since + Duration::from_secs(next))
    }

    /// Keep in-progress transfers and local retries on their own stream rows.
    /// Refreshing a progress label must not move the row under the pointer.
    pub fn set_offers(&mut self, offers: Vec<HistoryOffer>) {
        self.offers = offers
            .into_iter()
            .map(|offer| {
                let at = self
                    .offers
                    .iter()
                    .find(|(old, _)| old.id == offer.id)
                    .map_or_else(local_now, |(_, at)| *at);
                (offer, at)
            })
            .collect();
    }

    pub fn offer(&self, id: u64) -> Option<&HistoryOffer> {
        self.offers
            .iter()
            .find(|(offer, _)| offer.id == id)
            .map(|(offer, _)| offer)
    }

    /// The footer names the update step; clicking it opens the update card in Settings.
    pub fn set_update(&mut self, update: Option<&UpdateState>) {
        // Byte counts are not shown here, so download progress must not repaint.
        let next = update.map(UpdateState::layout_key);
        if next == self.update {
            return;
        }
        match &next {
            // One tip follows the update through its steps, changing in place.
            Some(update) => {
                let text = update_note(update);
                let existing = self
                    .update_tip
                    .and_then(|id| self.tips.iter_mut().find(|entry| entry.tip.id == id));
                if let Some(entry) = existing {
                    self.revision += 1;
                    entry.revision = self.revision;
                    entry.tip.text = text;
                } else {
                    let id = self.event_id();
                    self.update_tip = Some(id);
                    self.push_tip(
                        Tip {
                            id,
                            text,
                            tone: Tone::Info,
                            action: Some(TipAction::ViewUpdate),
                        },
                        local_now(),
                    );
                }
            }
            None => {
                if let Some(id) = self.update_tip.take() {
                    self.tips.retain(|entry| entry.tip.id != id);
                }
            }
        }
        self.update = next;
    }

    /// Adds or replaces the card with the same id. A finished card stays in
    /// the stream with its final rows; older cards drop out after a while.
    pub fn upsert_card(&mut self, card: Card) {
        self.upsert_phone_card(0, card)
    }
    pub fn upsert_phone_card(&mut self, owner: i64, mut card: Card) {
        if let Some((row, revision)) = card.origin
            && self.file_revision(row) != Some(revision)
        {
            return;
        }
        // The sender retains retry data for just one task. Preserve results
        // on superseded cards but retire their buttons and accessibility actions.
        for entry in &mut self.cards {
            if entry.owner == owner
                && entry.card.id != card.id
                && (entry.card.can_act || entry.card.update_shortcut)
            {
                entry.card.can_act = false;
                entry.card.update_shortcut = false;
                self.revision += 1;
                entry.revision = self.revision;
            }
        }
        if let Some(entry) = self.cards.iter_mut().find(|entry| entry.card.id == card.id) {
            // Progress and retry updates cannot revive invalidated file links.
            for (row, previous) in card.rows.iter_mut().zip(&entry.card.rows) {
                if previous.local_file.is_none() {
                    row.local_file = None;
                }
            }
            if entry.card != card {
                self.revision += 1;
                entry.revision = self.revision;
                entry.card = card;
            }
            return;
        }
        self.revision += 1;
        self.cards.push(CardEntry {
            owner,
            card,
            at: local_now(),
            revision: self.revision,
        });
        if self.cards.len() > SESSION_EVENTS {
            self.cards.remove(0);
        }
    }

    pub fn retire_phone(&mut self, key: i64) {
        self.cards.retain(|entry| entry.owner != key);
        if let Some(picker) = &mut self.recipients {
            picker.checked.retain(|&id| id != key);
        }
    }

    pub fn remove_card(&mut self, id: u64) {
        self.cards.retain(|entry| entry.card.id != id);
    }

    /// A send from PC history reports on its row and has no card of its own.
    pub(crate) fn upload_without_card(&self) -> Option<u64> {
        let id = self.status.upload_id?;
        // Keep the composer cancellation action available when a filter hides the card.
        (!self.shows_files_from(Source::Pc)
            || !self.cards.iter().any(|entry| entry.card.task == id))
        .then_some(id)
    }

    pub(crate) fn active_batch(&self) -> Option<&Card> {
        self.cards
            .iter()
            .rev()
            .map(|e| &e.card)
            .find(|card| card.per_item && !card.finished)
    }

    pub fn card(&self, id: u64) -> Option<&Card> {
        self.cards
            .iter()
            .map(|entry| &entry.card)
            .find(|card| card.id == id)
    }

    pub(crate) fn file_target(&self, row: HistoryRowId, index: usize) -> Option<HistoryTarget> {
        let record = self.record(row)?;
        record.entry.files.get(index)?.local.as_ref()?;
        Some(HistoryTarget::Action(HistoryAction::OpenFile(
            FileTarget::History {
                row,
                revision: record.revision,
                index,
            },
        )))
    }

    /// The copy worker must revalidate the recorded identity before reuse.
    pub fn single_local_file(
        &self,
        row: HistoryRowId,
    ) -> Option<copiago_core::files::local::LocalFile> {
        let [item] = self.record(row)?.entry.files.as_slice() else {
            return None;
        };
        item.local.clone()
    }

    pub fn local_file(&self, target: FileTarget) -> Option<&copiago_core::files::local::LocalFile> {
        match target {
            FileTarget::History {
                row,
                revision,
                index,
            } if self.visible(row) => {
                let record = self.record(row)?;
                if record.revision != revision {
                    return None;
                }
                record.entry.files.get(index)?.local.as_ref()
            }
            FileTarget::Card { card, index } if self.shows_files_from(Source::Pc) => {
                self.card(card)?.rows.get(index)?.local_file.as_ref()
            }
            _ => None,
        }
    }

    /// A failed identity check retires only the clicked link. The history
    /// payload remains available for its independent copy/send actions.
    pub fn file_unavailable(&mut self, target: FileTarget) {
        if self.local_file(target).is_none() {
            return;
        }
        match target {
            FileTarget::History { row, index, .. } => {
                if let Some(record) = self.record_mut(row) {
                    record.entry.files[index].local = None;
                }
            }
            FileTarget::Card { card, index } => {
                if let Some(entry) = self.cards.iter_mut().find(|entry| entry.card.id == card) {
                    entry.card.rows[index].local_file = None;
                    self.revision += 1;
                    entry.revision = self.revision;
                }
            }
        }
    }

    pub fn tip(&self, id: u64) -> Option<&Tip> {
        self.tips.iter().map(|e| &e.tip).find(|tip| tip.id == id)
    }

    /// Shows a notice from the app as a tip in the stream. A notice equal to
    /// the newest tip is not repeated.
    pub fn notice(&mut self, text: Message, tone: Tone) {
        self.actionable_notice(text, tone, None);
    }

    /// An optional inline recovery action remains usable with history off.
    pub fn actionable_notice(&mut self, text: Message, tone: Tone, action: Option<TipAction>) {
        if self.tips.last().is_some_and(|entry| {
            entry.tip.text == text && entry.tip.tone == tone && entry.tip.action == action
        }) {
            return;
        }
        let id = self.event_id();
        self.push_tip(
            Tip {
                id,
                text,
                tone,
                action,
            },
            local_now(),
        );
    }

    fn push_tip(&mut self, tip: Tip, at: NaiveDateTime) {
        self.tips.push(TipEntry {
            tip,
            at,
            revision: 0,
        });
        if self.tips.len() > SESSION_EVENTS {
            self.tips.remove(0);
        }
    }

    fn event_id(&mut self) -> u64 {
        self.next_event += 1;
        self.next_event
    }

    pub fn set_entries(&mut self, phone: HistoryList, pc: HistoryList) {
        replace(&mut self.phone, phone, &mut self.revision);
        replace(&mut self.pc, pc, &mut self.revision);
        self.hovered = self.hovered.filter(|id| self.visible(*id));
        self.selected = self.selected.filter(|id| self.visible(*id));
        if self.list(Source::Phone).records.is_empty() && self.list(Source::Pc).records.is_empty() {
            self.clear_until = None;
        }
        self.copied = self.copied.filter(|&(id, revision)| {
            self.record(id)
                .is_some_and(|item| item.revision == revision)
        });
        let mut sent = std::mem::take(&mut self.sent);
        sent.retain(|&(id, revision, _)| {
            self.record(id)
                .is_some_and(|item| item.revision == revision)
        });
        self.sent = sent;
        let mut cards = std::mem::take(&mut self.cards);
        cards.retain(|entry| {
            entry
                .card
                .origin
                .is_none_or(|(row, rev)| self.file_revision(row) == Some(rev))
        });
        self.cards = cards;
    }

    /// Bind a recovery card to the exact PC history entry, not just its reusable ID.
    pub fn file_revision(&self, id: HistoryRowId) -> Option<u64> {
        self.record(id)
            .filter(|r| id.source == Source::Pc && r.entry.kind == "pc_files")
            .map(|r| r.revision)
    }

    /// Include forwarded phone files, even when their local copy outlives
    /// the record. Filtering a row out does not revoke its source revision.
    pub fn file_source_revision(&self, id: HistoryRowId) -> Option<u64> {
        self.record(id)
            .filter(|r| {
                matches!(
                    (id.source, r.entry.kind.as_str()),
                    (Source::Pc, "pc_files" | "image") | (Source::Phone, "file")
                )
            })
            .map(|r| r.revision)
    }

    /// Snapshot the rows affected by the current Clear action before refresh.
    /// Clearing one phone must preserve sends from its peers and the computer.
    pub fn cleared_file_sources(&self, source: Source) -> Vec<HistoryRowId> {
        self.list(source)
            .records
            .iter()
            .filter(|r| {
                source == Source::Pc || self.device.is_none_or(|key| key == r.entry.device_key)
            })
            .map(|r| HistoryRowId {
                source,
                id: r.entry.id,
            })
            .filter(|&row| self.file_source_revision(row).is_some())
            .collect()
    }

    pub fn filter(&self) -> Filter {
        self.filter
    }

    pub fn content_filter(&self) -> Option<ContentFilter> {
        self.content
    }

    fn shows_files_from(&self, source: Source) -> bool {
        self.filter.admits(Some(source.into())) && self.accepts_kind("file")
    }

    fn accepts_kind(&self, kind: &str) -> bool {
        self.content.is_none_or(|filter| filter.matches(kind))
    }

    /// The visible stream, oldest first, with time labels.
    pub fn stream(&self) -> Vec<stream::Item> {
        let entries = [Source::Phone, Source::Pc].into_iter().flat_map(|source| {
            self.list(source)
                .records
                .iter()
                .filter(|record| {
                    self.device.is_none_or(|key| key == record.entry.device_key)
                        && self.accepts_kind(&record.entry.kind)
                })
                .map(move |record| EntryRef {
                    source: source.into(),
                    id: record.entry.id,
                    created: &record.entry.created,
                    observed_ns: record.entry.observed_ns,
                    revision: self.row_revision(HistoryRowId {
                        source,
                        id: record.entry.id,
                    }),
                })
        });
        let mut events: Vec<EventRef> = self
            .cards
            .iter()
            .filter(|_| self.accepts_kind("pc_files"))
            .map(|entry| EventRef {
                key: Key::Batch(entry.card.id),
                at: entry.at,
                revision: entry.revision,
            })
            .chain(self.tips.iter().map(|entry| EventRef {
                key: Key::Tip(entry.tip.id),
                at: entry.at,
                revision: entry.revision,
            }))
            .collect();
        if self.accepts_kind("file") {
            events.extend(self.offers.iter().map(|(offer, at)| EventRef {
                key: Key::Offer(offer.id),
                at: *at,
                revision: offer_revision(offer),
            }));
        }
        stream::build(entries, &events, self.filter)
    }

    /// Invalidate only a visible installation QR, never the underlying record
    /// revision that binds file actions and pending send results to this row.
    pub fn set_shortcut_id(&mut self, id: copiago_core::shortcut::ShortcutId) {
        if self.shortcut_id != id {
            self.shortcut_id = id;
            self.shortcut_revision += 1;
        }
    }

    /// Repaint a row when its content or any per-row mark changes.
    fn row_revision(&self, id: HistoryRowId) -> u64 {
        let Some(record) = self.record(id) else {
            return 0;
        };
        let mut hash = record.revision.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        // Between snapshots links can only be retired. Keep the record's
        // revision (and any pending send or copy mark) stable when that happens.
        let links = record
            .entry
            .files
            .iter()
            .filter(|file| file.local.is_some())
            .count();
        hash ^= (links as u64) << 20;
        hash ^= self.names_revision.rotate_left(37);
        if record.entry.image_group != 0 {
            // Re-layout counts, ordinals and the footer after removing a sibling.
            let members = self.image_group(id);
            let position = members.partition_point(|other| *other < id.id);
            hash ^= (position as u64) << 48 | (members.len() as u64) << 56;
        }
        if let Some(text) = &record.expanded {
            hash ^= 1 | (text.offset() as u64) << 32;
        }
        if self.copied.is_some_and(|(copied, _)| copied == id) {
            hash ^= 2;
        }
        if let Some(mark) = self.send_mark_for(id) {
            hash ^= 4 + mark as u64 * 8;
        }
        if let Some((_, _, hint)) = self.file_hint.filter(|(row, _, _)| *row == id) {
            hash ^= 1024 + hint as u64 * 2048;
            if hint.shows_qr() {
                hash ^= self.shortcut_revision.rotate_left(48);
            }
        }
        hash
    }

    pub fn entry(&self, id: HistoryRowId) -> Option<&Entry> {
        self.record(id).map(|record| &record.entry)
    }

    /// Rebuild from live rows, never from a cached original list. Repeated
    /// images retain distinct row IDs and an independently deleted row stays gone.
    pub fn image_group(&self, id: HistoryRowId) -> Vec<i64> {
        let Some(entry) = self.entry(id).filter(|e| e.image_group != 0) else {
            return Vec::new();
        };
        let mut ids: Vec<_> = self
            .list(id.source)
            .records
            .iter()
            .filter(|r| {
                r.entry.image_group == entry.image_group && r.entry.device_key == entry.device_key
            })
            .map(|r| r.entry.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn can_send(&self, id: HistoryRowId) -> bool {
        self.entry(id)
            .is_some_and(|entry| id.source == Source::Pc || entry.kind == "file")
    }

    pub(crate) fn can_reveal_file(&self, id: HistoryRowId) -> bool {
        self.entry(id)
            .is_some_and(|entry| entry.files.iter().any(|file| file.local.is_some()))
    }

    /// Stable across status changes, invalidated by removal or replacement.
    pub fn image_revision(&self, id: HistoryRowId) -> Option<u64> {
        let record = self.record(id)?;
        (record.entry.kind == "image" && self.visible(id)).then_some(record.revision)
    }

    pub fn show_text(&mut self, id: HistoryRowId, text: String) {
        if let Some(record) = self.record_mut(id)
            && record.entry.kind == "text"
        {
            record.expanded = Some(ExpandedText {
                text,
                offsets: Vec::new(),
            });
        }
    }

    pub(crate) fn text_page(&self, id: HistoryRowId) -> Option<(&str, bool, bool)> {
        let text = self.record(id)?.expanded.as_ref()?;
        let end = text.end();
        Some((
            &text.text[text.offset()..end],
            text.offset() > 0,
            end < text.text.len(),
        ))
    }

    pub fn is_copied(&self, id: HistoryRowId) -> bool {
        self.copied.is_some_and(|(copied, _)| copied == id)
    }

    /// Expanded pages already contain exact source text. Only reload the
    /// original for a preview, which has normalized whitespace.
    pub fn selection_text(
        &self,
        row: HistoryRowId,
        start: u32,
        end: u32,
        load: impl FnOnce() -> Option<String>,
    ) -> Option<String> {
        let page = self.text_page(row);
        let text = match page {
            Some((page, ..)) => page,
            None => std::str::from_utf8(&self.entry(row)?.preview).ok()?,
        };
        // DirectWrite counts UTF-16 units. Reject invalid boundaries instead
        // of splitting a surrogate pair or falling back to the entire row.
        let boundary = |position: u32| {
            let mut units = 0;
            for (i, ch) in text.char_indices() {
                if units == position {
                    return Some(i);
                }
                units += ch.len_utf16() as u32;
            }
            (units == position).then_some(text.len())
        };
        let range = boundary(start)?..boundary(end)?;
        if range.is_empty() {
            return None;
        }
        if page.is_some() {
            return Some(text[range].to_owned());
        }
        copiago_core::history::preview_selection(&load()?, text, range).map(str::to_owned)
    }

    pub fn send_mark_for(&self, id: HistoryRowId) -> Option<SendMark> {
        let record = self.record(id)?;
        self.send_mark(id, record.revision)
    }

    /// Whether `source` records new items. Its old entries stay visible when off.
    pub fn enabled(&self, source: Source) -> bool {
        self.list(source).enabled
    }

    pub fn is_empty(&self, source: Source) -> bool {
        self.list(source).records.is_empty()
    }

    pub fn update(&self) -> Option<&UpdateState> {
        self.update.as_ref()
    }

    pub fn clear_pending(&self) -> bool {
        self.clear_until.is_some()
    }

    pub fn selected(&self) -> Option<HistoryRowId> {
        self.selected.filter(|id| self.visible(*id))
    }

    pub fn hovered(&self) -> Option<HistoryRowId> {
        self.hovered
    }

    fn visible(&self, id: HistoryRowId) -> bool {
        self.filter.admits(Some(id.source.into()))
            && self.record(id).is_some_and(|record| {
                self.device.is_none_or(|key| key == record.entry.device_key)
                    && self.accepts_kind(&record.entry.kind)
            })
    }

    fn visible_rows(&self) -> Vec<HistoryRowId> {
        self.stream()
            .into_iter()
            .filter_map(|item| match item.key {
                Key::Entry { source, id } => Some(HistoryRowId {
                    source: match source {
                        stream::Source::Phone => Source::Phone,
                        stream::Source::Pc => Source::Pc,
                    },
                    id,
                }),
                _ => None,
            })
            .collect()
    }

    /// Hover reveals a row's actions only; it never moves the keyboard row.
    pub fn hover(&mut self, target: Option<HistoryTarget>) -> bool {
        let next = match target {
            Some(
                HistoryTarget::Row(id)
                | HistoryTarget::Preview(id)
                | HistoryTarget::Expand(id)
                | HistoryTarget::TextPage { row: id, .. }
                | HistoryTarget::Action(
                    HistoryAction::OpenFile(FileTarget::History { row: id, .. })
                    | HistoryAction::Copy(id)
                    | HistoryAction::ImageGroup(id, _)
                    | HistoryAction::Send(id)
                    | HistoryAction::Delete(id)
                    | HistoryAction::RevealFile(id),
                ),
            ) if self.visible(id) => Some(id),
            _ => None,
        };
        if self.hovered == next {
            return false;
        }
        self.hovered = next;
        true
    }

    /// Moves the keyboard row through the visible stream. The stream reads
    /// oldest first, so a negative step moves to older items.
    pub fn move_selection(&mut self, step: isize) {
        self.hovered = None;
        let rows = self.visible_rows();
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let index = self
            .selected()
            .and_then(|id| rows.iter().position(|row| *row == id))
            .map_or(last, |index| index.saturating_add_signed(step).min(last));
        self.selected = Some(rows[index]);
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

    pub fn send_failed(&mut self, id: HistoryRowId) {
        self.mark_send(id, SendMark::Failed);
    }

    /// History sends have no separate transfer card for the recovery steps.
    pub fn file_warning(&mut self, id: HistoryRowId, mark: SendMark, reason: Message) {
        self.mark_send(id, mark);
        self.notice(reason, Tone::Warning);
    }

    /// Ends a send whose result will never arrive, such as one interrupted by
    /// forgetting the phone, so its row can be sent again.
    pub fn cancel_sending(&mut self) {
        self.sent.retain(|&(_, _, mark)| mark != SendMark::Sending);
    }

    /// Completed marks and paste instructions describe only the previous phone.
    pub fn clear_send_target(&mut self) {
        self.sent.clear();
        self.file_hint = None;
    }

    /// A cancelled file must not clear a concurrent text or image send mark.
    pub fn cancel_send(&mut self, row: HistoryRowId) {
        self.sent
            .retain(|&(id, _, mark)| id != row || mark != SendMark::Sending);
    }

    /// Bind the outcome to this row revision only.
    pub fn mark_send(&mut self, id: HistoryRowId, mark: SendMark) {
        self.sent.retain(|&(row, _, _)| row != id);
        if let Some(item) = self.record(id) {
            self.sent.push((id, item.revision, mark));
        }
    }

    pub(crate) fn send_mark(&self, id: HistoryRowId, revision: u64) -> Option<SendMark> {
        self.sent
            .iter()
            .copied()
            .find(|&(sent, sent_revision, _)| sent == id && sent_revision == revision)
            .map(|(_, _, mark)| mark)
    }

    /// Local targets change the filter, selection or folding. Action targets
    /// produce an application action when they are currently available.
    pub fn activate(&mut self, target: HistoryTarget, now: Instant) -> Option<HistoryAction> {
        if self.picking()
            && !matches!(
                target,
                HistoryTarget::Recipient(_)
                    | HistoryTarget::DismissOverlay
                    | HistoryTarget::PageOverlay(_)
                    | HistoryTarget::Action(HistoryAction::ConfirmRecipients)
            )
        {
            return None;
        }
        match target {
            HistoryTarget::Sources => {
                self.sources_open = !self.sources_open;
                self.overlay_page = 0;
                self.clear_until = None;
            }
            HistoryTarget::DismissOverlay => self.dismiss_overlay(),
            HistoryTarget::PageOverlay(next) => {
                self.overlay_page = if next {
                    self.overlay_page.saturating_add(1)
                } else {
                    self.overlay_page.saturating_sub(1)
                }
            }
            HistoryTarget::Recipient(key) => {
                if self
                    .phones
                    .iter()
                    .any(|p| p.key == key && p.can_receive_file())
                    && let Some(pick) = self.recipients.as_mut()
                    && pick.keys.contains(&key)
                {
                    if pick.checked.contains(&key) {
                        pick.checked.retain(|id| *id != key);
                    } else {
                        pick.checked.push(key);
                    }
                }
            }
            HistoryTarget::Device(key) if self.phone_title(key).is_some() => {
                self.dismiss_overlay();
                self.device = Some(key);
                self.selected = None;
                self.hovered = None;
                self.clear_until = None;
                self.set_filters(Filter::Phone, self.content);
            }
            HistoryTarget::Filter(filter) => {
                self.dismiss_overlay();
                self.device = None;
                self.clear_until = None;
                self.set_filters(filter, self.content);
            }
            HistoryTarget::Content(content) => {
                let next = (self.content != Some(content)).then_some(content);
                self.set_filters(self.filter, next);
            }
            HistoryTarget::Row(id) if self.visible(id) => self.selected = Some(id),
            HistoryTarget::Expand(id) if self.visible(id) => {
                let record = self.record_mut(id)?;
                if record.entry.kind == "text" && record.expanded.take().is_none() {
                    return Some(HistoryAction::LoadText(id));
                }
            }
            HistoryTarget::TextPage { row, forward } if self.visible(row) => {
                let text = self.record_mut(row)?.expanded.as_mut()?;
                if forward {
                    let end = text.end();
                    if end < text.text.len() {
                        text.offsets.push(end);
                    }
                } else {
                    text.offsets.pop();
                }
            }
            HistoryTarget::Action(HistoryAction::Clear(source)) if self.can_clear(source) => {
                if self.clear_until.take().is_some_and(|limit| now < limit) {
                    return Some(HistoryAction::Clear(source));
                }
                self.clear_until = Some(now + CONFIRM_TIMEOUT);
            }
            HistoryTarget::Tip(id) => {
                let action = match self.tip(id)?.action? {
                    TipAction::Reconnect => HistoryAction::Retry,
                    TipAction::ViewUpdate => HistoryAction::OpenUpdate,
                    TipAction::ChangeReceiveFolder => HistoryAction::ChangeReceiveFolder,
                };
                return self.can_activate(action).then_some(action);
            }
            HistoryTarget::CancelBatch(task) => {
                let action = HistoryAction::CancelUpload(task);
                return self.can_activate(action).then_some(action);
            }
            HistoryTarget::CardRow(card, index) => {
                let card = self.card(card)?;
                let action = match card.row_action(index)? {
                    RowAction::Reselect => HistoryAction::ReselectFiles(card.task, index),
                    _ if card.per_item => HistoryAction::RetryItem(card.task, index),
                    _ => HistoryAction::RetryFile(card.task),
                };
                return self.can_activate(action).then_some(action);
            }
            HistoryTarget::Action(action) if self.can_activate(action) => return Some(action),
            _ => {}
        }
        None
    }

    /// Never clear hidden kinds. The store clears an entire source at once.
    pub fn can_clear(&self, source: Source) -> bool {
        self.content.is_none()
            && self.filter == source_filter(source)
            && !self.list(source).records.is_empty()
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
        self.sent
            .retain(|&(id, _, mark)| id != row || mark != SendMark::Sent);
    }

    pub fn clear_file_hint(&mut self) {
        self.file_hint = None;
    }

    /// The hint shown under its row, while that row still has the same content.
    pub fn current_file_hint(&self) -> Option<FileHint> {
        self.file_hint_row().map(|(_, hint)| hint)
    }

    pub fn file_hint_row(&self) -> Option<(HistoryRowId, FileHint)> {
        let (id, revision, hint) = self.file_hint?;
        (self.record(id)?.revision == revision).then_some((id, hint))
    }

    fn can_activate(&self, action: HistoryAction) -> bool {
        let card = |id: u64| self.cards.iter().map(|e| &e.card).find(|c| c.task == id);
        match action {
            HistoryAction::OpenFile(target) => self.local_file(target).is_some(),
            HistoryAction::LoadText(id) | HistoryAction::CopySelection { row: id, .. } => {
                self.visible(id) && self.entry(id).is_some_and(|e| e.kind == "text")
            }
            HistoryAction::ImageGroup(id, action) => {
                let group = self.image_group(id);
                self.visible(id)
                    && group.last() == Some(&id.id)
                    && match action {
                        ImageGroupAction::Copy => id.source == Source::Phone && group.len() > 1,
                        ImageGroupAction::Send => {
                            id.source == Source::Pc
                                && group.len() > 1
                                && self.send_mark_for(id) != Some(SendMark::Sending)
                        }
                        ImageGroupAction::Originals => id.source == Source::Pc,
                    }
            }
            HistoryAction::Copy(id) | HistoryAction::Delete(id) => self.visible(id),
            HistoryAction::RevealFile(id) => self.visible(id) && self.can_reveal_file(id),
            // A second click while the phone has not answered would queue a duplicate.
            HistoryAction::Send(id) => {
                self.can_send(id)
                    && self.visible(id)
                    && self.send_mark_for(id) != Some(SendMark::Sending)
            }
            HistoryAction::Enable(source) => !self.list(source).enabled,
            HistoryAction::RespondToOffer { id, .. } => {
                self.offer(id).is_some_and(|offer| !offer.busy)
            }
            HistoryAction::FileHint(a) => self.current_file_hint().is_some_and(|hint| {
                hint.action() == a
                    || a == FileHintAction::Dismiss
                    || (a == FileHintAction::RetryZip && hint == FileHint::Paste)
                    || (a == FileHintAction::Manual && hint == FileHint::Help)
            }),
            HistoryAction::ConfirmRecipients => self
                .recipients
                .as_ref()
                .is_some_and(|r| !r.checked.is_empty()),
            HistoryAction::ChooseFiles => true,
            HistoryAction::ReselectFiles(id, i) => card(id).is_some_and(|card| {
                card.row_action(i) == Some(RowAction::Reselect)
                    && card.action_enabled(RowAction::Reselect)
            }),
            HistoryAction::RetryFile(id) => card(id).is_some_and(|card| {
                !card.per_item
                    && card
                        .row_action(0)
                        .is_some_and(|a| a != RowAction::Reselect && card.action_enabled(a))
            }),
            HistoryAction::RetryItem(id, i) => card(id).is_some_and(|card| {
                card.per_item
                    && card
                        .row_action(i)
                        .is_some_and(|a| a != RowAction::Reselect && card.action_enabled(a))
            }),
            HistoryAction::RetryAsFile(id, i) => {
                card(id).is_some_and(|card| card.can_act && card.offers_file_retry(i))
            }
            HistoryAction::CancelUpload(id) => {
                card(id).map_or(self.status.upload_id == Some(id), |card| !card.finished)
            }
            HistoryAction::UpdateShortcut(id) => {
                card(id).is_some_and(|card| card.action() == Some(CardAction::UpdateShortcut))
            }
            HistoryAction::Retry => self.status.can_retry,
            HistoryAction::ResumeSync => {
                matches!(self.status.sync_banner, Some(SyncBanner::Paused(_)))
            }
            HistoryAction::OpenSettings
            | HistoryAction::OpenGitHub
            | HistoryAction::ChangeReceiveFolder => true,
            HistoryAction::OpenUpdate => self.update.is_some(),
            HistoryAction::Clear(_) => false,
        }
    }

    fn set_filters(&mut self, filter: Filter, content: Option<ContentFilter>) {
        if (self.filter, self.content) != (filter, content) {
            self.filter = filter;
            self.content = content;
            self.hovered = None;
            self.selected = self.selected.filter(|id| self.visible(*id));
            self.clear_until = None;
        }
    }

    fn list(&self, source: Source) -> &List {
        match source {
            Source::Phone => &self.phone,
            Source::Pc => &self.pc,
        }
    }

    fn record_mut(&mut self, id: HistoryRowId) -> Option<&mut Record> {
        let list = match id.source {
            Source::Phone => &mut self.phone,
            Source::Pc => &mut self.pc,
        };
        list.records
            .iter_mut()
            .find(|record| record.entry.id == id.id)
    }

    fn record(&self, id: HistoryRowId) -> Option<&Record> {
        self.list(id.source)
            .records
            .iter()
            .find(|record| record.entry.id == id.id)
    }
}

fn source_filter(source: Source) -> Filter {
    match source {
        Source::Phone => Filter::Phone,
        Source::Pc => Filter::Pc,
    }
}

/// Offers rebuild only when they switch to receiving. The percentage moves
/// the existing bar in place, so it is not part of the revision.
fn offer_revision(offer: &HistoryOffer) -> u64 {
    u64::from(offer.busy)
}

fn local_now() -> NaiveDateTime {
    chrono::Local::now().naive_local()
}

fn replace(list: &mut List, snapshot: HistoryList, revision: &mut u64) {
    let mut previous = std::mem::take(&mut list.records);
    list.enabled = snapshot.enabled;
    list.records = snapshot
        .entries
        .into_iter()
        .map(|entry| {
            let (revision, expanded) = previous
                .iter_mut()
                .find(|old| {
                    old.entry.id == entry.id
                        && old.entry.created == entry.created
                        && old.entry.observed_ns == entry.observed_ns
                        && old.entry.image_group == entry.image_group
                        && old.entry.kind == entry.kind
                        && old.entry.chars == entry.chars
                        && old.entry.size == entry.size
                        && old.entry.preview == entry.preview
                        && old.entry.files == entry.files
                })
                .map_or_else(
                    || {
                        *revision += 1;
                        (*revision, None)
                    },
                    |old| (old.revision, old.expanded.take()),
                );
            Record {
                entry,
                revision,
                expanded,
            }
        })
        .collect();
}

#[cfg(test)]
mod tests;
