//! Small retained pieces of the panel. Each one changes in place, so a state
//! change never rebuilds its surroundings.

use windows::{
    UI::{
        Color,
        Composition::{ContainerVisual, SpriteVisual},
    },
    core::{Interface, Result, h},
};
use windows_numerics::Vector2;

use crate::{
    animation::{Animator, Tween},
    components::{Rect, holder, text, xy},
    composition::{Font, PopupScene, RoundedRectangle, TextStyle, TextSurface, rounded_rectangle},
};

/// Old text leaves first, then the new text arrives in the same place, so
/// the two never overlap and the eye reads a single change.
const TEXT_OUT: Tween = Tween::new(90).exit();
const TEXT_IN: Tween = Tween::delayed(140, 90).enter();

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Align {
    Left,
    Right,
}

/// A label anchored at a fixed point. `set` either swaps the
/// glyphs in one frame (for numbers that tick, such as progress) or fades
/// between the two values (for any change of meaning).
pub(super) struct FadeLabel {
    parent: ContainerVisual,
    visual: SpriteVisual,
    anchor: Vector2,
    align: Align,
    max_width: f32,
    lines: u8,
    font: Font,
    size: f32,
    value: String,
    color: Color,
    width: f32,
}

impl FadeLabel {
    /// `anchor` is the left, right or center point of the text's top edge.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        scene: &PopupScene,
        parent: &ContainerVisual,
        anchor: Vector2,
        align: Align,
        max_width: f32,
        (font, size): (Font, f32),
        value: &str,
        color: Color,
    ) -> Result<Self> {
        Self::wrapped(
            scene,
            parent,
            anchor,
            align,
            value,
            TextStyle {
                font,
                size,
                max_width,
                color,
            },
            1,
        )
    }

    pub(super) fn wrapped(
        scene: &PopupScene,
        parent: &ContainerVisual,
        anchor: Vector2,
        align: Align,
        value: &str,
        style: TextStyle,
        lines: u8,
    ) -> Result<Self> {
        let TextStyle {
            font,
            size,
            max_width,
            color,
        } = style;
        let surface = scene.wrapped_text(value, style, lines)?;
        place(&surface, anchor, align)?;
        parent.Children()?.InsertAtTop(&surface.visual)?;
        Ok(Self {
            parent: parent.clone(),
            width: surface.size.X,
            visual: surface.visual,
            anchor,
            align,
            max_width,
            lines,
            font,
            size,
            value: value.to_owned(),
            color,
        })
    }

    pub(super) fn width(&self) -> f32 {
        self.width
    }

    pub(super) fn value(&self) -> &str {
        &self.value
    }

    pub(super) fn set(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        value: &str,
        color: Color,
        fade: bool,
    ) -> Result<()> {
        if self.value == value && self.color == color {
            return Ok(());
        }
        let surface = scene.wrapped_text(
            value,
            TextStyle {
                font: self.font,
                size: self.size,
                max_width: self.max_width,
                color,
            },
            self.lines,
        )?;
        place(&surface, self.anchor, self.align)?;
        let children = self.parent.Children()?;
        let old = std::mem::replace(&mut self.visual, surface.visual);
        children.InsertAbove(&self.visual, &old)?;
        if fade && animator.policy().allows_motion() {
            self.visual.SetOpacity(0.0)?;
            animator.opacity(&self.visual, 1.0, TEXT_IN)?;
            animator.detach_after(&self.parent, &old, || animator.opacity(&old, 0.0, TEXT_OUT))?;
        } else {
            children.Remove(&old)?;
        }
        self.width = surface.size.X;
        self.value = value.to_owned();
        self.color = color;
        Ok(())
    }
}

impl FadeLabel {
    /// Changes the width the text may take, redrawing it at once.
    pub(super) fn set_max_width(&mut self, scene: &PopupScene, max_width: f32) -> Result<()> {
        if self.max_width == max_width {
            return Ok(());
        }
        self.max_width = max_width;
        let surface = scene.wrapped_text(
            &self.value,
            TextStyle {
                font: self.font,
                size: self.size,
                max_width,
                color: self.color,
            },
            self.lines,
        )?;
        place(&surface, self.anchor, self.align)?;
        let children = self.parent.Children()?;
        children.InsertAbove(&surface.visual, &self.visual)?;
        children.Remove(&self.visual)?;
        self.width = surface.size.X;
        self.visual = surface.visual;
        Ok(())
    }
}

fn place(surface: &TextSurface, anchor: Vector2, align: Align) -> Result<()> {
    let x = match align {
        Align::Left => anchor.X,
        Align::Right => anchor.X - surface.size.X,
    };
    surface.visual.SetOffset(xy(x.round(), anchor.Y.round()))
}

