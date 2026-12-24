//! Present the live history, settings and pairing pages on the Win32 UI thread.

mod preview;
mod text_drag;
mod theme;
use text_drag::MouseCapture;

use std::{
    cell::OnceCell,
    time::{Duration, Instant},
};

use copiago_core::tr;
use copiago_ui::{
    animation::{Animator, MotionPolicy},
    components::Rect,
    composition::{CompositionThread, POPUP_SETTINGS_CHANGED, PopupBounds, PopupHost, PopupScene},
    focus::{FocusElement, FocusEvent, FocusId, FocusRole},
    history::{HistoryAction, HistoryPage, HistoryTarget},
    page_transition::{PageDirection, PageSlide, transition_pages},
    panel::{PanelLayout, PanelView, ThumbnailPixels, ThumbnailRequest},
    settings_page::{
        ControlRole, SettingsAction, SettingsLayout, SettingsScreen, SettingsState, SettingsView,
    },
    stream::Filter,
};
use copiago_win::{image::decode_scaled, tray::Tray};
use windows::{
    UI::Composition::ContainerVisual,
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        UI::{
            Input::KeyboardAndMouse::{
                GetKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_DELETE,
                VK_DOWN, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
            },
            WindowsAndMessaging::{
                MSG, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
                WM_MOUSEWHEEL,
            },
        },
    },
    core::Result,
};
use windows_numerics::Vector2;

const WM_MOUSELEAVE: u32 = 0x02A3;
const SCROLL_FRAMES: Duration = Duration::from_millis(440);
const FRAME_INTERVAL: Duration = Duration::from_millis(32);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Screen {
    History,
    Settings,
    Guide,
}

impl Screen {
    fn settings(self) -> SettingsScreen {
        match self {
            Self::Settings => SettingsScreen::Settings,
            Self::Guide => SettingsScreen::PairingGuide,
            Self::History => unreachable!("history has its own view"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    History(HistoryTarget),
    Settings(SettingsAction),
}

pub(super) enum Input {
    Dispatch,
    Handled,
    Target(Target),
    MoveSelection(isize),
}

#[derive(Clone, Copy)]
pub(super) struct Models<'a> {
    pub history: &'a HistoryPage,
    pub settings: &'a SettingsState,
}

pub(super) struct Popup<'a> {
    thread: &'a OnceCell<CompositionThread>,
    host: Option<PopupHost<'a>>,
    view: Option<PageView>,
    preview: Option<preview::ImagePreview>,
    loading_preview: Option<preview::PreviewRequest>,
    screen: Screen,
    viewport: Option<Rect>,
    policy: MotionPolicy,
    appearance: theme::Appearance,
    pressed: Option<Target>,
    text_drag: Option<MouseCapture>,
    point: Option<Vector2>,
    hover_pending: bool,
    targets: Vec<(FocusId, Target)>,
    next_focus: u64,
    sample_until: Option<Instant>,
    next_frame: Option<Instant>,
    height: f32,
    available_height: f32,
    resize: Option<HeightTransition>,
    /// A dialog opened from the panel, such as the file picker, has focus.
    held: bool,
}

impl<'a> Popup<'a> {
    pub fn new(thread: &'a OnceCell<CompositionThread>) -> Self {
        Self {
            thread,
            host: None,
            view: None,
            preview: None,
            loading_preview: None,
            screen: Screen::History,
            viewport: None,
            policy: MotionPolicy::system(),
            appearance: theme::Appearance::default(),
            pressed: None,
            text_drag: None,
            point: None,
            hover_pending: false,
            targets: Vec::new(),
            next_focus: 0,
            sample_until: None,
            next_frame: None,
            height: 0.0,
            available_height: 0.0,
            resize: None,
            held: false,
        }
    }

