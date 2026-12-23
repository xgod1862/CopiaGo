//! Platform-independent model of the popup's conversation stream.
//!
//! The stream merges both clipboard histories with session events in chat
//! order, oldest first. Every item keeps a stable [`Key`] and a revision, so a
//! view can insert, remove and update single items instead of repainting the
//! page. Session events (tips, file batches, incoming offers) live only in
//! memory and never depend on history being enabled.

pub mod batch;
mod reconcile;
mod text;

pub use reconcile::{Change, reconcile};
pub use text::{TextFold, fold_text, human_size, time_label};

use chrono::NaiveDateTime;
use copiago_core::i18n::{Message, message};

/// The device a clip came from. Mirrors `copiago_core::history::Source`,
/// which exists only on Windows, so this model builds and tests everywhere.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Source {
    Phone,
    Pc,
}

#[cfg(windows)]
impl From<copiago_core::history::Source> for Source {
    fn from(source: copiago_core::history::Source) -> Self {
        match source {
            copiago_core::history::Source::Phone => Self::Phone,
            copiago_core::history::Source::Pc => Self::Pc,
        }
    }
}

/// Insert a time label only when two neighbours are at least this far apart.
pub const TIME_GAP_MINUTES: i64 = 5;

/// The segmented filter in the header.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Filter {
    #[default]
    All,
    Phone,
    Pc,
}

impl Filter {
    /// Centered items belong to no side and stay visible under every filter.
    pub fn admits(self, side: Option<Source>) -> bool {
        match (self, side) {
            (Self::All, _) | (_, None) => true,
            (Self::Phone, Some(side)) => side == Source::Phone,
            (Self::Pc, Some(side)) => side == Source::Pc,
        }
    }
}

/// Stable identity of one stream item across rebuilds.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Key {
    Entry {
        source: Source,
        id: i64,
    },
    /// A time label, identified by the minute of the item it introduces.
    Time(i64),
    Tip(u64),
    Batch(u64),
    Offer(u64),
}

/// One stored history entry as the stream needs it. `id` grows across both
/// sources because both lists share one table, so it orders entries exactly.
#[derive(Clone, Copy, Debug)]
pub struct EntryRef<'a> {
    pub source: Source,
    pub id: i64,
    pub observed_ns: i64,
    /// `created` from the history store, local time to the minute.
    pub created: &'a str,
    pub revision: u64,
}

/// A session-only item. Tips are centered and belong to no side.
#[derive(Clone, Copy, Debug)]
pub struct EventRef {
    pub key: Key,
    pub at: NaiveDateTime,
    pub revision: u64,
}

impl EventRef {
    fn side(&self) -> Option<Source> {
        match self.key {
            Key::Entry { source, .. } => Some(source),
            Key::Batch(_) => Some(Source::Pc),
            Key::Offer(_) => Some(Source::Phone),
            Key::Tip(_) | Key::Time(_) => None,
        }
    }
}

/// One positioned item of the visible stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Item {
    pub key: Key,
    pub revision: u64,
    pub side: Option<Source>,
    pub at: Option<NaiveDateTime>,
}

/// Builds the visible stream, oldest first, with time labels between gaps.
///
/// Entries are ordered by observation time, then id for ties and legacy rows. Events are placed by time; an event in the same
/// minute as an entry follows it, since events are recorded as they happen.
/// Entries whose time cannot be parsed keep their relative order and never start a
/// time label of their own.
pub fn build<'a>(
    entries: impl IntoIterator<Item = EntryRef<'a>>,
    events: &[EventRef],
    filter: Filter,
) -> Vec<Item> {
    let mut ordered: Vec<_> = entries
        .into_iter()
        .filter(|entry| filter.admits(Some(entry.source)))
        .collect();
    ordered.sort_by_key(|entry| (entry.observed_ns, entry.id));
    let entries = ordered.into_iter().map(|entry| Item {
        key: Key::Entry {
            source: entry.source,
            id: entry.id,
        },
        revision: entry.revision,
        side: Some(entry.source),
        at: parse_created(entry.created),
    });
    let mut events: Vec<_> = events
        .iter()
        .filter(|event| filter.admits(event.side()))
        .map(|event| Item {
            key: event.key,
            revision: event.revision,
            side: event.side(),
            at: Some(event.at),
        })
        .collect();
    events.sort_by_key(|item| item.at);

    let mut merged = Vec::with_capacity(entries.len() + events.len());
    let mut events = events.into_iter().peekable();
    let mut last_entry_at = None;
    for entry in entries {
        if entry.at.is_some() {
            last_entry_at = entry.at;
        }
        let bound = entry.at.or(last_entry_at);
        while let Some(event) = events
            .next_if(|event| bound.is_some_and(|bound| minute(event.at.unwrap()) < minute(bound)))
        {
            merged.push(event);
        }
        merged.push(entry);
    }
    merged.extend(events);

    let mut stream = Vec::with_capacity(merged.len() + merged.len() / 4);
    let mut previous: Option<NaiveDateTime> = None;
    for item in merged {
        if let Some(at) = item.at {
            let starts_gap = previous.is_none_or(|before| {
                before.date() != at.date() || minute(at) - minute(before) >= TIME_GAP_MINUTES
            });
            if starts_gap {
                stream.push(Item {
                    key: Key::Time(minute(at)),
                    revision: 0,
                    side: None,
                    at: Some(at),
                });
            }
            previous = Some(at);
        }
        stream.push(item);
    }
    stream
}

