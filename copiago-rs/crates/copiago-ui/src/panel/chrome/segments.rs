//! A segmented control in the header. The content group can also have no selection.
use super::*;
use crate::page_transition::{INDICATOR_MOTION, slide_indicator};

pub(super) struct Segments {
    pub(super) track: ContainerVisual,
    pub(super) left: f32,
    items: Vec<(HistoryTarget, String, Rect)>,
    hover: RoundedRectangle,
    indicator: ContainerVisual,
    marker: RoundedRectangle,
    selected: Option<HistoryTarget>,
}

impl Segments {
    pub(super) fn new(
        scene: &PopupScene,
        measure: &TextMeasurer,
        root: &ContainerVisual,
        language: Language,
        right: f32,
        choices: [(HistoryTarget, &str); 3],
        selected: Option<HistoryTarget>,
    ) -> Result<Self> {
        let mut items = Vec::with_capacity(choices.len());
        let mut x = 2.0;
        for (target, source) in choices {
            let label = tr!(language, source).into_owned();
            let width = measure.width(&label, Font::Regular, 12.5)?.ceil() + 14.0;
            items.push((
                target,
                label,
                Rect::new(x, 2.0, width, SEGMENT_HEIGHT - 4.0),
            ));
            x += width;
        }
        let width = x + 2.0;
        let left = right - width;
        let track = group(scene, root, Rect::new(left, 14.0, width, SEGMENT_HEIGHT))?;
        shape(
            scene,
            &track,
            Rect::new(0., 0., width, SEGMENT_HEIGHT),
            9.0,
            scene.theme().control,
        )?;
        let initial = items
            .iter()
            .find(|(target, _, _)| Some(*target) == selected)
            .unwrap_or(&items[0])
            .2;
        let hover = shape(scene, &track, initial, 7.0, scene.theme().control_hover)?;
        hover.visual.SetIsVisible(false)?;
        let indicator = group(scene, &track, initial)?;
        indicator.SetIsVisible(selected.is_some())?;
        let marker = shape(
            scene,
            &indicator,
            Rect::new(0., 0., initial.width, initial.height),
            7.0,
            scene.theme().selected,
        )?;
        marker.visual.SetSize(Vector2::new(width, initial.height))?;
        for (_, label, rect) in &mut items {
            let surface = crate::components::text(
                scene,
                label,
                Font::Regular,
                12.5,
                rect.width,
                scene.theme().ink,
            )?;
            surface.visual.SetOffset(xy(
                (rect.x + (rect.width - surface.size.X) / 2.0).round(),
                ((SEGMENT_HEIGHT - surface.size.Y) / 2.0).round(),
            ))?;
            track.Children()?.InsertAtTop(&surface.visual)?;
            *rect = rect.translated(Vector2::new(left, 14.0));
        }
        Ok(Self {
            track,
            left,
            items,
            hover,
            indicator,
            marker,
            selected,
        })
    }

    pub(super) fn label_width(&self, clear: bool) -> f32 {
        // Reserve the dot, pill padding and space for the clear button.
        (self.left - PAD - 8.0 - 40.0 - if clear { 36.0 } else { 0.0 }).max(12.0)
    }

    pub(super) fn select(
        &mut self,
        animator: &Animator,
        selected: Option<HistoryTarget>,
    ) -> Result<()> {
        if selected == self.selected {
            return Ok(());
        }
        let previous = self.selected;
        self.selected = selected;
        self.indicator.SetIsVisible(selected.is_some())?;
        self.hover.visual.SetIsVisible(false)?;
        if let Some((_, _, rect)) = self
            .items
            .iter()
            .find(|(target, _, _)| Some(*target) == selected)
        {
            let x = rect.x - self.left;
            let geometry = &self.marker.geometry;
            self.indicator.SetSize(rect.size())?;
            if previous.is_none() {
                self.indicator
                    .StopAnimation(windows::core::h!("Offset.X"))?;
                geometry.StopAnimation(windows::core::h!("Size"))?;
                self.indicator.SetOffset(xy(x, 2.0))?;
                geometry.SetSize(rect.size())?;
            } else {
                slide_indicator(animator, &self.indicator, x)?;
                animator.animate_v2(
                    &geometry.cast()?,
                    windows::core::h!("Size"),
                    rect.size(),
                    INDICATOR_MOTION,
                    |size| geometry.SetSize(size),
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn hit(&self, point: Vector2) -> Option<HistoryTarget> {
        self.items
            .iter()
            .find(|(_, _, rect)| rect.contains(point))
            .map(|item| item.0)
    }

    pub(super) fn hover(&self, target: Option<HistoryTarget>) -> Result<()> {
        let active = self
            .items
            .iter()
            .find(|(item, _, _)| Some(*item) == target && target != self.selected);
        self.hover.visual.SetIsVisible(active.is_some())?;
        if let Some((_, _, rect)) = active {
            self.hover.visual.SetOffset(xy(rect.x - self.left, 2.0))?;
            self.hover.geometry.SetSize(rect.size())?;
            self.hover.visual.SetSize(rect.size())?;
        }
        Ok(())
    }

    pub(super) fn controls(
        &self,
    ) -> impl Iterator<Item = (HistoryTarget, String, Rect, bool)> + '_ {
        self.items
            .iter()
            .map(|(target, label, rect)| (*target, label.clone(), *rect, true))
    }
}
