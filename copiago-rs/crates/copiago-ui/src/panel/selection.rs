//! Selection belongs to a single retained text visual. Replacing the row
//! (including folding or paging) invalidates both its range and highlight.
use std::time::Instant;

use windows::{
    UI::{Color, Composition::ContainerVisual},
    Win32::Graphics::DirectWrite::{DWRITE_HIT_TEST_METRICS, IDWriteTextLayout},
    core::Result,
};
use windows_numerics::Vector2;

use super::{HistoryAction, HistoryRowId, PanelView, Rect, xy};
use crate::composition::TextSurface;

#[cfg(test)]
mod tests;

pub(super) struct TextBody {
    pub(super) bounds: Rect,
    layout: IDWriteTextLayout,
    scale: f32,
    highlight: ContainerVisual,
    accent: Color,
    // Anchor and moving endpoint in DirectWrite UTF-16 units.
    selection: Option<(u32, u32)>,
}

impl TextBody {
    pub(super) fn new(
        content: &ContainerVisual,
        surface: &TextSurface,
        scale: f32,
        accent: Color,
    ) -> Result<Self> {
        let origin = surface.visual.Offset()?;
        let compositor = content.Compositor()?;
        let highlight = compositor.CreateContainerVisual()?;
        highlight.SetSize(surface.size)?;
        highlight.SetOffset(origin)?;
        highlight.SetClip(&compositor.CreateInsetClip()?)?;
        content.Children()?.InsertAtBottom(&highlight)?;
        Ok(Self {
            bounds: Rect::new(origin.X, origin.Y, surface.size.X, surface.size.Y),
            layout: surface.layout.clone(),
            scale,
            highlight,
            accent,
            selection: None,
        })
    }

    fn position(&self, point: Vector2) -> Result<u32> {
        let x = (point.X - self.bounds.x) * self.scale - 1.0;
        let y = (point.Y - self.bounds.y) * self.scale - 1.0;
        // Above/below the paragraph, snap to its first/last visible edge.
        let height = (self.bounds.height * self.scale - 2.0).max(1.0);
        let (x, y) = if point.Y < self.bounds.y {
            (0.0, 0.0)
        } else if point.Y >= self.bounds.bottom() {
            (self.bounds.width * self.scale, height - 1.0)
        } else {
            (x, y.clamp(0.0, height - 1.0))
        };
        let mut hit = DWRITE_HIT_TEST_METRICS::default();
        let mut trailing = Default::default();
        let mut inside = Default::default();
        // SAFETY: All three outputs are live and writable throughout the call.
        unsafe {
            self.layout
                .HitTestPoint(x, y, &mut trailing, &mut inside, &mut hit)?
        };
        // A trimmed run represents the ellipsis and all the hidden characters.
        Ok(if trailing.as_bool() && !hit.isTrimmed.as_bool() {
            hit.textPosition + hit.length
        } else {
            hit.textPosition
        })
    }

    fn extend(&mut self, point: Vector2) -> Result<()> {
        let Some((anchor, last)) = self.selection else {
            return Ok(());
        };
        let end = self.position(point)?;
        if last == end {
            return Ok(());
        }
        self.selection = Some((anchor, end));
        let children = self.highlight.Children()?;
        children.RemoveAll()?;
        if end == anchor {
            return Ok(());
        }

        let length = anchor.abs_diff(end);
        // Even when every character has a different direction, each run
        // contains at least one UTF-16 unit. Pages are bounded to 320 chars.
        let mut runs = vec![DWRITE_HIT_TEST_METRICS::default(); length as usize];
        let mut count = 0;
        // SAFETY: DirectWrite gets a bounded output slice and a live count.
        unsafe {
            self.layout.HitTestTextRange(
                anchor.min(end),
                length,
                1.0,
                1.0,
                Some(&mut runs),
                &mut count,
            )?;
        }
        let compositor = self.highlight.Compositor()?;
        let brush = compositor.CreateColorBrushWithColor(Color {
            A: 90,
            ..self.accent
        })?;
        for run in &runs[..count as usize] {
            if run.isTrimmed.as_bool() {
                continue;
            }
            let stripe = compositor.CreateSpriteVisual()?;
            stripe.SetBrush(&brush)?;
            stripe.SetOffset(xy(run.left / self.scale, run.top / self.scale))?;
            stripe.SetSize(Vector2::new(
                run.width.max(2.0) / self.scale,
                run.height / self.scale,
            ))?;
            children.InsertAtTop(&stripe)?;
        }
        Ok(())
    }
}

impl PanelView {
    pub fn clear_text_selection(&mut self) -> Result<()> {
        for slot in &mut self.slots {
            if let Some(text) = &mut slot.item.text
                && text.selection.take().is_some()
            {
                text.highlight.Children()?.RemoveAll()?;
            }
        }
        Ok(())
    }

    /// Called only for a row hit, after buttons and footer links had priority.
    pub fn begin_text_selection(
        &mut self,
        row: HistoryRowId,
        point: Vector2,
        now: Instant,
    ) -> Result<bool> {
        let Some(point) = self.content_point(point, now) else {
            return Ok(false);
        };
        let Some(slot) = self
            .slots
            .iter_mut()
            .find(|slot| slot.item.row == Some(row))
        else {
            return Ok(false);
        };
        let local = Vector2::new(point.X, point.Y - slot.bounds_at(now).y);
        let Some(text) = slot
            .item
            .text
            .as_mut()
            .filter(|text| text.bounds.contains(local))
        else {
            return Ok(false);
        };
        let anchor = text.position(local)?;
        text.selection = Some((anchor, anchor));
        Ok(true)
    }

    /// The captured pointer can move outside the viewport. Keep using the
    /// starting row, sampled at the current animated scroll/reflow position.
    pub fn extend_text_selection(&mut self, point: Vector2, now: Instant) -> Result<()> {
        let viewport = self.layout.viewport();
        let y = point.Y.clamp(viewport.y, viewport.bottom() - 0.01) - viewport.y
            + self.scroll.offset_at(now);
        for slot in &mut self.slots {
            let top = slot.bounds_at(now).y;
            if let Some(text) = &mut slot.item.text
                && text.selection.is_some()
            {
                return text.extend(Vector2::new(point.X - viewport.x, y - top));
            }
        }
        Ok(())
    }

    /// Ctrl+C prefers a highlighted range, even if another row has keyboard focus.
    pub fn copy_action(&self) -> Option<HistoryAction> {
        self.selection_copy()
            .or_else(|| self.selected.map(HistoryAction::Copy))
    }

    fn selection_copy(&self) -> Option<HistoryAction> {
        self.slots.iter().find_map(|slot| {
            let (anchor, end) = slot.item.text.as_ref()?.selection?;
            (anchor != end).then_some(HistoryAction::CopySelection {
                row: slot.item.row?,
                start: anchor.min(end),
                end: anchor.max(end),
            })
        })
    }
}
