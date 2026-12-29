use std::time::Duration;

use super::*;
use crate::{composition::CompositionThread, history::HistoryList};
use copiago_core::history::Entry;

fn pc(id: i64) -> HistoryRowId {
    HistoryRowId {
        source: Source::Pc,
        id,
    }
}

fn sample() -> HistoryPage {
    let mut page = HistoryPage::new(Language::ZhCn);
    let mut entries: Vec<_> = (1..=16)
        .rev()
        .map(|id| Entry {
            device_key: 0,
            id,
            created: format!("2026-12-17T12:{id:02}"),
            kind: "text".into(),
            preview: b"test".to_vec(),
            chars: Some(4),
            ..Default::default()
        })
        .collect();
    entries[1].kind = "pc_files".into();
    entries[1].preview = b"notes.txt".to_vec();
    entries[1].files.push(copiago_core::history::FileItem {
        name: "notes.txt".into(),
        local: copiago_core::files::local::LocalFile::capture(&std::env::current_exe().unwrap()),
    });
    entries[2].preview = "文".repeat(96).into_bytes();
    entries[2].chars = Some(226);
    page.set_entries(
        HistoryList {
            enabled: true,
            entries: Vec::new(),
        },
        HistoryList {
            enabled: true,
            entries,
        },
    );
    page
}

fn bounds(view: &PanelView, now: Instant, target: HistoryTarget) -> Rect {
    view.controls(now)
        .into_iter()
        .find(|c| c.target == target)
        .unwrap()
        .bounds
        .unwrap()
}

#[test]
fn preview_targets_only_image_tiles_and_leaves_actions_and_selection_alone() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let mut page = HistoryPage::new(Language::ZhCn);
    let list = |id| HistoryList {
        enabled: true,
        entries: vec![Entry {
            device_key: 0,
            id,
            created: format!("2026-12-17T12:{id:02}"),
            kind: "image".into(),
            ..Default::default()
        }],
    };
    page.set_entries(list(1), list(2));
    let now = Instant::now();
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
    let phone = HistoryRowId {
        source: Source::Phone,
        id: 1,
    };
    for row in [phone, pc(2)] {
        let target = HistoryTarget::Preview(row);
        let tile = bounds(&view, now, target);
        let point = Vector2::new(tile.x + 20.0, tile.y + 20.0);
        assert_eq!(view.hit(point, now), Some(target));
        assert_eq!(
            view.hit(Vector2::new(point.X, tile.bottom() + 4.0), now),
            Some(HistoryTarget::Row(row))
        );
        let selected = page.selected();
        assert!(page.hover(Some(target)));
        assert_eq!(page.hovered(), Some(row));
        assert_eq!(page.activate(target, now), None);
        assert_eq!(page.selected(), selected);
        view.set_interaction(Some(target), None, now)?;
        let actions: Vec<_> = view
            .controls(now)
            .into_iter()
            .filter(|c| c.row == Some(row) && matches!(c.target, HistoryTarget::Action(_)))
            .collect();
        assert_eq!(actions.len(), if row == phone { 2 } else { 3 });
        for control in actions {
            let b = control.bounds.unwrap();
            assert_eq!(
                view.hit(Vector2::new(b.x + 14.0, b.y + 14.0), now),
                Some(control.target)
            );
        }
    }
    let old = page.image_revision(pc(2)).unwrap();
    page.set_entries(list(1), list(2));
    assert_eq!(page.image_revision(pc(2)), Some(old));
    page.set_entries(list(1), HistoryList::default());
    assert_eq!(page.image_revision(pc(2)), None);
    page.set_entries(list(1), list(2));
    assert_ne!(page.image_revision(pc(2)), Some(old));
    Ok(())
}