    pub fn visible(&self) -> bool {
        self.view.is_some() && self.closing_until().is_none()
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// Keeps the panel open while a dialog it opened has focus, so choosing
    /// files does not collapse it. Releasing restores focus-loss dismissal.
    pub fn hold_open(&mut self, held: bool) {
        self.held = held;
        if let Some(host) = &self.host {
            host.set_dismiss_on_focus_loss(self.screen != Screen::Guide && !held);
        }
    }

    pub fn reactivate(&self, activate: bool) -> Result<()> {
        if !self.held
            && let Some(host) = &self.host
        {
            host.reshow(activate)?;
        }
        Ok(())
    }

    pub fn show(
        &mut self,
        tray: &Tray,
        screen: Screen,
        activate: bool,
        models: Models<'_>,
        now: Instant,
    ) -> Result<()> {
        if self.visible() {
            self.dismiss_preview(models, now)?;
            if self.screen == screen {
                self.clear_pointer();
                if let Some(view) = &mut self.view {
                    if let Body::History(panel) = &mut view.body {
                        panel.clear_text_selection()?;
                    }
                    view.scroll_to_start(now)?;
                }
                self.render(models, now)?;
            } else {
                self.navigate(screen, models, now)?;
            }
            return self.reactivate(activate);
        }
        self.hide();
        self.appearance.invalidate();
        self.screen = screen;
        self.policy = MotionPolicy::system();
        self.clear_pointer();

        if self.thread.get().is_none() {
            let _ = self.thread.set(CompositionThread::new()?);
        }
        let thread = self.thread.get().unwrap();
        let host = match &mut self.host {
            Some(host) => host,
            empty => {
                let mut host = PopupHost::new(thread)?;
                host.set_animate_dismissal(true);
                empty.insert(host)
            }
        };
        host.set_dismiss_on_focus_loss(screen != Screen::Guide && !self.held);
        let anchor = tray.icon_rect().ok().map(|rect| RECT {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        });
        host.show_at_tray_with_layout(
            anchor,
            None,
            activate,
            |available| {
                self.available_height = available;
                let layout = Layout::new(screen, &models, available)?;
                Ok((layout.bounds(), layout))
            },
            |scene, layout| {
                scene.set_dark(self.appearance.dark(models.settings.settings().theme))?;
                self.viewport = layout.viewport();
                self.height = layout.bounds().height;
                self.view = Some(PageView::new(
                    scene,
                    screen,
                    &layout,
                    &models,
                    self.policy,
                    now,
                )?);
                attach(scene, self.view.as_ref().unwrap())
            },
        )?;
        self.publish_and_decode(models, now)
    }

    pub fn navigate(&mut self, screen: Screen, models: Models<'_>, now: Instant) -> Result<()> {
        if !self.visible() || self.screen == screen {
            return Ok(());
        }
        self.dismiss_preview(models, now)?;
        let direction = if screen == Screen::Settings {
            PageDirection::Forward
        } else {
            PageDirection::Back
        };
        self.clear_pointer();
        let layout = Layout::new(screen, &models, self.available_height)?;
        self.resize_to(layout.bounds(), now)?;
        self.schedule_frames(now);
        let host = self.host.as_mut().unwrap();
        let previous = self.view.as_ref().unwrap();
        host.set_dismiss_on_focus_loss(screen != Screen::Guide && !self.held);
        let scene = host.scene().unwrap();
        let mut view = PageView::new(scene, screen, &layout, &models, self.policy, now)?;
        view.slide = transition_pages(
            &view.animator,
            scene.content(),
            previous.visual(),
            view.visual(),
            direction,
            previous.slide.as_ref(),
            now,
        )?;
        self.view = Some(view);
        self.screen = screen;
        self.viewport = layout.viewport();
        self.publish_and_decode(models, now)
    }

    pub fn render(&mut self, models: Models<'_>, now: Instant) -> Result<()> {
        if !self.visible() {
            return Ok(());
        }
        if let Some(preview) = &self.preview {
            if preview.current(models.history) {
                return Ok(());
            }
            return self.dismiss_preview(models, now);
        }
        let layout = Layout::new(self.screen, &models, self.available_height)?;
        self.resize_to(layout.bounds(), now)?;
        let host = self.host.as_ref().unwrap();
        let scene = host.scene().unwrap();
        let view = self.view.as_mut().unwrap();
        let recolor = scene.set_dark(self.appearance.dark(models.settings.settings().theme))?;
        if recolor || (self.viewport != layout.viewport() && !view.can_refresh(&layout)) {
            let scroll = view.scroll_offset();
            let mut next = PageView::new(scene, self.screen, &layout, &models, self.policy, now)?;
            if recolor
                && let (Body::History(next), Body::History(previous)) = (&mut next.body, &view.body)
            {
                next.restore_after_theme_change(previous, now)?;
            } else {
                next.restore_scroll(scroll, now)?;
            }
            // Only a theme or work-area change requires a new page. Exchange
            // it atomically with the background, without a whole-panel flash.
            if let Some(slide) = &view.slide {
                slide.detach(scene.content())?;
            }
            attach(scene, &next)?;
            scene.content().Children()?.Remove(view.visual())?;
            *view = next;
            self.viewport = layout.viewport();
        } else {
            view.refresh(scene, &layout, &models, self.policy, now)?;
            self.viewport = layout.viewport();
        }
        self.update_pointer(now)?;
        self.schedule_frames(now);
        self.publish_and_decode(models, now)
    }

    fn refresh_work_area(&mut self) -> Result<()> {
        let host = self.host.as_mut().unwrap();
        self.available_height = host.available_tray_height(None)?;
        let displayed = host.scene().unwrap().content().Size()?.Y;
        if displayed != self.height {
            self.height = displayed;
            self.resize = None;
        }
        Ok(())
    }

    fn resize_to(&mut self, bounds: PopupBounds, now: Instant) -> Result<()> {
        if self.policy.allows_motion() {
            if self
                .resize
                .is_some_and(|run| run.target.height == bounds.height)
            {
                return Ok(());
            }
            self.resize = (self.height != bounds.height).then_some(HeightTransition {
                start: self.height,
                target: bounds,
                since: now,
            });
        } else {
            self.resize = None;
            if self.height != bounds.height {
                self.host.as_mut().unwrap().resize_at_tray(bounds)?;
                self.height = bounds.height;
            }
        }
        Ok(())
    }

    pub fn close(&mut self, now: Instant) -> Result<()> {
        self.clear_pointer();
        if let Some(host) = &mut self.host {
            host.request_hide(now)?;
            if host.scene().is_none() {
                self.hide();
            }
        }
        Ok(())
    }

    pub fn hide(&mut self) {
        self.preview = None;
        self.loading_preview = None;
        self.view = None;
        self.targets.clear();
        self.sample_until = None;
        self.next_frame = None;
        self.resize = None;
        self.clear_pointer();
        if let Some(host) = &mut self.host {
            host.hide();
        }
    }

    pub fn closing_until(&self) -> Option<Instant> {
        self.host.as_ref().and_then(PopupHost::closing_until)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.closing_until()
            .or_else(|| self.preview.as_ref().and_then(|p| p.detail_due))
            .or(self.next_frame)
    }

    pub fn tick(&mut self, models: Models<'_>, now: Instant) -> Result<()> {
        if let Some(deadline) = self.closing_until() {
            if now >= deadline {
                self.hide();
            }
        } else if self.next_frame.is_some_and(|frame| now >= frame) {
            // Rows can move under a stationary pointer when scrolling.
            self.hover_pending |= self.point.is_some() && self.pressed.is_none();
            if let Some(run) = self.resize {
                let (bounds, finished) = run.sample(now);
                self.host.as_mut().unwrap().resize_at_tray(bounds)?;
                self.height = bounds.height;
                if finished {
                    self.resize = None;
                }
            }
            self.publish_and_decode(models, now)?;
            self.next_frame = self.sample_until.filter(|end| now < *end).map(|end| {
                (now + if self.resize.is_some() {
                    Duration::from_millis(16)
                } else {
                    FRAME_INTERVAL
                })
                .min(end)
            });
        }
        Ok(())
    }

    pub fn handle(
        &mut self,
        message: &windows_sys::Win32::UI::WindowsAndMessaging::MSG,
        models: Models<'_>,
        now: Instant,
    ) -> Result<Input> {
        match self.route_message(message, models, now)? {
            Input::Target(Target::History(HistoryTarget::Preview(row))) => {
                self.open_preview(row, models, now)?;
                Ok(Input::Handled)
            }
            input => Ok(input),
        }
    }

    fn route_message(
        &mut self,
        message: &windows_sys::Win32::UI::WindowsAndMessaging::MSG,
        models: Models<'_>,
        now: Instant,
    ) -> Result<Input> {
        // Do not borrow the view or initialize Composition for unrelated messages.
        let Some(host) = self
            .host
            .as_mut()
            .filter(|host| host.hwnd().0 == message.hwnd)
        else {
            return Ok(Input::Dispatch);
        };
        let message = MSG {
            hwnd: HWND(message.hwnd),
            message: message.message,
            wParam: WPARAM(message.wParam),
            lParam: LPARAM(message.lParam),
            pt: POINT {
                x: message.pt.x,
                y: message.pt.y,
            },
            time: message.time,
        };
        // Escape must return to the history before PopupHost can dismiss the window.
        if self.loading_preview.is_some() {
            if preview::escape(&message) {
                self.loading_preview = None;
                return Ok(Input::Handled);
            }
            if matches!(message.message, WM_LBUTTONDOWN | WM_KEYDOWN | WM_MOUSEWHEEL) {
                self.loading_preview = None;
            }
        }
        if self.preview.is_some() && preview::escape(&message) {
            self.dismiss_preview(models, now)?;
            return Ok(Input::Handled);
        }
        let view = &mut self.view;
        let mut rebuilt = false;
        if host.handle_message(&message, |scene| {
            rebuilt = true;
            scene.set_dark(self.appearance.dark(models.settings.settings().theme))?;
            let layout = Layout::new(self.screen, &models, self.available_height)?;
            let scroll = view.as_ref().map_or(0.0, PageView::scroll_offset);
            let mut next = PageView::new(scene, self.screen, &layout, &models, self.policy, now)?;
            next.restore_scroll(scroll, now)?;
            attach(scene, &next)?;
            *view = Some(next);
            Ok(())
        })? {
            if self.text_drag.take().is_some() {
                self.pressed = None;
            }
            if host.scene().is_none() {
                self.hide();
            } else if rebuilt {
                self.refresh_work_area()?;
                if let Some(previous) = self.preview.take() {
                    self.open_preview(previous.row, models, now)?;
                } else {
                    self.render(models, now)?;
                }
            } else if host.closing_until().is_none() {
                self.publish_and_decode(models, now)?;
            }
            return Ok(Input::Handled);
        }
        if !self.visible() {
            return Ok(Input::Dispatch);
        }
        if self.preview.is_some() {
            return self.preview_input(&message, models, now);
        }
        self.check_text_drag()?;
        if message.message == WM_KEYDOWN
            && let Some(input) = self.selection_key(&message)?
        {
            return Ok(input);
        }
        let host = self.host.as_ref().unwrap();
        let view = self.view.as_mut().unwrap();
        if let Some(event) = host.handle_focus_message(&message)? {
            return match event {
                FocusEvent::Changed(Some(id)) => {
                    if let Some(target) = self.target(id) {
                        self.reveal(target, models, now)?;
                    }
                    Ok(Input::Handled)
                }
                FocusEvent::Changed(None) => {
                    if let Body::History(panel) = &mut view.body {
                        panel.clear_action_focus()?;
                    }
                    Ok(Input::Handled)
                }
                FocusEvent::Activated(id) => {
                    let action = self.target(id);
                    host.notify_invoked(id);
                    let target = action.map(|action| match action {
                        Target::History(HistoryTarget::Row(id))
                            if message.message == WM_KEYDOWN
                                && message.wParam.0 == usize::from(VK_RETURN.0) =>
                        {
                            Target::History(HistoryTarget::Action(HistoryAction::Copy(id)))
                        }
                        _ => action,
                    });
                    Ok(target.map_or(Input::Handled, Input::Target))
                }
                _ => Ok(Input::Handled),
            };
        }
        match message.message {
            POPUP_SETTINGS_CHANGED => {
                self.appearance.invalidate();
                self.refresh_work_area()?;
                self.policy = MotionPolicy::system();
                self.render(models, now)?;
                Ok(Input::Handled)
            }
            WM_KEYDOWN => Ok(key_input(&message, self.screen, &models)),
            WM_MOUSEWHEEL => {
                view.scroll((message.wParam.0 >> 16) as i16, now)?;
                self.hover_pending = self.point.is_some() && self.pressed.is_none();
                self.schedule_frames(now);
                self.publish_and_decode(models, now)?;
                Ok(Input::Handled)
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                self.handle_pointer_message(&message, now)
            }
            WM_MOUSELEAVE if self.text_drag.is_some() => {
                self.point = None;
                Ok(Input::Handled)
            }
            WM_MOUSELEAVE => {
                self.clear_pointer();
                self.update_pointer(now)?;
                Ok(Input::Handled)
            }
            _ => Ok(Input::Dispatch),
        }
    }

    fn pointer_position(&mut self, message: &MSG) -> Vector2 {
        let host = self.host.as_ref().unwrap();
        if self.point.is_none() {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: host.hwnd(),
                dwHoverTime: 0,
            };
            // SAFETY: The structure and the owning HWND are valid for the call.
            let _ = unsafe { TrackMouseEvent(&mut track) };
        }
        let point = host.scene().unwrap().client_to_dips(POINT {
            x: i32::from(message.lParam.0 as i16),
            y: i32::from((message.lParam.0 >> 16) as i16),
        });
        self.point = Some(point);
        point
    }

