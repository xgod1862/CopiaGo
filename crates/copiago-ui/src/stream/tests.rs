use chrono::{NaiveDate, NaiveDateTime};
use copiago_core::i18n::{Language, tr};

use super::batch::{Card, CardAction, Row, RowAction, RowState, Slot};
use super::*;

fn at(text: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
}

fn entry(source: Source, id: i64, created: &'static str) -> EntryRef<'static> {
    EntryRef {
        source,
        id,
        created,
        observed_ns: 0,
        revision: 0,
    }
}

fn keys(items: &[Item]) -> Vec<Key> {
    items.iter().map(|item| item.key).collect()
}

fn phone(id: i64) -> Key {
    Key::Entry {
        source: Source::Phone,
        id,
    }
}

fn pc(id: i64) -> Key {
    Key::Entry {
        source: Source::Pc,
        id,
    }
}

fn minute_of(text: &str) -> Key {
    Key::Time(at(text).and_utc().timestamp() / 60)
}

#[test]
fn merges_sources_by_id_and_labels_only_gaps() {
    let entries = [
        entry(Source::Pc, 3, "2026-12-17 10:03"),
        entry(Source::Phone, 1, "2026-12-17 10:00"),
        entry(Source::Phone, 2, "2026-12-17 10:02"),
        entry(Source::Phone, 4, "2026-12-17 10:20"),
    ];
    let stream = build(entries, &[], Filter::All);
    assert_eq!(
        keys(&stream),
        [
            minute_of("2026-12-17 10:00"),
            phone(1),
            phone(2),
            pc(3),
            minute_of("2026-12-17 10:20"),
            phone(4),
        ]
    );
}

#[test]
fn a_new_day_always_gets_a_label() {
    let entries = [
        entry(Source::Phone, 1, "2026-12-16 23:58"),
        entry(Source::Phone, 2, "2026-12-17 00:01"),
    ];
    let stream = build(entries, &[], Filter::All);
    assert_eq!(
        stream
            .iter()
            .filter(|i| matches!(i.key, Key::Time(_)))
            .count(),
        2
    );
}

#[test]
fn filter_hides_the_other_side_but_keeps_centered_tips() {
    let entries = [
        entry(Source::Phone, 1, "2026-12-17 10:00"),
        entry(Source::Pc, 2, "2026-12-17 10:01"),
    ];
    let events = [
        EventRef {
            key: Key::Tip(7),
            at: at("2026-12-17 10:02"),
            revision: 0,
        },
        EventRef {
            key: Key::Batch(9),
            at: at("2026-12-17 10:03"),
            revision: 0,
        },
    ];
    let stream = build(entries, &events, Filter::Phone);
    assert_eq!(
        keys(&stream),
        [minute_of("2026-12-17 10:00"), phone(1), Key::Tip(7)]
    );
}

#[test]
fn events_follow_entries_of_the_same_minute_and_precede_later_ones() {
    let entries = [
        entry(Source::Phone, 1, "2026-12-17 10:00"),
        entry(Source::Phone, 2, "2026-12-17 10:04"),
    ];
    let events = [
        EventRef {
            key: Key::Tip(1),
            at: at("2026-12-17 10:00"),
            revision: 0,
        },
        EventRef {
            key: Key::Tip(2),
            at: at("2026-12-17 10:02"),
            revision: 0,
        },
    ];
    let stream = build(entries, &events, Filter::All);
    assert_eq!(
        keys(&stream)[1..],
        [phone(1), Key::Tip(1), Key::Tip(2), phone(2)]
    );
}

#[test]
fn history_off_still_shows_session_events() {
    let events = [EventRef {
        key: Key::Batch(1),
        at: at("2026-12-17 10:00"),
        revision: 3,
    }];
    let stream = build([], &events, Filter::All);
    assert_eq!(
        keys(&stream),
        [minute_of("2026-12-17 10:00"), Key::Batch(1)]
    );
}

#[test]
fn reconcile_only_touches_what_changed() {
    let old = [
        Item {
            key: Key::Tip(1),
            revision: 0,
            side: None,
            at: None,
        },
        Item {
            key: Key::Batch(2),
            revision: 1,
            side: Some(Source::Pc),
            at: None,
        },
        Item {
            key: Key::Tip(3),
            revision: 0,
            side: None,
            at: None,
        },
    ];
    let mut new = old.to_vec();
    new[1].revision = 2;
    new.remove(0);
    new.push(Item {
        key: Key::Tip(4),
        revision: 0,
        side: None,
        at: None,
    });
    assert_eq!(
        reconcile(&old, &new),
        [
            Change::Remove {
                key: Key::Tip(1),
                from: 0
            },
            Change::Keep {
                key: Key::Batch(2),
                to: 0,
                repaint: true
            },
            Change::Keep {
                key: Key::Tip(3),
                to: 1,
                repaint: false
            },
            Change::Insert {
                key: Key::Tip(4),
                at: 2
            },
        ]
    );
}

#[test]
fn time_labels_keep_the_clock_time() {
    let today = NaiveDate::from_ymd_opt(2026, 12, 17).unwrap();
    let zh = Language::ZhCn;
    assert_eq!(time_label(at("2026-12-17 15:20"), today, zh), "15:20");
    assert_eq!(time_label(at("2026-12-16 09:05"), today, zh), "昨天 09:05");
    assert_eq!(
        time_label(at("2026-12-14 09:05"), today, zh),
        "12月14日 09:05"
    );
    assert_eq!(
        time_label(at("2025-12-14 09:05"), today, zh),
        "2025年12月14日 09:05"
    );
    assert_eq!(
        time_label(at("2026-12-14 09:05"), today, Language::En),
        "12/14 09:05"
    );
}

#[test]
fn long_text_folds_after_four_lines() {
    assert_eq!(fold_text(4, Some(80), false, false).toggle, None);
    assert!(fold_text(2, Some(500), false, true).toggle.is_some());
    assert!(fold_text(1, None, true, false).toggle.is_some());
    let folded = fold_text(6, Some(182), false, true);
    assert_eq!(folded.visible_lines, Some(4));
    assert_eq!(
        folded.toggle.unwrap().render(Language::ZhCn),
        "展开全部 · 共 182 字"
    );
    let open = fold_text(6, Some(182), true, false);
    assert_eq!(open.visible_lines, None);
    assert_eq!(open.toggle.unwrap().render(Language::ZhCn), "收起");
}

#[test]
fn preparation_starts_with_the_first_row_not_the_last() {
    let card = card(vec![row("a", 0, RowState::Preparing); 128], false);
    assert_eq!(card.current(), Some(0));
    assert!(zh(card.header()).contains("第 1 / 128 个"));
}

#[test]
fn banner_waits_out_a_quick_reconnect() {
    assert_eq!(Banner::disconnected(2), None);
    let banner = Banner::disconnected(3).unwrap();
    assert_eq!(
        banner.text.render(Language::ZhCn),
        "iPhone 已断开，正在自动重连"
    );
    assert_eq!(
        Banner::disconnected(185)
            .unwrap()
            .text
            .render(Language::ZhCn),
        "iPhone 已断开 3 分钟，正在重连"
    );
}

const MIB: u64 = 1 << 20;

fn row(name: &str, size: u64, state: RowState) -> Row {
    Row {
        #[cfg(windows)]
        local_file: None,
        name: name.to_owned(),
        photos: false,
        size,
        state,
        reason: None,
    }
}

fn card(rows: Vec<Row>, finished: bool) -> Card {
    Card {
        id: 1,
        task: 1,
        rows,
        note: None,
        per_item: true,
        retry_zip: false,
        update_shortcut: false,
        #[cfg(windows)]
        origin: None,
        finished,
        cancelled: false,
        can_act: true,
    }
}

fn zh(message: copiago_core::i18n::Message) -> String {
    message.render(Language::ZhCn).into_owned()
}

#[test]
fn an_active_batch_lists_every_file_with_its_own_state() {
    let card = card(
        vec![
            row("行程单.pdf", 2 * MIB, RowState::Saved),
            row(
                "合影.jpg",
                4 * MIB,
                RowState::Sending {
                    acknowledged: MIB,
                    bytes_per_second: 4 * MIB,
                },
            ),
            row("发票.pdf", MIB / 2, RowState::Queued),
        ],
        false,
    );
    assert_eq!(zh(card.header()), "逐个存到 iPhone · 第 2 / 3 个");
    assert_eq!(card.slot(&card.rows[0]), Slot::Saved);
    assert_eq!(card.slot(&card.rows[1]), Slot::Percent(25));
    assert_eq!(zh(card.detail(&card.rows[1])), "1.0 MB / 4.0 MB · 4.0 MB/s");
    assert_eq!(zh(card.detail(&card.rows[2])), "512 KB");
    assert_eq!(card.action(), Some(CardAction::Cancel));
    assert_eq!(card.summary(), None);
}

#[test]
fn a_single_file_uses_the_same_card() {
    let mut single = card(vec![row("报价单.xlsx", MIB, RowState::Waiting)], false);
    assert_eq!(zh(single.header()), "已发送，等待 iPhone 确认保存");
    assert_eq!(single.action(), Some(CardAction::StopWaiting));
    single.rows[0].state = RowState::Saved;
    single.finished = true;
    assert_eq!(zh(single.header()), "已保存到 iPhone");
    assert_eq!(single.summary(), None);
    assert_eq!(single.action(), None);
}

#[test]
fn a_finished_batch_summarises_only_nonzero_counts() {
    let mut finished = card(
        vec![
            row("a", 1, RowState::Saved),
            row("b", 1, RowState::Saved),
            row("c", 1, RowState::Failed),
            row("d", 1, RowState::NotStarted),
            row("e", 1, RowState::NotStarted),
        ],
        true,
    );
    assert_eq!(zh(finished.header()), "部分已保存，请核对后重试");
    assert_eq!(
        zh(finished.summary().unwrap()),
        "已保存 2 · 失败 1 · 未开始 2"
    );
    assert_eq!(
        finished.slot(&finished.rows[2]),
        Slot::Action(RowAction::Retry)
    );
    assert!(finished.action_enabled(RowAction::Retry));
    finished.can_act = false;
    assert!(!finished.action_enabled(RowAction::Retry));
}

#[test]
fn unconfirmed_rows_warn_before_retry() {
    let finished = card(
        vec![
            row("a", 1, RowState::Saved),
            row("b", 1, RowState::Unconfirmed),
        ],
        true,
    );
    assert_eq!(
        finished.slot(&finished.rows[1]),
        Slot::Action(RowAction::RetryAnyway)
    );
    assert_eq!(
        zh(finished.summary().unwrap()),
        "先核对「照片」或「我的 iPhone → 下载 → CopiaGo」，只重试缺失项，以免重复保存。 · 已保存 1 · 未确认 1"
    );
}

#[test]
fn only_unsaved_album_rows_offer_an_explicit_files_retry() {
    let mut single = card(vec![row("clip.mp4", 12, RowState::SaveFailed)], true);
    assert!(!single.offers_file_retry(0));
    single.rows[0].photos = true;
    for state in [
        RowState::Failed,
        RowState::NotStarted,
        RowState::SaveFailed,
        RowState::Unconfirmed,
        RowState::SaveUnconfirmed,
    ] {
        single.rows[0].state = state;
        assert!(single.offers_file_retry(0));
        assert!(!single.offers_file_retry(1));
        if matches!(state, RowState::Unconfirmed | RowState::SaveUnconfirmed) {
            assert!(zh(single.summary().unwrap()).contains("先核对"));
        }
    }
    single.finished = false;
    assert!(!single.offers_file_retry(0));
    single.finished = true;
    single.rows[0].state = RowState::Rejected;
    assert!(!single.offers_file_retry(0));
    single.rows[0].state = RowState::Saved;
    assert!(!single.offers_file_retry(0));
    assert_eq!(zh(single.header()), "已存入相册");
}

#[test]
fn save_receipts_and_transport_results_offer_different_recovery() {
    let mut result = card(vec![row("a", 1, RowState::Unconfirmed)], true);
    assert_eq!(zh(result.header()), "发送结果未确认");
    result.rows[0].state = RowState::SaveUnconfirmed;
    assert_eq!(zh(result.header()), "已发送，保存未确认");
    assert_eq!(result.row_action(0), Some(RowAction::RetryAnyway));
    result.rows.push(row("b", 2, RowState::NotStarted));
    assert_eq!(zh(result.header()), "发送结果未确认");
    assert_eq!(zh(result.detail(&result.rows[0])), "已发送，保存未确认");
    result.rows.pop();
    result.per_item = false;
    assert_eq!(result.row_action(0), Some(RowAction::Reselect));
    result.rows[0].state = RowState::SaveFailed;
    assert_eq!(zh(result.header()), "保存失败");
    assert_eq!(result.row_action(0), Some(RowAction::Retry));
    assert_eq!(result.action(), None);
    result.rows[0].state = RowState::Failed;
    assert_eq!(zh(result.header()), "发送失败");
    result.update_shortcut = true;
    assert_eq!(result.action(), Some(CardAction::UpdateShortcut));
    assert_eq!(zh(result.action().unwrap().label()), "扫码更新");
}

#[test]
fn a_rejected_name_asks_for_another_file_even_offline() {
    let mut rejected = card(
        vec![
            Row {
                reason: Some(copiago_core::i18n::message!(
                    "快捷指令不支持此文件名，请重命名后重新选择"
                )),
                ..row("Q1#终稿?.docx", 1, RowState::Rejected)
            },
            row("b", 1, RowState::NotStarted),
        ],
        true,
    );
    rejected.can_act = false;
    assert_eq!(zh(rejected.header()), "发送失败");
    assert_eq!(
        rejected.slot(&rejected.rows[0]),
        Slot::Action(RowAction::Reselect)
    );
    assert!(rejected.action_enabled(RowAction::Reselect));
    assert!(!rejected.action_enabled(RowAction::Retry));
    assert_eq!(
        zh(rejected.detail(&rejected.rows[0])),
        "快捷指令不支持此文件名，请重命名后重新选择"
    );
}

#[test]
fn a_cancelled_send_says_so() {
    let mut cancelled = card(
        vec![
            row("a", 1, RowState::NotStarted),
            row("b", 1, RowState::NotStarted),
        ],
        true,
    );
    cancelled.cancelled = true;
    assert_eq!(zh(cancelled.header()), "已取消发送");
    assert_eq!(zh(cancelled.detail(&cancelled.rows[0])), "已取消发送");
}

#[test]
fn progress_never_claims_completion_early() {
    let sending = card(
        vec![row(
            "a",
            1000,
            RowState::Sending {
                acknowledged: 999,
                bytes_per_second: 1,
            },
        )],
        false,
    );
    assert_eq!(sending.slot(&sending.rows[0]), Slot::Percent(99));
}

/// Every Chinese source string in the stream model must have an English
/// translation, so the panel never mixes languages.
#[test]
fn every_stream_string_is_translated() {
    let sources = [
        include_str!("../stream.rs"),
        include_str!("batch.rs"),
        include_str!("text.rs"),
    ];
    let mut missing = Vec::new();
    for source in sources {
        for macro_name in ["message!(", "tr!("] {
            for chunk in source.split(macro_name).skip(1) {
                let mut rest = chunk.trim_start();
                if macro_name == "tr!(" {
                    // Skip the language argument.
                    rest = rest.split_once(',').map_or("", |(_, r)| r).trim_start();
                }
                let Some(literal) = rest.strip_prefix('"').and_then(|r| r.split('"').next()) else {
                    continue;
                };
                if literal
                    .chars()
                    .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
                    && tr!(Language::En, literal) == literal
                {
                    missing.push(literal.to_owned());
                }
            }
        }
    }
    for literal in [
        "昨天 {time}",
        "{month}月{day}日 {time}",
        "{year}年{month}月{day}日 {time}",
    ] {
        if tr!(Language::En, literal) == literal {
            missing.push(literal.to_owned());
        }
    }
    assert!(missing.is_empty(), "missing English: {missing:?}");
}

/// The panel looks labels up from tables, so check every Chinese literal in
/// its code, not only macro arguments. Comments and tests are not scanned.
#[test]
fn every_panel_string_is_translated() {
    let sources = [
        include_str!("../history.rs"),
        include_str!("../panel.rs"),
        include_str!("../panel/card.rs"),
        include_str!("../panel/chrome.rs"),
        include_str!("../panel/items.rs"),
        include_str!("../panel/widgets.rs"),
        include_str!("../../../copiago-app/src/gui/file_send/card.rs"),
        include_str!("../settings_page/view/form.rs"),
    ];
    // Language names are shown in their own language.
    let native = ["简体中文"];
    let mut missing = Vec::new();
    for source in sources {
        for line in source.lines() {
            let code = line.split("//").next().unwrap_or_default();
            for (i, literal) in code.split('"').enumerate() {
                if i % 2 == 1
                    && literal
                        .chars()
                        .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
                    && !native.contains(&literal)
                    && tr!(Language::En, literal) == literal
                {
                    missing.push(literal.to_owned());
                }
            }
        }
    }
    assert!(missing.is_empty(), "missing English: {missing:?}");
}

#[test]
fn a_clipboard_paste_is_sent_not_saved() {
    let pasted = card(vec![row("a.pdf", 1, RowState::Delivered)], true);
    assert_eq!(zh(pasted.header()), "已发送到 iPhone");
    assert_eq!(
        pasted.slot(&pasted.rows[0]),
        Slot::Text(copiago_core::i18n::message!("已发送"))
    );
}

#[test]
fn an_unopened_file_shows_no_size() {
    let queued = card(vec![row("a.pdf", 0, RowState::Queued)], false);
    assert_eq!(zh(queued.detail(&queued.rows[0])), "");
}

#[test]
fn mixed_sources_sort_by_observation_before_insert_id() {
    let stamp = "2026-12-20T12:00";
    let mut image = entry(Source::Phone, 103, stamp);
    image.observed_ns = 1;
    let mut text = entry(Source::Pc, 102, stamp);
    text.observed_ns = 2;
    let rows = build(
        [text, image, entry(Source::Phone, 101, stamp)],
        &[],
        Filter::All,
    );
    assert_eq!(keys(&rows)[1..], [phone(101), phone(103), pc(102)]);
}

#[test]
fn pc_history_distinguishes_recording_from_browsing_old_copies() {
    let paused = pc_history_hint(false, false);
    assert_eq!(
        paused.render(Language::ZhCn),
        "电脑历史已关闭，可在设置中开启"
    );
    assert_eq!(
        paused.render(Language::En),
        "PC history is off. Turn it on in Settings."
    );
    assert_eq!(
        pc_history_hint(false, true).render(Language::En),
        "PC clipboard history is off"
    );
    assert_eq!(
        pc_history_hint(true, true).render(Language::ZhCn),
        "电脑历史已开启，复制内容后可在这里查看"
    );
    assert_eq!(
        pc_history_hint(true, false).render(Language::En),
        "History on · encrypted on this PC"
    );
    assert_eq!(tr!(Language::En, "使用电脑历史"), "Use PC history");
}

#[test]
fn reconnect_action_retries_now_in_both_languages() {
    assert_eq!(retry_label(false), "继续连接");
    let label = TipAction::Reconnect.label();
    assert_eq!(label.render(Language::ZhCn), "立即重试");
    assert_eq!(label.render(Language::En), "Retry now");
}