fn minute(at: NaiveDateTime) -> i64 {
    at.and_utc().timestamp().div_euclid(60)
}

/// Parses the store's `created` column. Returns `None` for unknown formats.
pub fn parse_created(created: &str) -> Option<NaiveDateTime> {
    ["%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M:%S%.f"]
        .into_iter()
        .find_map(|format| NaiveDateTime::parse_from_str(created, format).ok())
}

/// How a centered tip or the top banner reads.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Tone {
    #[default]
    Info,
    Success,
    Warning,
}

/// The single action a centered tip may offer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TipAction {
    /// Retry the connection now instead of waiting for the next attempt.
    Reconnect,
    ViewUpdate,
    ChangeReceiveFolder,
}

/// Only a background reconnect can be retried immediately. A paused
/// pairing still needs the user to continue the interactive steps.
pub(crate) fn retry_label(reconnecting: bool) -> &'static str {
    if reconnecting {
        "立即重试"
    } else {
        "继续连接"
    }
}

impl TipAction {
    pub fn label(self) -> Message {
        match self {
            Self::Reconnect => message!(retry_label(true)),
            Self::ViewUpdate => message!("查看"),
            Self::ChangeReceiveFolder => message!("更改文件夹"),
        }
    }
}

/// A centered system tip: one sentence and at most one action.
#[derive(Clone, Debug, PartialEq)]
pub struct Tip {
    pub id: u64,
    pub text: Message,
    pub tone: Tone,
    pub action: Option<TipAction>,
}

impl Tip {
    pub fn disconnected(id: u64) -> Self {
        Self {
            id,
            text: message!("iPhone 已断开，正在自动重连"),
            tone: Tone::Warning,
            action: None,
        }
    }

    pub fn reconnected(id: u64) -> Self {
        Self {
            id,
            text: message!("已重新连接 iPhone"),
            tone: Tone::Success,
            action: None,
        }
    }
}

/// The persistent strip under the header for states that block sending.
///
/// It appears only after a grace period, so a quick reconnect leaves just a
/// tip in the stream. Recovery removes it and the caller records a tip.
#[derive(Clone, Debug, PartialEq)]
pub struct Banner {
    pub text: Message,
    pub tone: Tone,
}

/// Wait this long after a disconnect before raising the banner.
pub const BANNER_GRACE_SECONDS: u64 = 3;

impl Banner {
    /// The banner for an iPhone that has been disconnected for `seconds`.
    pub fn disconnected(seconds: u64) -> Option<Self> {
        Self::with_detail(seconds, None)
    }

    pub(crate) fn with_detail(seconds: u64, detail: Option<&Message>) -> Option<Self> {
        if seconds < BANNER_GRACE_SECONDS {
            return None;
        }
        if seconds < 60 {
            return Some(Self {
                text: detail
                    .cloned()
                    .unwrap_or_else(|| message!("iPhone 已断开，正在自动重连")),
                tone: Tone::Warning,
            });
        }
        let minutes = seconds / 60;
        Some(Self {
            text: match detail {
                Some(reason) => message!(
                    "已断开 {minutes} 分钟 · {reason}",
                    minutes = minutes,
                    reason = reason.clone()
                ),
                None => message!("iPhone 已断开 {minutes} 分钟，正在重连", minutes = minutes),
            },
            tone: Tone::Warning,
        })
    }
}

/// The PC tab can still contain past copies when recording is off. In that
/// case the empty-state opt-in is absent, so point to the Settings switch.
pub fn pc_history_hint(recording: bool, empty: bool) -> Message {
    match (recording, empty) {
        (false, true) => message!("电脑剪贴板历史未开启"),
        (false, false) => message!("电脑历史已关闭，可在设置中开启"),
        (true, true) => message!("电脑历史已开启，复制内容后可在这里查看"),
        (true, false) => message!("已开启 · 加密保存在本机"),
    }
}

/// The composer's one-line hint, chosen by what blocks sending.
pub fn composer_hint(connected: bool, sending: bool) -> Message {
    if !connected {
        message!("连接 iPhone 后才能发送文件")
    } else if sending {
        message!("发送中请保持 iPhone 解锁")
    } else {
        message!("在 iPhone 上复制，这里就会出现")
    }
}

#[cfg(test)]
mod tests;