#[test]
fn preview_and_read_error_layers_leave_scrolled_history_in_place() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let page = sample();
    let now = Instant::now();
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Full, now)?;
    view.restore_scroll(110.0, now)?;
    view.scroll_wheel(-120, now)?;
    let now = now + Duration::from_millis(20);
    let offset = view.scroll.offset_at(now);
    assert!(offset > 110.0 && offset < view.scroll_offset());
    view.pause_scroll(now)?;
    let children = scene.content().Children()?;
    children.InsertAtTop(view.visual())?;
    for image in [
        Some(preview::PreviewPixels {
            original: [2, 1],
            size: [2, 1],
            bgra: &[255_u8; 8],
        }),
        None,
    ] {
        let layer = preview::Preview::new(
            &scene,
            Vector2::new(1024., 720.),
            Language::En,
            Source::Phone,
            image,
        )?;
        view.visual().SetIsVisible(false)?;
        children.InsertAtTop(&layer.root)?;
        let close = layer.buttons.last().unwrap();
        assert_eq!(close.label, "Close");
        assert_eq!(
            layer.hit(close.button.bounds().origin()),
            Some(preview::PreviewAction::Close)
        );
        children.Remove(&layer.root)?;
        view.visual().SetIsVisible(true)?;
        view.refresh(&scene, &page, &layout, now)?;
        assert_eq!(view.scroll_offset(), offset);
    }
    Ok(())
}

#[test]
fn history_upload_has_a_cancel_control_only_for_the_current_task() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let mut page = sample();
    let mut status = crate::history::HistoryStatus {
        connection: crate::components::Status::Connected,
        upload_id: Some(42),
        ..Default::default()
    };
    page.set_status(status.clone());
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let now = Instant::now();
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
    let action = HistoryAction::CancelUpload(42);
    let target = HistoryTarget::Action(action);
    let check = |view: &PanelView, label: &str| {
        let controls = view.controls(now);
        let control = controls
            .iter()
            .find(|c| c.target == target)
            .expect("history send cancellation");
        assert!(control.enabled);
        assert_eq!(control.label, label);
        let b = control.bounds.unwrap();
        assert_eq!(
            view.hit(Vector2::new(b.x + 15.0, b.y + 15.0), now),
            Some(target)
        );
    };
    check(&view, "取消发送");
    assert_eq!(page.activate(target, now), Some(action));
    status.awaiting_receipt = true;
    page.set_status(status.clone());
    view.refresh(&scene, &page, &layout, now)?;
    check(&view, "停止等待");
    assert_eq!(page.activate(target, now), Some(action));
    status.awaiting_receipt = false;
    status.upload_id = Some(43);
    page.set_status(status.clone());
    assert_eq!(page.activate(target, now), None);
    status.upload_id = None;
    page.set_status(status);
    view.refresh(&scene, &page, &layout, now)?;
    assert_eq!(page.activate(target, now), None);
    assert!(
        view.controls(now)
            .iter()
            .any(|c| c.enabled && c.target == HistoryTarget::Action(HistoryAction::ChooseFiles))
    );
    Ok(())
}

#[test]
fn pinned_text_folds_without_jumping_or_displacing_the_next_row() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let mut page = sample();
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let now = Instant::now();
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Full, now)?;
    let text = HistoryTarget::Row(pc(14));
    let file = HistoryTarget::Row(pc(15));
    let next = bounds(&view, now, file);
    let folded = bounds(&view, now, text);
    page.show_text(pc(14), "文".repeat(226));
    view.refresh(&scene, &page, &layout, now)?;
    let duration = Duration::from_millis(MOVE.duration_ms.into());
    let expanded = bounds(&view, now + duration, text);
    assert!(expanded.y < folded.y);
    let toggle = HistoryTarget::Expand(pc(14));
    let link = bounds(&view, now + duration, toggle);
    let check_motion = |view: &PanelView, start: Instant, from: Rect, to: Rect| {
        assert_eq!(bounds(view, start, text), from);
        assert_eq!(bounds(view, start + duration, text), to);
        let mid = bounds(view, start + duration / 2, text);
        assert!(expanded.y < mid.y && mid.y < folded.y);
        for step in 0..=15 {
            let frame = start + duration * step / 15;
            let row = bounds(view, frame, text);
            assert!((row.bottom() - folded.bottom()).abs() < 0.01);
            assert!((bounds(view, frame, file).y - next.y).abs() < 0.01);
            assert_eq!(
                view.hit(Vector2::new(300.0, next.y + 10.0), frame),
                Some(file)
            );
            assert_eq!(
                view.hit(Vector2::new(link.x + 10.0, link.y + 10.0), frame),
                Some(toggle)
            );
        }
    };
    check_motion(&view, now, folded, expanded);
    let collapse = now + duration;
    page.activate(toggle, collapse);
    view.refresh(&scene, &page, &layout, collapse)?;
    check_motion(&view, collapse, expanded, folded);
    // Reverse a collapse before it completes, without resetting either edge.
    let reverse = collapse + duration / 4;
    let before = bounds(&view, reverse, text);
    page.show_text(pc(14), "文".repeat(226));
    view.refresh(&scene, &page, &layout, reverse)?;
    check_motion(&view, reverse, before, expanded);
    Ok(())
}

