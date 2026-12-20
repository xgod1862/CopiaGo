//! Draw focus above the page, using the same clipped bounds as UI Automation.
use super::*;

pub(super) struct FocusRing {
    visual: ShapeVisual,
    geometry: CompositionRoundedRectangleGeometry,
    pub(super) brush: CompositionColorBrush,
}

impl FocusRing {
    pub(super) fn new(compositor: &Compositor, parent: &ContainerVisual) -> Result<Self> {
        let geometry = compositor.CreateRoundedRectangleGeometry()?;
        let brush = compositor.CreateColorBrushWithColor(LIGHT_THEME.accent)?;
        let shape = compositor.CreateSpriteShapeWithGeometry(&geometry)?;
        shape.SetStrokeBrush(&brush)?;
        shape.SetStrokeThickness(2.0)?;
        let visual = compositor.CreateShapeVisual()?;
        visual.Shapes()?.Append(&shape)?;
        visual.SetIsVisible(false)?;
        parent.Children()?.InsertAtTop(&visual)?;
        Ok(Self {
            visual,
            geometry,
            brush,
        })
    }

    pub(super) fn update(&self, target: Option<Rect>, size: Vector2) -> Result<()> {
        let Some(rect) = target else {
            return self.visual.SetIsVisible(false);
        };
        // Leave a gap around filled buttons, but keep full-width list items inside the card.
        let left = (rect.x - 2.0).max(2.0);
        let top = (rect.y - 2.0).max(2.0);
        let width = (rect.right() + 2.0).min(size.X - 2.0) - left;
        let height = (rect.bottom() + 2.0).min(size.Y - 2.0) - top;
        if width < 4.0 || height < 4.0 {
            return self.visual.SetIsVisible(false);
        }
        let radius = 9.0_f32.min(height.min(width) / 2.0);
        self.geometry
            .SetCornerRadius(Vector2::new(radius, radius))?;
        self.geometry.SetSize(Vector2::new(width, height))?;
        self.geometry.SetOffset(Vector2::new(left, top))?;
        self.visual.SetSize(size)?;
        self.visual.SetIsVisible(true)
    }
}

#[test]
fn focus_and_background_follow_the_scene_palette() -> Result<()> {
    let _thread = CompositionThread::new()?;
    let scene = PopupScene::offscreen(PopupBounds::new(480., 700., 24.))?;
    let size = scene.content().Size()?;
    let ring = &scene.focus_ring;
    for dark in [true, false] {
        assert!(scene.set_dark(dark)?);
        assert!(!scene.set_dark(dark)?);
        let theme = if dark { DARK_THEME } else { LIGHT_THEME };
        assert_eq!(scene.background.brush.Color()?, theme.surface);
        assert_eq!(ring.brush.Color()?, theme.accent);
        ring.update(Some(Rect::new(0., 48., 480., 44.)), size)?;
        assert!(ring.visual.IsVisible()?);
        assert!(ring.geometry.Size()?.X < size.X);
        ring.update(None, size)?;
        assert!(!ring.visual.IsVisible()?);
    }
    Ok(())
}