    fn handle_pointer_message(&mut self, message: &MSG, now: Instant) -> Result<Input> {
        let point = self.pointer_position(message);
        let point = self.view.as_ref().unwrap().local(point, now);
        self.hover_pending = message.message == WM_MOUSEMOVE && self.pressed.is_none();
        let target = self.view.as_ref().unwrap().hit(point, now);
        self.selection_pointer(message, target, point, now)?;
        let action = match message.message {
            // The first release has already opened the file.
            WM_LBUTTONDBLCLK
                if matches!(
                    target,
                    Some(Target::History(HistoryTarget::Action(
                        HistoryAction::OpenFile(_)
                    )))
                ) =>
            {
                self.pressed = None;
                None
            }
            WM_LBUTTONDBLCLK if matches!(target, Some(Target::History(HistoryTarget::Row(_)))) => {
                let Some(Target::History(HistoryTarget::Row(id))) = target else {
                    unreachable!()
                };
                self.pressed = None;
                Some(Target::History(HistoryTarget::Action(HistoryAction::Copy(
                    id,
                ))))
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                self.pressed = target;
                None
            }
            WM_LBUTTONUP => self
                .pressed
                .take()
                .filter(|pressed| Some(*pressed) == target),
            _ => None,
        };
        if let Some(action) = action {
            let focus = self
                .targets
                .iter()
                .find(|(_, target)| *target == action)
                .map(|(id, _)| *id);
            if let Some(id) = focus {
                let host = self.host.as_ref().unwrap();
                host.set_focused_element(Some(id))?;
                host.notify_invoked(id);
            }
        }
        self.update_pointer(now)?;
        Ok(action.map_or(Input::Handled, Input::Target))
    }

