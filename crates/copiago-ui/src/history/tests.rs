use super::*;
use crate::stream::batch::{Row, RowState};

fn history(ids: &[i64], enabled: bool) -> HistoryList {
    HistoryList {
        enabled,
        entries: ids
            .iter()
            .map(|&id| Entry {
                device_key: 0,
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
        local_file: None,
        name: "a.pdf".into(),
        photos: false,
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
        retry_zip: false,
        update_shortcut: false,
        origin: None,
        finished,
        cancelled: false,
        can_act: true,
    }
}

#[test]
fn failed_receipt_offers_a_folder_picker_even_with_history_off() {
    let mut page = HistoryPage::new(Language::En);
    page.set_entries(history(&[], false), history(&[], false));
    page.actionable_notice(
        Message::new("failed"),
        Tone::Warning,
        Some(TipAction::ChangeReceiveFolder),
    );
    let target = HistoryTarget::Tip(page.tips.last().unwrap().tip.id);
    assert_eq!(
        page.activate(target, Instant::now()),
        Some(HistoryAction::ChangeReceiveFolder)
    );
    assert_eq!(
        TipAction::ChangeReceiveFolder.label().render(Language::En),
        "Change folder"
    );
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
fn reveal_file_requires_a_visible_disk_reference_and_never_fires_on_the_row() {
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut phone = history(&[3, 2, 1], true);
    for entry in &mut phone.entries[..2] {
        entry.kind = "file".into();
    }
    phone.entries[0]
        .files
        .push(copiago_core::history::FileItem {
            name: "notes.txt".into(),
            local: copiago_core::files::local::LocalFile::capture(
                &std::env::current_exe().unwrap(),
            ),
        });
    let mut pc = history(&[5, 4], true);
    pc.entries[0].kind = "pc_files".into();
    pc.entries[0].preview = "×2 · 示例.txt".into();
    pc.entries[0].files.push(copiago_core::history::FileItem {
        name: "notes.txt".into(),
        local: copiago_core::files::local::LocalFile::capture(&std::env::current_exe().unwrap()),
    });
    pc.entries[1].kind = "image".into();
    page.set_entries(phone, pc);
    let now = Instant::now();
    for (source, id, available) in [
        (Source::Phone, 1, false),
        (Source::Phone, 2, false),
        (Source::Phone, 3, true),
        (Source::Pc, 4, false),
        (Source::Pc, 5, true),
    ] {
        let row = HistoryRowId { source, id };
        let action = HistoryAction::RevealFile(row);
        let button = HistoryTarget::Action(action);
        assert_eq!(page.activate(HistoryTarget::Row(row), now), None);
        assert_eq!(page.activate(button, now), available.then_some(action));
        if available {
            page.hover(Some(HistoryTarget::Row(row)));
            assert!(!page.hover(Some(button)));
            assert_eq!(page.hovered(), Some(row));
        }
    }
    let pc_button = HistoryTarget::Action(HistoryAction::RevealFile(HistoryRowId {
        source: Source::Pc,
        id: 5,
    }));
    page.activate(HistoryTarget::Filter(Filter::Phone), now);
    assert_eq!(page.activate(pc_button, now), None);
    page.activate(HistoryTarget::Filter(Filter::All), now);
    page.set_entries(history(&[], true), history(&[], true));
    assert_eq!(page.activate(pc_button, now), None);
}

#[test]
fn expand_requests_the_original_text_instead_of_unfolding_the_preview() {
    let mut page = HistoryPage::new(Language::ZhCn);
    let id = HistoryRowId {
        source: Source::Phone,
        id: 5,
    };
    let mut phone = history(&[5], true);
    phone.entries[0].chars = Some(226);
    page.set_entries(phone, HistoryList::default());
    assert_eq!(
        page.activate(HistoryTarget::Expand(id), Instant::now()),
        Some(HistoryAction::LoadText(id))
    );
    assert!(page.text_page(id).is_none());
    let original = format!("{}\r\nCG-END-527", "文".repeat(214));
    page.show_text(id, original.clone());
    assert_eq!(page.text_page(id), Some((original.as_str(), false, false)));
    page.activate(HistoryTarget::Expand(id), Instant::now());
    assert!(page.text_page(id).is_none());
    let long = format!("{}{}尾", "👋".repeat(332), "a\n".repeat(35));
    page.show_text(id, long.clone());
    let first = page.row_revision(id);
    let mut full = String::new();
    while let Some((slice, _, more)) = page.text_page(id) {
        full.push_str(slice);
        if !more {
            break;
        }
        page.activate(
            HistoryTarget::TextPage {
                row: id,
                forward: true,
            },
            Instant::now(),
        );
        assert_ne!(first, page.row_revision(id));
    }
    assert_eq!(full, long);
    page.activate(
        HistoryTarget::TextPage {
            row: id,
            forward: false,
        },
        Instant::now(),
    );
    assert!(page.text_page(id).unwrap().2);
    page.set_entries(history(&[5], true), HistoryList::default());
    assert!(page.text_page(id).is_none());
}

#[test]
fn new_send_retires_older_retry_actions_and_repaints_their_rows() {
    let mut page = HistoryPage::new(Language::ZhCn);
    page.upsert_card(card(
        7,
        true,
        true,
        vec![row(RowState::Unconfirmed), row(RowState::Failed)],
    ));
    let retry = HistoryTarget::CardRow(1, 0);
    assert_eq!(
        page.activate(retry, Instant::now()),
        Some(HistoryAction::RetryItem(7, 0))
    );
    let old = page
        .stream()
        .into_iter()
        .find(|i| i.key == Key::Batch(1))
        .unwrap();
    let mut next = card(8, false, false, vec![row(RowState::Preparing)]);
    next.id = 2;
    page.upsert_card(next);
    assert_eq!(page.activate(retry, Instant::now()), None);
    let stale = page.card(1).unwrap();
    assert!(!stale.action_enabled(stale.row_action(1).unwrap()));
    assert_eq!(stale.rows[0].state, RowState::Unconfirmed);
    assert_ne!(
        old.revision,
        page.stream()
            .into_iter()
            .find(|i| i.key == old.key)
            .unwrap()
            .revision
    );
}

#[test]
fn delivered_file_can_only_be_resent_as_zip_for_its_live_retry() {
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut delivered = card(73, false, true, vec![row(RowState::Delivered)]);
    let button = HistoryTarget::CardRow(delivered.id, 0);
    page.upsert_card(delivered.clone());
    assert_eq!(page.activate(button, Instant::now()), None);
    delivered.retry_zip = true;
    page.upsert_card(delivered.clone());
    assert_eq!(
        page.activate(button, Instant::now()),
        Some(HistoryAction::RetryFile(73))
    );
    delivered.can_act = false;
    page.upsert_card(delivered);
    assert_eq!(page.activate(button, Instant::now()), None);
}

#[test]
fn pinned_cancel_belongs_to_the_running_task_only() {
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_status(HistoryStatus {
        upload_id: Some(44),
        ..Default::default()
    });
    let mut active = card(44, true, false, vec![row(RowState::Queued); 128]);
    let cancel = HistoryTarget::CancelBatch(44);
    page.upsert_card(active.clone());
    assert_eq!(page.upload_without_card(), None);
    assert_eq!(
        page.activate(cancel, Instant::now()),
        Some(HistoryAction::CancelUpload(44))
    );
    active.finished = true;
    page.upsert_card(active);
    assert_eq!(page.activate(cancel, Instant::now()), None);
}

#[test]
fn shortcut_update_is_not_cancel_and_expires_with_the_original_file_revision() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut pc = history(&[21], true);
    pc.entries[0].kind = "pc_files".into();
    page.set_entries(HistoryList::default(), pc);
    let source = HistoryRowId {
        source: Source::Pc,
        id: 21,
    };
    let mut failed = card(44, true, true, vec![row(RowState::NotStarted); 2]);
    failed.origin = Some((source, page.file_revision(source).unwrap()));
    failed.can_act = false; // An offline phone need not reconnect to show the QR.
    let update = HistoryAction::UpdateShortcut(44);
    let target = HistoryTarget::Action(update);
    page.upsert_card(failed.clone());
    assert_eq!(page.activate(target, now), None);
    failed.update_shortcut = true;
    page.upsert_card(failed.clone());
    assert_eq!(page.activate(target, now), Some(update));
    assert_eq!(page.activate(HistoryTarget::CancelBatch(44), now), None);

    let mut replacement = history(&[21], true);
    replacement.entries[0].kind = "pc_files".into();
    replacement.entries[0].preview = b"different files".to_vec();
    page.set_entries(HistoryList::default(), replacement);
    page.upsert_card(failed); // A delayed refresh must not revive a retired card.
    assert!(page.card(1).is_none());
    assert_eq!(page.activate(target, now), None);
}

#[test]
fn file_failure_keeps_the_specific_warning_in_the_stream() {
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut pc = history(&[21], true);
    pc.entries[0].kind = "pc_files".into();
    page.set_entries(HistoryList::default(), pc);
    let row = HistoryRowId {
        source: Source::Pc,
        id: 21,
    };
    page.sending(row);
    let reason = message!("请更新「CopiaGo传文件」，或在设置中选择旧版");
    page.file_warning(row, SendMark::Failed, reason.clone());
    assert_eq!(page.send_mark_for(row), Some(SendMark::Failed));
    assert!(
        page.tips
            .iter()
            .any(|entry| entry.tip.text == reason && entry.tip.tone == Tone::Warning)
    );
}

#[test]
fn changing_shortcut_repaints_only_qr_hints_and_preserves_the_sent_row() {
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut pc = history(&[21], true);
    pc.entries[0].kind = "pc_files".into();
    page.set_entries(HistoryList::default(), pc);
    let row = HistoryRowId {
        source: Source::Pc,
        id: 21,
    };
    page.sent(row);
    for hint in [FileHint::Paste, FileHint::Setup, FileHint::Help] {
        page.set_shortcut_id(copiago_core::shortcut::ShortcutId::BUILTIN);
        page.show_file_hint(row, hint);
        let before = page.row_revision(row);
        page.set_shortcut_id(crate::shortcut::test_id());
        let after = page.row_revision(row);
        assert_eq!(before != after, hint.shows_qr());
        page.set_shortcut_id(crate::shortcut::test_id());
        assert_eq!(after, page.row_revision(row));
        assert_eq!(page.file_hint_row(), Some((row, hint)));
        assert_eq!(page.send_mark_for(row), Some(SendMark::Sent));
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
    page.move_selection(0);
    assert_eq!(page.selected(), Some(id));
    page.move_selection(-1);
    assert_eq!(
        page.selected(),
        Some(HistoryRowId {
            source: Source::Pc,
            id: 20
        })
    );
    assert_eq!(
        page.activate(HistoryTarget::Action(enable), now),
        Some(enable)
    );
    page.sending(id);
    assert_eq!(page.current_file_hint(), None);
    for mark in [SendMark::Sent, SendMark::Saved, SendMark::Sending] {
        page.mark_send(id, mark);
        page.show_file_hint(id, FileHint::Paste);
        assert_eq!(page.send_mark_for(id), Some(mark));
        page.clear_send_target();
        assert_eq!(page.send_mark_for(id), None);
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
        Some(HistoryAction::ReselectFiles(7, 0))
    );
}

#[test]
fn reselect_keeps_the_original_task_even_when_only_another_phone_can_send() {
    let now = Instant::now();
    for state in [RowState::SaveUnconfirmed, RowState::Unconfirmed] {
        let mut page = HistoryPage::new(Language::ZhCn);
        let mut offline = card(7, false, true, vec![row(state)]);
        offline.can_act = false;
        page.upsert_phone_card(10, offline);
        let mut online = card(8, false, true, vec![row(RowState::Failed)]);
        online.id = 2;
        page.upsert_phone_card(20, online);
        let target = HistoryTarget::CardRow(1, 0);
        assert_eq!(
            page.activate(target, now),
            Some(HistoryAction::ReselectFiles(7, 0))
        );
        assert!(!page.can_activate(HistoryAction::RetryFile(7)));
        page.retire_phone(10);
        assert_eq!(page.activate(target, now), None);
        assert!(!page.can_activate(HistoryAction::ReselectFiles(7, 0)));
    }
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
fn paused_banner_is_immediate_and_stale_resume_clicks_are_ignored() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    let target = HistoryTarget::Action(HistoryAction::ResumeSync);
    let text = message!("自动同步已暂停，直到手动恢复");
    page.set_status(HistoryStatus {
        sync_banner: SyncBanner::for_phones(Some(text.clone()), [false].into_iter()),
        connection: Status::Reconnecting,
        can_retry: true,
        ..Default::default()
    });
    assert_eq!(page.banner(now).unwrap().text, text);
    assert_eq!(page.banner_deadline(now), None);
    assert_eq!(page.activate(target, now), Some(HistoryAction::ResumeSync));
    page.set_status(HistoryStatus::default());
    assert_eq!(page.activate(target, now), None);
}

#[test]
fn resuming_waits_for_every_online_baseline_without_offering_resume_again() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    let status = |online: &[bool]| HistoryStatus {
        sync_banner: SyncBanner::for_phones(None, online.iter().copied()),
        connection: Status::Connected,
        ..Default::default()
    };
    page.set_status(status(&[true, false]));
    assert_eq!(
        page.banner(now).unwrap().text,
        SyncBanner::Resuming.message()
    );
    assert_eq!(
        page.activate(HistoryTarget::Action(HistoryAction::ResumeSync), now),
        None
    );
    for online in [&[true, true][..], &[true], &[]] {
        // The second phone acknowledged, disconnected, or all phones left.
        page.set_status(status(online));
        assert!(page.banner(now).is_none());
    }
}

#[test]
fn saved_pairing_shows_retry_after_grace_without_fabricating_a_disconnect() {
    let start = Instant::now();
    let due = start + Duration::from_secs(stream::BANNER_GRACE_SECONDS);
    let mut page = HistoryPage::new(Language::ZhCn);
    let waiting = HistoryStatus {
        connection: Status::Reconnecting,
        can_retry: true,
        detail: Some(message!("等待 iPhone 连接")),
        ..HistoryStatus::default()
    };
    page.set_status_at(waiting.clone(), start, local_now());
    page.set_status_at(waiting, start + Duration::from_secs(2), local_now());
    assert_eq!(page.banner_deadline(start), Some(due));
    assert!(page.banner(start).is_none());
    assert_eq!(page.banner(due).unwrap().text, message!("等待 iPhone 连接"));
    assert_eq!(page.banner_deadline(due), None);
    assert_eq!(
        page.activate(HistoryTarget::Action(HistoryAction::Retry), due),
        Some(HistoryAction::Retry)
    );
    page.set_status_at(
        HistoryStatus {
            connection: Status::Connected,
            ..HistoryStatus::default()
        },
        due,
        local_now(),
    );
    assert!(page.banner(due).is_none());
    assert!(page.stream().is_empty());
}

#[test]
fn startup_requiring_user_action_shows_the_reason_without_claiming_auto_retry() {
    let start = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    let status = HistoryStatus {
        connection: Status::Disconnected,
        can_retry: true,
        detail: Some(message!("连接未完成")),
        ..HistoryStatus::default()
    };
    page.set_status_at(status, start, local_now());
    let due = start + Duration::from_secs(stream::BANNER_GRACE_SECONDS);
    assert_eq!(page.banner(due).unwrap().text, message!("连接未完成"));
    assert!(page.stream().is_empty());
    page.set_status_at(HistoryStatus::default(), due, local_now());
    assert!(page.banner(due).is_none());
    assert!(page.banner_deadline(due).is_none());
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
        detail: Some(message!("等待 iPhone 连接")),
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
    let banner = page.banner(since + Duration::from_secs(125)).unwrap();
    let reason = banner.text.render(Language::ZhCn);
    assert!(reason.contains("2 分钟") && reason.contains("等待 iPhone 连接"));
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

fn mixed_history() -> HistoryPage {
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut phone = history(&[5, 3, 1], true);
    phone.entries[0].kind = "file".into();
    phone.entries[1].kind = "image".into();
    let mut pc = history(&[6, 4, 2], true);
    pc.entries[0].kind = "pc_files".into();
    pc.entries[1].kind = "image".into();
    page.set_entries(phone, pc);
    page
}

#[test]
fn pc_onboarding_clears_stale_filters_and_releases_the_pc_tab_after_pairing() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::En);
    page.set_entries(history(&[1], false), history(&[2], false));
    page.set_phones(vec![]); // Only a forgotten phone's history remains.
    page.activate(HistoryTarget::Device(0), now);
    page.activate(HistoryTarget::Content(ContentFilter::Image), now);
    assert!(page.visible_rows().is_empty());
    page.open_pc_history();
    page.set_phones(vec![]);
    assert!(page.local_only() && !page.enabled(Source::Pc));
    assert_eq!(page.filter(), Filter::Pc);
    assert_eq!(page.device_filter(), None);
    assert_eq!(page.content_filter(), None);
    let row = HistoryRowId {
        source: Source::Pc,
        id: 2,
    };
    assert_eq!(page.visible_rows(), [row]);
    let copy = HistoryAction::Copy(row);
    assert_eq!(page.activate(HistoryTarget::Action(copy), now), Some(copy));

    page.set_phones(vec![crate::settings_page::PhoneView {
        key: 7,
        title: "iPhone".into(),
        detail: "USB".into(),
        online: true,
        file_busy: false,
    }]);
    assert!(!page.local_only());
    assert_eq!(page.filter(), Filter::All);
}

#[test]
fn content_and_source_filters_intersect_and_toggle_independently() {
    let now = Instant::now();
    let mut page = mixed_history();
    for (content, first) in [
        (ContentFilter::Text, 1),
        (ContentFilter::Image, 3),
        (ContentFilter::File, 5),
    ] {
        page.activate(HistoryTarget::Content(content), now);
        for (filter, expected) in [
            (Filter::Phone, vec![first]),
            (Filter::Pc, vec![first + 1]),
            (Filter::All, vec![first, first + 1]),
        ] {
            page.activate(HistoryTarget::Filter(filter), now);
            page.reset_for_show();
            assert_eq!(page.content_filter(), Some(content));
            assert_eq!(page.filter(), filter);
            assert_eq!(
                page.visible_rows().iter().map(|r| r.id).collect::<Vec<_>>(),
                expected
            );
            page.move_selection(0);
            assert_eq!(page.selected().unwrap().id, *expected.last().unwrap());
        }
    }
    page.activate(HistoryTarget::Filter(Filter::Pc), now);
    page.activate(HistoryTarget::Content(ContentFilter::File), now);
    assert_eq!(page.content_filter(), None);
    assert_eq!(page.filter(), Filter::Pc);
    assert_eq!(page.visible_rows().len(), 3);
}

#[test]
fn filtering_cancels_clear_and_blocks_actions_on_hidden_records() {
    let now = Instant::now();
    let mut page = mixed_history();
    let text = HistoryRowId {
        source: Source::Pc,
        id: 2,
    };
    let clear = HistoryTarget::Action(HistoryAction::Clear(Source::Pc));
    page.activate(HistoryTarget::Filter(Filter::Pc), now);
    page.activate(HistoryTarget::Row(text), now);
    page.hover(Some(HistoryTarget::Row(text)));
    page.activate(clear, now);
    assert!(page.clear_pending());
    page.activate(HistoryTarget::Content(ContentFilter::Image), now);
    assert!(!page.can_clear(Source::Pc) && !page.clear_pending());
    assert_eq!((page.hovered(), page.selected()), (None, None));
    assert_eq!(page.activate(clear, now), None);
    assert!(!page.clear_pending());
    for action in [
        HistoryAction::Copy(text),
        HistoryAction::Send(text),
        HistoryAction::Delete(text),
    ] {
        assert_eq!(page.activate(HistoryTarget::Action(action), now), None);
    }
    page.activate(HistoryTarget::Content(ContentFilter::Image), now);
    assert!(page.can_clear(Source::Pc));
    assert_eq!(page.selected(), None);
}

#[test]
fn file_events_follow_both_filters_and_hidden_uploads_remain_cancellable() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::En);
    page.set_status(HistoryStatus {
        upload_id: Some(7),
        ..Default::default()
    });
    page.upsert_card(card(7, false, false, vec![row(RowState::Failed)]));
    page.set_offers(vec![
        HistoryOffer {
            id: 8,
            name: "already-downloaded.txt".into(),
            metadata: String::new(),
            reason: Message::new(""),
            busy: false,
            downloaded: true,
            percent: None,
        },
        HistoryOffer {
            id: 9,
            name: "sample.txt".into(),
            metadata: String::new(),
            reason: Message::new(""),
            busy: false,
            downloaded: false,
            percent: None,
        },
    ]);
    for id in [8, 9] {
        let action = HistoryAction::RespondToOffer { id, accept: true };
        assert_eq!(
            page.activate(HistoryTarget::Action(action), now),
            Some(action)
        );
    }
    page.activate(HistoryTarget::Content(ContentFilter::Text), now);
    assert!(page.stream().is_empty());
    assert_eq!(page.upload_without_card(), Some(7));
    page.activate(HistoryTarget::Content(ContentFilter::File), now);
    assert_eq!(page.upload_without_card(), None);
    for (source, batch, incoming) in [
        (Filter::All, true, true),
        (Filter::Phone, false, true),
        (Filter::Pc, true, false),
    ] {
        page.activate(HistoryTarget::Filter(source), now);
        let items = page.stream();
        assert_eq!(items.iter().any(|item| item.key == Key::Batch(1)), batch);
        assert_eq!(items.iter().any(|item| item.key == Key::Offer(8)), incoming);
        assert_eq!(items.iter().any(|item| item.key == Key::Offer(9)), incoming);
    }
}

