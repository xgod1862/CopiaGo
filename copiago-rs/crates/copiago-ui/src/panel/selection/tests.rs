use super::*;
use crate::{
    animation::MotionPolicy,
    composition::{CompositionThread, PopupScene},
    history::{HistoryList, HistoryPage, HistoryTarget},
    panel::{PREFERRED_HEIGHT, PanelLayout},
};
use copiago_core::{
    history::{Entry, Source},
    i18n::Language,
};

fn sample(row: HistoryRowId, preview: &str) -> HistoryPage {
    let mut page = HistoryPage::new(Language::ZhCn);
    let list = |source| HistoryList {
        enabled: true,
        entries: if source == row.source {
            vec![Entry {
                device_key: 0,
                id: row.id,
                created: "2026-12-17T12:34".into(),
                kind: "text".into(),
                preview: preview.as_bytes().to_vec(),
                ..Default::default()
            }]
        } else {
            Vec::new()
        },
    };
    page.set_entries(list(Source::Phone), list(Source::Pc));
    page
}

// Independently ask DirectWrite where the character was drawn, then send
// the panel a pointer at its leading or trailing quarter in viewport DIPs.
fn point(view: &PanelView, pos: u32, trailing: bool, now: Instant) -> Result<Vector2> {
    let slot = view
        .slots
        .iter()
        .find(|slot| slot.item.text.is_some())
        .unwrap();
    let text = slot.item.text.as_ref().unwrap();
    let (mut x, mut y) = (0.0, 0.0);
    let mut hit = DWRITE_HIT_TEST_METRICS::default();
    // SAFETY: All outputs are live and writable for the duration of the call.
    unsafe {
        text.layout
            .HitTestTextPosition(pos, false, &mut x, &mut y, &mut hit)?
    };
    Ok(Vector2::new(
        text.bounds.x
            + (1.0 + hit.left + hit.width * if trailing { 0.75 } else { 0.25 }) / text.scale,
        view.layout.viewport().y + slot.bounds_at(now).y - view.scroll.offset_at(now)
            + text.bounds.y
            + (1.0 + hit.top + hit.height * 0.5) / text.scale,
    ))
}

#[test]
fn reverse_drag_on_either_side_preserves_original_whitespace_and_emoji() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let now = Instant::now();
    for source in [Source::Pc, Source::Phone] {
        let row = HistoryRowId { source, id: 42 };
        let mut page = sample(row, "前 中😀 123 尾");
        page.activate(HistoryTarget::Row(row), now);
        let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
        let scene = PopupScene::offscreen(layout.bounds())?;
        let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
        let start = point(&view, 2, false, now)?;
        let end = point(&view, 8, true, now)?;
        assert_eq!(view.hit(end, now), Some(HistoryTarget::Row(row)));
        assert!(view.begin_text_selection(row, end, now)?);
        assert_eq!(view.selection_copy(), None);
        assert_eq!(view.copy_action(), Some(HistoryAction::Copy(row)));
        view.extend_text_selection(start, now)?;
        let action = HistoryAction::CopySelection {
            row,
            start: 2,
            end: 9,
        };
        assert_eq!(view.copy_action(), Some(action));
        assert_eq!(
            page.activate(HistoryTarget::Action(action), now),
            Some(action)
        );
        view.show_feedback(&scene, "已复制")?;
        view.refresh(&scene, &page, &layout, now)?;
        assert_eq!(
            view.copy_action(),
            Some(action),
            "feedback keeps the selection"
        );
        let load = || Some("  前  中😀\r\n \t123   尾 ".to_owned());
        assert_eq!(
            page.selection_text(row, 2, 9, load).as_deref(),
            Some("中😀\r\n \t123")
        );
        assert_eq!(page.selection_text(row, 4, 9, load), None);
        assert_eq!(page.selection_text(row, 2, 9, || None), None);
        let copy = HistoryTarget::Action(HistoryAction::Copy(row));
        view.set_interaction(Some(HistoryTarget::Row(row)), None, now)?;
        let b = view
            .controls(now)
            .into_iter()
            .find(|control| control.target == copy)
            .unwrap()
            .bounds
            .unwrap();
        assert_eq!(
            view.hit(Vector2::new(b.x + 10.0, b.y + 10.0), now),
            Some(copy)
        );
        view.clear_text_selection()?;
        assert_eq!(view.selection_copy(), None);
        assert_eq!(view.copy_action(), Some(HistoryAction::Copy(row)));
        let emoji = point(&view, 3, false, now)?;
        assert!(view.begin_text_selection(row, emoji, now)?);
        view.extend_text_selection(point(&view, 3, true, now)?, now)?;
        assert_eq!(
            view.copy_action(),
            Some(HistoryAction::CopySelection {
                row,
                start: 3,
                end: 5
            })
        );
        assert_eq!(page.selection_text(row, 3, 5, load).as_deref(), Some("😀"));
        view.extend_text_selection(emoji, now)?;
        assert_eq!(view.selection_copy(), None);
    }
    Ok(())
}

