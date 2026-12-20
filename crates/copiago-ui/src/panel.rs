//! The tray panel: a header with the connection and filter, an optional
//! blocking banner, the conversation stream, and the composer.
//!
//! The stream is retained. Each refresh diffs the model by key
//! ([`crate::stream::reconcile`]): kept items glide to their new place,
//! new items fade in, removed items fade out where they were, and only an
//! item whose revision changed is repainted. Nothing rebuilds the page.

mod card;
mod chrome;
mod items;
pub mod preview;
mod selection;
#[cfg(test)]
mod tests;
mod widgets;

use std::time::Instant;

use chrono::Local;
use copiago_core::{history::Source, i18n::Language};
use windows::{UI::Composition::ContainerVisual, core::Result};
use windows_numerics::Vector2;

use crate::{
    animation::{Animator, MotionPolicy, Tween},
    components::{
        Interaction, OffsetTransition, Rect, ScrollLayout, ScrollView, Toast, Tooltip, holder, xy,
    },
    composition::{MAX_THUMBNAIL_SIDE, PopupBounds, PopupScene, TextMeasurer},
    history::{FileTarget, HistoryAction, HistoryPage, HistoryRowId, HistoryTarget},
    stream::{self, Change, Key, reconcile},
};
use chrome::Chrome;
use items::{Context, ItemVisual};

pub const WIDTH: f32 = 480.0;
const PAD: f32 = 16.0;
const INNER: f32 = WIDTH - 2.0 * PAD;
const HEADER: f32 = 56.0;
const BANNER: f32 = 48.0;
const COMPOSER: f32 = 60.0;
/// The panel uses this height when the work area allows it.
pub(crate) const PREFERRED_HEIGHT: f32 = 700.0;
const GAP: f32 = 10.0;
const EDGE: f32 = 12.0;
const MAX_VISIBLE_THUMBNAILS: usize = 6;

/// The popup's height for a work area, shared by the panel and the settings
/// page so that moving between them never resizes the popup.
pub(crate) fn popup_height(available_height: f32) -> f32 {
    available_height.floor().clamp(1.0, PREFERRED_HEIGHT)
}

/// Item moves share one duration, so the stream reflows as one piece.
const MOVE: Tween = ScrollView::SETTLE;
const ENTER: Tween = Tween::new(170);
const ACTIONS_IN: Tween = Tween::new(120);
const ACTIONS_OUT: Tween = Tween::new(180);

/// Geometry decided before showing the popup, so the host can size it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelLayout {
    height: f32,
    banner: bool,
}

impl PanelLayout {
    pub fn new(page: &HistoryPage, available_height: f32) -> Self {
        Self {
            height: popup_height(available_height),
            banner: page.banner(Instant::now()).is_some(),
        }
    }

    pub fn bounds(&self) -> PopupBounds {
        PopupBounds::new(WIDTH, self.height, 24.0)
    }

    /// The stream's viewport. The banner pushes it down while it is shown.
    pub fn viewport(&self) -> Rect {
        let top = HEADER + if self.banner { BANNER } else { 0.0 };
        Rect::new(0.0, top, WIDTH, (self.height - top - COMPOSER).max(1.0))
    }
}

/// What the host should decode for one visible image item.
pub struct ThumbnailRequest<'a> {
    pub id: HistoryRowId,
    /// The stored 88 × 56 PNG, when valid. No full-resolution read is needed.
    pub preview: Option<&'a [u8]>,
    /// Pixel size of the image slot. Decode to fit inside it, keeping the aspect ratio.
    pub width: u32,
    pub height: u32,
}

/// Decoder result for a history image. Pixels are tightly packed top-down
/// straight-alpha BGRA, at most `MAX_THUMBNAIL_SIDE` on each edge.
pub struct ThumbnailPixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// One focusable control, including offscreen ones (`bounds` is then `None`).
pub struct PanelControl {
    pub target: HistoryTarget,
    pub label: String,
    pub bounds: Option<Rect>,
    pub enabled: bool,
    /// The row a row action belongs to, for accessibility parents.
    pub row: Option<HistoryRowId>,
}

struct Slot {
    key: Key,
    revision: u64,
    /// Top and bottom in content coordinates, sampled together during reflow.
    edges: OffsetTransition,
    item: ItemVisual,
}

impl Slot {
    fn y(&self) -> f32 {
        self.edges.target().X
    }