#[test]
fn folding_respects_manual_scroll_and_reduced_motion() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let mut page = sample();
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let now = Instant::now();
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
    let offset = view.scroll_offset() - 64.0;
    view.restore_scroll(offset, now)?;
    let text = HistoryTarget::Row(pc(14));
    let before = bounds(&view, now, text);
    page.show_text(pc(14), "文".repeat(226));
    view.refresh(&scene, &page, &layout, now)?;
    let expanded = bounds(&view, now, text);
    assert_eq!(expanded.y, before.y);
    assert!(expanded.height > before.height);
    page.activate(HistoryTarget::Expand(pc(14)), now);
    view.refresh(&scene, &page, &layout, now)?;
    assert_eq!(bounds(&view, now, text), before);
    assert_eq!(view.scroll_offset(), offset);
    Ok(())
}

#[test]
fn first_run_offers_only_pc_history_and_requires_an_explicit_click() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let now = Instant::now();
    for language in [Language::ZhCn, Language::En] {
        let mut page = HistoryPage::new(language);
        page.open_pc_history();
        let layout = PanelLayout::new(&page, 350.);
        let scene = PopupScene::offscreen(layout.bounds())?;
        let view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
        assert!(!page.enabled(Source::Pc));
        assert!(!view.controls(now).iter().any(|control| {
            control.target == HistoryTarget::Action(HistoryAction::Enable(Source::Phone))
        }));
        let action = HistoryAction::Enable(Source::Pc);
        let rect = bounds(&view, now, HistoryTarget::Action(action));
        let target = view
            .hit(Vector2::new(rect.x + 8., rect.y + 8.), now)
            .unwrap();
        assert_eq!(page.activate(target, now), Some(action));
    }
    Ok(())
}

#[test]
fn keyboard_reveals_disabled_history_buttons_above_session_notices() -> Result<()> {
    let _thread = CompositionThread::new()?;
    for notices in [0, 6] {
        let mut page = HistoryPage::new(Language::ZhCn);
        for index in 0..notices {
            page.notice(
                copiago_core::i18n::message!("已忽略「{name}」", name = index),
                crate::stream::Tone::Info,
            );
        }
        let layout = PanelLayout::new(&page, 250.0);
        let scene = PopupScene::offscreen(layout.bounds())?;
        let now = Instant::now();
        let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
        for side in [Source::Phone, Source::Pc] {
            let target = HistoryTarget::Action(HistoryAction::Enable(side));
            view.reveal_control(target, now)?;
            let settled = now + Duration::from_secs(1);
            let rect = bounds(&view, settled, target);
            assert!(rect.y >= layout.viewport().y && rect.bottom() <= layout.viewport().bottom());
            assert_eq!(
                view.hit(Vector2::new(rect.x + 8.0, rect.y + 8.0), settled),
                Some(target)
            );
        }
    }
    Ok(())
}

