//! A settings row owns its visuals and controls. Every moving row is clipped
//! to the same animated interval used for pointer and accessibility bounds.
use super::*;
use crate::components::OffsetTransition;

const MOVE: Tween = ScrollView::SETTLE;

pub(super) struct Block {
    key: String,
    sig: String,
    pub(super) layer: ContainerVisual,
    pub(super) controls: Vec<Control>,
    pub(super) top: f32,
    height: f32,
    edges: OffsetTransition,
    card: Option<RoundedRectangle>,
}

impl Block {
    fn target(&self) -> Vector2 {
        Vector2::new(self.top, self.top + self.height)
    }

    pub(super) fn bounds_at(&self, now: Instant) -> Rect {
        let edges = self.edges.at(now);
        Rect::new(0., edges.X, WIDTH, (edges.Y - edges.X).max(0.))
    }

    fn place(
        &mut self,
        animator: &Animator,
        from: Vector2,
        to: Vector2,
        now: Instant,
    ) -> Result<()> {
        self.edges = OffsetTransition::place_row(&self.layer, animator, WIDTH, from, to, now)?;
        let height = |edges: Vector2| (edges.Y - edges.X).max(0.);
        let start = self.edges.at(now);
        if let Some(card) = &self.card {
            let size = |edges| Vector2::new(INNER, height(edges));
            card.geometry.SetSize(size(start))?;
            card.visual.SetSize(size(start))?;
            if height(start) != height(to) {
                animator.animate_v2(&card.geometry.cast()?, h!("Size"), size(to), MOVE, |v| {
                    card.geometry.SetSize(v)
                })?;
                animator.animate_v2(&card.visual.cast()?, h!("Size"), size(to), MOVE, |v| {
                    card.visual.SetSize(v)
                })?;
            }
        }
        Ok(())
    }
}

impl SettingsView {
    /// The compositor moves a row between input samples. A separate focus
    /// outline can only track the button exactly once it comes to rest.
    pub fn is_moving(&self, action: SettingsAction, now: Instant) -> bool {
        let scroll = &self.body.scroll;
        self.body.iter().any(|(control, block)| {
            control.action == action
                && ((control.scrolled && scroll.offset_at(now) != scroll.target_offset())
                    || block.is_some_and(|b| b.edges.at(now) != b.edges.target()))
        })
    }
}

impl Body {
    pub(super) fn finish_motion(&mut self, animator: &Animator, now: Instant) -> Result<()> {
        self.clear_exits()?;
        for row in &mut self.blocks {
            row.place(animator, row.target(), row.target(), now)?;
            animator.opacity(&row.layer, 1., Tween::new(0))?;
        }
        Ok(())
    }

