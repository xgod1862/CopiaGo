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