#[test]
fn github_link_stays_left_of_the_composer_action_and_after_the_stream() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let now = Instant::now();
    let target = HistoryTarget::Action(HistoryAction::OpenGitHub);
    for (language, dark, label) in [
        (Language::ZhCn, false, "在 GitHub 上查看 CopiaGo"),
        (Language::En, true, "View CopiaGo on GitHub"),
    ] {
        let mut page = HistoryPage::new(language);
        let layout = PanelLayout::new(&page, 350.0);
        let scene = PopupScene::offscreen(layout.bounds())?;
        scene.set_dark(dark)?;
        let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
        for action in [HistoryAction::ChooseFiles, HistoryAction::CancelUpload(42)] {
            if let HistoryAction::CancelUpload(id) = action {
                page.set_status(crate::history::HistoryStatus {
                    connection: crate::components::Status::Connected,
                    upload_id: Some(id),
                    ..Default::default()
                });
                view.refresh(&scene, &page, &layout, now)?;
            }
            let controls = view.controls(now);
            let [.., link, send] = controls.as_slice() else {
                panic!("missing composer")
            };
            assert_eq!(link.target, target);
            assert_eq!(link.label, label);
            assert!(link.enabled);
            assert_eq!(send.target, HistoryTarget::Action(action));
            assert!(send.enabled, "offline file selection remains available");
            let b = link.bounds.unwrap();
            assert_eq!(b.x, PAD);
            assert!(b.y >= layout.viewport().bottom() && b.bottom() <= layout.height);
            assert!(b.right() < send.bounds.unwrap().x);
            assert_eq!(
                view.hit(Vector2::new(b.x + 16.0, b.y + 16.0), now),
                Some(target)
            );
            assert_eq!(
                view.hit(Vector2::new(b.right() + 2.0, b.y + 16.0), now),
                None
            );
            assert_eq!(page.activate(target, now), Some(HistoryAction::OpenGitHub));
        }
    }
    Ok(())
}

#[test]
fn compact_layout_keeps_the_composer_inside_the_work_area() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let page = sample();
    for h in [250.75, 190.0, 150.0] {
        let layout = PanelLayout::new(&page, h);
        assert!(layout.bounds().height <= h);
        let scene = PopupScene::offscreen(layout.bounds())?;
        let now = Instant::now();
        let view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
        let button = bounds(
            &view,
            now,
            HistoryTarget::Action(HistoryAction::ChooseFiles),
        );
        assert!(button.y >= layout.viewport().bottom() && button.bottom() <= h);
    }
    Ok(())
}

#[test]
fn whitespace_only_text_pages_always_have_an_accessible_name() -> Result<()> {
    let _thread = CompositionThread::new()?;
    for (language, fallback) in [(Language::ZhCn, "文字"), (Language::En, "Text")] {
        let mut page = sample();
        page.set_language(language);
        for prefix in ["\n".repeat(20), " ".repeat(100)] {
            page.show_text(pc(14), prefix + "actual text");
            let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
            let scene = PopupScene::offscreen(layout.bounds())?;
            let now = Instant::now();
            let view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
            let row = view
                .controls(now)
                .into_iter()
                .find(|c| c.target == HistoryTarget::Row(pc(14)))
                .unwrap();
            assert_eq!(row.label, fallback);
        }
    }
    Ok(())
}

#[test]
fn keyboard_actions_remain_visible_during_refresh_until_focus_moves() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let page = sample();
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let now = Instant::now();
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
    let id = pc(15);
    for action in [
        HistoryAction::RevealFile(id),
        HistoryAction::Copy(id),
        HistoryAction::Send(id),
        HistoryAction::Delete(id),
    ] {
        let target = HistoryTarget::Action(action);
        let button = bounds(&view, now, target);
        let point = Vector2::new(button.x + 12.0, button.y + 12.0);
        view.reveal_control(target, now)?;
        assert_eq!(view.hit(point, now), Some(target));
        view.refresh(&scene, &page, &layout, now)?;
        view.set_interaction(Some(HistoryTarget::Row(pc(16))), None, now)?;
        assert_eq!(view.hit(point, now), Some(target));
        view.reveal_control(HistoryTarget::Row(pc(16)), now)?;
        assert_eq!(view.hit(point, now), Some(HistoryTarget::Row(id)));
        view.set_interaction(None, None, now)?;
    }
    Ok(())
}