#[test]
fn folded_drag_stops_at_ellipsis_and_paging_invalidates_selection() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let now = Instant::now();
    let row = HistoryRowId {
        source: Source::Phone,
        id: 42,
    };
    let mut page = sample(row, &"文".repeat(96));
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
    let start = point(&view, 0, false, now)?;
    assert!(view.begin_text_selection(row, start, now)?);
    let link = HistoryTarget::Expand(row);
    let b = view
        .controls(now)
        .into_iter()
        .find(|control| control.target == link)
        .unwrap()
        .bounds
        .unwrap();
    let footer = Vector2::new(b.x + 8.0, b.y + 8.0);
    assert_eq!(view.hit(footer, now), Some(link));
    view.extend_text_selection(footer, now)?;
    let Some(HistoryAction::CopySelection { start: 0, end, .. }) = view.selection_copy() else {
        panic!()
    };
    assert!((50..96).contains(&end), "selected {end} units");
    let text = format!("{}第  😀\r\n  二\n三", "文".repeat(320));
    page.show_text(row, text);
    view.refresh(&scene, &page, &layout, now)?;
    assert_eq!(view.selection_copy(), None);
    let start = point(&view, 1, false, now)?;
    assert!(view.begin_text_selection(row, start, now)?);
    view.extend_text_selection(point(&view, 99, true, now)?, now)?;
    assert_eq!(
        view.selection_copy(),
        Some(HistoryAction::CopySelection {
            row,
            start: 1,
            end: 100
        })
    );
    assert_eq!(
        page.selection_text(row, 1, 100, || panic!()),
        Some("文".repeat(99))
    );
    page.activate(HistoryTarget::TextPage { row, forward: true }, now);
    view.refresh(&scene, &page, &layout, now)?;
    assert_eq!(view.selection_copy(), None);
    let start = point(&view, 3, false, now)?;
    assert!(view.begin_text_selection(row, start, now)?);
    view.extend_text_selection(point(&view, 9, true, now)?, now)?;
    assert_eq!(
        view.selection_copy(),
        Some(HistoryAction::CopySelection {
            row,
            start: 3,
            end: 10
        })
    );
    assert_eq!(
        page.selection_text(row, 3, 10, || panic!()).as_deref(),
        Some("😀\r\n  二")
    );
    let text = view
        .slots
        .iter()
        .find_map(|slot| slot.item.text.as_ref())
        .unwrap();
    assert!(text.highlight.Children()?.Count()? >= 2);
    page.activate(link, now);
    view.refresh(&scene, &page, &layout, now)?;
    assert_eq!(view.selection_copy(), None);
    Ok(())
}

#[test]
fn drag_tracks_the_displayed_scroll_offset_and_stays_on_the_starting_row() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let now = Instant::now();
    let row = HistoryRowId {
        source: Source::Pc,
        id: 9,
    };
    let mut page = sample(row, "123");
    page.show_text(row, "123\n".repeat(15));
    let layout = PanelLayout::new(&page, 300.0);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Full, now)?;
    view.restore_scroll(40.0, now)?;
    let start = point(&view, 8, false, now)?;
    assert!(view.begin_text_selection(row, start, now)?);
    view.scroll_wheel(-120, now)?;
    for millis in [20, 90, 500] {
        let frame = now + std::time::Duration::from_millis(millis);
        let end = point(&view, 26, true, frame)?;
        assert!(layout.viewport().contains(end));
        view.extend_text_selection(end, frame)?;
        assert_eq!(
            view.copy_action(),
            Some(HistoryAction::CopySelection {
                row,
                start: 8,
                end: 27
            })
        );
    }
    view.clear_text_selection()?;
    view.extend_text_selection(start, now)?;
    assert_eq!(view.copy_action(), None);
    Ok(())
}