/// Draws one line of text at `(x, y)` and returns its surface.
#[allow(clippy::too_many_arguments)]
pub(super) fn label(
    scene: &PopupScene,
    parent: &ContainerVisual,
    x: f32,
    y: f32,
    max_width: f32,
    value: &str,
    (font, size): (Font, f32),
    color: Color,
) -> Result<TextSurface> {
    let surface = text(scene, value, font, size, max_width, color)?;
    surface.visual.SetOffset(xy(x.round(), y.round()))?;
    parent.Children()?.InsertAtTop(&surface.visual)?;
    Ok(surface)
}

pub(super) fn shape(
    scene: &PopupScene,
    parent: &ContainerVisual,
    rect: Rect,
    radius: f32,
    color: Color,
) -> Result<RoundedRectangle> {
    let shape = rounded_rectangle(scene.compositor(), rect.size(), radius, color)?;
    shape.visual.SetOffset(xy(rect.x, rect.y))?;
    parent.Children()?.InsertAtTop(&shape.visual)?;
    Ok(shape)
}

pub(super) fn glyph(
    scene: &PopupScene,
    parent: &ContainerVisual,
    center: Vector2,
    glyph: char,
    size: f32,
    color: Color,
) -> Result<TextSurface> {
    let surface = scene.icon(glyph, size, color)?;
    surface.visual.SetOffset(xy(
        (center.X - surface.size.X / 2.0).round(),
        (center.Y - surface.size.Y / 2.0).round(),
    ))?;
    parent.Children()?.InsertAtTop(&surface.visual)?;
    Ok(surface)
}

pub(super) fn group(
    scene: &PopupScene,
    parent: &ContainerVisual,
    rect: Rect,
) -> Result<ContainerVisual> {
    let visual = holder(scene, rect)?;
    parent.Children()?.InsertAtTop(&visual)?;
    Ok(visual)
}

/// Repeats a soft opacity pulse while something waits on the iPhone. With
/// reduced motion it stays still, at full opacity.
pub(super) fn pulse(animator: &Animator, visual: &impl Interface) -> Result<()> {
    let visual: windows::UI::Composition::Visual = visual.cast()?;
    if !animator.policy().allows_motion() {
        visual.StopAnimation(h!("Opacity"))?;
        return visual.SetOpacity(1.0);
    }
    let animation = animator.compositor().CreateScalarKeyFrameAnimation()?;
    animation.InsertKeyFrame(0.0, 1.0)?;
    animation.InsertKeyFrameWithEasingFunction(0.5, 0.35, animator.easing())?;
    animation.InsertKeyFrameWithEasingFunction(1.0, 1.0, animator.easing())?;
    animation.SetDuration(crate::animation::milliseconds(1200))?;
    animation
        .SetIterationBehavior(windows::UI::Composition::AnimationIterationBehavior::Forever)?;
    visual.StartAnimation(h!("Opacity"), &animation)
}

/// A thin bar whose fill scales from the left. Only `Scale.X` animates.
pub(super) struct Bar {
    pub(super) visual: ContainerVisual,
    fill: SpriteVisual,
    fraction: f32,
}

impl Bar {
    pub(super) fn new(
        scene: &PopupScene,
        parent: &ContainerVisual,
        rect: Rect,
        track: Color,
        fill: Color,
    ) -> Result<Self> {
        let visual = group(scene, parent, rect)?;
        shape(
            scene,
            &visual,
            Rect::new(0.0, 0.0, rect.width, rect.height),
            rect.height / 2.0,
            track,
        )?;
        let compositor = scene.compositor();
        let sprite = compositor.CreateSpriteVisual()?;
        sprite.SetBrush(&compositor.CreateColorBrushWithColor(fill)?)?;
        sprite.SetSize(rect.size())?;
        sprite.SetScale(windows_numerics::Vector3::new(0.0, 1.0, 1.0))?;
        visual.Children()?.InsertAtTop(&sprite)?;
        Ok(Self {
            visual,
            fill: sprite,
            fraction: 0.0,
        })
    }

    pub(super) fn set(&mut self, animator: &Animator, fraction: f32) -> Result<()> {
        let fraction = fraction.clamp(0.0, 1.0);
        if fraction == self.fraction {
            return Ok(());
        }
        self.fraction = fraction;
        let visual: windows::UI::Composition::Visual = self.fill.cast()?;
        // Progress reports arrive several times a second; each one eases from
        // wherever the bar is, so the fill moves continuously.
        animator.animate_scalar(
            &visual.cast()?,
            h!("Scale.X"),
            fraction,
            Tween::new(260),
            |value| visual.SetScale(windows_numerics::Vector3::new(value, 1.0, 1.0)),
        )
    }
}