#[test]
fn open_file_hits_only_the_icon_or_title_and_keeps_actions_separate() -> Result<()> {
    use crate::stream::batch::{Card, Row, RowState};
    use copiago_core::{files::local::LocalFile, history::FileItem};
    let _thread = CompositionThread::new()?;
    let file = LocalFile::capture(&std::env::current_exe().unwrap()).unwrap();
    let mut page = HistoryPage::new(Language::En);
    let id = pc(1);
    page.set_entries(
        HistoryList::default(),
        HistoryList {
            enabled: true,
            entries: vec![Entry {
                device_key: 0,
                id: id.id,
                kind: "pc_files".into(),
                preview: b"sample.txt".to_vec(),
                files: (0..3)
                    .map(|i| FileItem {
                        name: format!("sample{i}.txt"),
                        local: (i != 1).then(|| file.clone()),
                    })
                    .collect(),
                ..Entry::default()
            }],
        },
    );
    page.upsert_card(Card {
        id: 2,
        task: 77,
        per_item: true,
        can_act: true,
        retry_zip: false,
        update_shortcut: false,
        origin: None,
        finished: true,
        cancelled: false,
        note: None,
        rows: (0..2)
            .map(|i| Row {
                name: format!("sample{i}.txt"),
                size: 2,
                photos: i == 1,
                state: RowState::Failed,
                reason: None,
                local_file: Some(file.clone()),
            })
            .collect(),
    });
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let now = Instant::now();
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
    let controls: Vec<_> = view
        .controls(now)
        .into_iter()
        .filter(|c| matches!(c.target, HistoryTarget::Action(HistoryAction::OpenFile(_))))
        .collect();
    assert_eq!(controls.len(), 4);
    let mut previous = None;
    for (control, index) in controls.iter().zip([0, 2, 0, 1]) {
        let HistoryTarget::Action(HistoryAction::OpenFile(target)) = control.target else {
            unreachable!()
        };
        match target {
            FileTarget::History { row, index: i, .. } => assert_eq!((row, i), (id, index)),
            FileTarget::Card { card, index: i } => assert_eq!((card, i), (2, index)),
        }
        assert!(control.label.starts_with("Open file"));
        let rect = control.bounds.unwrap();
        for (x, y) in [(16.0, 25.0), (46.0, 8.0)] {
            let hit = view.hit(Vector2::new(rect.x + x, rect.y + y), now);
            assert_eq!(hit, Some(control.target));
            page.hover(hit);
            view.set_interaction(hit, None, now)?;
            assert_eq!(page.selected(), None);
        }
        assert_ne!(
            view.hit(Vector2::new(rect.x + 46.0, rect.y + 24.0), now),
            Some(control.target)
        );
        assert_eq!(
            page.activate(control.target, now),
            Some(HistoryAction::OpenFile(target))
        );
        assert_ne!(previous, Some(target));
        previous = Some(target);
    }
    view.set_interaction(Some(controls[0].target), None, now)?;
    for action in [
        HistoryAction::RevealFile(id),
        HistoryAction::Copy(id),
        HistoryAction::Send(id),
        HistoryAction::Delete(id),
    ] {
        let target = HistoryTarget::Action(action);
        let rect = bounds(&view, now, target);
        assert_eq!(
            view.hit(Vector2::new(rect.x + 14.0, rect.y + 14.0), now),
            Some(target)
        );
        assert_eq!(page.activate(target, now), Some(action));
    }
    let retry = HistoryTarget::CardRow(2, 1);
    let rect = bounds(&view, now, retry);
    assert_eq!(
        view.hit(Vector2::new(rect.x + 8.0, rect.y + 8.0), now),
        Some(retry)
    );
    assert_eq!(
        page.activate(retry, now),
        Some(HistoryAction::RetryItem(77, 1))
    );
    let override_action = HistoryAction::RetryAsFile(77, 1);
    let override_target = HistoryTarget::Action(override_action);
    let override_rect = bounds(&view, now, override_target);
    assert!(override_rect.x + override_rect.width < rect.x);
    assert_eq!(
        view.hit(
            Vector2::new(override_rect.x + 8.0, override_rect.y + 8.0),
            now
        ),
        Some(override_target)
    );
    assert_eq!(page.activate(override_target, now), Some(override_action));
    for stale in [
        HistoryAction::RetryAsFile(77, 0),
        HistoryAction::RetryAsFile(76, 1),
    ] {
        assert_eq!(page.activate(HistoryTarget::Action(stale), now), None);
    }
    let update = page.card(2).unwrap().clone();
    for i in [0, 2] {
        let HistoryTarget::Action(HistoryAction::OpenFile(target)) = controls[i].target else {
            unreachable!()
        };
        page.file_unavailable(target);
        assert_eq!(page.activate(controls[i].target, now), None);
    }
    page.upsert_card(update);
    view.refresh(&scene, &page, &layout, now)?;
    let remaining: Vec<_> = view
        .controls(now)
        .into_iter()
        .filter(|c| matches!(c.target, HistoryTarget::Action(HistoryAction::OpenFile(_))))
        .map(|c| c.target)
        .collect();
    assert_eq!(remaining, [controls[1].target, controls[3].target]);
    page.remove_card(2);
    page.set_entries(HistoryList::default(), HistoryList::default());
    for control in controls {
        assert_eq!(page.activate(control.target, now), None);
    }
    Ok(())
}

