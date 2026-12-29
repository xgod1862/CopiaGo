use std::time::{Duration, Instant};

use copiago_core::{
    DeviceInfo,
    i18n::{Language, LanguagePreference, tr},
    settings::{SyncKind, ThemePreference},
};
use windows::{
    UI::{Color, Composition::ContainerVisual},
    core::{Interface, Result, h},
};
use windows_numerics::Vector2;

use super::{
    ConnectionPhase, DriverState, SettingSwitch, SettingsAction, SettingsState, StartupState,
    UpdateState,
};
use crate::{
    animation::{Animator, MotionPolicy, Tween},
    components::{
        Button, Interaction, LiveLabel, ProgressBar, ProgressState, Rect, ScrollLayout, ScrollView,
        Status, StatusPill, Toggle, center, holder, xy,
    },
    composition::{Font, PopupBounds, PopupScene, RoundedRectangle, TextStyle, rounded_rectangle},
};

mod feedback;
pub use feedback::SettingsLayout;
mod form;
mod guide;
mod update_card;

/// Same width as the history panel: switching pages only animates the
/// popup's height, so a different width would jump in one frame.
const WIDTH: f32 = crate::panel::WIDTH;
/// The settings page has the panel's height; see `crate::panel::popup_height`.
const HEIGHT: f32 = crate::panel::PREFERRED_HEIGHT;
const PAD: f32 = 18.0;
const INNER: f32 = WIDTH - 2.0 * PAD;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsScreen {
    Settings,
    PairingGuide,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlRole {
    Button,
    Toggle { checked: bool },
    Choice { selected: bool },
}

#[derive(Clone, Copy, Debug)]
pub struct ControlInfo<'a> {
    /// An identity that remains stable when the view changes language or scrolls.
    pub action: SettingsAction,
    pub label: &'a str,
    pub role: ControlRole,
    pub enabled: bool,
    /// Clipped bounds in popup DIPs. Offscreen controls remain in traversal order.
    pub bounds: Option<Rect>,
}

/// Visuals for a visible scene. Rebuild after a DPI change and drop with that
/// scene. Keep SettingsState in the host while the popup is hidden.
pub struct SettingsView {
    visual: ContainerVisual,
    screen: SettingsScreen,
    body: Body,
    layout: LayoutKey,
    was_busy: bool,
    progress_complete_until: Option<Instant>,
    policy: MotionPolicy,
    geometry: SettingsLayout,
}

impl SettingsView {
    pub const BOUNDS: PopupBounds = PopupBounds::new(WIDTH, HEIGHT, 24.0);

    pub fn new(
        scene: &PopupScene,
        animator: &Animator,
        state: &SettingsState,
        screen: SettingsScreen,
        now: Instant,
    ) -> Result<Self> {
        let geometry = SettingsLayout::measure(state, screen, scene.content().Size()?.Y)?;
        Self::with_layout(scene, animator, state, screen, now, &geometry)
    }

    pub fn with_layout(
        scene: &PopupScene,
        animator: &Animator,
        state: &SettingsState,
        screen: SettingsScreen,
        now: Instant,
        geometry: &SettingsLayout,
    ) -> Result<Self> {
        let visual = holder(scene, Rect::new(0.0, 0.0, WIDTH, geometry.height))?;
        let layout = LayoutKey::new(state, screen, now);
        let body = Body::new(scene, animator, state, &layout, geometry, now)?;
        visual.Children()?.InsertAtTop(&body.visual)?;
        let mut view = Self {
            visual,
            screen,
            body,
            layout,
            geometry: geometry.clone(),
            was_busy: false,
            progress_complete_until: None,
            policy: animator.policy(),
        };
        view.update_layout(scene, animator, state, now, geometry)?;
        Ok(view)
    }

    pub fn visual(&self) -> &ContainerVisual {
        &self.visual
    }

    /// Reapply after state changes, after the confirmation deadline and when
    /// reduced motion changes. Progress and switches update in their current visuals.
    pub fn update(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        state: &SettingsState,
        now: Instant,
    ) -> Result<()> {
        let geometry = SettingsLayout::measure(state, self.screen, scene.content().Size()?.Y)?;
        self.update_layout(scene, animator, state, now, &geometry)
    }