    pub fn reveal(&mut self, target: Target, models: Models<'_>, now: Instant) -> Result<()> {
        if let Some(view) = self.view.as_mut() {
            match (&mut view.body, target) {
                (Body::History(view), Target::History(target)) => {
                    view.reveal_control(target, now)?
                }
                (Body::Settings(settings), Target::Settings(action)) => {
                    settings.reveal(&view.animator, action, now)?;
                }
                _ => {}
            }
            self.schedule_frames(now);
            self.publish_and_decode(models, now)?;
        }
        Ok(())
    }

    pub fn focus(&self, target: Target) -> Result<()> {
        if let Some(host) = &self.host
            && let Some((id, _)) = self.targets.iter().find(|(_, action)| *action == target)
        {
            host.set_focused_element(Some(*id))?;
        }
        Ok(())
    }

    fn clear_pointer(&mut self) {
        self.text_drag = None;
        self.point = None;
        self.pressed = None;
        self.hover_pending = true;
    }

    /// Only actual pointer changes and animation frames need a hit test. Keep
    /// the pressed row's actions stable until the corresponding mouse-up.
    pub(super) fn update_hover(&mut self, page: &mut HistoryPage, now: Instant) -> bool {
        if self.preview.is_some() {
            return false;
        }
        if !std::mem::take(&mut self.hover_pending) || self.pressed.is_some() {
            return false;
        }
        let target = self.point.and_then(|point| {
            let view = self.view.as_ref()?;
            view.hit(view.local(point, now), now)
        });
        page.hover(match target {
            Some(Target::History(target)) => Some(target),
            _ => None,
        })
    }

