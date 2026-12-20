use std::time::{Duration, Instant};

use copiago_core::{
    DeviceInfo,
    i18n::{Language, LanguagePreference, tr},
    settings::{SyncKind, ThemePreference},
};
use windows::{
    UI::{
        Color,
        Composition::{ContainerVisual, Visual},
    },
    core::{Interface, Result, h},
};
use windows_numerics::{Vector2, Vector3};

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
        let body = Body::new(scene, animator, state, &layout, geometry, None)?;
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
            // The status pill continues from what it showed, so a connection change
            // animates instead of swapping with the rebuilt page.
            let pill_from = self
                .body
                .pill
                .as_ref()
                .filter(|_| next_layout.language == self.layout.language)
                .map(|pill| (pill.status(), pill.label().to_owned()));
            let mut next = Body::new(scene, animator, state, &next_layout, geometry, pill_from)?;
            let offset = self.body.scroll.offset_at(now);
            if offset > 0.0
                && !(geometry.inline
                    && (geometry.lines != self.geometry.lines || !self.geometry.inline))
            {
                let snap = Animator::new(scene.compositor(), MotionPolicy::Reduced)?;
                next.scroll.scroll_to(&snap, offset, now)?;
            }
            self.visual.SetSize(Vector2::new(WIDTH, geometry.height))?;
            // Crossfade the whole page only when the status and feedback area changes in
            // place. A click on a choice, the file mode or the forget button rebuilds the
            // same page with a few rows changed: those rows morph (see `morph_blocks`), and
            // fading the whole page instead would read as a flicker. A language change
            // replaces every label at once, so it swaps instantly.
            let feedback_changed = geometry != &self.geometry;
            let same_language = next_layout.language == self.layout.language;
            let morph = !feedback_changed
                && same_language
                && animator.policy().allows_motion()
                && !self.body.blocks.is_empty()
                && !next.blocks.is_empty();
            if feedback_changed && same_language {
                crate::page_transition::crossfade(
                    animator,
                    &self.visual,
                    &self.body.visual,
                    &next.visual,
                )?;
            } else {
                self.visual.Children()?.InsertAtTop(&next.visual)?;
            }
            self.geometry = geometry.clone();
            let shift = offset - next.scroll.target_offset();
            let old = std::mem::replace(&mut self.body, next);
            if morph {
                morph_blocks(animator, &old, &self.body, shift)?;
            }
            if !(feedback_changed && same_language) {
                self.visual.Children()?.Remove(&old.visual)?;
            }
            let opening = matches!(
                next_layout.content,
                ContentKey::Settings {
                    shortcut_setup: true,
                    ..
                }
            ) && !matches!(
                self.layout.content,
                ContentKey::Settings {
                    shortcut_setup: true,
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
            self.layout = next_layout;
            if opening {
                let bottom = if SettingsAction::confirm_qr_shortcut()
                    == SettingsAction::ConfirmFileShortcut
                {
                    SettingsAction::ConfirmUnifiedShortcut
                } else {
                    SettingsAction::ConfirmFileShortcut
                };
                self.reveal(animator, bottom, now)?;
            } else if let Some(key) = expanding {
                // Keep the phone header and its save options together when a
                // previously expanded phone above the new one collapses.
                let bounds = |action| {
                    self.body
                        .controls
                        .iter()
                        .find(|c| c.action == action)
                        .map(Control::bounds)
                };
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
        for control in &mut self.body.controls {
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
        self.body.controls.iter().map(move |control| ControlInfo {
            action: control.action,
            label: &control.label,
            role: control.role(),
            enabled: control.enabled(),
            bounds: control.visible_bounds(&self.body.scroll, now),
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
        for control in &mut self.body.controls {
            let interaction = if hover == Some(control.action) {
                if hover == pressed {
                    Interaction::Pressed
                } else {
                    Interaction::Hovered
                }
            } else {
                Interaction::Idle
            };
            control.set_interaction(animator, interaction, self.body.hover_color)?;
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
        if let Some(control) = self
            .body
            .controls
            .iter()
            .find(|control| control.scrolled && control.action == action && control.enabled())
        {
            self.body.scroll.reveal(animator, control.bounds(), now)?;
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
        device: Option<DeviceInfo>,
        retry: Option<&'static str>,
        confirming: bool,
        forget_enabled: bool,
        startup_available: bool,
        language_choice: LanguagePreference,
        theme_choice: ThemePreference,
        pull_types: Vec<SyncKind>,
        push_types: Vec<SyncKind>,
        file_ask_mb: u8,
        shortcut_setup: bool,
        shortcut_version: Option<bool>,
        update: Option<Box<UpdateState>>,
    },
    Guide {
        phase: ConnectionPhase,
        complete: bool,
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
                device: connection.device.clone(),
                retry: state
                    .can_activate(SettingsAction::Retry)
                    .then_some(form::continue_label(connection.phase)),
                confirming: state.confirming_forget(now),
                forget_enabled: state.can_activate(SettingsAction::ForgetDevice),
                startup_available: state.startup() != StartupState::Unavailable,
                language_choice: settings.language,
                theme_choice: settings.theme,
                pull_types: settings.pull_types.clone(),
                push_types: settings.push_types.clone(),
                file_ask_mb: settings.file_ask_mb,
                shortcut_setup: state.shortcut_setup,
                shortcut_version: settings
                    .file_shortcut
                    .then_some(settings.unified_file_shortcut),
                update: state.update().map(|update| Box::new(update.layout_key())),
            },
            SettingsScreen::PairingGuide => ContentKey::Guide {
                phase: connection.phase,
                complete: connection.pairing_complete(),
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
    /// Scrolled content in the order it was built, for `morph_blocks`.
    blocks: Vec<Block>,
}

/// A run of scrolled content that moves as one when the page is rebuilt:
/// a section title, a row, a card, or a group's background.
struct Block {
    key: String,
    /// Differs whenever anything drawn in the block differs. A block whose
    /// signature is unchanged only moves; otherwise it crossfades as it moves.
    sig: String,
    visual: Visual,
    /// Top edge in content coordinates; the visual itself sits at offset zero.
    top: f32,
    /// A group background, which resizes instead of fading.
    card: Option<(RoundedRectangle, Rect)>,
}

impl Body {
    fn new(
        scene: &PopupScene,
        animator: &Animator,
        state: &SettingsState,
        key: &LayoutKey,
        geometry: &SettingsLayout,
        pill_from: Option<(Status, String)>,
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
            blocks: Vec::new(),
        };
        body.visual.Children()?.InsertAtTop(body.scroll.visual())?;
        let mut build = Builder {
            measure: crate::composition::TextMeasurer::new()?,
            scene,
            animator,
            state,
            language: key.language,
            body: &mut body,
            block: None,
            pill_from,
        };
        if matches!(key.content, ContentKey::Settings { .. }) {
            // The pill animates itself, so the header never needs a crossfade.
            build.begin("head".into(), String::new(), 0.0)?;
        }
        let start = build.feedback(geometry)?;
        let bottom = match key.content {
            ContentKey::Settings { confirming, .. } => build.settings(confirming, start)?,
            ContentKey::Guide { complete, .. } => build.guide(complete, start)?,
        };
        body.scroll
            .set_content_height(bottom + 8.0, Instant::now())?;
        Ok(body)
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
    pill_from: Option<(Status, String)>,
}

impl Builder<'_> {
    fn target(&self, scrolled: bool) -> &ContainerVisual {
        if scrolled || self.body.scroll_all {
            self.block
                .as_ref()
                .unwrap_or_else(|| self.body.scroll.content())
        } else {
            &self.body.visual
        }
    }

    /// Starts a block: scrolled content drawn until the next `begin` or `end`
    /// goes into it. `top` is where its content starts.
    fn begin(&mut self, key: String, sig: String, top: f32) -> Result<()> {
        let visual = holder(self.scene, Rect::new(0.0, 0.0, WIDTH, 1.0))?;
        self.body
            .scroll
            .content()
            .Children()?
            .InsertAtTop(&visual)?;
        self.body.blocks.push(Block {
            key,
            sig,
            visual: visual.cast()?,
            top,
            card: None,
        });
        self.block = Some(visual);
        Ok(())
    }

    fn end(&mut self) {
        self.block = None;
    }

    /// A group background behind rows already drawn, as its own block.
    fn group_card(&mut self, key: String, bounds: Rect) -> Result<()> {
        self.end();
        let card = shape(self.scene, bounds, 16.0, self.scene.theme().card)?;
        self.body
            .scroll
            .content()
            .Children()?
            .InsertAtBottom(&card.visual)?;
        self.body.blocks.push(Block {
            key,
            sig: String::new(),
            visual: card.visual.cast()?,
            top: bounds.y,
            card: Some((card, bounds)),
        });
        Ok(())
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

    fn visible_bounds(&self, scroll: &ScrollView, now: Instant) -> Option<Rect> {
        let bounds = self.bounds();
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

/// Old and new page share their geometry except for a few rows. Rows that
/// kept their content glide to their new place; changed rows crossfade while
/// they move; new rows fade in after the others start moving, removed rows
/// fade out where they were; group backgrounds grow or shrink. `shift` is how
/// far the new page scrolled less than the old one, so nothing jumps on screen.
fn morph_blocks(animator: &Animator, old: &Body, next: &Body, shift: f32) -> Result<()> {
    const MOVE: Tween = Tween::new(240);
    const APPEAR: Tween = Tween::delayed(180, 80);
    const VANISH: Tween = Tween::new(140).exit();
    let content = next.scroll.content();
    let children = content.Children()?;
    let old_children = old.scroll.content().Children()?;
    // Moves an old visual into the new page at the same place on screen.
    let adopt = |visual: &Visual| -> Result<Vector3> {
        old_children.Remove(visual)?;
        let at = visual.Offset()?;
        let at = Vector3::new(at.X, at.Y - shift, at.Z);
        visual.SetOffset(at)?;
        Ok(at)
    };
    for block in &next.blocks {
        let previous = old.blocks.iter().find(|previous| previous.key == block.key);
        if let Some((card, to)) = &block.card {
            if let Some((_, from)) = previous.and_then(|previous| previous.card.as_ref()) {
                let from = from.translated(Vector2::new(0.0, -shift));
                if from != *to {
                    card.geometry.SetSize(from.size())?;
                    card.visual.SetSize(from.size())?;
                    card.visual.SetOffset(xy(from.x, from.y))?;
                    animator.animate_v2(
                        &card.geometry.cast()?,
                        h!("Size"),
                        to.size(),
                        MOVE,
                        |size| card.geometry.SetSize(size),
                    )?;
                    animator.animate_v2(
                        &card.visual.cast()?,
                        h!("Size"),
                        to.size(),
                        MOVE,
                        |size| card.visual.SetSize(size),
                    )?;
                    animator.offset(&card.visual, xy(to.x, to.y), MOVE)?;
                }
            } else {
                block.visual.SetOpacity(0.0)?;
                animator.opacity(&block.visual, 1.0, APPEAR)?;
            }
            continue;
        }
        let Some(previous) = previous else {
            block.visual.SetOpacity(0.0)?;
            animator.opacity(&block.visual, 1.0, APPEAR)?;
            continue;
        };
        let start = previous.top - shift - block.top;
        if start != 0.0 {
            block.visual.SetOffset(xy(0.0, start))?;
            animator.offset(&block.visual, xy(0.0, 0.0), MOVE)?;
        }
        if previous.sig != block.sig {
            // The new copy fades in over the old one while both move together.
            let at = adopt(&previous.visual)?;
            children.InsertBelow(&previous.visual, &block.visual)?;
            block.visual.SetOpacity(0.0)?;
            animator.opacity(&block.visual, 1.0, crate::page_transition::CROSSFADE_IN)?;
            let end = Vector3::new(at.X, at.Y - start, at.Z);
            animator.detach_after(content, &previous.visual, || {
                animator.offset(&previous.visual, end, MOVE)?;
                animator.opacity(&previous.visual, 0.0, crate::page_transition::CROSSFADE_OUT)
            })?;
        }
    }
    for previous in &old.blocks {
        if next.blocks.iter().any(|block| block.key == previous.key) {
            continue;
        }
        adopt(&previous.visual)?;
        children.InsertAtTop(&previous.visual)?;
        animator.detach_after(content, &previous.visual, || {
            animator.opacity(&previous.visual, 0.0, VANISH)
        })?;
    }
    Ok(())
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
