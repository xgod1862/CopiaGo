use super::*;
use crate::stream::batch::{Row, RowState};

fn history(ids: &[i64], enabled: bool) -> HistoryList {
    HistoryList {
        enabled,
        entries: ids
            .iter()
            .map(|&id| Entry {
                id,
                created: "2026-11-24T14:23".into(),
                kind: "text".into(),
                preview: b"synthetic".to_vec(),
                ..Entry::default()
            })
            .collect(),
    }
}

fn row(state: RowState) -> Row {
    Row {
        name: "a.pdf".into(),
        size: 10,
        state,
        reason: None,
    }
}

fn card(task: u64, per_item: bool, finished: bool, rows: Vec<Row>) -> Card {
    Card {
        id: 1,
        task,
        rows,
        note: None,
        per_item,
        finished,
        cancelled: false,
        can_act: true,
    }
}

#[test]
fn clearing_is_offered_only_for_the_filtered_source_and_needs_a_second_click() {
    let start = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_entries(history(&[3, 2, 1], true), history(&[12], true));
    let phone = HistoryTarget::Action(HistoryAction::Clear(Source::Phone));
    let pc = HistoryTarget::Action(HistoryAction::Clear(Source::Pc));
    // "All" mixes both sources, so no clear button exists there.
    assert!(!page.can_clear(Source::Phone));
    assert_eq!(page.activate(phone, start), None);
    assert_eq!(page.clear_deadline(), None);

    page.activate(HistoryTarget::Filter(Filter::Phone), start);
    assert!(page.can_clear(Source::Phone) && !page.can_clear(Source::Pc));
    assert_eq!(page.activate(phone, start), None);
    assert_eq!(page.clear_deadline(), Some(start + CONFIRM_TIMEOUT));
    assert_eq!(page.activate(phone, start + CONFIRM_TIMEOUT), None);
    // Switching the filter drops a pending confirmation.
    page.activate(HistoryTarget::Filter(Filter::Pc), start);
    assert_eq!(page.clear_deadline(), None);
    assert_eq!(page.activate(phone, start), None);
    assert_eq!(page.activate(pc, start), None);
    assert_eq!(
        page.activate(pc, start + Duration::from_secs(2)),
        Some(HistoryAction::Clear(Source::Pc))
    );
    assert_eq!(page.clear_deadline(), None);
    assert_eq!(page.activate(pc, start), None);
    assert!(page.expire_confirmation(start + CONFIRM_TIMEOUT));
}

#[test]
fn hovering_reveals_actions_without_moving_the_keyboard_row() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut pc = history(&[21, 20], true);
    pc.entries[1].kind = "pc_files".into();
    page.set_entries(history(&[5, 4], true), pc);
    page.move_selection(0);
    let selected = page.selected();
    assert!(selected.is_some());
    for (source, id) in [(Source::Phone, 4), (Source::Pc, 20)] {
        let other = HistoryRowId { source, id };
        assert!(page.hover(Some(HistoryTarget::Row(other))));
        assert_eq!(page.hovered(), Some(other));
        // Moving onto the row's own action keeps the actions shown.
        assert!(!page.hover(Some(HistoryTarget::Action(HistoryAction::Copy(other)))));
        assert_eq!(page.selected(), selected);
        assert!(page.hover(None));
        assert_eq!(page.selected(), selected);
        let send = HistoryAction::Send(other);
        if source == Source::Pc {
            assert_eq!(page.activate(HistoryTarget::Action(send), now), Some(send));
            page.show_file_hint(other, FileHint::Unzip);
            assert_eq!(page.file_hint_row(), Some((other, FileHint::Unzip)));
        } else {
            assert_eq!(page.activate(HistoryTarget::Action(send), now), None);
        }
    }
}

#[test]
fn file_hint_actions_follow_the_sent_row_not_the_selection() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut pc = history(&[21, 20], true);
    pc.entries[0].kind = "pc_files".into();
    page.set_entries(HistoryList::default(), pc);
    let id = HistoryRowId {
        source: Source::Pc,
        id: 21,
    };
    assert_eq!(page.current_file_hint(), None);
    let setup = HistoryAction::FileHint(FileHintAction::Setup);
    let enable = HistoryAction::FileHint(FileHintAction::Enable);
    assert_eq!(page.activate(HistoryTarget::Action(enable), now), None);
    page.sending(id);
    assert_eq!(
        page.activate(HistoryTarget::Action(HistoryAction::Send(id)), now),
        None
    );
    page.sent(id);
    let retry = HistoryTarget::Action(HistoryAction::FileHint(FileHintAction::RetryZip));
    page.show_file_hint(id, FileHint::Paste);
    assert_eq!(
        page.activate(retry, now),
        Some(HistoryAction::FileHint(FileHintAction::RetryZip))
    );
    page.show_file_hint(id, FileHint::Unzip);
    assert_eq!(page.activate(retry, now), None);
    assert_eq!(
        page.activate(HistoryTarget::Action(setup), now),
        Some(setup)
    );
    page.show_file_hint(id, FileHint::Setup);
    // The hint stays usable when the keyboard row is elsewhere.
    page.move_selection(-1);
    assert_ne!(page.selected(), Some(id));
    assert_eq!(
        page.activate(HistoryTarget::Action(enable), now),
        Some(enable)
    );
    page.sending(id);
    assert_eq!(page.current_file_hint(), None);
    for mark in [SendMark::Sent, SendMark::Saved, SendMark::Sending] {
        page.mark_send(id, mark);
        page.show_file_hint(id, FileHint::Paste);
        assert!(page.sent.is_some());
        page.clear_send_target();
        assert!(page.sent.is_none());
        assert_eq!(page.current_file_hint(), None);
        assert_eq!(page.activate(retry, now), None);
    }
}