    fn update_pointer(&mut self, now: Instant) -> Result<()> {
        if let Some(view) = self.view.as_mut() {
            let point = self.point.map(|point| view.local(point, now));
            match &mut view.body {
                Body::History(history) => {
                    let hovered = point.and_then(|point| history.hit(point, now));
                    let pressed = match self.pressed {
                        Some(Target::History(target)) => Some(target),
                        _ => None,
                    };
                    history.set_interaction(hovered, pressed, now)?;
                }
                Body::Settings(settings) => {
                    let pressed = match self.pressed {
                        Some(Target::Settings(action)) => Some(action),
                        _ => None,
                    };
                    settings.set_pointer(&view.animator, point, pressed, now)?;
                }
            }
        }
        Ok(())
    }

    fn schedule_frames(&mut self, now: Instant) {
        if self.policy.allows_motion() {
            self.sample_until = Some(now + SCROLL_FRAMES);
            // A burst of progress events must not keep pushing the first resize frame back.
            let interval = if self.resize.is_some() {
                Duration::from_millis(16)
            } else {
                FRAME_INTERVAL
            };
            let due = now + interval;
            self.next_frame = Some(self.next_frame.map_or(due, |pending| pending.min(due)));
        }
    }

    fn target(&self, id: FocusId) -> Option<Target> {
        self.targets
            .iter()
            .find(|(key, _)| id == *key)
            .map(|(_, target)| *target)
    }

