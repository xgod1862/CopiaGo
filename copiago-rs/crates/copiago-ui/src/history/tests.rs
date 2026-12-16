use super::*;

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

#[test]
fn clear_confirmation_expires_and_is_scoped_to_a_source() {
    let start = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    page.set_entries(history(&[3, 2, 1], true), history(&[12], true));
    let phone = HistoryTarget::Action(HistoryAction::Clear(Source::Phone));
    let pc = HistoryTarget::Action(HistoryAction::Clear(Source::Pc));
    assert_eq!(page.activate(phone, start), None);
    assert_eq!(page.clear_deadline(), Some(start + CONFIRM_TIMEOUT));
    assert_eq!(page.activate(phone, start + CONFIRM_TIMEOUT), None);
    page.activate(HistoryTarget::Tab(Source::Pc), start);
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
fn hovering_never_selects_a_row_but_send_selects_the_actual_target() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut pc = history(&[21, 20], true);
    pc.entries[1].kind = "pc_files".into();
    page.set_entries(history(&[5, 4], true), pc);
    for (source, id) in [(Source::Phone, 4), (Source::Pc, 20)] {
        page.activate(HistoryTarget::Tab(source), now);
        let selected = page.selected();
        let other = HistoryRowId { source, id };
        assert!(page.hover(Some(HistoryTarget::Row(other))));
        assert!(!page.hover(Some(HistoryTarget::Action(HistoryAction::Copy(other)))));
        assert_eq!(page.selected(), selected);
        assert!(page.hover(None));
        assert_eq!(page.selected(), selected);
        assert!(page.hover(Some(HistoryTarget::Row(other))));
        let send = HistoryAction::Send(other);
        if source == Source::Pc {
            assert_eq!(page.activate(HistoryTarget::Action(send), now), Some(send));
            assert_eq!(page.selected(), Some(other));
            page.show_file_hint(other, FileHint::Unzip);
            assert_eq!(page.current_file_hint(), Some(FileHint::Unzip));
        } else {
            assert_eq!(page.activate(HistoryTarget::Action(send), now), None);
        }
    }
}

#[test]
fn file_controls_follow_the_sent_row_and_only_allow_the_visible_action() {
    let now = Instant::now();
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut pc = history(&[21, 20], true);
    pc.entries[0].kind = "pc_files".into();
    page.set_entries(HistoryList::default(), pc);
    page.activate(HistoryTarget::Tab(Source::Pc), now);
    let id = page.selected().unwrap();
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
    assert_eq!(
        page.activate(HistoryTarget::Action(enable), now),
        Some(enable)
    );
    page.move_selection(1);
    assert_eq!(page.current_file_hint(), None);
    assert_eq!(page.activate(HistoryTarget::Action(enable), now), None);
    page.move_selection(-1);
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
