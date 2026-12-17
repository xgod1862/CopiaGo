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
mod widgets;

use std::time::Instant;

use chrono::Local;
use copiago_core::{history::Source, i18n::Language};
use windows::{UI::Composition::ContainerVisual, core::Result};
use windows_numerics::Vector2;

use crate::{
    animation::{Animator, MotionPolicy, Tween},
    components::{Interaction, LIGHT_THEME, Rect, ScrollLayout, ScrollView, Tooltip, holder, xy},
    composition::{MAX_THUMBNAIL_SIDE, PopupBounds, PopupScene, TextMeasurer},
    history::{HistoryAction, HistoryPage, HistoryRowId, HistoryTarget},
    stream::{self, Change, Filter, Key, reconcile},
};
use chrome::Chrome;
use items::{Context, ItemVisual};

pub const WIDTH: f32 = 480.0;
const PAD: f32 = 16.0;
const INNER: f32 = WIDTH - 2.0 * PAD;
const HEADER: f32 = 56.0;
const BANNER: f32 = 42.0;
const COMPOSER: f32 = 60.0;
/// The panel uses this height when the work area allows it.
pub(crate) const PREFERRED_HEIGHT: f32 = 700.0;
const MIN_HEIGHT: f32 = 320.0;
const GAP: f32 = 10.0;
const EDGE: f32 = 12.0;
const MAX_VISIBLE_THUMBNAILS: usize = 6;

/// The popup's height for a work area, shared by the panel and the settings
/// page so that moving between them never resizes the popup.
pub(crate) fn popup_height(available_height: f32) -> f32 {
    PREFERRED_HEIGHT
        .min(available_height)
        .max(MIN_HEIGHT)
        .round()
}

/// Item moves share one duration, so the stream reflows as one piece.
const MOVE: Tween = Tween::new(240);
const ENTER: Tween = Tween::delayed(220, 60).enter();
const EXIT: Tween = Tween::new(140).exit();
/// Text and icons replaced inside an item swap with the shared crossfade.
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
        Rect::new(0.0, top, WIDTH, self.height - top - COMPOSER)
    }
}

/// What the host should decode for one visible image item.
pub struct ThumbnailRequest<'a> {
    pub id: HistoryRowId,
    /// The stored 88 × 56 PNG, when valid. Use it if the original cannot be read.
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
    /// Target offset inside the scroll content.
    y: f32,
    item: ItemVisual,
}