    fn publish_and_decode(&mut self, models: Models<'_>, now: Instant) -> Result<()> {
        if self.preview.is_some() {
            return Ok(());
        }
        self.check_text_drag()?;
        let host = self.host.as_ref().unwrap();
        let scene = host.scene().unwrap();
        let focused = host.focused_element().and_then(|id| self.target(id));
        let view = self.view.as_mut().unwrap();
        let mut previous = std::mem::take(&mut self.targets);
        let mut id_for = |target| {
            let id = if let Some(index) = previous.iter().position(|(_, action)| *action == target)
            {
                previous.swap_remove(index).0
            } else {
                self.next_focus += 1;
                FocusId(self.next_focus)
            };
            self.targets.push((id, target));
            id
        };
        let mut elements = Vec::new();
        let x = view.slide.as_ref().map_or(0., |slide| slide.x(now));
        if x == 0. {
            view.slide = None;
        }
        match &mut view.body {
            Body::Settings(view) => {
                for control in view.controls(now) {
                    let role = match control.role {
                        ControlRole::Button => FocusRole::Button,
                        ControlRole::Toggle { checked } => FocusRole::Toggle { checked },
                        ControlRole::Choice { selected } => FocusRole::Toggle { checked: selected },
                    };
                    elements.push(FocusElement {
                        id: id_for(Target::Settings(control.action)),
                        parent: None,
                        name: control.label.to_owned(),
                        role,
                        bounds: control.bounds,
                        enabled: control.enabled,
                    });
                }
            }
            Body::History(view) => {
                if self.text_drag.is_some()
                    && let Some(point) = self.point
                {
                    view.extend_text_selection(point - Vector2::new(x, 0.), now)?;
                }
                view.refresh_thumbnails(scene, models.history, now, thumbnail)?;
                let controls = view.controls(now);
                let list = FocusId(0);
                let mut last_row = None;
                let mut list_published = false;
                for control in controls {
                    let id = id_for(Target::History(control.target));
                    let (role, parent) = match control.target {
                        HistoryTarget::Row(_) => {
                            if !list_published {
                                list_published = true;
                                elements.push(FocusElement {
                                    id: list,
                                    parent: None,
                                    name: tr!(models.settings.language(), "剪贴板历史")
                                        .into_owned(),
                                    role: FocusRole::List,
                                    bounds: self.viewport,
                                    enabled: true,
                                });
                            }
                            last_row = Some(id);
                            (FocusRole::ListItem, Some(list))
                        }
                        HistoryTarget::Filter(source) => (
                            FocusRole::Toggle {
                                checked: models.history.filter() == source,
                            },
                            None,
                        ),
                        HistoryTarget::Content(content) => (
                            FocusRole::Toggle {
                                checked: models.history.content_filter() == Some(content),
                            },
                            None,
                        ),
                        _ if control.row.is_some() => (FocusRole::Button, last_row),
                        _ => (FocusRole::Button, None),
                    };
                    elements.push(FocusElement {
                        id,
                        parent,
                        name: control.label,
                        role,
                        bounds: control.bounds,
                        enabled: control.enabled,
                    });
                }
            }
        }
        if x != 0. {
            let size = scene.content().Size()?;
            let viewport = Rect::new(0., 0., size.X, size.Y);
            for element in &mut elements {
                element.bounds = element
                    .bounds
                    .and_then(|r| r.translated(Vector2::new(x, 0.)).intersect(viewport));
            }
        }
        let moving = x != 0.
            || match (&view.body, focused) {
                (Body::Settings(view), Some(Target::Settings(action))) => {
                    view.is_moving(action, now)
                }
                _ => false,
            };
        host.set_focus_elements_with_motion(elements, moving)
    }
}

impl Drop for Popup<'_> {
    fn drop(&mut self) {
        self.hide();
    }
}

