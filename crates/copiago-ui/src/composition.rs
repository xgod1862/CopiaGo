//! Win32 popup host and drawing primitives for the Visual Layer.

mod drawing;
mod position;
mod ring;
mod thread;
mod window;

pub use drawing::{Font, MAX_THUMBNAIL_SIDE, TextMeasurer, TextStyle, TextSurface};
pub use thread::CompositionThread;
pub use window::POPUP_SETTINGS_CHANGED;

use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
    time::{Duration, Instant},
};

use crate::{
    animation::MotionPolicy,
    components::{DARK_THEME, LIGHT_THEME, Rect, Theme},
    focus::{Card, FocusElement, FocusEvent, FocusId},
};
use drawing::Drawing;
use position::TrayPlacement;
use window::{CLOSE_POPUP, DISMISS_POPUP, DPI_CHANGED, Placement, PopupWindows, RETRY_ACTIVATION};
use windows::{
    UI::{
        Color,
        Composition::{
            CompositionColorBrush, CompositionRoundedRectangleGeometry, Compositor,
            ContainerVisual, Desktop::DesktopWindowTarget, ShapeVisual, SpriteVisual, Visual,
        },
    },
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HWND, POINT, RECT},
        System::WinRT::Composition::ICompositorDesktopInterop,
        UI::{
            Input::KeyboardAndMouse::VK_ESCAPE,
            WindowsAndMessaging::{MSG, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN},
        },
    },
    core::{Error, Interface, Result},
};
use windows_numerics::{Vector2, Vector3};

pub const DEFAULT_DPI: u32 = 96;
const SHADOW_MARGIN: f32 = 40.0;
const HIDE_MS: u32 = 170;

pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        A: 255,
        R: r,
        G: g,
        B: b,
    }
}

/// The card dimensions in DIPs, excluding the shadow.
#[derive(Clone, Copy, Debug)]
pub struct PopupBounds {
    pub width: f32,
    pub height: f32,
    pub radius: f32,
}

impl PopupBounds {
    pub const fn new(width: f32, height: f32, radius: f32) -> Self {
        Self {
            width,
            height,
            radius,
        }
    }

    pub fn pixel_size(self, dpi: u32) -> Result<(i32, i32)> {
        let placement = Placement::new(POINT::default(), self, dpi)?;
        Ok((placement.width, placement.height))
    }

    fn size(self) -> Vector2 {
        Vector2::new(self.width, self.height)
    }
}

/// Popup windows and the optional scene. A hidden host owns no Composition graphics.
pub struct PopupHost<'ui> {
    visible: Option<VisiblePopup>,
    windows: PopupWindows,
    animate_dismissal: bool,
    closing_until: Option<Instant>,
    _thread: &'ui CompositionThread,
}

impl<'ui> PopupHost<'ui> {
    /// Create hidden windows on a Per-Monitor V2 aware UI thread.
    pub fn new(thread: &'ui CompositionThread) -> Result<Self> {
        Ok(Self {
            visible: None,
            windows: PopupWindows::new()?,
            animate_dismissal: false,
            closing_until: None,
            _thread: thread,
        })
    }

    /// The card's input window. Mouse coordinates for this HWND start at the
    /// top-left of the card and are in physical pixels.
    pub fn hwnd(&self) -> HWND {
        self.windows.input()
    }

    pub fn scene(&self) -> Option<&PopupScene> {
        self.visible.as_ref().map(|visible| &visible.scene)
    }

    /// Disable focus-loss dismissal while showing pairing instructions.
    /// The default is to dismiss 150 ms after this window loses focus.
    pub fn set_dismiss_on_focus_loss(&self, enabled: bool) {
        self.windows.set_dismiss_on_focus_loss(enabled);
    }