    fn bounds_at(&self, now: Instant) -> Rect {
        let edges = self.edges.at(now);
        Rect::new(0.0, edges.X, WIDTH, edges.Y - edges.X)
    }
}

pub struct PanelView {
    root: ContainerVisual,
    animator: Animator,
    measure: TextMeasurer,
    chrome: Chrome,
    scroll: ScrollView,
    tooltip: Tooltip,
    feedback: Toast,
    stream: Vec<stream::Item>,
    slots: Vec<Slot>,
    closing: Vec<ContainerVisual>,
    /// A disabled source, or None for an empty combination of filters.
    empty: Vec<(Option<Source>, ItemVisual)>,
    language: Language,
    layout: PanelLayout,
    hovered: Option<HistoryTarget>,
    focused_action: Option<HistoryRowId>,
    selected: Option<HistoryRowId>,
    /// Where an oversized running batch opens. Manual scrolling opts out.
    batch_offset: Option<f32>,
    following: bool,
}

/// Feedback belongs to the current layer. It must not reflow history or
/// discard the active text selection when the user copies an excerpt.
fn feedback(scene: &PopupScene, root: &ContainerVisual) -> Result<Toast> {
    let size = root.Size()?;
    let toast = Toast::new(
        scene,
        Vector2::new(size.X / 2.0, (size.Y - Toast::HEIGHT - PAD).max(0.0)),
        (size.X - 2.0 * PAD).clamp(64.0, 460.0),
        scene.theme(),
    )?;
    root.Children()?.InsertAtTop(toast.visual())?;
    Ok(toast)
}

impl PanelView {
    /// Build without attaching, for a page transition. The stream starts at the newest item.
    pub fn new(
        scene: &PopupScene,
        page: &HistoryPage,
        layout: &PanelLayout,
        policy: MotionPolicy,
        now: Instant,
    ) -> Result<Self> {
        let root = holder(scene, Rect::new(0.0, 0.0, WIDTH, layout.height))?;
        let animator = Animator::new(scene.compositor(), policy)?;
        let measure = TextMeasurer::new()?;
        let scroll = ScrollView::new(
            scene,
            ScrollLayout::new(layout.viewport(), 1.0)?,
            scene.theme(),
        )?;
        root.Children()?.InsertAtTop(scroll.visual())?;
        let chrome = Chrome::new(scene, &animator, &measure, &root, page, layout, now)?;
        let tooltips: Vec<String> = items::TOOLTIPS
            .iter()
            .map(|source| copiago_core::i18n::tr!(page.language(), source).into_owned())
            .collect();
        let labels: Vec<&str> = tooltips.iter().map(String::as_str).collect();
        let tooltip = Tooltip::new(
            scene,
            Rect::new(0.0, 0.0, WIDTH, layout.height),
            &labels,
            scene.theme(),
        )?;
        root.Children()?.InsertAtTop(tooltip.visual())?;
        let mut view = Self {
            feedback: feedback(scene, &root)?,
            root,
            animator,
            measure,
            chrome,
            scroll,
            tooltip,
            stream: Vec::new(),
            slots: Vec::new(),
            closing: Vec::new(),
            empty: Vec::new(),
            language: page.language(),
            layout: *layout,
            hovered: None,
            focused_action: None,
            selected: None,
            batch_offset: None,
            following: false,
        };
        view.apply(scene, page, now, false)?;
        view.restore_scroll(f32::MAX, now)?;
        Ok(view)
    }

    pub fn visual(&self) -> &ContainerVisual {
        &self.root
    }

    pub fn show_feedback(&mut self, scene: &PopupScene, text: &str) -> Result<()> {
        self.feedback.show(scene, &self.animator, text, None)
    }

    pub fn set_motion_policy(&mut self, policy: MotionPolicy) {
        self.animator.set_policy(policy);
    }

    /// Whether `refresh` can apply `layout` in place. Only a height change
    /// of the popup itself needs a new view.
    pub fn can_refresh(&self, layout: &PanelLayout) -> bool {
        layout.height == self.layout.height
    }