fn key_input(message: &MSG, screen: Screen, models: &Models<'_>) -> Input {
    let key = message.wParam.0 as u16;
    if screen == Screen::History && models.history.overlay_open() {
        return if key == 27 {
            Input::Target(Target::History(HistoryTarget::DismissOverlay))
        } else {
            Input::Dispatch
        };
    }
    let target = match screen {
        Screen::History => match key {
            key if key == VK_UP.0 => return Input::MoveSelection(-1),
            key if key == VK_DOWN.0 => return Input::MoveSelection(1),
            key if key == VK_LEFT.0 => {
                Some(HistoryTarget::Filter(cycle(models.history.filter(), -1)))
            }
            key if key == VK_RIGHT.0 => {
                Some(HistoryTarget::Filter(cycle(models.history.filter(), 1)))
            }
            key if key == VK_DELETE.0 => models
                .history
                .selected()
                .map(|id| HistoryTarget::Action(HistoryAction::Delete(id))),
            key if key == VK_RETURN.0 => models
                .history
                .selected()
                .map(|id| HistoryTarget::Action(HistoryAction::Copy(id))),
            _ => None,
        }
        .map(Target::History),
        Screen::Guide if key == VK_RETURN.0 => {
            let connection = models.settings.connection();
            Some(Target::Settings(if connection.pairing_complete() {
                SettingsAction::FinishPairing
            } else if connection.phase.can_continue() {
                SettingsAction::Retry
            } else {
                SettingsAction::RequestPair
            }))
        }
        _ => None,
    };
    target.map_or(Input::Dispatch, Input::Target)
}

/// Left and Right step through the header's filter segments, stopping at the ends.
fn cycle(filter: Filter, step: isize) -> Filter {
    const ORDER: [Filter; 3] = [Filter::All, Filter::Phone, Filter::Pc];
    let index = ORDER.iter().position(|f| *f == filter).unwrap_or(0);
    ORDER[index.saturating_add_signed(step).min(ORDER.len() - 1)]
}

fn control_down() -> bool {
    // SAFETY: GetKeyState reads the calling thread's event queue keyboard state.
    (unsafe { GetKeyState(i32::from(VK_CONTROL.0)) }) < 0
}

/// Painting a row must never decrypt and decode a full photo on the UI thread.
/// The panel has already checked the stored PNG's byte and pixel bounds.
fn thumbnail(request: ThumbnailRequest<'_>) -> Option<ThumbnailPixels> {
    let picture = decode_scaled(request.preview?, request.width, request.height).ok()?;
    let (width, height) = picture.dimensions();
    Some(ThumbnailPixels {
        width,
        height,
        bgra: picture.pixels().to_vec(),
    })
}

#[derive(Clone, Copy)]
struct HeightTransition {
    start: f32,
    target: PopupBounds,
    since: Instant,
}

impl HeightTransition {
    fn sample(self, now: Instant) -> (PopupBounds, bool) {
        let t = (now.saturating_duration_since(self.since).as_secs_f32() / 0.24).min(1.0);
        let height = self.target.height + (self.start - self.target.height) * (1.0 - t).powi(3);
        (
            PopupBounds {
                height,
                ..self.target
            },
            t >= 1.0,
        )
    }
}

enum Layout {
    History(Box<PanelLayout>),
    Settings(SettingsLayout),
}

impl Layout {
    fn new(screen: Screen, models: &Models<'_>, available_height: f32) -> Result<Self> {
        Ok(if screen == Screen::History {
            Self::History(Box::new(PanelLayout::new(models.history, available_height)))
        } else {
            Self::Settings(SettingsLayout::measure(
                models.settings,
                screen.settings(),
                available_height,
            )?)
        })
    }