    /// Present a fresh scene with its card at the given screen pixel.
    /// Set activate to false when opening without taking keyboard focus.
    pub fn show(
        &mut self,
        position: POINT,
        bounds: PopupBounds,
        activate: bool,
        build: impl FnOnce(&PopupScene) -> Result<()>,
    ) -> Result<()> {
        self.hide();
        let placement = Placement::new(position, bounds, self.windows.dpi_at(position)?)?;
        self.present(placement, None, activate, build)
    }

    /// Refresh the visible tray anchor and fit its current card into the work area.
    /// Return the DIP height available for laying out the next frame.
    pub fn available_tray_height(&mut self, icon: Option<RECT>) -> Result<f32> {
        if let Some(visible) = &mut self.visible {
            let dpi = visible.placement.dpi;
            if let Some(tray) = visible.tray {
                let previous = visible.placement;
                let tray = tray.refresh(previous.position)?;
                let placement = tray.place(previous.bounds, dpi)?;
                visible.tray = Some(tray);
                if placement.position != previous.position
                    || placement.bounds.height != previous.bounds.height
                {
                    self.resize_at_tray(placement.bounds)?;
                }
                return Ok(tray.available_height(dpi));
            }
            let tray = TrayPlacement::resolve(icon, Some(visible.placement.position))?;
            return Ok(tray.available_height(dpi));
        }
        let tray = TrayPlacement::resolve(icon, None)?;
        Ok(tray.available_height(self.windows.dpi_at(tray.dpi_sample())?))
    }

    /// Usable DIPs on the visible card's monitor, using the same margins as resize_at_tray.
    pub fn tray_size(&self) -> Result<Vector2> {
        let visible = self
            .visible
            .as_ref()
            .ok_or_else(|| Error::new(E_FAIL, "The popup is hidden"))?;
        let tray = visible
            .tray
            .ok_or_else(|| Error::new(E_INVALIDARG, "The popup has no tray anchor"))?;
        let dpi = visible.placement.dpi;
        Ok(Vector2::new(
            tray.available_width(dpi),
            tray.available_height(dpi),
        ))
    }

    /// Place a card in the work-area corner next to the tray monitor's taskbar.
    /// Pass the current shell icon rectangle in physical screen pixels when
    /// available. Otherwise use the monitor of the given screen point or cursor.
    pub fn show_at_tray(
        &mut self,
        icon_rect: Option<RECT>,
        fallback: Option<POINT>,
        bounds: PopupBounds,
        activate: bool,
        build: impl FnOnce(&PopupScene) -> Result<()>,
    ) -> Result<()> {
        self.show_at_tray_with_layout(
            icon_rect,
            fallback,
            activate,
            |_| Ok((bounds, ())),
            |scene, ()| build(scene),
        )
    }

    /// Measure and place against the same monitor snapshot, even if the cursor moves.
    pub fn show_at_tray_with_layout<L>(
        &mut self,
        icon_rect: Option<RECT>,
        fallback: Option<POINT>,
        activate: bool,
        measure: impl FnOnce(f32) -> Result<(PopupBounds, L)>,
        build: impl FnOnce(&PopupScene, L) -> Result<()>,
    ) -> Result<()> {
        self.hide();
        let tray = TrayPlacement::resolve(icon_rect, fallback)?;
        let dpi = self.windows.dpi_at(tray.dpi_sample())?;
        let (bounds, layout) = measure(tray.available_height(dpi))?;
        self.present(tray.place(bounds, dpi)?, Some(tray), activate, |scene| {
            build(scene, layout)
        })
    }

    fn present(
        &mut self,
        placement: Placement,
        tray: Option<TrayPlacement>,
        activate: bool,
        build: impl FnOnce(&PopupScene) -> Result<()>,
    ) -> Result<()> {
        let visible = VisiblePopup::new(self.windows.visual(), placement, tray, build)?;
        self.windows.place(placement)?;
        if let Some(tray) = tray {
            tray.animate_in(&visible.scene, MotionPolicy::system())?;
        }
        self.place_accessibility(placement);
        if let Err(error) = self.windows.show(activate) {
            self.hide();
            return Err(error);
        }
        self.visible = Some(visible);
        Ok(())
    }