#[test]
fn multi_device_stream_labels_do_not_mix_same_text_or_hidden_rows() {
    use crate::settings_page::PhoneView;
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_phones(
        [1, 2]
            .into_iter()
            .map(|key| PhoneView {
                key,
                title: format!("phone{key}"),
                detail: String::new(),
                online: true,
                file_busy: false,
            })
            .collect(),
    );
    let row = |id, device_key, kind: &str| Entry {
        id,
        device_key,
        kind: kind.into(),
        created: "2026-12-20T12:00".into(),
        ..Default::default()
    };
    page.set_entries(
        HistoryList {
            enabled: true,
            entries: vec![
                row(4, 1, "image"),
                row(3, 2, "text"),
                row(2, 1, "text"),
                row(1, 0, "text"),
            ],
        },
        HistoryList {
            enabled: true,
            entries: vec![row(5, 0, "text")],
        },
    );
    let ids = |p: &HistoryPage| {
        p.visible_rows()
            .into_iter()
            .map(|row| row.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&page), [1, 2, 3, 4, 5]);
    page.activate(HistoryTarget::Device(1), now);
    assert_eq!(ids(&page), [2, 4]);
    page.activate(HistoryTarget::Content(ContentFilter::Text), now);
    assert_eq!(ids(&page), [2]);
    assert!(!page.visible(HistoryRowId {
        source: Source::Phone,
        id: 3
    }));
    page.activate(HistoryTarget::Filter(Filter::Phone), now);
    assert_eq!(ids(&page), [1, 2, 3]);
}

