//! Shared page and tab indicator transitions for the popup.

use std::time::Instant;
use windows::{
    UI::Composition::{ContainerVisual, Visual},
    core::{Interface, Result, h},
};
use windows_numerics::{Vector2, Vector3};

use crate::{
    animation::{Animator, Tween},
    components::OffsetTransition,
};

// Adjacent pages travel the same distance with the same easing. No frame
// blends two text runs or fades the entire panel to the background.
const SLIDE: Tween = Tween::new(260);
pub(crate) const INDICATOR_MOTION: Tween = Tween::new(280);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageDirection {
    Forward,
    Back,
}

pub struct PageSlide {
    outgoing: ContainerVisual,
    offset: OffsetTransition,
}

impl PageSlide {
    pub fn x(&self, now: Instant) -> f32 {
        self.offset.at(now).X
    }

    pub fn detach(&self, parent: &ContainerVisual) -> Result<()> {
        if self.outgoing.Parent().is_ok() {
            parent.Children()?.Remove(&self.outgoing)?;
        }
        Ok(())
    }
}

fn page_offsets(width: f32, direction: PageDirection, previous: f32) -> (f32, f32) {
    let distance = match direction {
        PageDirection::Forward => width,
        PageDirection::Back => -width,
    };
    // Going back mid-slide replaces the retiring page at its current position.
    let from = if previous * distance < 0.0 {
        previous
    } else {
        0.0
    };
    (from, from + distance)
}

/// Route input to the incoming page using the same sampled offset as its visual.
/// The parent clips both pages, and contains the stationary card background.
pub fn transition_pages(
    animator: &Animator,
    parent: &ContainerVisual,
    outgoing: &ContainerVisual,
    incoming: &ContainerVisual,
    direction: PageDirection,
    previous: Option<&PageSlide>,
    now: Instant,
) -> Result<Option<PageSlide>> {
    let children = parent.Children()?;
    if let Some(slide) = previous {
        slide.detach(parent)?;
    }
    if !animator.policy().allows_motion() {
        children.InsertAtTop(incoming)?;
        children.Remove(outgoing)?;
        return Ok(None);
    }

    let width = parent.Size()?.X;
    let (from, start) = page_offsets(width, direction, previous.map_or(0., |p| p.x(now)));
    let at = |x| Vector3::new(x, 0., 0.);
    animator.offset(outgoing, at(from), Tween::new(0))?;
    incoming.SetOffset(at(start))?;
    children.InsertAtTop(incoming)?;
    animator.offset(incoming, at(0.), SLIDE)?;
    animator.detach_after(parent, outgoing, || {
        animator.offset(outgoing, at(from - start), SLIDE)
    })?;
    Ok(Some(PageSlide {
        outgoing: outgoing.clone(),
        offset: OffsetTransition::new(
            Vector2::new(start, 0.),
            Vector2::default(),
            now,
            SLIDE.duration_ms,
        ),
    }))
}

/// Move the active-tab marker in its parent's DIP coordinates.
pub fn slide_indicator(animator: &Animator, indicator: &impl Interface, x: f32) -> Result<()> {
    let visual: Visual = indicator.cast()?;
    animator.animate_scalar(&visual.cast()?, h!("Offset.X"), x, INDICATOR_MOTION, |x| {
        visual.SetOffset(Vector3 {
            X: x,
            ..visual.Offset()?
        })
    })
}

/// Exchange two text layers without showing both sets of glyphs on the same frame.
pub fn crossfade(
    animator: &Animator,
    parent: &ContainerVisual,
    outgoing: &ContainerVisual,
    incoming: &ContainerVisual,
) -> Result<()> {
    let children = parent.Children()?;
    if !animator.policy().allows_motion() {
        children.InsertAbove(incoming, outgoing)?;
        return children.Remove(outgoing);
    }
    incoming.SetOpacity(0.0)?;
    children.InsertAbove(incoming, outgoing)?;
    animator.opacity(incoming, 1.0, CROSSFADE_IN)?;
    animator.detach_after(parent, outgoing, || {
        animator.opacity(outgoing, 0.0, CROSSFADE_OUT)
    })
}

pub(crate) const CROSSFADE_OUT: Tween = Tween::new(85);
pub(crate) const CROSSFADE_IN: Tween = Tween::delayed(145, CROSSFADE_OUT.duration_ms);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{animation::MotionPolicy, composition::CompositionThread};
    use std::time::Duration;
    use windows::UI::Composition::Compositor;

    #[test]
    fn reverse_slide_replaces_only_the_retiring_page_at_the_shared_edge() -> Result<()> {
        let _thread = CompositionThread::new()?;
        let compositor = Compositor::new()?;
        let mut animator = Animator::new(&compositor, MotionPolicy::Full)?;
        let parent = compositor.CreateContainerVisual()?;
        let width = 460.;
        parent.SetSize(Vector2::new(width, 600.))?;
        let mut page = compositor.CreateContainerVisual()?;
        parent.Children()?.InsertAtTop(&page)?;
        let mut now = Instant::now();
        let mut slide: Option<PageSlide> = None;
        for (ms, direction) in [
            (0, PageDirection::Forward),
            (75, PageDirection::Back),
            (39, PageDirection::Forward),
            (165, PageDirection::Back),
        ] {
            now += Duration::from_millis(ms);
            let x = slide.as_ref().map_or(0., |p| p.x(now));
            let next = compositor.CreateContainerVisual()?;
            slide = transition_pages(
                &animator,
                &parent,
                &page,
                &next,
                direction,
                slide.as_ref(),
                now,
            )?;
            let current = slide.as_ref().unwrap();
            assert!(((current.x(now) - x).abs() - width).abs() < 0.001);
            assert_eq!(current.x(now + Duration::from_millis(260)), 0.);
            assert_eq!(parent.Children()?.Count()?, 2);
            page = next;
        }
        animator.set_policy(MotionPolicy::Reduced);
        let next = compositor.CreateContainerVisual()?;
        assert!(
            transition_pages(
                &animator,
                &parent,
                &page,
                &next,
                PageDirection::Forward,
                slide.as_ref(),
                now
            )?
            .is_none()
        );
        assert_eq!(parent.Children()?.Count()?, 1);
        assert_eq!(next.Offset()?, Vector3::default());
        Ok(())
    }
}