    /// Move a visible card to a screen pixel and release any tray anchor. A
    /// monitor DPI change queues a rebuild through handle_message.
    pub fn move_to(&mut self, position: POINT) -> Result<()> {
        if let Some(visible) = &mut self.visible {
            let placement =
                Placement::new(position, visible.placement.bounds, visible.placement.dpi)?;
            if let Err(error) = self.windows.place(placement) {
                self.hide();
                return Err(error);
            }
            visible.placement = placement;
            visible.tray = None;
            self.place_accessibility(placement);
        }
        Ok(())
    }

    /// Rebuild a visible card at a new position or height without hiding it,
    /// changing its focus, or recreating its graphics device. An explicit
    /// position releases any tray anchor.
    pub fn rebuild(
        &mut self,
        position: POINT,
        bounds: PopupBounds,
        build: impl FnOnce(&PopupScene) -> Result<()>,
    ) -> Result<()> {
        if let Some(visible) = self.visible.as_ref() {
            let placement = Placement::new(position, bounds, visible.placement.dpi)?;
            self.rebuild_visible(placement, None, build)?;
        }
        Ok(())
    }

    /// Rebuild a card opened by show_at_tray, keeping it against the taskbar as
    /// its bounds change. The entrance animation runs only when shown.
    pub fn rebuild_at_tray(
        &mut self,
        bounds: PopupBounds,
        build: impl FnOnce(&PopupScene) -> Result<()>,
    ) -> Result<()> {
        let Some(visible) = self.visible.as_ref() else {
            return Ok(());
        };
        let tray = visible
            .tray
            .ok_or_else(|| Error::new(E_INVALIDARG, "The popup has no tray anchor"))?
            .refresh(visible.placement.position)?;
        let placement = tray.place(bounds, visible.placement.dpi)?;
        self.rebuild_visible(placement, Some(tray), build)
    }

    fn rebuild_visible(
        &mut self,
        placement: Placement,
        tray: Option<TrayPlacement>,
        build: impl FnOnce(&PopupScene) -> Result<()>,
    ) -> Result<()> {
        if let Some(visible) = self.visible.as_mut() {
            if let Err(error) = visible
                .rebuild(placement, build)
                .and_then(|()| self.windows.place(placement))
            {
                self.hide();
                return Err(error);
            }
            visible.tray = tray;
            self.place_accessibility(placement);
            self.refresh_focus()?;
        }
        Ok(())
    }

    /// Resize the existing scene so the caller can transition both page visuals in place.
    pub fn resize_at_tray(&mut self, bounds: PopupBounds) -> Result<()> {
        let Some(visible) = self.visible.as_mut() else {
            return Ok(());
        };
        let tray = visible
            .tray
            .ok_or_else(|| Error::new(E_INVALIDARG, "The popup has no tray anchor"))?;
        let placement = tray.place(bounds, visible.placement.dpi)?;
        visible.scene.resize(placement)?;
        self.windows.place(placement)?;
        visible.placement = placement;
        visible.tray = Some(tray);
        self.place_accessibility(placement);
        self.refresh_focus()
    }

    pub fn set_animate_dismissal(&mut self, enabled: bool) {
        self.animate_dismissal = enabled;
    }

    pub fn reshow(&self, activate: bool) -> Result<()> {
        if self.visible.is_some() && self.closing_until.is_none() {
            self.windows.show(activate)?;
        }
        Ok(())
    }

    pub fn request_hide(&mut self, now: Instant) -> Result<()> {
        if self.closing_until.is_some() {
            return Ok(());
        }
        let policy = MotionPolicy::system();
        if self.animate_dismissal
            && policy.allows_motion()
            && let Some(visible) = self.visible.as_ref()
            && let Some(tray) = visible.tray
        {
            tray.animate_out(&visible.scene, policy)?;
            self.windows.interaction().hide();
            self.closing_until = Some(now + Duration::from_millis(u64::from(HIDE_MS)));
        } else {
            self.hide();
        }
        Ok(())
    }

