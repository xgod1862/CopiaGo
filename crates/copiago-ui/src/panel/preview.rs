//! A modal layer on the existing history popup. All geometry is in DIPs.
use copiago_core::{history::Source, i18n::Language, tr};
use windows::{UI::Composition::ContainerVisual, core::Result};
use windows_numerics::Vector2;

use super::widgets::{label, shape};
use crate::{
    animation::Animator,
    components::{Button, ButtonStyle, Interaction, Rect, Toast, Tooltip, holder, xy},
    composition::{Font, MAX_THUMBNAIL_SIDE, PopupBounds, PopupScene},
};

const PAD: f32 = 16.0;
const HEADER: f32 = 56.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewAction {
    Copy,
    Send,
    Close,
}

impl PreviewAction {
    fn available(image: bool, source: Source) -> &'static [Self] {
        match (image, source) {
            (false, _) => &[Self::Close],
            (true, Source::Phone) => &[Self::Copy, Self::Close],
            (true, Source::Pc) => &[Self::Copy, Self::Send, Self::Close],
        }
    }

    fn icon(self) -> (char, &'static str) {
        match self {
            Self::Copy => ('\u{E8C8}', "复制"),
            Self::Send => ('\u{E724}', "发送到 iPhone"),
            Self::Close => ('\u{E711}', "关闭"),
        }
    }
}

pub struct PreviewButton {
    pub action: PreviewAction,
    pub label: String,
    pub button: Button,
}

pub struct Preview {
    pub root: ContainerVisual,
    pub bounds: PopupBounds,
    pub buttons: Vec<PreviewButton>,
    pub feedback: Toast,
    tooltip: Tooltip,
}

fn canvas(available: Vector2) -> Vector2 {
    Vector2::new(
        (available.X - 2.0 * PAD).clamp(1.0, 1440.0),
        (available.Y - HEADER - PAD).clamp(1.0, 1080.0),
    )
}

/// Bound decoding before allocating the surface, even on high-DPI desktops.
pub fn pixel_limit(available: Vector2, scale: f32) -> (u32, u32) {
    let area = canvas(available);
    let pixels = |side: f32| ((side * scale).ceil() as u32).clamp(1, MAX_THUMBNAIL_SIDE);
    (pixels(area.X), pixels(area.Y))
}

fn layout(available: Vector2, width: u32, height: u32) -> (PopupBounds, Rect) {
    let area = canvas(available);
    let (w, h) = (width as f32, height as f32);
    // Avoid magnifying tiny originals to the entire desktop.
    let scale = (area.X / w)
        .min(area.Y / h)
        .min((480.0 / w.max(h)).max(1.0));
    let (w, h) = (w * scale, h * scale);
    let bounds = PopupBounds::new(
        (w + 2.0 * PAD).ceil().max(360.0).min(available.X),
        (h + HEADER + PAD).ceil().max(180.0).min(available.Y),
        24.0,
    );
    let left = (bounds.width - w) / 2.0;
    let top = HEADER + (bounds.height - HEADER - PAD - h) / 2.0;
    (bounds, Rect::new(left, top, w, h))
}

impl Preview {
    pub fn new(
        scene: &PopupScene,
        available: Vector2,
        language: Language,
        source: Source,
        image: Option<(u32, u32, &[u8])>,
    ) -> Result<Self> {
        let (bounds, picture) = match image {
            Some((w, h, _)) => layout(available, w, h),
            None => (
                PopupBounds::new(420.0_f32.min(available.X), 160.0_f32.min(available.Y), 24.0),
                Rect::default(),
            ),
        };
        let root = holder(scene, Rect::new(0.0, 0.0, bounds.width, bounds.height))?;
        let actions = PreviewAction::available(image.is_some(), source);
        let mut buttons = Vec::with_capacity(actions.len());
        let side = 32.0;
        let gap = 6.0;
        let start = bounds.width - PAD - actions.len() as f32 * (side + gap) + gap;
        for (index, &action) in actions.iter().enumerate() {
            let (glyph, title) = action.icon();
            let button = Button::icon(
                scene,
                Rect::new(start + index as f32 * (side + gap), 12.0, side, side),
                ButtonStyle::Neutral,
                glyph,
                10.0,
                scene.theme(),
            )?;
            root.Children()?.InsertAtTop(button.visual())?;
            buttons.push(PreviewButton {
                action,
                label: tr!(language, title).into_owned(),
                button,
            });
        }
        label(
            scene,
            &root,
            PAD,
            17.0,
            (start - PAD - gap).max(1.0),
            &tr!(language, "图片预览"),
            (Font::Semibold, 15.0),
            scene.theme().ink,
        )?;
        if let Some((width, height, bgra)) = image {
            let sprite = scene.thumbnail(width, height, bgra, picture.size())?;
            sprite.SetOffset(xy(picture.x, picture.y))?;
            shape(scene, &root, picture, 0.0, scene.theme().card)?;
            root.Children()?.InsertAtTop(&sprite)?;
        } else {
            label(
                scene,
                &root,
                PAD,
                80.0,
                (bounds.width - 2.0 * PAD).max(1.0),
                &tr!(language, "无法读取原图，预览失败。"),
                (Font::Regular, 14.0),
                scene.theme().danger,
            )?;
        }
        let labels: Vec<_> = buttons.iter().map(|b| b.label.as_str()).collect();
        let tooltip = Tooltip::new(
            scene,
            Rect::new(0.0, 0.0, bounds.width, bounds.height),
            &labels,
            scene.theme(),
        )?;
        root.Children()?.InsertAtTop(tooltip.visual())?;
        Ok(Self {
            feedback: super::feedback(scene, &root)?,
            root,
            bounds,
            buttons,
            tooltip,
        })
    }

