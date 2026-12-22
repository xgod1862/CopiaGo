//! Capture only a press in the text body. Hover buttons and all other
//! targets keep their existing click handling.
use windows::{
    Win32::{
        Foundation::HWND,
        UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture},
    },
    core::Result,
};

use super::{
    Body, HistoryTarget, Input, Instant, MSG, Popup, Target, VK_CONTROL, Vector2, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, control_down,
};

pub(super) struct MouseCapture(HWND);

impl MouseCapture {
    pub(super) fn capture(hwnd: HWND) -> Option<Self> {
        // SAFETY: This is the popup HWND owned by the current UI thread.
        unsafe {
            let _ = SetCapture(hwnd);
        }
        let drag = Self(hwnd);
        drag.owns_capture().then_some(drag)
    }

    pub(super) fn owns_capture(&self) -> bool {
        // SAFETY: GetCapture queries only the current thread.
        unsafe { GetCapture() == self.0 }
    }
}

impl Drop for MouseCapture {
    fn drop(&mut self) {
        if self.owns_capture() {
            // SAFETY: Never release a different window's capture.
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }
}

impl Popup<'_> {
    pub(super) fn selection_key(&mut self, message: &MSG) -> Result<Option<Input>> {
        let key = message.wParam.0 as u16;
        if key != VK_CONTROL.0 || self.text_drag.is_none() {
            self.clear_pointer();
        }
        let Body::History(panel) = &mut self.view.as_mut().unwrap().body else {
            return Ok(None);
        };
        if key == u16::from(b'C') && control_down() {
            // Holding C must not repeat writes or replace a selected excerpt.
            if message.lParam.0 & (1 << 30) != 0 {
                return Ok(Some(Input::Handled));
            }
            return Ok(Some(
                panel.copy_action().map_or(Input::Dispatch, |action| {
                    Input::Target(Target::History(HistoryTarget::Action(action)))
                }),
            ));
        }
        if key != VK_CONTROL.0 {
            panel.clear_text_selection()?;
        }
        Ok(None)
    }

    pub(super) fn selection_pointer(
        &mut self,
        message: &MSG,
        target: Option<Target>,
        point: Vector2,
        now: Instant,
    ) -> Result<()> {
        let Body::History(panel) = &mut self.view.as_mut().unwrap().body else {
            return Ok(());
        };
        match message.message {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                self.text_drag = None;
                panel.clear_text_selection()?;
                if message.message == WM_LBUTTONDOWN
                    && let Some(Target::History(HistoryTarget::Row(row))) = target
                    && panel.begin_text_selection(row, point, now)?
                {
                    self.text_drag = MouseCapture::capture(message.hwnd);
                    if self.text_drag.is_none() {
                        panel.clear_text_selection()?;
                    }
                }
            }
            // A missed button-up must not turn later hover into a drag.
            WM_MOUSEMOVE if self.text_drag.is_some() && message.wParam.0 & 1 == 0 => {
                panel.clear_text_selection()?;
                self.clear_pointer();
            }
            WM_MOUSEMOVE | WM_LBUTTONUP if self.text_drag.is_some() => {
                panel.extend_text_selection(point, now)?;
                if message.message == WM_LBUTTONUP {
                    self.text_drag = None;
                }
            }
            _ => {}
        }
        Ok(())
    }

    // WM_CAPTURECHANGED is sent directly to the window procedure, not
    // queued. Recheck ownership before processing input or scroll frames.
    pub(super) fn check_text_drag(&mut self) -> Result<()> {
        if self
            .text_drag
            .as_ref()
            .is_some_and(|drag| !drag.owns_capture())
        {
            self.clear_pointer();
            if let Some(view) = &mut self.view
                && let Body::History(panel) = &mut view.body
            {
                panel.clear_text_selection()?;
            }
        }
        Ok(())
    }
}