    pub fn refresh(
        &mut self,
        scene: &PopupScene,
        page: &HistoryPage,
        layout: &PanelLayout,
        now: Instant,
    ) -> Result<()> {
        if page.language() != self.language {
            // Every label changes; rebuild the content in place.
            self.language = page.language();
            for slot in self.slots.drain(..) {
                self.scroll.content().Children()?.Remove(&slot.item.root)?;
            }
            for (_, item) in self.empty.drain(..) {
                self.scroll.content().Children()?.Remove(&item.root)?;
            }
            self.stream.clear();
            let chrome = Chrome::new(
                scene,
                &self.animator,
                &self.measure,
                &self.root,
                page,
                layout,
                now,
            )?;
            self.root.Children()?.Remove(self.chrome.visual())?;
            self.chrome = chrome;
            // Keep tooltips above the new header.
            self.root.Children()?.Remove(self.tooltip.visual())?;
            self.root.Children()?.InsertAtTop(self.tooltip.visual())?;
        }
        self.chrome
            .update(scene, &self.animator, &self.measure, page, layout, now)?;
        if layout.viewport() != self.layout.viewport() {
            let pinned = self.pinned();
            self.scroll
                .set_viewport(&self.animator, layout.viewport(), MOVE, now)?;
            self.layout = *layout;
            self.apply(scene, page, now, true)?;
            if pinned {
                self.scroll_to_latest(now)?;
            }
            return Ok(());
        }
        self.layout = *layout;
        self.apply(scene, page, now, true)
    }

    fn pinned(&self) -> bool {
        if self.batch_offset.is_some() {
            return self.following;
        }
        let layout = self.scroll.layout();
        layout.limit() - self.scroll.target_offset() < 48.0
    }

    fn scroll_to_latest(&mut self, now: Instant) -> Result<()> {
        self.following = self.batch_offset.is_some();
        let target = self.batch_offset.unwrap_or(self.scroll.layout().limit());
        self.scroll.scroll_to(&self.animator, target, now)
    }

