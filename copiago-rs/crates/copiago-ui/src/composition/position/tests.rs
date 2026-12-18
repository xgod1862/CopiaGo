use super::*;

mod live;

const CARD: PopupBounds = PopupBounds::new(392.0, 452.0, 24.0);
const DISPLAY: RECT = rect(-2560, -1440, 0, 0);

const fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn card_box(placement: Placement) -> RECT {
    rect(
        placement.position.x,
        placement.position.y,
        placement.position.x + placement.width,
        placement.position.y + placement.height,
    )
}

fn anchor(work: RECT, bar: Option<RECT>, icon: Option<RECT>) -> TrayPlacement {
    TrayPlacement::on_display(
        HMONITOR::default(),
        DISPLAY,
        work,
        bar.and_then(|bar| Edge::from_bar(DISPLAY, bar).map(|edge| (edge, bar))),
        icon,
    )
}

#[test]
fn preview_work_area_respects_side_taskbar_negative_origin_and_fractional_dpi() {
    let bar = rect(-2560, -1440, -2460, 0);
    let tray = anchor(DISPLAY, Some(bar), None);
    for dpi in [96, 120, 144, 168, 192] {
        let bounds = PopupBounds::new(tray.available_width(dpi), tray.available_height(dpi), 24.);
        let placed = card_box(tray.place(bounds, dpi).unwrap());
        let margin = (12. * dpi as f32 / 96.).round() as i32;
        assert!(placed.left >= bar.right + margin && placed.right <= DISPLAY.right - margin);
        assert!(placed.top >= DISPLAY.top + margin && placed.bottom <= DISPLAY.bottom - margin);
    }
}

#[test]
fn all_taskbar_edges_anchor_inside_the_correct_monitor_at_each_dpi() {
    for (edge, bar, work, icon, offset, pivot) in [
        (
            Edge::Left,
            rect(-2560, -1440, -2512, 0),
            rect(-2512, -1440, 0, 0),
            rect(-2552, -400, -2528, -376),
            Vector3::new(-18.0, 0.0, 0.0),
            Vector3::new(0.0, 226.0, 0.0),
        ),
        (
            Edge::Top,
            rect(-2560, -1440, 0, -1392),
            rect(-2560, -1392, 0, 0),
            rect(-850, -1428, -826, -1404),
            Vector3::new(0.0, -18.0, 0.0),
            Vector3::new(196.0, 0.0, 0.0),
        ),
        (
            Edge::Right,
            rect(-48, -1440, 0, 0),
            rect(-2560, -1440, -48, 0),
            rect(-42, -400, -18, -376),
            Vector3::new(18.0, 0.0, 0.0),
            Vector3::new(392.0, 226.0, 0.0),
        ),
        (
            Edge::Bottom,
            rect(-2560, -48, 0, 0),
            rect(-2560, -1440, 0, -48),
            rect(-850, -42, -826, -18),
            Vector3::new(0.0, 18.0, 0.0),
            Vector3::new(196.0, 452.0, 0.0),
        ),
    ] {
        assert_eq!(Edge::from_bar(DISPLAY, bar), Some(edge));
        assert_eq!(Edge::from_work_area(DISPLAY, work, Some(icon)), edge);
        let (axis, actual_offset, actual_pivot) = edge.entrance(CARD.width, CARD.height);
        assert_eq!(actual_offset, offset);
        assert_eq!(actual_pivot, pivot);
        assert_eq!(matches!(axis, Axis::X), offset.X != 0.0);

        let tray = anchor(work, Some(bar), Some(icon));
        for (dpi, width, height, gap) in
            [(96, 392, 452, 12), (144, 588, 678, 18), (192, 784, 904, 24)]
        {
            let placement = tray.place(CARD, dpi).unwrap();
            let expected = match edge {
                Edge::Left => rect(
                    work.left + gap,
                    work.bottom - gap - height,
                    work.left + gap + width,
                    work.bottom - gap,
                ),
                Edge::Top => rect(
                    work.right - gap - width,
                    work.top + gap,
                    work.right - gap,
                    work.top + gap + height,
                ),
                Edge::Right => rect(
                    work.right - gap - width,
                    work.bottom - gap - height,
                    work.right - gap,
                    work.bottom - gap,
                ),
                Edge::Bottom => rect(
                    work.right - gap - width,
                    work.bottom - gap - height,
                    work.right - gap,
                    work.bottom - gap,
                ),
            };
            assert_eq!(card_box(placement), expected);
            // Without an Explorer window, the tray icon still identifies a real reserved edge.
            assert_eq!(
                card_box(anchor(work, None, Some(icon)).place(CARD, dpi).unwrap()),
                expected
            );
            // A revealed auto-hide taskbar can overlap rcWork.
            assert_eq!(
                card_box(anchor(DISPLAY, Some(bar), None).place(CARD, dpi).unwrap()),
                expected
            );
            assert_eq!(intersection(expected, work), Some(expected));
        }
    }
}