#[test]
fn reveal_file_keeps_existing_actions_and_bubble_clear_on_hover() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let page = sample();
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let now = Instant::now();
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Full, now)?;
    for id in [pc(15), pc(16)] {
        let row = HistoryTarget::Row(id);
        let send = HistoryTarget::Action(HistoryAction::Send(id));
        assert_eq!(
            view.controls(now)
                .iter()
                .filter(|c| c.target == send)
                .count(),
            1
        );
        let actions: Vec<_> = view
            .controls(now)
            .into_iter()
            .filter(|c| {
                c.row == Some(id)
                    && !matches!(c.target, HistoryTarget::Action(HistoryAction::OpenFile(_)))
            })
            .collect();
        let original = bounds(&view, now, row);
        let mut expected = vec![
            HistoryAction::Copy(id),
            HistoryAction::Send(id),
            HistoryAction::Delete(id),
        ];
        if id == pc(15) {
            expected.insert(0, HistoryAction::RevealFile(id));
            assert_eq!(actions[0].label, "在文件资源管理器中显示");
        }
        assert_eq!(actions.len(), expected.len());
        view.set_interaction(Some(row), None, now)?;
        let mut right = 0.0;
        for (control, action) in actions.iter().zip(expected) {
            let rect = control.bounds.unwrap();
            assert!(rect.x > right);
            right = rect.right();
            let point = Vector2::new(rect.x + 14.0, rect.y + 14.0);
            view.set_interaction(Some(control.target), None, now)?;
            assert_eq!(view.hit(point, now), Some(HistoryTarget::Action(action)));
        }
        if id == pc(15) {
            assert!(right < WIDTH - PAD - 28.0 - 300.0);
        }
        assert_eq!(bounds(&view, now, row), original);
        view.set_interaction(None, None, now)?;
        let send = bounds(&view, now, send);
        assert_eq!(
            view.hit(Vector2::new(send.x + 14.0, send.y + 14.0), now),
            Some(row)
        );
    }
    Ok(())
}

#[test]
fn received_file_can_be_revealed_and_sent_to_any_phone_including_its_source() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let mut page = HistoryPage::new(Language::En);
    let row = HistoryRowId {
        source: Source::Phone,
        id: 1,
    };
    let entry = Entry {
        device_key: 1,
        id: row.id,
        created: "2026-12-17T12:15".into(),
        kind: "file".into(),
        files: vec![copiago_core::history::FileItem {
            name: "notes.txt".into(),
            local: copiago_core::files::local::LocalFile::capture(
                &std::env::current_exe().unwrap(),
            ),
        }],
        preview: format!("{}.txt\n40000000", "中文 ".repeat(50)).into_bytes(),
        ..Default::default()
    };
    page.set_entries(
        HistoryList {
            enabled: true,
            entries: vec![entry],
        },
        HistoryList {
            enabled: true,
            entries: vec![],
        },
    );
    let now = Instant::now();
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
    let target = HistoryTarget::Action(HistoryAction::RevealFile(row));
    view.reveal_control(target, now)?;
    let button = view
        .controls(now)
        .into_iter()
        .find(|c| c.target == target)
        .unwrap();
    assert_eq!(button.label, "Show in File Explorer");
    assert!(button.enabled && button.row == Some(row));
    let rect = button.bounds.unwrap();
    assert!(rect.x > PAD + 28.0 + 260.0 && rect.right() <= WIDTH);
    assert_eq!(
        view.hit(Vector2::new(rect.x + 14.0, rect.y + 14.0), now),
        Some(target)
    );
    let send = HistoryTarget::Action(HistoryAction::Send(row));
    let rect = bounds(&view, now, send);
    assert!(rect.right() <= WIDTH);
    assert_eq!(
        view.hit(Vector2::new(rect.x + 14., rect.y + 14.), now),
        Some(send)
    );
    assert_eq!(page.activate(send, now), Some(HistoryAction::Send(row)));
    page.set_phones(
        [1, 2]
            .map(|key| crate::settings_page::PhoneView {
                key,
                title: format!("Phone {key}"),
                detail: "USB".into(),
                online: true,
                file_busy: false,
            })
            .into(),
    );
    page.pick_recipients("notes.txt".into(), vec![1, 2]);
    assert!(page.recipients.as_ref().unwrap().checked.is_empty());
    page.activate(HistoryTarget::Recipient(1), now);
    page.activate(HistoryTarget::Recipient(2), now);
    assert_eq!(page.take_recipients(), [1, 2]);
    Ok(())
}

