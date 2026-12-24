//! A modal layer on the existing history popup. All geometry is in DIPs.
use crate::zoom::{MIN_CANVAS, Zoom};
use copiago_core::{history::Source, i18n::Language, tr};
use windows::{
    UI::Composition::{CompositionStretch, CompositionSurfaceBrush, ContainerVisual, SpriteVisual},
    core::{Interface, Result},
};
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

struct Picture {
    frame: Rect,
    zoom: Zoom,
    canvas: ContainerVisual,
    base: SpriteVisual,
    base_size: [u32; 2],
    detail: Option<SpriteVisual>,
}

#[derive(Clone, Copy)]
pub struct PreviewPixels<'a> {
    pub original: [u32; 2],
    pub size: [u32; 2],
    pub bgra: &'a [u8],
}

impl Picture {
    fn update(&mut self) -> Result<()> {
        if let Some(previous) = self.detail.take() {
            self.canvas.Children()?.Remove(&previous)?;
            self.base.SetIsVisible(true)?;
        }
        let z = self.zoom;
        self.base.SetSize(Vector2::new(z.extent(0), z.extent(1)))?;
        self.base.SetOffset(xy(z.origin[0], z.origin[1]))
    }
}

pub struct Preview {
    picture: Option<Picture>,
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

fn layout(available: Vector2, width: u32, height: u32, dpi: f32) -> (PopupBounds, Rect) {
    let area = canvas(available);
    let (w, h) = (width as f32, height as f32);
    let scale = Zoom::fit_scale([width, height], [area.X, area.Y], dpi);
    let (w, h) = (w * scale, h * scale);
    let bounds = PopupBounds::new(
        (w.max(MIN_CANVAS[0]) + 2.0 * PAD).ceil().min(available.X),
        (h.max(MIN_CANVAS[1]) + HEADER + PAD)
            .ceil()
            .min(available.Y),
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
        image: Option<PreviewPixels<'_>>,
    ) -> Result<Self> {
        let (bounds, picture) = match image {
            Some(data) => layout(available, data.original[0], data.original[1], scene.scale()),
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
        let picture = if let Some(data) = image {
            let frame = Rect::new(
                PAD,
                HEADER,
                (bounds.width - 2. * PAD).max(1.),
                (bounds.height - HEADER - PAD).max(1.),
            );
            let canvas = holder(scene, frame)?;
            canvas.SetClip(&scene.compositor().CreateInsetClip()?)?;
            shape(
                scene,
                &canvas,
                Rect::new(0., 0., frame.width, frame.height),
                0.,
                scene.theme().card,
            )?;
            let base = scene.thumbnail(data.size[0], data.size[1], data.bgra, picture.size())?;
            // The fitted bitmap's short side may be rounded to just a few pixels.
            // Stretch it to the original aspect ratio without cropping either edge.
            base.Brush()?
                .cast::<CompositionSurfaceBrush>()?
                .SetStretch(CompositionStretch::Fill)?;
            canvas.Children()?.InsertAtTop(&base)?;
            root.Children()?.InsertAtTop(&canvas)?;
            let zoom = Zoom::new(
                data.original,
                [frame.width, frame.height],
                picture.width / data.original[0] as f32,
                scene.scale(),
            );
            let mut picture = Picture {
                frame,
                zoom,
                canvas,
                base,
                base_size: data.size,
                detail: None,
            };
            picture.update()?;
            Some(picture)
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
            None
        };
        let labels: Vec<_> = buttons.iter().map(|b| b.label.as_str()).collect();
        let tooltip = Tooltip::new(
            scene,
            Rect::new(0.0, 0.0, bounds.width, bounds.height),
            &labels,
            scene.theme(),
        )?;
        root.Children()?.InsertAtTop(tooltip.visual())?;
        Ok(Self {
            picture,
            feedback: super::feedback(scene, &root)?,
            root,
            bounds,
            buttons,
            tooltip,
        })
    }

    pub fn on_picture(&self, point: Vector2) -> bool {
        self.picture.as_ref().is_some_and(|p| {
            let z = p.zoom;
            p.frame.contains(point)
                && Rect::new(
                    p.frame.x + z.origin[0],
                    p.frame.y + z.origin[1],
                    z.extent(0),
                    z.extent(1),
                )
                .contains(point)
        })
    }

    /// Return true only when the visible region changed.
    pub fn zoom(&mut self, point: Vector2, wheel: Option<i16>) -> Result<bool> {
        let Some(p) = self.picture.as_mut().filter(|p| p.frame.contains(point)) else {
            return Ok(false);
        };
        let old = p.zoom;
        p.zoom
            .zoom([point.X - p.frame.x, point.Y - p.frame.y], wheel);
        if p.zoom == old {
            return Ok(wheel.is_none()
                && p.detail.is_none()
                && p.zoom.detail(p.base_size).is_some());
        }
        p.update()?;
        Ok(true)
    }

    pub fn pan(&mut self, delta: Vector2) -> Result<bool> {
        let Some(p) = &mut self.picture else {
            return Ok(false);
        };
        let old = p.zoom;
        p.zoom.pan([delta.X, delta.Y]);
        if p.zoom == old {
            return Ok(false);
        }
        p.update()?;
        Ok(true)
    }

    /// No second decode for small originals already fully resident.
    pub fn detail_request(&self) -> Option<([u32; 4], u32)> {
        let p = self.picture.as_ref()?;
        if p.detail.is_some() {
            return None;
        }
        p.zoom.detail(p.base_size)
    }

    /// Replace the fitted layer, so transparent pixels never blend twice.
    pub fn show_detail(
        &mut self,
        scene: &PopupScene,
        [x, y, w, h]: [u32; 4],
        size: (u32, u32),
        bgra: &[u8],
    ) -> Result<()> {
        let Some(p) = &mut self.picture else {
            return Ok(());
        };
        let z = p.zoom;
        let sprite = scene.preview_surface(
            size.0,
            size.1,
            bgra,
            Vector2::new(w as f32 * z.scale, h as f32 * z.scale),
        )?;
        sprite
            .Brush()?
            .cast::<CompositionSurfaceBrush>()?
            .SetStretch(CompositionStretch::Fill)?;
        sprite.SetOffset(xy(
            z.origin[0] + x as f32 * z.scale,
            z.origin[1] + y as f32 * z.scale,
        ))?;
        p.canvas.Children()?.InsertAtTop(&sprite)?;
        p.base.SetIsVisible(false)?;
        p.detail = Some(sprite);
        Ok(())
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
        let image = Some(PreviewPixels {
            original: [1, 1],
            size: [1, 1],
            bgra: &[255u8; 4],
        });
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
    fn double_click_loads_a_crop_and_drag_invalidates_it() -> Result<()> {
        use crate::composition::CompositionThread;
        let _thread = CompositionThread::new()?;
        let scene = PopupScene::offscreen(PopupBounds::new(600., 600., 24.))?;
        let mut preview = Preview::new(
            &scene,
            Vector2::new(600., 600.),
            Language::En,
            Source::Phone,
            Some(PreviewPixels {
                original: [1200, 20000],
                size: [30, 500],
                bgra: &vec![127; 30 * 500 * 4],
            }),
        )?;
        let center = Vector2::new(preview.bounds.width / 2., 300.);
        assert!(!preview.zoom(Vector2::new(55., 15.), Some(120))?);
        assert!(preview.on_picture(center));
        assert!(preview.zoom(center, None)?);
        let (rect, _) = preview.detail_request().unwrap();
        preview.show_detail(&scene, rect, (1, 1), &[0, 0, 0, 0])?;
        assert!(preview.pan(Vector2::new(0., -20000.))?);
        assert!(preview.picture.as_ref().unwrap().detail.is_none());
        let ([_, y, _, h], _) = preview.detail_request().unwrap();
        assert_eq!(y + h, 20000);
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
                let (card, image) = layout(available, w, h, 1.);
                assert!(card.width <= available.X && card.height <= available.Y);
                assert!(image.x >= PAD - 0.01 && image.right() <= card.width - PAD + 0.01);
                assert!(image.y >= HEADER - 0.01 && image.bottom() <= card.height - PAD + 0.01);
                assert!((image.width / image.height - w as f32 / h as f32).abs() < 0.001);
            }
        }
    }

    #[test]
    fn portrait_card_keeps_its_minimum_width_and_only_shortens_oversized_crops() {
        let available = Vector2::new(552., 952.);
        for (width, dpi, height) in [(2000, 5., 720.), (1200, 5., 818.), (2000, 4., 880.)] {
            let (card, _) = layout(available, width, 20000, dpi);
            assert_eq!(card.width, 360.);
            assert_eq!(card.height - HEADER - PAD, height);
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