#[test]
fn multi_device_files_keep_independent_retries_and_retire_only_one_target() {
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut failed = card(11, false, true, vec![row(RowState::Failed)]);
    failed.id = 11;
    let mut other = card(12, false, true, vec![row(RowState::Failed)]);
    other.id = 12;
    page.upsert_phone_card(101, failed);
    page.upsert_phone_card(102, other);
    assert!(page.can_activate(HistoryAction::RetryFile(11)));
    assert!(page.can_activate(HistoryAction::RetryFile(12)));
    page.retire_phone(101);
    assert!(!page.can_activate(HistoryAction::RetryFile(11)));
    assert!(page.can_activate(HistoryAction::RetryFile(12)));
}

#[test]
fn finishing_one_send_does_not_enable_another_busy_row() {
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_entries(HistoryList::default(), history(&[21, 20], true));
    let a = HistoryRowId {
        source: Source::Pc,
        id: 21,
    };
    let b = HistoryRowId { id: 20, ..a };
    page.sending(a);
    page.sending(b);
    page.sent(b);
    assert_eq!(page.send_mark_for(a), Some(SendMark::Sending));
    let send = HistoryTarget::Action(HistoryAction::Send(a));
    assert_eq!(page.activate(send, Instant::now()), None);
    page.send_failed(a);
    assert_eq!(page.send_mark_for(b), Some(SendMark::Sent));
    assert_eq!(
        page.activate(send, Instant::now()),
        Some(HistoryAction::Send(a))
    );
}