#[test]
fn recoloring_history_preserves_scroll_and_access_to_focused_actions() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let page = sample();
    let layout = PanelLayout::new(&page, 440.);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let now = Instant::now();
    let build = || PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now);
    let mut original = build()?;
    let target = HistoryTarget::Action(HistoryAction::Copy(pc(8)));
    original.reveal_control(target, now)?;
    let rect = bounds(&original, now, target);
    let point = Vector2::new(rect.x + 5., rect.y + 5.);
    assert_eq!(original.hit(point, now), Some(target));
    scene.set_dark(true)?;
    let mut dark = build()?;
    dark.restore_after_theme_change(&original, now)?;
    assert_eq!(dark.scroll_offset(), original.scroll_offset());
    assert_eq!(dark.hit(point, now), Some(target));
    let bubble = dark
        .slots
        .iter()
        .find_map(|s| s.item.bubble.as_ref())
        .unwrap();
    assert_eq!(
        bubble.selection.brush.Color()?,
        crate::components::DARK_THEME.accent
    );
    Ok(())
}

#[test]
fn filter_groups_fit_with_long_device_name_and_keep_independent_hit_targets() -> Result<()> {
    use crate::{
        history::{ContentFilter, HistoryStatus},
        stream::Filter,
    };
    let _thread = CompositionThread::new()?;
    let now = Instant::now();
    for language in [Language::ZhCn, Language::En] {
        let mut page = sample();
        page.set_language(language);
        page.set_status(HistoryStatus {
            connection: crate::components::Status::Connected,
            device_name: "Sample iPhone 16 Pro Max with a long device name".into(),
            ..Default::default()
        });
        let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
        let scene = PopupScene::offscreen(layout.bounds())?;
        let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
        for action in [
            HistoryTarget::Filter(Filter::Pc),
            HistoryTarget::Action(HistoryAction::Clear(Source::Pc)),
            HistoryTarget::Content(ContentFilter::Image),
            HistoryTarget::Content(ContentFilter::Text),
            HistoryTarget::Filter(Filter::Phone),
            HistoryTarget::Content(ContentFilter::Text),
        ] {
            let controls = view.controls(now);
            let filters: Vec<_> = controls
                .iter()
                .filter(|c| {
                    matches!(
                        c.target,
                        HistoryTarget::Filter(_) | HistoryTarget::Content(_)
                    )
                })
                .collect();
            assert_eq!(filters.len(), 6);
            let mut last = PAD;
            for control in filters {
                let bounds = control.bounds.unwrap();
                assert!(bounds.x >= last && bounds.right() <= WIDTH - PAD - 32.0);
                last = bounds.right();
                assert_eq!(view.hit(bounds.origin(), now), Some(control.target));
            }
            if matches!(action, HistoryTarget::Action(_)) && !page.can_clear(Source::Pc) {
                continue;
            }
            let area = controls
                .iter()
                .find(|c| c.target == action)
                .unwrap()
                .bounds
                .unwrap();
            assert_eq!(view.hit(area.origin(), now), Some(action));
            page.activate(action, now);
            view.refresh(&scene, &page, &layout, now)?;
            if page.content_filter().is_some() {
                assert!(
                    !view.controls(now).iter().any(|c| matches!(
                        c.target,
                        HistoryTarget::Action(HistoryAction::Clear(_))
                    ))
                );
            }
        }
    }
    Ok(())
}