    fn context<'a>(&'a self, scene: &'a PopupScene, page: &'a HistoryPage) -> Context<'a> {
        Context {
            scene,
            animator: &self.animator,
            measure: &self.measure,
            page,
            language: self.language,
            today: Local::now().date_naive(),
        }
    }

    /// Reconciles the retained items with the page's current stream.
    fn apply(
        &mut self,
        scene: &PopupScene,
        page: &HistoryPage,
        now: Instant,
        animate: bool,
    ) -> Result<()> {
        let pinned = self.pinned() || self.slots.is_empty();
        let next = page.stream();
        let changes = reconcile(&self.stream, &next);
        let content = self.scroll.content().clone();
        let structural = changes
            .iter()
            .any(|change| !matches!(change, Change::Keep { .. }));
        if structural || !self.animator.policy().allows_motion() {
            for layer in self.closing.drain(..) {
                if layer.Parent().is_ok() {
                    content.Children()?.Remove(&layer)?;
                }
            }
        }
        let mut removing = Vec::new();
        let mut old: Vec<Option<Slot>> = std::mem::take(&mut self.slots)
            .into_iter()
            .map(Some)
            .collect();
        let index_of = |old: &[Option<Slot>], key: Key| {
            old.iter()
                .position(|slot| slot.as_ref().is_some_and(|slot| slot.key == key))
        };
        let mut slots: Vec<Slot> = Vec::with_capacity(next.len());
        let mut inserted = Vec::new();
        for change in &changes {
            match *change {
                Change::Remove { key, .. } => {
                    if let Some(index) = index_of(&old, key)
                        && let Some(slot) = old[index].take()
                    {
                        removing.push((index, slot));
                    }
                }
                Change::Keep { key, to, repaint } => {
                    let Some(mut slot) = index_of(&old, key).and_then(|index| old[index].take())
                    else {
                        continue;
                    };
                    if repaint {
                        slot.revision = next[to].revision;
                        let ctx = self.context(scene, page);
                        let updated = match key {
                            Key::Batch(id) => match page.card(id) {
                                Some(card) => items::update_card(&ctx, &mut slot.item, card)?,
                                None => false,
                            },
                            _ => false,
                        };
                        if !updated && let Some(mut item) = items::build(&ctx, &next[to])? {
                            let current = slot.bounds_at(now);
                            item.root.SetOffset(xy(0.0, current.y))?;
                            slot.edges = OffsetTransition::stationary(
                                Vector2::new(current.y, current.bottom()),
                                now,
                            );
                            if animate
                                && items::resize_bubble(
                                    &self.animator,
                                    &content,
                                    &slot.item,
                                    &mut item,
                                    current.height,
                                )?
                            {
                                // Expanded or collapsed: the bubble resized in place.
                            } else {
                                // Only the new row follows the layout. Leaving the old text
                                // behind at its former position can cover moving neighbors.
                                content
                                    .Children()?
                                    .InsertAbove(&item.root, &slot.item.root)?;
                                content.Children()?.Remove(&slot.item.root)?;
                            }
                            slot.item = item;
                        }
                    }
                    if key_is_offer(key) {
                        let ctx = self.context(scene, page);
                        items::update_offer(&ctx, &mut slot.item)?;
                    }
                    slots.push(slot);
                }
                Change::Insert { key, at } => {
                    let ctx = self.context(scene, page);
                    if let Some(item) = items::build(&ctx, &next[at])? {
                        content.Children()?.InsertAtTop(&item.root)?;
                        inserted.push(slots.len());
                        slots.push(Slot {
                            key,
                            revision: next[at].revision,
                            edges: OffsetTransition::stationary(Vector2::default(), now),
                            item,
                        });
                    }
                }
            }
        }
        for (index, slot) in old.into_iter().enumerate() {
            if let Some(slot) = slot {
                removing.push((index, slot));
            }
        }

        let no_matches = page.content_filter().is_some()
            && !slots
                .iter()
                .any(|slot| matches!(slot.key, Key::Entry { .. } | Key::Offer(_) | Key::Batch(_)));
        let was_empty = !self.empty.is_empty();
        self.update_empty(scene, page, no_matches)?;
        let empty_height: f32 = self.empty.iter().map(|(_, item)| item.height + GAP).sum();

        // Lay out, bottom-aligned like a conversation.
        let total: f32 = slots.iter().map(|slot| slot.item.height).sum::<f32>()
            + GAP * slots.len().saturating_sub(1) as f32;
        let viewport = self.layout.viewport().height;
        let mut y = EDGE + empty_height;
        let used = y + total + EDGE;
        if used < viewport {
            y += viewport - used;
        }
        let mut top = EDGE;
        for (_, item) in &self.empty {
            item.root.SetOffset(xy(0., top))?;
            top += item.height + GAP;
        }
        let moving = animate && self.animator.policy().allows_motion();
        let shared = slots.len() > inserted.len() && !was_empty && self.empty.is_empty();
        let start = y;
        let mut destinations = Vec::with_capacity(slots.len());
        for slot in &slots {
            destinations.push(Vector2::new(y, y + slot.item.height));
            y += slot.item.height + GAP;
        }
        // The stream is ordered. Open new rows from the next retained top,
        // and close removed rows towards the previous retained bottom.
        let mut boundary = slots
            .iter()
            .rev()
            .find(|slot| slot.edges.target().Y > 0.)
            .map_or(start, |slot| slot.edges.at(now).Y);
        let mut moving_rows = false;
        for (index, slot) in slots.iter_mut().enumerate().rev() {
            let fresh = inserted.contains(&index);
            let to = destinations[index];
            let from = if fresh {
                if moving {
                    slot.item.root.SetOpacity(0.)?;
                    self.animator.opacity(&slot.item.root, 1., ENTER)?;
                }
                if shared {
                    Vector2::new(boundary, boundary)
                } else {
                    to
                }
            } else {
                let current = slot.edges.at(now);
                boundary = current.X;
                current
            };
            if fresh
                || slot.edges.target() != to
                || (structural && from != to)
                || (!moving && from != to)
            {
                let from = if moving && shared { from } else { to };
                if from != to {
                    moving_rows = true;
                }
                slot.edges = OffsetTransition::place_row(
                    &slot.item.root,
                    &self.animator,
                    WIDTH,
                    from,
                    to,
                    now,
                )?;
            }
        }
        for (index, slot) in removing {
            if moving && shared && moving_rows {
                let layer = slot.item.root;
                let endpoint = self.stream[..index]
                    .iter()
                    .rev()
                    .find_map(|item| {
                        slots
                            .iter()
                            .find(|slot| slot.key == item.key)
                            .map(|s| s.edges.target().Y)
                    })
                    .unwrap_or(start);
                self.animator.detach_after(&content, &layer, || {
                    OffsetTransition::place_row(
                        &layer,
                        &self.animator,
                        WIDTH,
                        slot.edges.at(now),
                        Vector2::new(endpoint, endpoint),
                        now,
                    )?;
                    Ok(())
                })?;
                self.closing.push(layer);
            } else {
                content.Children()?.Remove(&slot.item.root)?;
            }
        }
        let content_height = (y - GAP + EDGE).max(viewport);
        self.batch_offset = page.active_batch().and_then(|card| {
            let slot = slots.iter().find(|s| s.key == Key::Batch(card.id))?;
            let shape = slot.item.card.as_ref()?.shape;
            (shape.height() > viewport).then(|| {
                slot.y()
                    + shape.follow_offset(
                        card.current()
                            .unwrap_or_else(|| card.rows.len().saturating_sub(1)),
                        viewport,
                    )
            })
        });
        self.slots = slots;
        self.stream = next;
        if animate {
            let target = if pinned || self.following {
                self.following = self.batch_offset.is_some();
                self.batch_offset.unwrap_or(f32::MAX)
            } else {
                self.scroll.target_offset()
            };
            self.scroll
                .reflow(&self.animator, content_height, target, now)?;
        } else {
            self.scroll.set_content_height(content_height, now)?;
        }
        // Keep hover actions on the row under the pointer after a reflow.
        self.selected = page.selected();
        for slot in &self.slots {
            if let Some(bubble) = &slot.item.bubble {
                bubble
                    .selection
                    .visual
                    .SetOpacity(if slot.item.row == self.selected {
                        1.0
                    } else {
                        0.0
                    })?;
            }
        }
        self.focused_action = self
            .focused_action
            .filter(|id| self.slots.iter().any(|slot| slot.item.row == Some(*id)));
        self.show_actions(page.hovered().or(self.selected))?;
        Ok(())
    }

    fn update_empty(
        &mut self,
        scene: &PopupScene,
        page: &HistoryPage,
        no_matches: bool,
    ) -> Result<()> {
        let mut wanted: Vec<_> = [Source::Phone, Source::Pc]
            .into_iter()
            .filter(|&source| {
                page.filter().admits(Some(source.into()))
                    && !page.enabled(source)
                    && page.is_empty(source)
            })
            .map(Some)
            .collect();
        if no_matches && wanted.is_empty() {
            wanted.push(None);
        }
        let content = self.scroll.content().clone();
        let mut kept = Vec::new();
        for (source, item) in std::mem::take(&mut self.empty) {
            if wanted.contains(&source) {
                kept.push((source, item));
            } else {
                content.Children()?.Remove(&item.root)?;
            }
        }
        for source in wanted {
            if kept.iter().all(|(s, _)| *s != source) {
                let ctx = self.context(scene, page);
                let item = match source {
                    Some(source) => items::disabled_source(&ctx, source)?,
                    None => items::no_matches(&ctx)?,
                };
                content.Children()?.InsertAtTop(&item.root)?;
                kept.push((source, item));
            }
        }
        kept.sort_by_key(|(source, _)| *source == Some(Source::Pc));
        self.empty = kept;
        Ok(())
    }

    fn show_actions(&mut self, row: Option<HistoryRowId>) -> Result<()> {
        for slot in self.slots.iter_mut() {
            let shown = slot
                .item
                .row
                .is_some_and(|id| Some(id) == row || Some(id) == self.focused_action);
            if let Some(layer) = &slot.item.actions
                && shown != slot.item.actions_shown
            {
                slot.item.actions_shown = shown;
                self.animator.opacity(
                    layer,
                    if shown { 1.0 } else { 0.0 },
                    if shown { ACTIONS_IN } else { ACTIONS_OUT },
                )?;
            }
        }
        Ok(())
    }

    /// Converts a panel point to a point inside the scroll content.
    fn content_point(&self, point: Vector2, now: Instant) -> Option<Vector2> {
        self.scroll.content_point(point, now)
    }

    pub fn hit(&self, point: Vector2, now: Instant) -> Option<HistoryTarget> {
        if let Some(target) = self.chrome.hit(point) {
            return Some(target);
        }
        let point = self.content_point(point, now)?;
        for (_, item) in &self.empty {
            if let Some(target) = item_hit(item, point, item_y(item), item.height, true) {
                return Some(target);
            }
        }
        for slot in &self.slots {
            let bounds = slot.bounds_at(now);
            if point.Y < bounds.y || point.Y >= bounds.bottom() + GAP {
                continue;
            }
            return item_hit(
                &slot.item,
                point,
                bounds.y,
                bounds.height,
                slot.item.actions_shown,
            )
            .or(slot.item.row.map(HistoryTarget::Row));
        }
        None
    }

    pub fn set_interaction(
        &mut self,
        hovered: Option<HistoryTarget>,
        pressed: Option<HistoryTarget>,
        now: Instant,
    ) -> Result<()> {
        let previous_hover = self.hovered;
        self.hovered = hovered;
        if pressed.is_some() {
            self.focused_action = None;
        }
        self.chrome
            .set_interaction(&self.animator, hovered, pressed)?;
        let row = hovered.and_then(row_of);
        self.show_actions(row.or(self.selected))?;
        let mut tooltip = self.chrome.tooltip(hovered);
        let offset = self.scroll.offset_at(now);
        let viewport = self.layout.viewport();
        for slot in &mut self.slots {
            let y = slot.bounds_at(now).y;
            for link in &slot.item.links {
                if previous_hover == Some(link.target) || hovered == Some(link.target) {
                    link.underline.SetIsVisible(hovered == Some(link.target))?;
                }
            }
            for button in &mut slot.item.buttons {
                let interaction = interaction(button.target, hovered, pressed);
                button.button.set_interaction(&self.animator, interaction)?;
                if interaction != Interaction::Idle
                    && let Some(key) = button.tooltip
                {
                    let bounds = button
                        .button
                        .bounds()
                        .translated(Vector2::new(0.0, y - offset + viewport.y));
                    tooltip = Some((key, bounds));
                }
            }
            if let Some(card) = &mut slot.item.card {
                card.set_interaction(&self.animator, hovered, pressed)?;
            }
        }
        for (_, item) in &mut self.empty {
            for button in &mut item.buttons {
                button.button.set_interaction(
                    &self.animator,
                    interaction(button.target, hovered, pressed),
                )?;
            }
        }
        self.tooltip.set(&self.animator, tooltip)
    }

    pub fn scroll_wheel(&mut self, delta: i16, now: Instant) -> Result<()> {
        if self.chrome.overlay_open() {
            return Ok(());
        }
        self.following = false;
        self.scroll.scroll_wheel(&self.animator, delta, now)
    }

    pub fn scroll_offset(&self) -> f32 {
        self.scroll.target_offset()
    }

    /// Stop a wheel animation at the offset used to hit-test the image.
    pub fn pause_scroll(&mut self, now: Instant) -> Result<()> {
        self.scroll.jump_to(self.scroll.offset_at(now), now)
    }

    /// Theme swaps replace retained visuals but keep keyboard actions and batch following.
    pub fn restore_after_theme_change(&mut self, previous: &Self, now: Instant) -> Result<()> {
        self.focused_action = previous.focused_action;
        self.following = previous.following;
        self.restore_scroll(previous.scroll_offset(), now)?;
        self.show_actions(self.selected)
    }

    /// Restores a saved offset. Pass `f32::MAX` to show the newest item.
    pub fn restore_scroll(&mut self, offset: f32, now: Instant) -> Result<()> {
        if offset == f32::MAX {
            self.following = self.batch_offset.is_some();
            return self
                .scroll
                .jump_to(self.batch_offset.unwrap_or(offset), now);
        }
        self.scroll.jump_to(offset, now)
    }

    /// Every focusable control in reading order: header, stream, composer.
    pub fn controls(&self, now: Instant) -> Vec<PanelControl> {
        let layout = self.scroll.layout();
        let offset = self.scroll.offset_at(now);
        // ScrollLayout applies the viewport origin when placing content.
        let visible = |rect: Rect| layout.visible_bounds(rect, offset);
        let mut controls = Vec::new();
        let mut chrome = self.chrome.controls();
        if self.chrome.overlay_open() {
            return chrome
                .into_iter()
                .map(|(target, label, bounds, enabled)| PanelControl {
                    target,
                    label,
                    bounds: Some(bounds),
                    enabled,
                    row: None,
                })
                .collect();
        }
        let composer = chrome.pop();
        for (target, label, bounds, enabled) in chrome {
            controls.push(PanelControl {
                target,
                label,
                bounds: Some(bounds),
                enabled,
                row: None,
            });
        }
        let items = self
            .empty
            .iter()
            .map(|(_, item)| (Rect::new(0.0, item_y(item), WIDTH, item.height), item))
            .chain(
                self.slots
                    .iter()
                    .map(|slot| (slot.bounds_at(now), &slot.item)),
            );
        for (bounds, item) in items {
            let y = bounds.y;
            if let Some(row) = item.row {
                controls.push(PanelControl {
                    target: HistoryTarget::Row(row),
                    label: item.name.clone(),
                    bounds: visible(bounds),
                    enabled: true,
                    row: None,
                });
                if let Some(image) = &item.image {
                    controls.push(PanelControl {
                        target: HistoryTarget::Preview(row),
                        label: copiago_core::tr!(self.language, "图片预览").into_owned(),
                        bounds: visible(image.tile.translated(Vector2::new(0.0, y))),
                        enabled: true,
                        row: Some(row),
                    });
                }
            }
            for link in &item.links {
                controls.push(PanelControl {
                    target: link.target,
                    label: link.label.clone(),
                    bounds: visible(
                        link.bounds(bounds.height - item.height)
                            .translated(Vector2::new(0.0, y)),
                    ),
                    enabled: true,
                    row: item.row,
                });
            }
            for button in &item.buttons {
                controls.push(PanelControl {
                    target: button.target,
                    label: button.label.clone(),
                    bounds: visible(button.button.bounds().translated(Vector2::new(0.0, y))),
                    enabled: button.button.enabled(),
                    row: item.row.filter(|_| button.hover),
                });
            }
            if let Some(card) = &item.card {
                for (target, label, rect, enabled) in card.controls(self.language) {
                    controls.push(PanelControl {
                        target,
                        label,
                        bounds: visible(rect.translated(Vector2::new(0.0, y))),
                        enabled,
                        row: None,
                    });
                }
            }
        }
        if let Some((target, label, bounds, enabled)) = composer {
            controls.push(PanelControl {
                target,
                label,
                bounds: Some(bounds),
                enabled,
                row: None,
            });
        }
        controls
    }

    pub fn clear_action_focus(&mut self) -> Result<()> {
        self.focused_action = None;
        self.show_actions(self.hovered.and_then(row_of).or(self.selected))
    }

    /// Scrolls a focused control into view and keeps its action layer visible
    /// independently of the pointer during subsequent layout updates.
    pub fn reveal_control(&mut self, target: HistoryTarget, now: Instant) -> Result<()> {
        self.focused_action = match target {
            HistoryTarget::Action(_) => row_of(target),
            _ => None,
        };
        self.show_actions(self.hovered.and_then(row_of).or(self.selected))?;
        // Reveal the actual button, not the entire (possibly 128-row) card.
        let mut items = self
            .empty
            .iter()
            .map(|(_, item)| (item_y(item), item))
            .chain(self.slots.iter().map(|slot| (slot.y(), &slot.item)));
        let found = items.find_map(|(y, item)| {
            let local = if item.row.is_some_and(|id| target == HistoryTarget::Row(id)) {
                Rect::new(0.0, 0.0, WIDTH, item.height)
            } else if item
                .row
                .is_some_and(|id| target == HistoryTarget::Preview(id))
            {
                item.image.as_ref()?.tile
            } else if let Some(button) = item.buttons.iter().find(|b| b.target == target) {
                button.button.bounds()
            } else if let Some(link) = item.links.iter().find(|l| l.target == target) {
                link.rect
            } else {
                item.card
                    .as_ref()?
                    .hits()
                    .into_iter()
                    .find(|(_, t)| *t == target)?
                    .0
            };
            Some(local.translated(Vector2::new(0.0, y)))
        });
        if let Some(rect) = found {
            self.following = false;
            self.scroll.reveal(&self.animator, rect, now)?;
        }
        Ok(())
    }

    /// Loads pictures for visible image items and releases offscreen ones.
    pub fn refresh_thumbnails(
        &mut self,
        scene: &PopupScene,
        page: &HistoryPage,
        now: Instant,
        mut decode: impl FnMut(ThumbnailRequest<'_>) -> Option<ThumbnailPixels>,
    ) -> Result<()> {
        let layout = self.scroll.layout();
        let offset = self.scroll.offset_at(now);
        let viewport = layout.viewport();
        let on_screen = |y: f32, tile: Rect| {
            let top = viewport.y + y + tile.y - offset;
            top + tile.height > viewport.y && top < viewport.bottom()
        };
        let mut loaded = 0;
        for slot in &mut self.slots {
            let y = slot.bounds_at(now).y;
            if let Some(image) = &mut slot.item.image {
                if image.loaded && !on_screen(y, image.tile) {
                    let children = image.holder.Children()?;
                    children.RemoveAll()?;
                    image.loaded = false;
                }
                loaded += usize::from(image.loaded);
            }
        }
        for slot in &mut self.slots {
            if loaded >= MAX_VISIBLE_THUMBNAILS {
                break;
            }
            let (Some(row), y) = (slot.item.row, slot.bounds_at(now).y) else {
                continue;
            };
            let Some(image) = &mut slot.item.image else {
                continue;
            };
            if image.loaded || image.invalid || !on_screen(y, image.tile) {
                continue;
            }
            let pixels =
                |dips: f32| ((dips * scene.scale()).ceil() as u32).clamp(1, MAX_THUMBNAIL_SIDE);
            let preview = page
                .entry(row)
                .map(|entry| entry.preview.as_slice())
                .filter(|preview| items::bounded_png(preview));
            let picture = decode(ThumbnailRequest {
                id: row,
                preview,
                width: pixels(image.tile.width),
                height: pixels(image.tile.height),
            });
            let Some(picture) = picture else {
                image.invalid = true;
                continue;
            };
            let slot_size = image.tile.size();
            let scale =
                (slot_size.X / picture.width as f32).min(slot_size.Y / picture.height as f32);
            let size = Vector2::new(
                (picture.width as f32 * scale)
                    .round()
                    .clamp(1.0, slot_size.X),
                (picture.height as f32 * scale)
                    .round()
                    .clamp(1.0, slot_size.Y),
            );
            let sprite = scene.thumbnail(picture.width, picture.height, &picture.bgra, size)?;
            sprite.SetOffset(xy(
                ((slot_size.X - size.X) / 2.0).round(),
                ((slot_size.Y - size.Y) / 2.0).round(),
            ))?;
            sprite.SetOpacity(0.0)?;
            image.holder.Children()?.InsertAtTop(&sprite)?;
            self.animator.opacity(&sprite, 1.0, Tween::new(160))?;
            image.loaded = true;
            loaded += 1;
        }
        Ok(())
    }
}