#[test]
fn group_uses_only_live_siblings_and_moves_the_footer_after_deletion() {
    let pictures = |ids: &[i64]| {
        let mut list = history(ids, true);
        for e in &mut list.entries {
            e.kind = "image".into();
            e.image_group = if e.id < 4 { 123 } else { 456 };
        }
        list
    };
    let pc = |id| HistoryRowId {
        source: Source::Pc,
        id,
    };
    let action = |row| HistoryAction::ImageGroup(row, ImageGroupAction::Send);
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_entries(history(&[], false), pictures(&[5, 4, 3, 2, 1]));
    assert_eq!(page.image_group(pc(2)), vec![1, 2, 3]);
    assert!(page.can_activate(action(pc(3))));
    assert!(!page.can_activate(action(pc(2))));
    let revision = page.row_revision(pc(2));
    page.set_entries(history(&[], false), pictures(&[5, 4, 2, 1]));
    assert_ne!(page.row_revision(pc(2)), revision);
    assert_eq!(page.image_group(pc(2)), vec![1, 2]);
    assert!(page.can_activate(action(pc(2))));
    assert!(!page.can_activate(action(pc(3))));
    page.set_entries(history(&[], false), pictures(&[5, 4, 2]));
    assert!(!page.can_activate(action(pc(2))));
    assert!(page.can_activate(HistoryAction::ImageGroup(
        pc(2),
        ImageGroupAction::Originals
    )));
}