    pub fn closing_until(&self) -> Option<Instant> {
        self.closing_until
    }

    /// Call before dispatching a message returned by GetMessageW. Returns true
    /// for messages handled here. The builder restores the card contents when
    /// Windows changes monitor DPI, including re-rasterizing text and icons.
    pub fn handle_message(
        &mut self,
        message: &MSG,
        rebuild: impl FnOnce(&PopupScene) -> Result<()>,
    ) -> Result<bool> {
        if message.hwnd != self.hwnd() {
            return Ok(false);
        }
        match message.message {
            CLOSE_POPUP => {
                copiago_core::diagnostic::event(format_args!("event=popup_close reason=window"));
                self.request_hide(Instant::now())?;
            }
            RETRY_ACTIVATION => {
                if self.visible.is_some() && self.closing_until.is_none() {
                    self.windows.retry_activation();
                }
            }
            DISMISS_POPUP => {
                if self.windows.should_dismiss() {
                    copiago_core::diagnostic::event(format_args!(
                        "event=popup_close reason=focus_loss"
                    ));
                    self.request_hide(Instant::now())?;
                }
            }
            WM_KEYDOWN if message.wParam.0 == usize::from(VK_ESCAPE.0) => {
                copiago_core::diagnostic::event(format_args!("event=popup_close reason=escape"));
                self.request_hide(Instant::now())?;
            }
            DPI_CHANGED => {
                if let Some((dpi, position)) = self.windows.take_dpi_change()
                    && self.closing_until.is_none()
                    && let Some(visible) = self.visible.as_ref()
                {
                    let bounds = visible.placement.bounds;
                    let tray = visible
                        .tray
                        .map(|tray| tray.refresh(position))
                        .transpose()?;
                    let placement = match tray {
                        Some(tray) => tray.place(bounds, dpi)?,
                        None => Placement::new(position, bounds, dpi)?,
                    };
                    self.rebuild_visible(placement, tray, rebuild)?;
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Hide immediately and tear down the visual tree, surfaces, and graphics devices.
    pub fn hide(&mut self) {
        self.closing_until = None;
        self.windows.interaction().hide();
        self.windows.hide();
        self.visible = None;
    }

    /// Publish the visible page's controls in tab order. Call again after
    /// a page, scroll offset, layout or label change. Existing focus survives
    /// while the same control stays enabled and present.
    pub fn set_focus_elements(&self, elements: Vec<FocusElement>) -> Result<()> {
        self.set_focus_elements_with_motion(elements, false)
    }

    /// Publish live UIA bounds even when the focused visual is moving
    /// between samples and the separately drawn ring would lag behind.
    pub fn set_focus_elements_with_motion(
        &self,
        elements: Vec<FocusElement>,
        moving: bool,
    ) -> Result<()> {
        if self.visible.is_none() {
            return Err(Error::new(E_FAIL, "The popup is hidden"));
        }
        self.windows.interaction().publish(self.hwnd(), elements)?;
        if let Some(scene) = self.scene() {
            scene.focus_in_motion.set(moving);
        }
        self.refresh_focus()
    }

    /// The last logical target, including while this popup has lost Win32 focus.
    pub fn focused_element(&self) -> Option<FocusId> {
        self.windows.interaction().focused_element()
    }

    /// Update logical focus without setting Win32 focus. Call for pointer selection
    /// or to set a default action when opening a page. None clears logical focus.
    pub fn set_focused_element(&self, id: Option<FocusId>) -> Result<bool> {
        let changed = self.windows.interaction().request_focus(id);
        if changed {
            self.refresh_focus()?;
        }
        Ok(changed)
    }

    /// Process the card's queued keyboard or UI Automation messages before
    /// TranslateMessage/DispatchMessage. Some means the message was consumed.
    pub fn handle_focus_message(&self, message: &MSG) -> Result<Option<FocusEvent>> {
        if message.hwnd != self.hwnd() || self.visible.is_none() {
            return Ok(None);
        }
        if let Some(scene) = self.scene() {
            match message.message {
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                    scene.pointer_focus.set(true);
                    self.refresh_focus()?;
                }
                WM_KEYDOWN if scene.pointer_focus.replace(false) => self.refresh_focus()?,
                _ => {}
            }
        }
        let event = self.windows.interaction().handle_message(message);
        if matches!(event, Some(FocusEvent::Changed(_))) {
            self.refresh_focus()?;
        }
        Ok(event)
    }

    /// Notify assistive technology that a button or list item action ran.
    /// Call before an action that removes its own element or starts longer work.
    pub fn notify_invoked(&self, id: FocusId) {
        self.windows.interaction().notify_invoked(self.hwnd(), id);
    }

    fn place_accessibility(&self, placement: Placement) {
        self.windows.interaction().place(Card {
            origin: placement.position,
            bounds: Rect::new(0.0, 0.0, placement.bounds.width, placement.bounds.height),
            scale: f64::from(placement.scale()),
        });
    }

    fn refresh_focus(&self) -> Result<()> {
        let interaction = self.windows.interaction();
        if let Some(scene) = self.scene() {
            let bounds = interaction
                .focus_bounds()
                .filter(|_| !scene.pointer_focus.get() && !scene.focus_in_motion.get());
            scene.focus_ring.update(bounds, scene.content.Size()?)?;
        }
        interaction.announce_focus(self.hwnd());
        Ok(())
    }
}

impl Drop for PopupHost<'_> {
    fn drop(&mut self) {
        self.hide();
    }
}

/// The resources for one visible popup. Handles obtained here belong to the
/// visible scene and must be discarded when the popup is hidden or rebuilt.
pub struct PopupScene {
    compositor: Compositor,
    drawing: Rc<OnceCell<Drawing>>,
    root: ContainerVisual,
    motion_root: ContainerVisual,
    content: ContainerVisual,
    background: RoundedRectangle,
    dark: Cell<bool>,
    focus_ring: ring::FocusRing,
    pointer_focus: Cell<bool>,
    focus_in_motion: Cell<bool>,
    dpi: u32,
}

impl PopupScene {
    #[cfg(test)]
    pub(crate) fn offscreen(bounds: PopupBounds) -> Result<Self> {
        Self::offscreen_at_dpi(bounds, DEFAULT_DPI)
    }

    #[cfg(test)]
    pub(crate) fn offscreen_at_dpi(bounds: PopupBounds, dpi: u32) -> Result<Self> {
        let placement = Placement::new(POINT::default(), bounds, dpi)?;
        Self::new(&Compositor::new()?, Rc::default(), placement)
    }

    fn new(
        compositor: &Compositor,
        drawing: Rc<OnceCell<Drawing>>,
        placement: Placement,
    ) -> Result<Self> {
        let bounds = placement.bounds;
        let root = compositor.CreateContainerVisual()?;
        let scale = placement.scale();
        let margin = placement.margin as f32;
        root.SetOffset(Vector3::new(margin, margin, 0.0))?;
        root.SetScale(Vector3::new(scale, scale, 1.0))?;

        let size = bounds.size();
        let motion_root = compositor.CreateContainerVisual()?;
        motion_root.SetSize(size)?;
        motion_root.SetCenterPoint(Vector3::new(size.X / 2.0, size.Y / 2.0, 0.0))?;
        root.Children()?.InsertAtTop(&motion_root)?;

        let content = compositor.CreateContainerVisual()?;
        content.SetSize(size)?;
        let background = rounded_rectangle(compositor, size, bounds.radius, LIGHT_THEME.surface)?;
        content.Children()?.InsertAtBottom(&background.visual)?;
        content.SetClip(&compositor.CreateInsetClip()?)?;
        motion_root.Children()?.InsertAtTop(&content)?;
        let focus_ring = ring::FocusRing::new(compositor, &motion_root)?;

        Ok(Self {
            compositor: compositor.clone(),
            drawing,
            root,
            motion_root,
            content,
            background,
            dark: Cell::new(false),
            focus_ring,
            pointer_focus: Cell::new(false),
            focus_in_motion: Cell::new(false),
            dpi: placement.dpi,
        })
    }

    fn resize(&self, placement: Placement) -> Result<()> {
        let bounds = placement.bounds;
        let size = bounds.size();
        self.content.SetSize(size)?;
        self.motion_root.SetSize(size)?;
        let radius = bounded_radius(size, bounds.radius)?;
        let rect = &self.background;
        rect.visual.SetSize(size)?;
        rect.geometry.SetSize(size)?;
        rect.geometry
            .SetCornerRadius(Vector2::new(radius, radius))?;
        Ok(())
    }

    pub fn theme(&self) -> &'static Theme {
        if self.dark.get() {
            &DARK_THEME
        } else {
            &LIGHT_THEME
        }
    }

    /// Returns true when retained visuals need rebuilding in the new palette.
    pub fn set_dark(&self, dark: bool) -> Result<bool> {
        if self.dark.get() == dark {
            return Ok(false);
        }
        let theme = if dark { &DARK_THEME } else { &LIGHT_THEME };
        self.background.brush.SetColor(theme.surface)?;
        self.focus_ring.brush.SetColor(theme.accent)?;
        self.dark.set(dark);
        Ok(true)
    }

    pub fn compositor(&self) -> &Compositor {
        &self.compositor
    }

    /// Animate this visual to move, fade, or scale the card and shadow together.
    pub fn motion_root(&self) -> &ContainerVisual {
        &self.motion_root
    }

    /// Place child visuals here using coordinates in DIPs, relative to the card.
    pub fn content(&self) -> &ContainerVisual {
        &self.content
    }

    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    pub fn scale(&self) -> f32 {
        self.dpi as f32 / DEFAULT_DPI as f32
    }

    pub fn client_to_dips(&self, point: POINT) -> Vector2 {
        Vector2::new(point.x as f32 / self.scale(), point.y as f32 / self.scale())
    }

    /// Rasterize one ellipsized line using the current DPI.
    pub fn text(&self, text: &str, style: TextStyle) -> Result<TextSurface> {
        self.draw(|drawing| drawing.text(&self.compositor, self.scale(), text, style))
    }

    /// Rasterize wrapped text with an ellipsis at the last visible line if needed.
    pub fn wrapped_text(&self, text: &str, style: TextStyle, max_lines: u8) -> Result<TextSurface> {
        self.draw(|drawing| {
            drawing.wrapped_text(&self.compositor, self.scale(), text, style, max_lines)
        })
    }

    /// Rasterize a glyph from Segoe Fluent Icons or Segoe MDL2 Assets.
    pub fn icon(&self, glyph: char, size: f32, color: Color) -> Result<TextSurface> {
        self.draw(|drawing| drawing.icon(&self.compositor, self.scale(), glyph, size, color))
    }

    pub(crate) fn thumbnail(
        &self,
        width: u32,
        height: u32,
        bgra: &[u8],
        tile: Vector2,
    ) -> Result<SpriteVisual> {
        if width > MAX_THUMBNAIL_SIDE || height > MAX_THUMBNAIL_SIDE {
            return Err(Error::new(E_INVALIDARG, "Invalid thumbnail dimensions"));
        }
        self.preview_surface(width, height, bgra, tile)
    }

    /// The zoomed crop can cover a high-DPI window. The drawing layer
    /// independently caps surface dimensions and total pixels.
    pub(crate) fn preview_surface(
        &self,
        width: u32,
        height: u32,
        bgra: &[u8],
        tile: Vector2,
    ) -> Result<SpriteVisual> {
        self.draw(|drawing| drawing.thumbnail(&self.compositor, width, height, bgra, tile))
    }

    fn draw<T>(&self, draw: impl FnOnce(&Drawing) -> Result<T>) -> Result<T> {
        if let Some(drawing) = self.drawing.get() {
            return draw(drawing);
        }
        let drawing = Drawing::new(&self.compositor)?;
        draw(self.drawing.get_or_init(|| drawing))
    }
}

struct VisiblePopup {
    target: DesktopWindowTarget,
    scene: PopupScene,
    placement: Placement,
    tray: Option<TrayPlacement>,
}

impl VisiblePopup {
    fn new(
        visual_hwnd: HWND,
        placement: Placement,
        tray: Option<TrayPlacement>,
        build: impl FnOnce(&PopupScene) -> Result<()>,
    ) -> Result<Self> {
        let compositor = Compositor::new()?;
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        // SAFETY: The host owns a live window on the current CompositionThread.
        let target = unsafe { interop.CreateDesktopWindowTarget(visual_hwnd, true)? };
        let visible = Self {
            target,
            scene: PopupScene::new(&compositor, Rc::default(), placement)?,
            placement,
            tray,
        };
        build(&visible.scene)?;
        visible.target.SetRoot(&visible.scene.root)?;
        Ok(visible)
    }