    fn clear_exits(&mut self) -> Result<()> {
        for row in self.exiting.drain(..) {
            if row.layer.Parent().is_ok() {
                self.scroll.content().Children()?.Remove(&row.layer)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn refresh(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        state: &SettingsState,
        key: &LayoutKey,
        geometry: &SettingsLayout,
        frame: bool,
        now: Instant,
    ) -> Result<()> {
        let first = self.blocks.is_empty();
        // Sample before changing the tree. A reversal starts where the partly
        // folded rows are now, including the rows pending asynchronous removal.
        let before: Vec<_> = self
            .blocks
            .iter()
            .map(|b| (b.key.clone(), b.edges.at(now)))
            .collect();
        let closing: Vec<_> = self
            .exiting
            .iter()
            .map(|b| (b.key.clone(), b.edges.at(now)))
            .filter(|(_, edges)| edges.Y > edges.X)
            .collect();
        self.clear_exits()?;
        if frame {
            self.fixed.Children()?.RemoveAll()?;
            self.inline.Children()?.RemoveAll()?;
            self.controls.clear();
            self.progress = None;
            self.live_lines.clear();
            self.live_activity = None;
            self.height = geometry.height;
            self.scroll_all = geometry.scroll_all;
            self.visual.SetSize(Vector2::new(WIDTH, geometry.height))?;
            self.scroll
                .set_viewport(animator, geometry.viewport, Tween::new(0), now)?;
        }
        if state.update().is_none() {
            self.update_detail = None;
            self.update_progress = None;
        }

        let cached = std::mem::take(&mut self.blocks);
        let mut build = Builder {
            measure: crate::composition::TextMeasurer::new()?,
            scene,
            animator,
            state,
            language: key.language,
            body: self,
            block: None,
            cached,
            frame,
        };
        if frame {
            build.body.start = build.feedback(geometry)?;
        }
        let start = build.body.start;
        let bottom = match key.content {
            ContentKey::Settings { confirming, .. } => build.settings(confirming, start)?,
            ContentKey::Guide { complete, .. } => build.guide(complete, start)?,
        };
        let removed = build.cached;
        let offset = self.scroll.target_offset();
        self.scroll.reflow(animator, bottom + 8., offset, now)?;

        // Grow insertions from the next surviving boundary. Old rows shrink
        // to the preceding boundary. Both ends use the same curve, so ordered
        // intervals at both endpoints stay disjoint at every intermediate frame.
        let position = |key: &str| before.iter().find(|(k, _)| k == key).map(|(_, p)| *p);
        let mut anchor = before.last().map_or(0., |(_, p)| p.Y);
        for row in self.blocks.iter_mut().rev() {
            let to = row.target();
            let current = position(&row.key);
            if let Some(pos) = current
                && row.card.is_none()
            {
                anchor = pos.X;
            }
            let from = if first {
                to
            } else {
                current
                    .or_else(|| closing.iter().find(|(k, _)| *k == row.key).map(|(_, p)| *p))
                    .unwrap_or(Vector2::new(anchor, anchor))
            };
            // Delay the ink until the moving clip has room for the first line.
            // Reversing a fold can start with part of that line already visible.
            if !first
                && current.is_none()
                && row.card.is_none()
                && animator.policy().allows_motion()
            {
                let fraction = ((from.Y - from.X) / row.height.max(1.)).clamp(0., 1.);
                row.layer.SetOpacity(fraction)?;
                animator.opacity(
                    &row.layer,
                    1.,
                    Tween::delayed(135, (60. * (1. - fraction)) as u32),
                )?;
            }
            if first || from != to || row.edges.target() != to {
                row.place(animator, from, to, now)?;
            }
        }
        for mut row in removed {
            let from = row.edges.at(now);
            let at = before
                .iter()
                .take_while(|(k, _)| *k != row.key)
                .filter_map(|(k, _)| self.blocks.iter().find(|b| b.key == *k && b.card.is_none()))
                .last()
                .map_or(0., |b| b.target().Y);
            let layer = row.layer.clone();
            animator.detach_after(self.scroll.content(), &layer, || {
                row.place(animator, from, Vector2::new(at, at), now)?;
                animator.opacity(&layer, 0., Tween::new(75))
            })?;
            if animator.policy().allows_motion() {
                self.exiting.push(row);
            }
        }
        Ok(())
    }
}

impl Builder<'_> {
    fn cached(&mut self, key: &str) -> Option<Block> {
        let index = self.cached.iter().position(|b| b.key == key)?;
        Some(self.cached.remove(index))
    }

    fn new_block(&self, key: String, top: f32, card: Option<RoundedRectangle>) -> Result<Block> {
        let layer = self.scene.compositor().CreateContainerVisual()?;
        layer.SetClip(&self.scene.compositor().CreateInsetClip()?)?;
        let children = self.body.scroll.content().Children()?;
        if let Some(background) = &card {
            layer.Children()?.InsertAtTop(&background.visual)?;
            children.InsertAtBottom(&layer)?;
        } else {
            children.InsertAtTop(&layer)?;
        }
        Ok(Block {
            key,
            sig: String::new(),
            layer,
            controls: vec![],
            top,
            height: 0.,
            edges: OffsetTransition::stationary(Vector2::default(), Instant::now()),
            card,
        })
    }

    pub(super) fn group_card(&mut self, key: String, bounds: Rect) -> Result<()> {
        let mut row = if let Some(cached) = self.cached(&key) {
            cached
        } else {
            let shape = shape(
                self.scene,
                Rect::new(PAD, 0., INNER, bounds.height),
                16.,
                self.scene.theme().card,
            )?;
            self.new_block(key, bounds.y, Some(shape))?
        };
        row.top = bounds.y;
        row.height = bounds.height;
        self.body.blocks.push(row);
        Ok(())
    }

    pub(super) fn row(
        &mut self,
        key: String,
        sig: String,
        top: f32,
        draw: impl FnOnce(&mut Self) -> Result<f32>,
    ) -> Result<f32> {
        let sig = format!("{:?}:{sig}", self.language);
        let mut row = match self.cached(&key) {
            Some(row) => row,
            None => self.new_block(key, top, None)?,
        };
        row.top = top;
        if row.sig != sig {
            // Replace changed ink in this one layer. Never stack two text runs.
            row.layer.Children()?.RemoveAll()?;
            self.block = Some(row.layer.clone());
            let first = self.body.controls.len();
            row.height = draw(self)?;
            row.controls = self.body.controls.split_off(first);
            row.sig = sig;
            self.block = None;
        }
        let height = row.height;
        self.body.blocks.push(row);
        Ok(height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        composition::CompositionThread,
        settings_page::{ConnectionState, PhoneView},
    };

    fn assert_separate(body: &Body, start: Instant) {
        for frame in 0..=30 {
            let at = start + Duration::from_millis(frame * 8);
            let mut rows: Vec<_> = body
                .blocks
                .iter()
                .chain(&body.exiting)
                .filter(|b| b.card.is_none())
                .map(|b| (&b.key, b.bounds_at(at)))
                .filter(|(_, bounds)| bounds.height > 0.01)
                .collect();
            rows.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
            for pair in rows.windows(2) {
                assert!(
                    pair[0].1.bottom() <= pair[1].1.y + 0.002,
                    "frame {frame}: {pair:?}"
                );
            }
        }
    }

    #[test]
    fn folder_help_expands_without_switching_the_save_protocol() -> Result<()> {
        let _thread = CompositionThread::new()?;
        let scene = PopupScene::offscreen(SettingsView::BOUNDS)?;
        let animator = Animator::new(scene.compositor(), MotionPolicy::Reduced)?;
        let fixture = crate::settings_page::tests::Fixture::new();
        let mut state = SettingsState::load(fixture.path(), "test");
        let now = Instant::now();
        let help = SettingsAction::ToggleFolderHelp;
        assert!(!state.can_activate(help));
        state.activate(SettingsAction::ConfirmUnifiedShortcut, now);
        for language in [LanguagePreference::ZhCn, LanguagePreference::En] {
            state.activate(SettingsAction::ChooseLanguage(language), now);
            let mut view =
                SettingsView::new(&scene, &animator, &state, SettingsScreen::Settings, now)?;
            let top = |view: &SettingsView| view.body.action_bounds(help).unwrap().y;
            let collapsed = top(&view);
            assert_eq!(state.activate(help, now), None);
            view.update(&scene, &animator, &state, now)?;
            assert!(top(&view) > collapsed + 100.);
            assert_separate(&view.body, now);
            state.activate(help, now);
            view.update(&scene, &animator, &state, now)?;
            assert_eq!(top(&view), collapsed);
            assert!(state.settings().unified_file_shortcut);
            assert_eq!(state.settings().shortcut_revision, None);
        }
        Ok(())
    }

    #[test]
    fn open_shortcut_row_replaces_its_qr_after_refresh() -> Result<()> {
        let _thread = CompositionThread::new()?;
        let scene = PopupScene::offscreen(SettingsView::BOUNDS)?;
        let animator = Animator::new(scene.compositor(), MotionPolicy::Reduced)?;
        let fixture = crate::settings_page::tests::Fixture::new();
        let mut state = SettingsState::load(fixture.path(), "test");
        let now = Instant::now();
        state.activate(SettingsAction::ShowFileShortcut, now);
        let mut view = SettingsView::new(&scene, &animator, &state, SettingsScreen::Settings, now)?;
        let first = |view: &SettingsView| {
            let row = view
                .body
                .blocks
                .iter()
                .find(|b| b.key == "file:None:detail:true")
                .unwrap();
            row.layer.Children()?.First()?.Current()
        };
        let original = first(&view)?;
        state.shortcut_id = crate::shortcut::test_id();
        view.update(&scene, &animator, &state, now)?;
        assert_ne!(original, first(&view)?);
        assert!(state.shortcut_setup && !state.settings().file_shortcut);
        Ok(())
    }

    #[test]
    fn retained_phone_rows_do_not_cross_on_reversal_switch_or_shortcut_setup() -> Result<()> {
        let _thread = CompositionThread::new()?;
        let scene = PopupScene::offscreen(SettingsView::BOUNDS)?;
        let animator = Animator::new(scene.compositor(), MotionPolicy::Full)?;
        let fixture = crate::settings_page::tests::Fixture::new();
        let mut state = SettingsState::load(fixture.path(), "test");
        state.set_connection(ConnectionState {
            phase: ConnectionPhase::Connected { wireless: true },
            device: Some(Default::default()),
            ..Default::default()
        });
        state.phones = (1..=3)
            .map(|key| PhoneView {
                key,
                title: format!("Phone {key}"),
                detail: "USB".into(),
                online: true,
                file_busy: false,
            })
            .collect();
        let mut now = Instant::now();
        let mut view = SettingsView::new(&scene, &animator, &state, SettingsScreen::Settings, now)?;
        let scroll = view.body.scroll.content().clone();
        let third = |body: &Body| {
            body.blocks
                .iter()
                .find(|b| b.key == "phone:3")
                .unwrap()
                .layer
                .clone()
        };
        let unchanged = third(&view.body);
        let content = unchanged.Children()?.First()?.Current()?;
        for (ms, key, setup) in [
            (0, Some(1), false),
            (53, None, false),
            (47, Some(1), false),
            (90, Some(2), false),
            (35, Some(1), false),
            (270, Some(1), true),
            (69, Some(1), false),
            (64, Some(2), true),
            (83, None, false),
            (250, Some(2), false),
        ] {
            now += Duration::from_millis(ms);
            let original = view
                .body
                .blocks
                .iter()
                .find(|b| b.key == "phone:3")
                .unwrap()
                .bounds_at(now);
            state.managing = key;
            state.shortcut_setup = setup;
            view.update(&scene, &animator, &state, now)?;
            let row = view
                .body
                .blocks
                .iter()
                .find(|b| b.key == "phone:3")
                .unwrap();
            assert_eq!(row.bounds_at(now), original);
            assert_eq!(&scroll, view.body.scroll.content());
            assert_eq!(unchanged, third(&view.body));
            assert_eq!(content, unchanged.Children()?.First()?.Current()?);
            assert_separate(&view.body, now);
        }
        let snap = Animator::new(scene.compositor(), MotionPolicy::Reduced)?;
        view.update(&scene, &snap, &state, now)?;
        assert!(view.body.exiting.is_empty());
        assert!(
            view.body
                .blocks
                .iter()
                .all(|b| b.edges.at(now) == b.target())
        );
        Ok(())
    }
}