    pub fn update_layout(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        state: &SettingsState,
        now: Instant,
        geometry: &SettingsLayout,
    ) -> Result<()> {
        let next_layout = LayoutKey::new(state, self.screen, now);
        if next_layout == self.layout
            && geometry != &self.geometry
            && geometry.same_frame(&self.geometry)
        {
            // Progress text only: rewrite the lines and keep the page, its progress bar
            // animation and its scroll position.
            for (label, (line, _)) in self.body.live_lines.iter_mut().zip(&geometry.lines) {
                label.set(scene, line)?;
            }
            if let (Some(label), Some(activity)) =
                (self.body.live_activity.as_mut(), geometry.activity())
            {
                label.set(scene, activity)?;
            }
            self.geometry = geometry.clone();
        } else if next_layout != self.layout || geometry != &self.geometry {
            let frame = geometry != &self.geometry
                || self.layout.language != next_layout.language
                || matches!(next_layout.content, ContentKey::Guide { .. });
            self.body
                .refresh(scene, animator, state, &next_layout, geometry, frame, now)?;
            if geometry.inline && (geometry.lines != self.geometry.lines || !self.geometry.inline) {
                self.body.scroll.scroll_to(animator, 0., now)?;
            }
            self.visual.SetSize(Vector2::new(WIDTH, geometry.height))?;
            self.geometry = geometry.clone();
            let opening = matches!(
                next_layout.content,
                ContentKey::Settings {
                    shortcut_setup: Some(_),
                    ..
                }
            ) && !matches!(
                self.layout.content,
                ContentKey::Settings {
                    shortcut_setup: Some(_),
                    ..
                }
            );
            let expanding = match (&self.layout.content, &next_layout.content) {
                (
                    ContentKey::Settings { managing: old, .. },
                    ContentKey::Settings {
                        managing: Some(key),
                        ..
                    },
                ) if *old != Some(*key) => Some(*key),
                _ => None,
            };
            let opening_help = state.folder_help
                && !matches!(
                    self.layout.content,
                    ContentKey::Settings {
                        folder_help: true,
                        ..
                    }
                );
            self.layout = next_layout;
            if opening {
                self.reveal(animator, SettingsAction::ConfirmFileShortcut, now)?;
            } else if opening_help {
                self.reveal(animator, SettingsAction::ToggleFolderHelp, now)?;
            } else if let Some(key) = expanding {
                // Keep the phone header and its save options together when a
                // previously expanded phone above the new one collapses.
                let bounds = |action| self.body.action_bounds(action);
                if let Some(phone) = bounds(SettingsAction::ManagePhone(key))
                    && let Some(last) = bounds(SettingsAction::Toggle(SettingSwitch::ZipSingleFile))
                        .or_else(|| bounds(SettingsAction::FileMode(false)))
                {
                    let top = phone.y - 14.;
                    let area = Rect::new(0., top, WIDTH, last.bottom() - top);
                    self.body.scroll.reveal(animator, area, now)?;
                }
            }
        }
        if self.policy != animator.policy() && !animator.policy().allows_motion() {
            self.body.finish_motion(animator, now)?;
            let target = self.body.scroll.target_offset();
            self.body.scroll.scroll_to(animator, target, now)?;
        }
        self.policy = animator.policy();

        let connection = state.connection();
        let status = state.connection_status();
        let language = self.layout.language;
        if let Some(pill) = self.body.pill.as_mut() {
            let (status, title) = settings_pill(state, status);
            pill.set_status(scene, animator, status, &title)?;
        }
        if !matches!(connection.phase, ConnectionPhase::Connected { .. }) {
            self.progress_complete_until = None;
        } else if self.was_busy {
            self.progress_complete_until = now.checked_add(Duration::from_millis(1560));
        }
        self.was_busy = connection.phase.busy();
        if let Some(bar) = self.body.progress.as_mut() {
            let complete = self
                .progress_complete_until
                .is_some_and(|until| now < until);
            bar.set_state(animator, progress_state(state, complete))?;
        }
        if let Some(update) = state.update() {
            // Download progress changes only these two visuals, never the page layout.
            if let Some(bar) = self.body.update_progress.as_mut() {
                let progress = update
                    .progress()
                    .map_or(ProgressState::Indeterminate, ProgressState::Determinate);
                bar.set_state(animator, progress)?;
            }
            if let Some(label) = self.body.update_detail.as_mut() {
                label.set(scene, &update_card::detail(language, update))?;
            }
        }
        for control in self.body.iter_mut() {
            if let SettingsAction::Toggle(setting) = control.action
                && let Input::Toggle { toggle, .. } = &mut control.input
            {
                let (checked, enabled) = state.switch(setting);
                toggle.set_state(animator, checked, enabled)?;
            }
        }
        Ok(())
    }