fn key_is_offer(key: Key) -> bool {
    matches!(key, Key::Offer(_))
}

fn item_y(item: &ItemVisual) -> f32 {
    item.root
        .Offset()
        .map(|offset| offset.Y)
        .unwrap_or_default()
}

fn interaction(
    target: HistoryTarget,
    hovered: Option<HistoryTarget>,
    pressed: Option<HistoryTarget>,
) -> Interaction {
    if pressed == Some(target) {
        Interaction::Pressed
    } else if hovered == Some(target) {
        Interaction::Hovered
    } else {
        Interaction::Idle
    }
}

/// The history row a target belongs to, for revealing its hover actions.
fn row_of(target: HistoryTarget) -> Option<HistoryRowId> {
    match target {
        HistoryTarget::Row(id)
        | HistoryTarget::Preview(id)
        | HistoryTarget::Expand(id)
        | HistoryTarget::TextPage { row: id, .. } => Some(id),
        HistoryTarget::Action(
            HistoryAction::OpenFile(FileTarget::History { row: id, .. })
            | HistoryAction::Copy(id)
            | HistoryAction::Send(id)
            | HistoryAction::Delete(id)
            | HistoryAction::RevealFile(id),
        ) => Some(id),
        _ => None,
    }
}

/// Finds the button or link under `point`, in content coordinates.
fn item_hit(
    item: &ItemVisual,
    point: Vector2,
    y: f32,
    height: f32,
    actions: bool,
) -> Option<HistoryTarget> {
    let local = Vector2::new(point.X, point.Y - y);
    for button in &item.buttons {
        if (actions || !button.hover) && button.button.hit_test(local) {
            return Some(button.target);
        }
    }
    if let Some(image) = &item.image
        && image.tile.contains(local)
    {
        return item.row.map(HistoryTarget::Preview);
    }
    for link in &item.links {
        if link.hit(local, height - item.height) {
            return Some(link.target);
        }
    }
    if let Some(card) = &item.card {
        for (rect, target) in card.hits() {
            if rect.contains(local) {
                return Some(target);
            }
        }
    }
    None
}