pub struct PanelView {
    root: ContainerVisual,
    animator: Animator,
    measure: TextMeasurer,
    chrome: Chrome,
    scroll: ScrollView,
    tooltip: Tooltip,
    stream: Vec<stream::Item>,
    slots: Vec<Slot>,
    /// Empty-state blocks for sources whose history is off.
    empty: Vec<(Source, ItemVisual)>,
    language: Language,
    layout: PanelLayout,
    content_height: f32,
    hovered: Option<HistoryTarget>,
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
            &LIGHT_THEME,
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
            &LIGHT_THEME,
        )?;
        root.Children()?.InsertAtTop(tooltip.visual())?;
        let mut view = Self {
            root,
            animator,
            measure,
            chrome,
            scroll,
            tooltip,
            stream: Vec::new(),
            slots: Vec::new(),
            empty: Vec::new(),
            language: page.language(),
            layout: *layout,
            content_height: 0.0,
            hovered: None,
        };
        view.apply(scene, page, now, false)?;
        let latest = view.scroll.layout().limit();
        view.scroll.jump_to(latest, now)?;
        Ok(view)
    }

    pub fn visual(&self) -> &ContainerVisual {
        &self.root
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
            .update(scene, &self.animator, &self.measure, page, now)?;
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
        let layout = self.scroll.layout();
        layout.limit() - self.scroll.target_offset() < 48.0
    }

    fn scroll_to_latest(&mut self, now: Instant) -> Result<()> {
        let limit = self.scroll.layout().limit();
        self.scroll.scroll_to(&self.animator, limit, now)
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
                        self.retire(&content, slot.item, animate)?;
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
                            item.root.SetOffset(xy(0.0, slot.y))?;
                            if animate
                                && items::resize_bubble(
                                    &self.animator,
                                    &content,
                                    &slot.item,
                                    &mut item,
                                )?
                            {
                                // Expanded or collapsed: the bubble resized in place.
                            } else if animate {
                                // New content fades in over the old, then the old leaves.
                                crate::page_transition::crossfade(
                                    &self.animator,
                                    &content,
                                    &slot.item.root,
                                    &item.root,
                                )?;
                            } else {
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
                            y: 0.0,
                            item,
                        });
                    }
                }
            }
        }
        for slot in old.into_iter().flatten() {
            self.retire(&content, slot.item, animate)?;
        }

        // Empty states for sources that do not record.
        self.update_empty(scene, page, animate)?;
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
            animate_to(&self.animator, &item.root, top, animate)?;
            top += item.height + GAP;
        }
        for (index, slot) in slots.iter_mut().enumerate() {
            let fresh = inserted.contains(&index);
            if fresh {
                slot.item.root.SetOffset(xy(0.0, y + 8.0))?;
                if animate && self.animator.policy().allows_motion() {
                    slot.item.root.SetOpacity(0.0)?;
                    self.animator.opacity(&slot.item.root, 1.0, ENTER)?;
                    self.animator.offset(&slot.item.root, xy(0.0, y), ENTER)?;
                } else {
                    slot.item.root.SetOffset(xy(0.0, y))?;
                }
            } else if slot.y != y {
                animate_to(&self.animator, &slot.item.root, y, animate)?;
            }
            slot.y = y;
            y += slot.item.height + GAP;
        }
        self.content_height = (y - GAP + EDGE).max(viewport);
        self.slots = slots;
        self.stream = next;
        self.scroll.set_content_height(self.content_height, now)?;
        if pinned && animate {
            self.scroll_to_latest(now)?;
        }
        // Keep hover actions on the row under the pointer after a reflow.
        self.show_actions(page.hovered().or(page.selected()))?;
        Ok(())
    }

    fn retire(&self, content: &ContainerVisual, item: ItemVisual, animate: bool) -> Result<()> {
        if animate {
            let visual = item.root.clone();
            self.animator.detach_after(content, &visual, || {
                self.animator.opacity(&visual, 0.0, EXIT)
            })
        } else {
            content.Children()?.Remove(&item.root)
        }
    }

    fn update_empty(
        &mut self,
        scene: &PopupScene,
        page: &HistoryPage,
        animate: bool,
    ) -> Result<()> {
        let wanted: Vec<Source> = [Source::Phone, Source::Pc]
            .into_iter()
            .filter(|&source| {
                let admitted = match page.filter() {
                    Filter::All => true,
                    Filter::Phone => source == Source::Phone,
                    Filter::Pc => source == Source::Pc,
                };
                admitted && !page.enabled(source) && page.is_empty(source)
            })
            .collect();
        let content = self.scroll.content().clone();
        let mut kept = Vec::new();
        for (source, item) in std::mem::take(&mut self.empty) {
            if wanted.contains(&source) {
                kept.push((source, item));
            } else {
                self.retire(&content, item, animate)?;
            }
        }
        for source in wanted {
            if kept.iter().all(|(s, _)| *s != source) {
                let ctx = self.context(scene, page);
                let item = items::disabled_source(&ctx, source)?;
                content.Children()?.InsertAtTop(&item.root)?;
                kept.push((source, item));
            }
        }
        kept.sort_by_key(|(source, _)| *source == Source::Pc);
        self.empty = kept;
        Ok(())
    }

    fn show_actions(&mut self, row: Option<HistoryRowId>) -> Result<()> {
        for slot in self.slots.iter_mut() {
            let shown = row.is_some() && slot.item.row == row;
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
            if let Some(target) = item_hit(item, point, item_y(item), true) {
                return Some(target);
            }
        }
        for slot in &self.slots {
            if point.Y < slot.y || point.Y >= slot.y + slot.item.height + GAP {
                continue;
            }
            return item_hit(&slot.item, point, slot.y, slot.item.actions_shown)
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
        let _ = now;
        self.hovered = hovered;
        self.chrome
            .set_interaction(&self.animator, hovered, pressed)?;
        let row = hovered.and_then(row_of);
        self.show_actions(row)?;
        let mut tooltip = self.chrome.tooltip(hovered);
        let offset = self.scroll.target_offset();
        let viewport = self.layout.viewport();
        for slot in &mut self.slots {
            for button in &mut slot.item.buttons {
                let interaction = interaction(button.target, hovered, pressed);
                button.button.set_interaction(&self.animator, interaction)?;
                if interaction != Interaction::Idle
                    && let Some(key) = button.tooltip
                {
                    let bounds = button
                        .button
                        .bounds()
                        .translated(Vector2::new(0.0, slot.y - offset + viewport.y));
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
        self.scroll.scroll_wheel(&self.animator, delta, now)
    }

    pub fn scroll_offset(&self) -> f32 {
        self.scroll.target_offset()
    }

    /// Restores a saved offset. Pass `f32::MAX` to show the newest item.
    pub fn restore_scroll(&mut self, offset: f32, now: Instant) -> Result<()> {
        self.scroll.jump_to(offset, now)
    }

    /// Every focusable control in reading order: header, stream, composer.
    pub fn controls(&self, now: Instant) -> Vec<PanelControl> {
        let layout = self.scroll.layout();
        let offset = self.scroll.offset_at(now);
        let visible = |rect: Rect| {
            layout.visible_bounds(
                rect.translated(Vector2::new(0.0, layout.viewport().y)),
                offset,
            )
        };
        let mut controls = Vec::new();
        let mut chrome = self.chrome.controls();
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
            .map(|(_, item)| (item_y(item), item))
            .chain(self.slots.iter().map(|slot| (slot.y, &slot.item)));
        for (y, item) in items {
            if let Some(row) = item.row {
                controls.push(PanelControl {
                    target: HistoryTarget::Row(row),
                    label: item.name.clone(),
                    bounds: visible(Rect::new(0.0, y, WIDTH, item.height)),
                    enabled: true,
                    row: None,
                });
            }
            for link in &item.links {
                controls.push(PanelControl {
                    target: link.target,
                    label: link.label.clone(),
                    bounds: visible(link.rect.translated(Vector2::new(0.0, y))),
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

    /// Scrolls a focused control into view.
    pub fn reveal_control(&mut self, target: HistoryTarget, now: Instant) -> Result<()> {
        let row = row_of(target);
        let found = self.slots.iter().find(|slot| {
            (row.is_some() && slot.item.row == row)
                || slot.item.buttons.iter().any(|b| b.target == target)
                || slot.item.links.iter().any(|l| l.target == target)
                || slot
                    .item
                    .card
                    .as_ref()
                    .is_some_and(|card| card.hits().iter().any(|(_, t)| *t == target))
        });
        if let Some(slot) = found {
            let rect = Rect::new(0.0, slot.y, WIDTH, slot.item.height)
                .translated(Vector2::new(0.0, self.layout.viewport().y));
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
            let y = slot.y;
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
            let (Some(row), y) = (slot.item.row, slot.y) else {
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

fn animate_to(animator: &Animator, visual: &ContainerVisual, y: f32, animate: bool) -> Result<()> {
    if animate {
        animator.offset(visual, xy(0.0, y), MOVE)
    } else {
        visual.SetOffset(xy(0.0, y))
    }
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
        HistoryTarget::Row(id) | HistoryTarget::Expand(id) => Some(id),
        HistoryTarget::Action(
            HistoryAction::Copy(id) | HistoryAction::Send(id) | HistoryAction::Delete(id),
        ) => Some(id),
        _ => None,
    }
}

/// Finds the button or link under `point`, in content coordinates.
fn item_hit(item: &ItemVisual, point: Vector2, y: f32, actions: bool) -> Option<HistoryTarget> {
    let local = Vector2::new(point.X, point.Y - y);
    for button in &item.buttons {
        if (actions || !button.hover) && button.button.hit_test(local) {
            return Some(button.target);
        }
    }
    for link in &item.links {
        if link.rect.contains(local) {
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