    pub fn controls(&self, now: Instant) -> impl Iterator<Item = ControlInfo<'_>> {
        self.body.iter().map(move |(control, block)| ControlInfo {
            action: control.action,
            label: &control.label,
            role: control.role(),
            enabled: control.enabled(),
            bounds: control.visible_bounds(&self.body.scroll, block, now),
        })
    }

    pub fn hit_test(&self, point: Vector2, now: Instant) -> Option<SettingsAction> {
        self.controls(now)
            .find(|control| {
                control.enabled && control.bounds.is_some_and(|area| area.contains(point))
            })
            .map(|control| control.action)
    }

    pub fn set_pointer(
        &mut self,
        animator: &Animator,
        point: Option<Vector2>,
        pressed: Option<SettingsAction>,
        now: Instant,
    ) -> Result<()> {
        let hover = point.and_then(|point| self.hit_test(point, now));
        let hover_color = self.body.hover_color;
        for control in self.body.iter_mut() {
            let interaction = if hover == Some(control.action) {
                if hover == pressed {
                    Interaction::Pressed
                } else {
                    Interaction::Hovered
                }
            } else {
                Interaction::Idle
            };
            control.set_interaction(animator, interaction, hover_color)?;
        }
        Ok(())
    }

    pub fn scroll_offset(&self) -> f32 {
        self.body.scroll.target_offset()
    }

    pub fn restore_scroll(&mut self, offset: f32, now: Instant) -> Result<()> {
        self.body.scroll.jump_to(offset, now)
    }

    pub fn scroll_wheel(&mut self, animator: &Animator, delta: i16, now: Instant) -> Result<()> {
        self.body.scroll.scroll_wheel(animator, delta, now)
    }

    pub fn reveal(
        &mut self,
        animator: &Animator,
        action: SettingsAction,
        now: Instant,
    ) -> Result<()> {
        if let Some(bounds) = self.body.action_bounds(action) {
            self.body.scroll.reveal(animator, bounds, now)?;
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct LayoutKey {
    language: Language,
    content: ContentKey,
}

#[derive(PartialEq, Eq)]
enum ContentKey {
    Settings {
        phones: Vec<super::PhoneView>,
        managing: Option<i64>,
        device: Option<Box<DeviceInfo>>,
        retry: Option<&'static str>,
        confirming: bool,
        forget_enabled: bool,
        startup_available: bool,
        explorer_available: bool,
        language_choice: LanguagePreference,
        theme_choice: ThemePreference,
        pull_types: Vec<SyncKind>,
        push_types: Vec<SyncKind>,
        file_ask_mb: u8,
        receive_folder: Option<std::path::PathBuf>,
        shortcut_setup: Option<Box<copiago_core::shortcut::ShortcutId>>,
        shortcut_version: Option<bool>,
        folder_help: bool,
        photos: (bool, bool),
        revision: Option<[u32; 3]>,
        offer: Option<([u32; 3], [u32; 3])>,
        update: Option<Box<UpdateState>>,
    },
    Guide {
        phase: ConnectionPhase,
        offer_pc_history: bool,
        complete: bool,
        result: (&'static str, &'static str),
    },
}

impl LayoutKey {
    fn new(state: &SettingsState, screen: SettingsScreen, now: Instant) -> Self {
        let settings = state.settings();
        let connection = state.connection();
        let content = match screen {
            SettingsScreen::Settings => ContentKey::Settings {
                phones: state.phones.clone(),
                managing: state.managing,
                device: connection.device.clone().map(Box::new),
                retry: state
                    .can_activate(SettingsAction::Retry)
                    .then_some(form::continue_label(connection.phase)),
                confirming: state.confirming_forget(now),
                forget_enabled: state.can_activate(SettingsAction::ForgetDevice),
                startup_available: state.startup() != StartupState::Unavailable,
                explorer_available: state.explorer_menu.is_some(),
                language_choice: settings.language,
                theme_choice: settings.theme,
                pull_types: settings.pull_types.clone(),
                push_types: settings.push_types.clone(),
                file_ask_mb: settings.file_ask_mb,
                receive_folder: settings.receive_folder.clone(),
                shortcut_setup: state.shortcut_setup.then(|| Box::new(state.shortcut_id)),
                folder_help: state.folder_help,
                photos: (settings.save_photos, settings.save_synced_photos),
                revision: settings.shortcut_revision,
                offer: state.shortcut_offer,
                shortcut_version: settings
                    .file_shortcut
                    .then_some(settings.unified_file_shortcut),
                update: state.update().map(|update| Box::new(update.layout_key())),
            },
            SettingsScreen::PairingGuide => ContentKey::Guide {
                phase: connection.phase,
                offer_pc_history: state.can_activate(SettingsAction::OpenPcHistory),
                complete: connection.pairing_complete(),
                result: connection.pairing_result(),
            },
        };
        Self {
            language: state.language(),
            content,
        }
    }
}

struct Body {
    visual: ContainerVisual,
    scroll: ScrollView,
    hover_color: Color,
    controls: Vec<Control>,
    height: f32,
    scroll_all: bool,
    progress: Option<ProgressBar>,
    pill: Option<StatusPill>,
    live_lines: Vec<LiveLabel>,
    live_activity: Option<LiveLabel>,
    update_progress: Option<ProgressBar>,
    update_detail: Option<LiveLabel>,
    fixed: ContainerVisual,
    inline: ContainerVisual,
    start: f32,
    blocks: Vec<Block>,
    exiting: Vec<Block>,
}

mod reflow;
use reflow::Block;

impl Body {
    fn new(
        scene: &PopupScene,
        animator: &Animator,
        state: &SettingsState,
        key: &LayoutKey,
        geometry: &SettingsLayout,
        now: Instant,
    ) -> Result<Self> {
        let viewport = geometry.viewport;
        let mut body = Self {
            visual: holder(scene, Rect::new(0.0, 0.0, WIDTH, geometry.height))?,
            scroll: ScrollView::new(scene, ScrollLayout::new(viewport, 0.0)?, scene.theme())?,
            hover_color: scene.theme().card_hover,
            controls: Vec::new(),
            height: geometry.height,
            scroll_all: geometry.scroll_all,
            progress: None,
            pill: None,
            live_lines: Vec::new(),
            live_activity: None,
            update_progress: None,
            update_detail: None,
            fixed: scene.compositor().CreateContainerVisual()?,
            inline: scene.compositor().CreateContainerVisual()?,
            start: 0.,
            blocks: vec![],
            exiting: vec![],
        };
        body.visual.Children()?.InsertAtTop(body.scroll.visual())?;
        body.visual.Children()?.InsertAtTop(&body.fixed)?;
        body.scroll
            .content()
            .Children()?
            .InsertAtTop(&body.inline)?;
        body.refresh(scene, animator, state, key, geometry, true, now)?;
        Ok(body)
    }

    fn iter(&self) -> impl Iterator<Item = (&Control, Option<&Block>)> {
        self.controls.iter().map(|c| (c, None)).chain(
            self.blocks
                .iter()
                .flat_map(|row| row.controls.iter().map(move |c| (c, Some(row)))),
        )
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut Control> {
        self.controls
            .iter_mut()
            .chain(self.blocks.iter_mut().flat_map(|b| &mut b.controls))
    }

    fn action_bounds(&self, action: SettingsAction) -> Option<Rect> {
        self.iter()
            .find(|(c, _)| c.scrolled && c.action == action && c.enabled())
            .map(|(c, b)| {
                c.bounds()
                    .translated(Vector2::new(0., b.map_or(0., |b| b.top)))
            })
    }
}

struct Builder<'a> {
    measure: crate::composition::TextMeasurer,
    scene: &'a PopupScene,
    animator: &'a Animator,
    state: &'a SettingsState,
    language: Language,
    body: &'a mut Body,
    /// The block that scrolled content is drawn into, if any.
    block: Option<ContainerVisual>,
    /// What the previous page's status pill showed, to animate from.
    cached: Vec<Block>,
    frame: bool,
}

impl Builder<'_> {
    fn target(&self, scrolled: bool) -> &ContainerVisual {
        if scrolled || self.body.scroll_all {
            self.block.as_ref().unwrap_or(&self.body.inline)
        } else {
            &self.body.fixed
        }
    }

    fn add_button(
        &mut self,
        button: Button,
        label: String,
        action: SettingsAction,
        scrolled: bool,
        role: ControlRole,
    ) -> Result<()> {
        let button = button.with_enabled(self.state.can_activate(action))?;
        self.target(scrolled)
            .Children()?
            .InsertAtTop(button.visual())?;
        self.body.controls.push(Control {
            action,
            label,
            scrolled: scrolled || self.body.scroll_all,
            input: Input::Button { button, role },
        });
        Ok(())
    }

    fn add_progress(&mut self, y: f32, scrolled: bool) -> Result<()> {
        let bar = ProgressBar::new(
            self.scene,
            Vector2::new(PAD + 12.0, y),
            INNER - 24.0,
            self.scene.theme(),
        )?;
        self.target(scrolled)
            .Children()?
            .InsertAtTop(bar.visual())?;
        self.body.progress = Some(bar);
        Ok(())
    }
}

struct Control {
    action: SettingsAction,
    label: String,
    scrolled: bool,
    input: Input,
}

enum Input {
    Button {
        button: Button,
        role: ControlRole,
    },
    Toggle {
        toggle: Toggle,
        hover: RoundedRectangle,
        hovered: bool,
        policy: MotionPolicy,
    },
    /// A whole row that selects one of several exclusive options.
    Option {
        bounds: Rect,
        hover: RoundedRectangle,
        hovered: bool,
        selected: bool,
    },
}

impl Control {
    fn role(&self) -> ControlRole {
        match &self.input {
            Input::Button { role, .. } => *role,
            Input::Toggle { toggle, .. } => ControlRole::Toggle {
                checked: toggle.checked(),
            },
            Input::Option { selected, .. } => ControlRole::Choice {
                selected: *selected,
            },
        }
    }

    fn enabled(&self) -> bool {
        match &self.input {
            Input::Button { button, .. } => button.enabled(),
            Input::Toggle { toggle, .. } => toggle.enabled(),
            Input::Option { .. } => true,
        }
    }

    fn bounds(&self) -> Rect {
        match &self.input {
            Input::Button { button, .. } => button.bounds(),
            Input::Toggle { toggle, .. } => toggle.bounds(),
            Input::Option { bounds, .. } => *bounds,
        }
    }

    fn visible_bounds(
        &self,
        scroll: &ScrollView,
        block: Option<&Block>,
        now: Instant,
    ) -> Option<Rect> {
        let mut bounds = self.bounds();
        if let Some(block) = block {
            let area = block.bounds_at(now);
            bounds = bounds.translated(area.origin()).intersect(area)?;
        }
        if self.scrolled {
            scroll
                .layout()
                .visible_bounds(bounds, scroll.offset_at(now))
        } else {
            Some(bounds)
        }
    }

    fn set_interaction(
        &mut self,
        animator: &Animator,
        interaction: Interaction,
        hover_color: Color,
    ) -> Result<()> {
        match &mut self.input {
            Input::Button { button, .. } => button.set_interaction(animator, interaction),
            Input::Toggle {
                hover,
                toggle,
                hovered,
                policy,
            } => {
                let active = toggle.enabled() && interaction != Interaction::Idle;
                if active != *hovered || animator.policy() != *policy {
                    let color = if active {
                        hover_color
                    } else {
                        transparent(hover_color)
                    };
                    let timing = Tween::new(if active { 120 } else { 180 });
                    animator.animate_color(&hover.brush, color, timing)?;
                    *hovered = active;
                    *policy = animator.policy();
                }
                Ok(())
            }
            Input::Option {
                hover,
                hovered,
                selected,
                ..
            } => {
                // The chosen option does not invite another click.
                let active = !*selected && interaction != Interaction::Idle;
                if active != *hovered {
                    let color = if active {
                        hover_color
                    } else {
                        transparent(hover_color)
                    };
                    let timing = Tween::new(if active { 120 } else { 180 });
                    animator.animate_color(&hover.brush, color, timing)?;
                    *hovered = active;
                }
                Ok(())
            }
        }
    }
}

fn label(
    scene: &PopupScene,
    parent: &ContainerVisual,
    value: &str,
    bounds: Rect,
    font: Font,
    size: f32,
    color: Color,
) -> Result<()> {
    let surface = scene.text(
        value,
        TextStyle {
            font,
            size,
            max_width: bounds.width,
            color,
        },
    )?;
    surface.visual.SetOffset(xy(
        bounds.x,
        bounds.y + (bounds.height - surface.size.Y) / 2.0,
    ))?;
    parent.Children()?.InsertAtTop(&surface.visual)
}

fn shape(scene: &PopupScene, bounds: Rect, radius: f32, color: Color) -> Result<RoundedRectangle> {
    let shape = rounded_rectangle(scene.compositor(), bounds.size(), radius, color)?;
    shape.visual.SetOffset(xy(bounds.x, bounds.y))?;
    Ok(shape)
}

fn background(
    scene: &PopupScene,
    parent: &ContainerVisual,
    bounds: Rect,
    radius: f32,
    color: Color,
) -> Result<()> {
    parent
        .Children()?
        .InsertAtTop(&shape(scene, bounds, radius, color)?.visual)
}

fn icon(
    scene: &PopupScene,
    parent: &ContainerVisual,
    bounds: Rect,
    glyph: char,
    size: f32,
    color: Color,
) -> Result<()> {
    let surface = scene.icon(glyph, size, color)?;
    center(&surface, bounds)?;
    parent.Children()?.InsertAtTop(&surface.visual)
}

fn transparent(color: Color) -> Color {
    Color { A: 0, ..color }
}

fn settings_pill(state: &SettingsState, status: Status) -> (Status, String) {
    let count = state.phones.iter().filter(|p| p.online).count();
    if state.phones.len() > 1 && count > 0 {
        (
            Status::Connected,
            tr!(state.language(), "已连接 {count} 台", count = count).into_owned(),
        )
    } else {
        (status, pill_label(state.language(), status).into_owned())
    }
}

fn pill_label(language: Language, status: Status) -> std::borrow::Cow<'static, str> {
    tr!(
        language,
        match status {
            Status::Connected => "已连接",
            Status::Connecting => "连接中",
            Status::Reconnecting => "正在重连",
            Status::Disconnected => "未连接",
        }
    )
}

fn guide_detail_visible(state: &SettingsState) -> bool {
    let connection = state.connection();
    connection.pairing_complete()
        || match connection.phase {
            ConnectionPhase::DeveloperMode => true,
            ConnectionPhase::Setup => connection
                .detail
                .as_ref()
                .is_some_and(|detail| *detail != connection.default_detail()),
            _ => true,
        }
}

fn progress_state(state: &SettingsState, complete: bool) -> ProgressState {
    let connection = state.connection();
    if connection.phase.busy() || state.connection_status() == Status::Reconnecting {
        let fraction = connection.progress.and_then(|(_, progress)| {
            let total = progress.total_bytes.filter(|total| *total > 0)?;
            Some(progress.received_bytes.min(total) as f32 / total as f32)
        });
        fraction.map_or(ProgressState::Indeterminate, ProgressState::Determinate)
    } else if connection.phase == ConnectionPhase::Waiting {
        ProgressState::Waiting
    } else if complete {
        ProgressState::Complete
    } else {
        ProgressState::Hidden
    }
}