#[test]
fn new_phone_is_not_a_recipient_of_an_existing_selection() {
    let mut page = HistoryPage::new(Language::ZhCn);
    page.pick_recipients("files".into(), vec![1, 2]);
    assert_eq!(page.recipient_keys(), Some([1, 2].as_slice()));
    page.dismiss_overlay();
    assert_eq!(page.recipient_keys(), None);
}

#[test]
fn explorer_send_exposes_task_hidden_by_phone_or_text_filter() {
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_filters(Filter::Phone, Some(ContentFilter::Text));
    page.device = Some(42);
    page.show_file_tasks();
    assert!(page.shows_files_from(Source::Pc));
    assert!(page.device.is_none());
    page.set_filters(Filter::Pc, None);
    page.show_file_tasks();
    assert_eq!(page.filter(), Filter::Pc);
}

#[test]
fn clearing_one_phone_only_revokes_its_forwarded_file_sources() {
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut phone = history(&[1, 2], true);
    for entry in &mut phone.entries {
        entry.kind = "file".into();
        entry.device_key = entry.id;
    }
    let mut pc = history(&[3], true);
    pc.entries[0].kind = "pc_files".into();
    page.set_entries(phone, pc);
    page.device = Some(1);
    let row = HistoryRowId {
        id: 1,
        source: Source::Phone,
    };
    assert!(page.file_source_revision(row).is_some());
    assert_eq!(page.cleared_file_sources(Source::Phone), [row]);
    assert_eq!(
        page.cleared_file_sources(Source::Pc),
        [HistoryRowId {
            id: 3,
            source: Source::Pc
        }]
    );
    page.set_entries(HistoryList::default(), HistoryList::default());
    assert!(page.file_source_revision(row).is_none());
}