    fn bounds(&self) -> PopupBounds {
        match self {
            Self::History(layout) => layout.bounds(),
            Self::Settings(layout) => layout.bounds(),
        }
    }

    fn viewport(&self) -> Option<Rect> {
        match self {
            Self::History(layout) => Some(layout.viewport()),
            Self::Settings(_) => None,
        }
    }
}

enum Body {
    History(Box<PanelView>),
    Settings(Box<SettingsView>),
}

struct PageView {
    slide: Option<PageSlide>,
    animator: Animator,
    body: Body,
}

impl PageView {
    fn new(
        scene: &PopupScene,
        screen: Screen,
        layout: &Layout,
        models: &Models<'_>,
        policy: MotionPolicy,
        now: Instant,
    ) -> Result<Self> {
        let animator = Animator::new(scene.compositor(), policy)?;
        let body = match layout {
            Layout::History(layout) => Body::History(Box::new(PanelView::new(
                scene,
                models.history,
                layout,
                policy,
                now,
            )?)),
            Layout::Settings(geometry) => Body::Settings(Box::new(SettingsView::with_layout(
                scene,
                &animator,
                models.settings,
                screen.settings(),
                now,
                geometry,
            )?)),
        };
        Ok(Self {
            animator,
            body,
            slide: None,
        })
    }

    fn visual(&self) -> &ContainerVisual {
        match &self.body {
            Body::History(view) => view.visual(),
            Body::Settings(view) => view.visual(),
        }
    }

    /// The settings rows and history viewport both reflow in place.
    fn can_refresh(&self, layout: &Layout) -> bool {
        match (&self.body, layout) {
            (Body::History(view), Layout::History(layout)) => view.can_refresh(layout),
            (Body::Settings(_), Layout::Settings(_)) => true,
            _ => false,
        }
    }

    fn refresh(
        &mut self,
        scene: &PopupScene,
        layout: &Layout,
        models: &Models<'_>,
        policy: MotionPolicy,
        now: Instant,
    ) -> Result<()> {
        self.animator.set_policy(policy);
        match (&mut self.body, layout) {
            (Body::History(view), Layout::History(layout)) => {
                view.set_motion_policy(policy);
                view.refresh(scene, models.history, layout, now)
            }
            (Body::Settings(view), Layout::Settings(geometry)) => {
                view.update_layout(scene, &self.animator, models.settings, now, geometry)
            }
            _ => unreachable!("layout belongs to the mounted page"),
        }
    }

    fn local(&self, point: Vector2, now: Instant) -> Vector2 {
        point - Vector2::new(self.slide.as_ref().map_or(0., |s| s.x(now)), 0.)
    }

    fn hit(&self, point: Vector2, now: Instant) -> Option<Target> {
        match &self.body {
            Body::History(view) => view.hit(point, now).map(Target::History),
            Body::Settings(view) => view.hit_test(point, now).map(Target::Settings),
        }
    }

    fn scroll_offset(&self) -> f32 {
        match &self.body {
            Body::History(view) => view.scroll_offset(),
            Body::Settings(view) => view.scroll_offset(),
        }
    }

    fn restore_scroll(&mut self, offset: f32, now: Instant) -> Result<()> {
        match &mut self.body {
            Body::History(view) => view.restore_scroll(offset, now),
            Body::Settings(view) => view.restore_scroll(offset, now),
        }
    }

    /// Reopening shows the newest item on the history page and the top of a settings page.
    fn scroll_to_start(&mut self, now: Instant) -> Result<()> {
        match &mut self.body {
            Body::History(view) => view.restore_scroll(f32::MAX, now),
            Body::Settings(view) => view.restore_scroll(0.0, now),
        }
    }

    fn scroll(&mut self, delta: i16, now: Instant) -> Result<()> {
        match &mut self.body {
            Body::History(view) => view.scroll_wheel(delta, now),
            Body::Settings(view) => view.scroll_wheel(&self.animator, delta, now),
        }
    }
}

fn attach(scene: &PopupScene, view: &PageView) -> Result<()> {
    scene.content().Children()?.InsertAtTop(view.visual())
}
