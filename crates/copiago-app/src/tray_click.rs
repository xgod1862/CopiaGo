//! Mouse clicks on the notification icon, independent of menu and keyboard commands.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Click {
    Open,
    Close,
    Reactivate,
    Ignore,
}

#[derive(Default)]
pub(super) struct TrayClicks {
    pressed: Option<(u32, bool)>,
    last: Option<(u32, bool)>,
}

impl TrayClicks {
    /// Explorer can take focus on button-down, before it sends the selection.
    /// Remember an open panel even if its dismissal finishes before button-up.
    pub(super) fn press(&mut self, time: u32, visible: bool, interval: u32) -> Click {
        self.pressed = Some((time, visible));
        // Cancel a pending focus-loss dismissal immediately. The user can hold
        // the second press longer than the popup's dismissal delay.
        if visible && self.repeated(time, visible, interval) {
            Click::Reactivate
        } else {
            Click::Ignore
        }
    }

    pub(super) fn select(&mut self, time: u32, visible: bool, interval: u32) -> Click {
        let (time, was_visible) = self.pressed.take().unwrap_or((time, visible));
        let open = if self.repeated(time, was_visible, interval) {
            was_visible
        } else {
            !was_visible
        };
        self.last = Some((time, open));
        match (open, visible) {
            (true, false) => Click::Open,
            (true, true) => Click::Reactivate,
            (false, true) => Click::Close,
            (false, false) => Click::Ignore,
        }
    }

    // Shell message times wrap every 2^32 ms. A slow first render must not
    // turn a queued double-click into two independent toggles.
    // An intervening close (Esc) or open (menu) starts a new gesture.
    fn repeated(&self, time: u32, visible: bool, interval: u32) -> bool {
        self.last
            .is_some_and(|(last, opened)| opened == visible && time.wrapping_sub(last) <= interval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_clicks_toggle_immediately() {
        let mut clicks = TrayClicks::default();
        assert_eq!(clicks.select(0, false, 500), Click::Open);
        assert_eq!(clicks.select(501, true, 500), Click::Close);
        assert_eq!(clicks.select(1002, false, 500), Click::Open);
    }

    #[test]
    fn escape_and_menu_activation_allow_an_immediate_new_click() {
        let mut clicks = TrayClicks::default();
        assert_eq!(clicks.select(100, false, 500), Click::Open);
        assert_eq!(clicks.select(200, false, 500), Click::Open);
        assert_eq!(clicks.select(800, true, 500), Click::Close);
        assert_eq!(clicks.select(900, true, 500), Click::Close);
    }

    #[test]
    fn double_click_preserves_the_first_result_in_both_directions() {
        let mut clicks = TrayClicks::default();
        assert_eq!(clicks.select(0, false, 650), Click::Open);
        assert_eq!(clicks.select(620, true, 650), Click::Reactivate);
        assert_eq!(clicks.select(1400, true, 650), Click::Close);
        assert_eq!(clicks.select(1520, false, 650), Click::Ignore);
    }

    #[test]
    fn losing_focus_while_pressed_cannot_reopen_the_popup() {
        let mut clicks = TrayClicks::default();
        assert_eq!(clicks.press(100, true, 500), Click::Ignore);
        assert_eq!(clicks.select(600, false, 500), Click::Ignore);
        assert_eq!(clicks.select(1200, false, 500), Click::Open);
    }

    #[test]
    fn use_the_press_time_even_if_release_is_delayed_or_the_clock_wraps() {
        let mut clicks = TrayClicks::default();
        clicks.press(u32::MAX - 99, false, 200);
        assert_eq!(clicks.select(u32::MAX - 49, false, 200), Click::Open);
        assert_eq!(clicks.press(100, true, 200), Click::Reactivate);
        assert_eq!(clicks.select(320, true, 200), Click::Reactivate);
        clicks.press(400, true, 200);
        assert_eq!(clicks.select(420, true, 200), Click::Close);
    }

    #[test]
    fn holding_the_second_press_keeps_the_first_clicks_result() {
        let mut clicks = TrayClicks::default();
        assert_eq!(clicks.select(100, false, 500), Click::Open);
        assert_eq!(clicks.press(210, true, 500), Click::Reactivate);
        assert_eq!(clicks.select(800, false, 500), Click::Open);
        assert_eq!(clicks.select(1300, true, 500), Click::Close);
        assert_eq!(clicks.press(1420, false, 500), Click::Ignore);
        assert_eq!(clicks.select(2100, false, 500), Click::Ignore);
    }
}