#[test]
fn multi_device_filter_and_picker_are_independent_native_controls() -> Result<()> {
    use crate::{
        history::{ContentFilter, HistoryStatus},
        settings_page::PhoneView,
    };
    let _thread = CompositionThread::new()?;
    let now = Instant::now();
    for (language, height) in [(Language::ZhCn, 700.), (Language::En, 402.)] {
        let mut page = sample();
        page.set_language(language);
        let mut phones = vec![
            PhoneView {
                key: 21,
                title: "个人手机".into(),
                detail: "iPhone 16 Pro · Wi-Fi".into(),
                online: true,
                file_busy: false,
            },
            PhoneView {
                key: 32,
                title: "工作手机".into(),
                detail: "iPhone 15 · USB".into(),
                online: true,
                file_busy: false,
            },
        ];
        page.set_phones(phones.clone());
        page.set_status(HistoryStatus {
            connection: crate::components::Status::Connected,
            ..Default::default()
        });
        let layout = PanelLayout::new(&page, height);
        let scene = PopupScene::offscreen(layout.bounds())?;
        let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Reduced, now)?;
        let mut press =
            |page: &mut HistoryPage, target: HistoryTarget| -> Result<Option<HistoryAction>> {
                view.refresh(&scene, page, &layout, now)?;
                let ctrl = view
                    .controls(now)
                    .into_iter()
                    .find(|c| c.target == target)
                    .unwrap();
                assert!(ctrl.enabled);
                let rect = ctrl.bounds.unwrap();
                assert!(rect.y >= 0. && rect.bottom() <= height && rect.right() <= WIDTH);
                assert_eq!(view.hit(rect.origin(), now), Some(target));
                Ok(page.activate(target, now))
            };
        press(&mut page, HistoryTarget::Sources)?;
        press(&mut page, HistoryTarget::Device(21))?;
        press(&mut page, HistoryTarget::Content(ContentFilter::Text))?;
        assert_eq!(page.device_filter(), Some(21));
        page.pick_recipients("徒步路线.pdf".into(), vec![21, 32]);
        for id in [21, 32] {
            press(&mut page, HistoryTarget::Recipient(id))?;
        }
        // A busy phone cannot be selected while its sibling is available.
        phones[0].file_busy = true;
        page.set_phones(phones.clone());
        page.activate(HistoryTarget::Recipient(21), now);
        assert_eq!(page.recipients.as_ref().unwrap().checked, [32]);
        phones[0].file_busy = false;
        page.set_phones(phones.clone());
        press(&mut page, HistoryTarget::Recipient(21))?;
        // A disconnect after a click cannot reassign or reselect that phone.
        phones[0].online = false;
        page.set_phones(phones.clone());
        phones[0].online = true;
        page.set_phones(phones);
        let send = HistoryAction::ConfirmRecipients;
        assert_eq!(press(&mut page, HistoryTarget::Action(send))?, Some(send));
        assert_eq!(page.take_recipients(), [32]);
        assert_eq!(page.device_filter(), Some(21));
        assert_eq!(page.content_filter(), Some(ContentFilter::Text));
    }
    Ok(())
}

#[test]
fn filtered_rows_keep_their_layers_and_never_cross_during_a_rapid_reversal() -> Result<()> {
    use crate::history::ContentFilter;
    let _thread = CompositionThread::new()?;
    let mut page = sample();
    let layout = PanelLayout::new(&page, PREFERRED_HEIGHT);
    let scene = PopupScene::offscreen(layout.bounds())?;
    let mut now = Instant::now();
    let mut view = PanelView::new(&scene, &page, &layout, MotionPolicy::Full, now)?;
    let anchored = |view: &PanelView| {
        view.slots
            .iter()
            .find(|s| s.item.row == Some(pc(16)))
            .unwrap()
            .item
            .root
            .clone()
    };
    let last = anchored(&view);
    for delay in [0, 32, 82, 65, 250, 240] {
        now += Duration::from_millis(delay);
        page.activate(HistoryTarget::Content(ContentFilter::Text), now);
        view.refresh(&scene, &page, &layout, now)?;
        assert_eq!(anchored(&view), last);
        for ms in (0..=240).step_by(8) {
            let time = now + Duration::from_millis(ms);
            for pair in view.slots.windows(2) {
                let a = pair[0].bounds_at(time);
                let b = pair[1].bounds_at(time);
                assert!(a.bottom() <= b.y + 0.001, "frame {ms}: {a:?} {b:?}");
            }
        }
    }
    Ok(())
}