    pub fn hit(&self, point: Vector2) -> Option<PreviewAction> {
        self.buttons
            .iter()
            .find(|b| b.button.hit_test(point))
            .map(|b| b.action)
    }

    pub fn interact(
        &mut self,
        animator: &Animator,
        hover: Option<PreviewAction>,
        press: Option<PreviewAction>,
    ) -> Result<()> {
        let mut tip = None;
        for (index, control) in self.buttons.iter_mut().enumerate() {
            let state = if hover != Some(control.action) {
                Interaction::Idle
            } else if press == hover {
                Interaction::Pressed
            } else {
                if press.is_none() {
                    tip = Some((index, control.button.bounds()));
                }
                Interaction::Hovered
            };
            control.button.set_interaction(animator, state)?;
        }
        self.tooltip.set(animator, tip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_toolbar_matches_source_and_only_exposes_valid_actions() -> Result<()> {
        use crate::{animation::MotionPolicy, composition::CompositionThread};
        use PreviewAction::{Close, Copy, Send};
        let _thread = CompositionThread::new()?;
        let size = Vector2::new(360.0, 360.0);
        let scene = PopupScene::offscreen(PopupBounds::new(size.X, size.Y, 24.0))?;
        let animator = Animator::new(scene.compositor(), MotionPolicy::Reduced)?;
        let image = Some((1, 1, &[255u8; 4][..]));
        for (source, picture, expected) in [
            (
                Source::Pc,
                image,
                vec![(Copy, "Copy"), (Send, "Send to iPhone"), (Close, "Close")],
            ),
            (Source::Phone, image, vec![(Copy, "Copy"), (Close, "Close")]),
            (Source::Pc, None, vec![(Close, "Close")]),
            (Source::Phone, None, vec![(Close, "Close")]),
        ] {
            let mut layer = Preview::new(&scene, size, Language::En, source, picture)?;
            assert_eq!(layer.buttons.len(), expected.len());
            let mut left = PAD;
            for (index, (action, label)) in expected.into_iter().enumerate() {
                let control = &layer.buttons[index];
                assert_eq!((control.action, control.label.as_str()), (action, label));
                let area = control.button.bounds();
                assert!(area.x > left && area.right() <= size.X - PAD);
                assert!(area.bottom() < HEADER);
                left = area.right();
                assert_eq!(layer.hit(area.origin()), Some(action));
                layer.interact(&animator, Some(action), None)?;
                layer.interact(&animator, Some(action), Some(action))?;
            }
            assert_eq!(layer.hit(Vector2::new(size.X / 2.0, HEADER + 8.0)), None);
            layer.interact(&animator, None, None)?;
        }
        Ok(())
    }

    #[test]
    fn long_wide_and_small_images_fit_without_cropping() {
        for available in [
            Vector2::new(576., 356.),
            Vector2::new(1900., 1016.),
            Vector2::new(850., 1500.),
        ] {
            for (w, h) in [(123, 1550), (1600, 100), (32, 32), (800, 600)] {
                let (card, image) = layout(available, w, h);
                assert!(card.width <= available.X && card.height <= available.Y);
                assert!(image.x >= PAD - 0.01 && image.right() <= card.width - PAD + 0.01);
                assert!(image.y >= HEADER - 0.01 && image.bottom() <= card.height - PAD + 0.01);
                assert!((image.width / image.height - w as f32 / h as f32).abs() < 0.001);
            }
        }
    }

    #[test]
    fn decode_box_tracks_scale_and_surface_limit() {
        let available = Vector2::new(532., 472.);
        assert_eq!(pixel_limit(available, 1.5), (750, 600));
        assert_eq!(
            pixel_limit(available, 4.),
            (MAX_THUMBNAIL_SIDE, MAX_THUMBNAIL_SIDE)
        );
    }
}