#[test]
fn filters_hide_rows_and_keyboard_selection_walks_the_visible_stream() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_entries(history(&[2, 1], true), history(&[11], true));
    page.move_selection(0);
    let newest = page.selected().unwrap();
    page.move_selection(-1);
    assert_ne!(page.selected(), Some(newest));
    page.activate(HistoryTarget::Filter(Filter::Pc), now);
    assert!(page.selected().is_none_or(|id| id.source == Source::Pc));
    assert!(page.stream().iter().all(|item| !matches!(
        item.key,
        Key::Entry {
            source: stream::Source::Phone,
            ..
        }
    )));
}

#[test]
fn every_failed_row_of_a_finished_batch_can_be_retried() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    page.upsert_card(card(
        7,
        true,
        true,
        vec![
            row(RowState::Saved),
            row(RowState::Failed),
            row(RowState::Failed),
        ],
    ));
    assert_eq!(page.activate(HistoryTarget::CardRow(1, 0), now), None);
    assert_eq!(
        page.activate(HistoryTarget::CardRow(1, 1), now),
        Some(HistoryAction::RetryItem(7, 1))
    );
    assert_eq!(
        page.activate(HistoryTarget::CardRow(1, 2), now),
        Some(HistoryAction::RetryItem(7, 2))
    );
}

#[test]
fn rows_wait_for_the_batch_to_finish_and_rejected_names_reselect() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    page.upsert_card(card(
        7,
        true,
        false,
        vec![
            row(RowState::Failed),
            row(RowState::Sending {
                acknowledged: 1,
                bytes_per_second: 0,
            }),
        ],
    ));
    assert_eq!(page.activate(HistoryTarget::CardRow(1, 0), now), None);
    page.upsert_card(card(
        7,
        true,
        true,
        vec![row(RowState::Rejected), row(RowState::NotStarted)],
    ));
    assert_eq!(
        page.activate(HistoryTarget::CardRow(1, 0), now),
        Some(HistoryAction::ChooseFiles)
    );
}

#[test]
fn a_single_file_retries_the_whole_send() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    page.upsert_card(card(9, false, true, vec![row(RowState::Failed)]));
    assert_eq!(
        page.activate(HistoryTarget::CardRow(1, 0), now),
        Some(HistoryAction::RetryFile(9))
    );
}

#[test]
fn connection_changes_add_tips_and_the_banner_waits_for_a_grace_period() {
    let start = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    let connected = HistoryStatus {
        connection: Status::Connected,
        ..HistoryStatus::default()
    };
    page.set_status(connected.clone());
    page.set_status(HistoryStatus {
        connection: Status::Connecting,
        ..HistoryStatus::default()
    });
    let tips = |page: &HistoryPage| {
        page.stream()
            .iter()
            .filter(|item| matches!(item.key, Key::Tip(_)))
            .count()
    };
    assert_eq!(tips(&page), 1);
    let since = page.disconnected_at.unwrap();
    assert!(page.banner(since).is_none());
    assert!(page.banner(since + Duration::from_secs(4)).is_some());
    page.set_status(connected);
    assert_eq!(tips(&page), 2);
    assert!(page.banner(start + Duration::from_secs(60)).is_none());
}

#[test]
fn one_update_tip_follows_the_download_in_place() {
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut update = UpdateState::available("1.2.0", crate::settings_page::UpdatePackage::Page, 0);
    page.set_update(Some(&update));
    let first = page.stream();
    assert_eq!(first.len(), 2);
    update.stage = UpdateStage::Ready;
    page.set_update(Some(&update));
    let second = page.stream();
    assert_eq!(second.len(), 2);
    assert_eq!(first[1].key, second[1].key);
    assert_ne!(first[1].revision, second[1].revision);
    page.set_update(None);
    assert!(page.stream().is_empty());
}
