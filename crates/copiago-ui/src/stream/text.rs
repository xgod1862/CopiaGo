//! Text rules shared by stream items: time labels, sizes and long-text folding.

use chrono::{Datelike, Days, NaiveDate, NaiveDateTime};
use copiago_core::i18n::{Language, Message, message, tr};

/// A long text shows this many lines until the user expands it.
pub const FOLDED_LINES: usize = 4;

/// Time label for a gap in the stream: the clock time today, then "yesterday",
/// then the date. The label always keeps the clock time, unlike history rows.
pub fn time_label(at: NaiveDateTime, today: NaiveDate, language: Language) -> String {
    let time = at.format("%H:%M").to_string();
    let date = at.date();
    if date == today {
        return time;
    }
    if today.checked_sub_days(Days::new(1)) == Some(date) {
        return tr!(language, "昨天 {time}", time = time).into_owned();
    }
    if date.year() == today.year() {
        tr!(
            language,
            "{month}月{day}日 {time}",
            month = date.month(),
            day = date.day(),
            time = time
        )
    } else {
        tr!(
            language,
            "{year}年{month}月{day}日 {time}",
            year = date.year(),
            month = date.month(),
            day = date.day(),
            time = time
        )
    }
    .into_owned()
}

pub fn human_size(bytes: u64) -> String {
    const KIB: u64 = 1 << 10;
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    match bytes {
        GIB.. => format!("{:.1} GB", bytes as f64 / GIB as f64),
        MIB.. => format!("{:.1} MB", bytes as f64 / MIB as f64),
        KIB.. => format!("{:.0} KB", bytes as f64 / KIB as f64),
        _ => format!("{bytes} B"),
    }
}

/// How a text bubble shows its body.
#[derive(Clone, Debug, PartialEq)]
pub struct TextFold {
    /// Lines to draw; `None` draws all of them.
    pub visible_lines: Option<usize>,
    /// The toggle under the text, when it is long enough to fold.
    pub toggle: Option<Message>,
}

/// Folds a text of `lines` measured lines. `chars` is the stored character
/// count, absent for texts too large to count while listing.
pub fn fold_text(lines: usize, chars: Option<usize>, expanded: bool, truncated: bool) -> TextFold {
    if !expanded && !truncated && lines <= FOLDED_LINES {
        return TextFold {
            visible_lines: None,
            toggle: None,
        };
    }
    if expanded {
        return TextFold {
            visible_lines: None,
            toggle: Some(message!("收起")),
        };
    }
    TextFold {
        visible_lines: Some(FOLDED_LINES),
        toggle: Some(match chars {
            Some(count) => message!("展开全部 · 共 {count} 字", count = count),
            None => message!("展开全部"),
        }),
    }
}