    fn rebuild(
        &mut self,
        placement: Placement,
        build: impl FnOnce(&PopupScene) -> Result<()>,
    ) -> Result<()> {
        let replacement = PopupScene::new(
            self.scene.compositor(),
            self.scene.drawing.clone(),
            placement,
        )?;
        build(&replacement)?;
        self.target.SetRoot(&replacement.root)?;
        self.scene = replacement;
        self.placement = placement;
        Ok(())
    }
}

impl Drop for VisiblePopup {
    fn drop(&mut self) {
        let _ = self.target.SetRoot(None::<&Visual>);
        let _ = self.target.Close();
        let _ = self.scene.compositor.Close();
    }
}

/// The handles callers need to animate a rounded shape or its fill.
pub struct RoundedRectangle {
    pub visual: ShapeVisual,
    pub geometry: CompositionRoundedRectangleGeometry,
    pub brush: CompositionColorBrush,
}

/// Construct a filled shape with DIP dimensions and a corner radius in DIPs.
pub fn rounded_rectangle(
    compositor: &Compositor,
    size: Vector2,
    radius: f32,
    color: Color,
) -> Result<RoundedRectangle> {
    let radius = bounded_radius(size, radius)?;
    let geometry = compositor.CreateRoundedRectangleGeometry()?;
    geometry.SetSize(size)?;
    geometry.SetCornerRadius(Vector2::new(radius, radius))?;
    let brush = compositor.CreateColorBrushWithColor(color)?;
    let shape = compositor.CreateSpriteShapeWithGeometry(&geometry)?;
    shape.SetFillBrush(&brush)?;
    let visual = compositor.CreateShapeVisual()?;
    visual.SetSize(size)?;
    visual.Shapes()?.Append(&shape)?;
    Ok(RoundedRectangle {
        visual,
        geometry,
        brush,
    })
}

fn bounded_radius(size: Vector2, radius: f32) -> Result<f32> {
    if !size.X.is_finite()
        || !size.Y.is_finite()
        || !radius.is_finite()
        || size.X <= 0.0
        || size.Y <= 0.0
        || radius < 0.0
    {
        return Err(Error::new(
            E_INVALIDARG,
            "Invalid rounded rectangle dimensions",
        ));
    }
    Ok(radius.min(size.X.min(size.Y) / 2.0))
}
