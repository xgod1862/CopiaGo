//! The file card. Rows keep their visuals across updates: progress swaps
//! digits in a fixed slot, and a change of state fades only that row's text.

use copiago_core::i18n::{Language, tr};
use windows::{
    UI::{
        Color,
        Composition::{ContainerVisual, ShapeVisual},
    },
    core::{Interface, Result, h},
};
use windows_numerics::Vector2;

use super::widgets::{Align, Bar, FadeLabel, glyph, group, label, pulse, shape};
use crate::{
    animation::{Animator, Tween},
    components::{Button, ButtonStyle, Interaction, Rect, Theme, xy},
    composition::{Font, PopupScene, RoundedRectangle, TextMeasurer, TextStyle},
    history::{FileTarget, HistoryAction, HistoryTarget},
    stream::batch::{Card, CardAction, RowState, Slot},
};

pub(super) const WIDTH: f32 = 372.0;
const PAD: f32 = 14.0;
const HEADER: f32 = 40.0;
const LINE: f32 = 18.0;
const ROW: f32 = 50.0;
const SLOT: f32 = 92.0;
const FILES_BUTTON: f32 = 80.0;
const ICON: f32 = 30.0;

#[test]
fn files_retry_caption_fits_both_languages() -> Result<()> {
    let measure = TextMeasurer::new()?;
    for language in [Language::ZhCn, Language::En] {
        let width = measure.width(&tr!(language, "改发文件"), Font::Regular, 12.5)?;
        // Neutral buttons reserve 8 DIPs on either side for the inset.
        assert!(width <= FILES_BUTTON - 16.0, "{language:?}: {width}");
    }
    Ok(())
}

/// Everything that decides the card's geometry. A change here rebuilds the card.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Shape {
    rows: usize,
    note: u8,
    summary: u8,
    action: Option<CardAction>,
    language: Language,
}

impl Shape {
    pub(super) fn of(card: &Card, language: Language, measure: &TextMeasurer) -> Result<Self> {
        let lines = |message: &copiago_core::i18n::Message| {
            measure
                .lines(
                    &message.render(language),
                    WIDTH - 2.0 * PAD - 3.0,
                    Font::Regular,
                    12.0,
                )
                .map(|lines| lines.len().clamp(1, 6) as u8)
        };
        Ok(Self {
            rows: card.rows.len(),
            note: card.note.as_ref().map(lines).transpose()?.unwrap_or(0),
            summary: card.summary().as_ref().map(lines).transpose()?.unwrap_or(0),
            action: card.action(),
            language,
        })
    }

    fn note_height(self) -> f32 {
        if self.note == 0 {
            0.0
        } else {
            LINE * f32::from(self.note) + 2.0
        }
    }

    /// Keep the header in view as long as the working row fits beneath it.
    pub(super) fn follow_offset(self, index: usize, viewport: f32) -> f32 {
        let bottom = HEADER + self.note_height() + ROW * (index + 1) as f32;
        (bottom + super::EDGE - viewport).max(-super::EDGE)
    }

    pub(super) fn height(self) -> f32 {
        HEADER
            + self.note_height()
            + ROW * self.rows as f32
            + if self.summary > 0 {
                LINE * f32::from(self.summary) + 14.0
            } else {
                8.0
            }
    }
}

#[derive(Clone, PartialEq)]
enum SlotKey {
    Text(String),
    Saved,
    Percent,
    Busy(String),
    Action(String),
}

struct RowVisual {
    open_link: Option<(f32, ShapeVisual)>,
    name: String,
    parent: ContainerVisual,
    top: f32,
    detail: FadeLabel,
    slot: ContainerVisual,
    slot_key: SlotKey,
    percent: Option<FadeLabel>,
    button: Option<Button>,
    files_button: Option<Button>,
    bar: Bar,
    bar_shown: bool,
}

pub(super) struct CardVisual {
    pub(super) shape: Shape,
    card_id: u64,
    task: u64,
    root: ContainerVisual,
    background: RoundedRectangle,
    header: FadeLabel,
    action: Option<Button>,
    note: Option<FadeLabel>,
    /// The divider and summary line, in one holder so they fade together.
    summary: Option<(ContainerVisual, FadeLabel)>,
    /// Where the summary line starts, below the last row.
    rows_bottom: f32,
    rows: Vec<RowVisual>,
}

impl CardVisual {
    /// `x` is the card's left edge inside `parent`.
    pub(super) fn new(
        scene: &PopupScene,
        animator: &Animator,
        measure: &TextMeasurer,
        parent: &ContainerVisual,
        x: f32,
        card: &Card,
        shape: Shape,
    ) -> Result<Self> {
        let language = shape.language;
        let root = group(scene, parent, Rect::new(x, 0.0, WIDTH, shape.height()))?;
        let background = super::widgets::shape(
            scene,
            &root,
            Rect::new(0.0, 0.0, WIDTH, shape.height()),
            14.0,
            scene.theme().tint,
        )?;
        let action = match shape.action {
            Some(action) => Some(action_button(scene, measure, &root, action, language)?),
            None => None,
        };
        let header = FadeLabel::new(
            scene,
            &root,
            Vector2::new(PAD, 12.0),
            Align::Left,
            header_width(action.as_ref()),
            (Font::Semibold, 13.0),
            &card.header().render(language),
            scene.theme().ink,
        )?;
        let mut y = HEADER;
        let note = match &card.note {
            Some(note) => {
                let label = wrapped_note(scene, &root, y - 6.0, &note.render(language))?;
                y += shape.note_height();
                Some(label)
            }
            None => None,
        };
        let mut rows = Vec::with_capacity(card.rows.len());
        for (index, row) in card.rows.iter().enumerate() {
            rows.push(RowVisual::new(
                scene, animator, &root, y, card, index, row, language,
            )?);
            y += ROW;
        }
        let summary = match card.summary() {
            Some(summary) => Some(summary_line(scene, &root, y, &summary.render(language))?),
            None => None,
        };
        Ok(Self {
            shape,
            card_id: card.id,
            task: card.task,
            root,
            background,
            header,
            action,
            note,
            summary,
            rows_bottom: y,
            rows,
        })
    }

    /// Applies a card whose rows stay but whose cancel button or summary line
    /// comes or goes, as when sending ends or a retry starts. Those fade, the
    /// card grows or shrinks, and the rows keep their visuals. Returns false
    /// when the rows or the note changed, which needs a new card.
    pub(super) fn reshape(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        measure: &TextMeasurer,
        card: &Card,
        language: Language,
    ) -> Result<bool> {
        const MOVE: Tween = Tween::new(240);
        const IN: Tween = crate::page_transition::CROSSFADE_IN;
        const OUT: Tween = crate::page_transition::CROSSFADE_OUT;
        let next = Shape::of(card, language, measure)?;
        if (next.rows, next.note, next.language)
            != (self.shape.rows, self.shape.note, self.shape.language)
        {
            return Ok(false);
        }
        if next.action != self.shape.action {
            if let Some(old) = self.action.take() {
                let visual = old.visual().clone();
                animator
                    .detach_after(&self.root, &visual, || animator.opacity(&visual, 0.0, OUT))?;
            }
            if let Some(action) = next.action {
                let button = action_button(scene, measure, &self.root, action, language)?;
                button.visual().SetOpacity(0.0)?;
                animator.opacity(button.visual(), 1.0, IN)?;
                self.action = Some(button);
            }
            self.header
                .set_max_width(scene, header_width(self.action.as_ref()))?;
        }
        if next.summary != self.shape.summary {
            if let Some((holder, _)) = self.summary.take() {
                animator
                    .detach_after(&self.root, &holder, || animator.opacity(&holder, 0.0, OUT))?;
            }
            if let Some(summary) = card.summary() {
                let line = summary_line(
                    scene,
                    &self.root,
                    self.rows_bottom,
                    &summary.render(language),
                )?;
                line.0.SetOpacity(0.0)?;
                animator.opacity(&line.0, 1.0, IN)?;
                self.summary = Some(line);
            }
            let size = Vector2::new(WIDTH, next.height());
            // The shape visual clips its geometry, so it only ever grows.
            let visual = &self.background.visual;
            if visual.Size()?.Y < size.Y {
                visual.SetSize(size)?;
            }
            let geometry = &self.background.geometry;
            animator.animate_v2(&geometry.cast()?, h!("Size"), size, MOVE, |size| {
                geometry.SetSize(size)
            })?;
            self.root.SetSize(size)?;
        }
        self.shape = next;
        self.update(scene, animator, card, language)?;
        Ok(true)
    }

    /// Applies a card with the same shape in place.
    pub(super) fn update(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        card: &Card,
        language: Language,
    ) -> Result<()> {
        self.task = card.task;
        self.header.set(
            scene,
            animator,
            &card.header().render(language),
            scene.theme().ink,
            // The batch index and the pinned progress must change together.
            !card.per_item || card.finished,
        )?;
        if let (Some(label), Some(note)) = (&mut self.note, &card.note) {
            label.set(
                scene,
                animator,
                &note.render(language),
                scene.theme().muted,
                true,
            )?;
        }
        if let (Some((_, label)), Some(summary)) = (&mut self.summary, card.summary()) {
            label.set(
                scene,
                animator,
                &summary.render(language),
                scene.theme().muted,
                true,
            )?;
        }
        for (index, (visual, row)) in self.rows.iter_mut().zip(&card.rows).enumerate() {
            visual.update(scene, animator, card, index, row, language)?;
        }
        Ok(())
    }

    /// Buttons with their targets, in reading order.
    pub(super) fn buttons(&mut self) -> impl Iterator<Item = (HistoryTarget, &mut Button)> {
        let target = self.action_target();
        let card = self.card_id;
        let task = self.task;
        self.action
            .iter_mut()
            .map(move |button| (target, button))
            .chain(self.rows.iter_mut().enumerate().flat_map(move |(i, row)| {
                row.files_button
                    .iter_mut()
                    .map(move |button| {
                        (
                            HistoryTarget::Action(HistoryAction::RetryAsFile(task, i)),
                            button,
                        )
                    })
                    .chain(
                        row.button
                            .iter_mut()
                            .map(move |button| (HistoryTarget::CardRow(card, i), button)),
                    )
            }))
    }

    /// A changed destination affects the title, local link bounds and space
    /// reserved for actions. Rebuild those rows even when height is unchanged.
    pub(super) fn matches_rows(&self, card: &Card) -> bool {
        self.rows.len() == card.rows.len()
            && self.rows.iter().enumerate().all(|(i, visual)| {
                visual.name == card.rows[i].name
                    && visual.files_button.is_some() == card.offers_file_retry(i)
            })
    }

    /// Bounds of a button in the card's parent coordinates.
    pub(super) fn offset(&self) -> Vector2 {
        self.root
            .Offset()
            .map(|offset| Vector2::new(offset.X, offset.Y))
            .unwrap_or_default()
    }

    pub(super) fn set_interaction(
        &mut self,
        animator: &Animator,
        hovered: Option<HistoryTarget>,
        pressed: Option<HistoryTarget>,
    ) -> Result<()> {
        for (target, button) in self.buttons() {
            let interaction = if pressed == Some(target) {
                Interaction::Pressed
            } else if hovered == Some(target) {
                Interaction::Hovered
            } else {
                Interaction::Idle
            };
            button.set_interaction(animator, interaction)?;
        }
        Ok(())
    }
}

fn action_button(
    scene: &PopupScene,
    measure: &TextMeasurer,
    root: &ContainerVisual,
    action: CardAction,
    language: Language,
) -> Result<Button> {
    let caption = action.label().render(language);
    let width = measure.width(&caption, Font::Regular, 12.5)?.ceil() + 24.0;
    let button = Button::text(
        scene,
        Rect::new(WIDTH - PAD - width + 6.0, 8.0, width, 26.0),
        ButtonStyle::Neutral,
        &caption,
        scene.theme(),
    )?;
    root.Children()?.InsertAtTop(button.visual())?;
    Ok(button)
}

/// The header leaves room for the top-right button when there is one.
fn header_width(action: Option<&Button>) -> f32 {
    WIDTH - 2.0 * PAD - action.map_or(0.0, |button| button.bounds().width + 8.0)
}

/// The divider and summary under the rows, starting at `y`.
fn summary_line(
    scene: &PopupScene,
    root: &ContainerVisual,
    y: f32,
    text: &str,
) -> Result<(ContainerVisual, FadeLabel)> {
    let holder = group(scene, root, Rect::new(0.0, 0.0, WIDTH, 1.0))?;
    shape_line(scene, &holder, y + 2.0)?;
    let label = wrapped_note(scene, &holder, y + 8.0, text)?;
    Ok((holder, label))
}

fn wrapped_note(
    scene: &PopupScene,
    parent: &ContainerVisual,
    y: f32,
    text: &str,
) -> Result<FadeLabel> {
    FadeLabel::wrapped(
        scene,
        parent,
        Vector2::new(PAD, y),
        Align::Left,
        text,
        TextStyle {
            font: Font::Regular,
            size: 12.0,
            max_width: WIDTH - 2.0 * PAD,
            color: scene.theme().muted,
        },
        6,
    )
}

fn shape_line(scene: &PopupScene, parent: &ContainerVisual, y: f32) -> Result<()> {
    shape(
        scene,
        parent,
        Rect::new(PAD, y, WIDTH - 2.0 * PAD, 1.0),
        0.0,
        scene.theme().tint_hover,
    )?;
    Ok(())
}

fn detail_color(scene: &PopupScene, state: RowState) -> Color {
    match state {
        RowState::Failed | RowState::SaveFailed | RowState::Rejected => scene.theme().danger,
        RowState::Unconfirmed | RowState::SaveUnconfirmed => scene.theme().disconnected.text,
        _ => scene.theme().muted,
    }
}

/// File-type badge: the extension in a colored tile.
fn badge(name: &str) -> (String, Color) {
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_uppercase())
        .filter(|ext| !ext.is_empty() && ext.len() <= 4)
        .unwrap_or_else(|| "FILE".into());
    let color = Theme::file_badge_color(&extension);
    (extension, color)
}

impl RowVisual {
    #[allow(clippy::too_many_arguments)]
    fn new(
        scene: &PopupScene,
        animator: &Animator,
        parent: &ContainerVisual,
        top: f32,
        card: &Card,
        index: usize,
        row: &crate::stream::batch::Row,
        language: Language,
    ) -> Result<Self> {
        let (extension, color) = badge(&row.name);
        shape(
            scene,
            parent,
            Rect::new(PAD, top + (ROW - ICON) / 2.0 - 2.0, ICON, ICON),
            7.0,
            color,
        )?;
        label_centered(
            scene,
            parent,
            PAD + ICON / 2.0,
            top + ROW / 2.0 - 2.0,
            &extension,
        )?;
        let text_x = PAD + ICON + 10.0;
        let mut text_width = WIDTH - PAD - SLOT - 8.0 - text_x;
        let files_button = if card.offers_file_retry(index) {
            text_width -= FILES_BUTTON + 4.0;
            let button = Button::text(
                scene,
                Rect::new(text_x + text_width + 8.0, top + 10.0, FILES_BUTTON, 26.0),
                ButtonStyle::Neutral,
                &tr!(language, "改发文件"),
                scene.theme(),
            )?
            .with_enabled(card.can_act)?;
            parent.Children()?.InsertAtTop(button.visual())?;
            Some(button)
        } else {
            None
        };
        let title = label(
            scene,
            parent,
            text_x,
            top + 7.0,
            text_width,
            &row.name,
            (Font::Semibold, 12.5),
            if row.local_file.is_some() {
                scene.theme().link_ink
            } else {
                scene.theme().ink
            },
        )?;
        let detail = FadeLabel::new(
            scene,
            parent,
            Vector2::new(text_x, top + 26.0),
            Align::Left,
            text_width,
            (Font::Regular, 11.5),
            &card.detail(row).render(language),
            detail_color(scene, row.state),
        )?;
        let bar = Bar::new(
            scene,
            parent,
            Rect::new(text_x, top + ROW - 6.0, text_width, 3.0),
            scene.theme().tint_hover,
            scene.theme().accent,
        )?;
        bar.visual.SetOpacity(0.0)?;
        let slot = group(
            scene,
            parent,
            Rect::new(WIDTH - PAD - SLOT, top, SLOT, ROW - 4.0),
        )?;
        let mut visual = Self {
            open_link: if row.local_file.is_some() {
                let width = title.size.X.min(text_width);
                Some((
                    text_x - PAD + width,
                    super::items::underline(scene, parent, text_x, top + 24.0, width)?,
                ))
            } else {
                None
            },
            name: row.name.clone(),
            parent: parent.clone(),
            top,
            detail,
            slot,
            slot_key: SlotKey::Text(String::new()),
            percent: None,
            button: None,
            files_button,
            bar,
            bar_shown: false,
        };
        visual.paint_slot(scene, animator, card, index, row, language, false)?;
        visual.paint_bar(animator, row)?;
        Ok(visual)
    }

    fn update(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        card: &Card,
        index: usize,
        row: &crate::stream::batch::Row,
        language: Language,
    ) -> Result<()> {
        // Progress text ticks in place; any other change of wording fades.
        let ticking =
            matches!(row.state, RowState::Sending { .. }) && self.detail.value().contains('/');
        self.detail.set(
            scene,
            animator,
            &card.detail(row).render(language),
            detail_color(scene, row.state),
            !ticking,
        )?;
        if let Some(button) = &mut self.files_button {
            button.set_enabled(animator, card.can_act)?;
        }
        self.paint_slot(scene, animator, card, index, row, language, true)?;
        self.paint_bar(animator, row)
    }

    fn paint_bar(&mut self, animator: &Animator, row: &crate::stream::batch::Row) -> Result<()> {
        let fraction = match row.state {
            RowState::Sending { acknowledged, .. } if row.size > 0 => {
                Some(acknowledged.min(row.size) as f32 / row.size as f32)
            }
            RowState::Sending { .. } => Some(0.0),
            _ => None,
        };
        if let Some(fraction) = fraction {
            self.bar.set(animator, fraction)?;
        }
        if fraction.is_some() != self.bar_shown {
            self.bar_shown = fraction.is_some();
            animator.opacity(
                &self.bar.visual,
                if self.bar_shown { 1.0 } else { 0.0 },
                Tween::new(160),
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_slot(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        card: &Card,
        index: usize,
        row: &crate::stream::batch::Row,
        language: Language,
        fade: bool,
    ) -> Result<()> {
        let slot = card.slot(row);
        let key = match &slot {
            Slot::Text(text) => SlotKey::Text(text.render(language).into_owned()),
            Slot::Saved => SlotKey::Saved,
            Slot::Percent(_) => SlotKey::Percent,
            Slot::Busy(text) => SlotKey::Busy(text.render(language).into_owned()),
            Slot::Action(action) => SlotKey::Action(action.label().render(language).into_owned()),
        };
        if key == self.slot_key {
            // Same kind: only numbers and the enabled state change.
            if let (Slot::Percent(percent), Some(label)) = (&slot, &mut self.percent) {
                label.set(
                    scene,
                    animator,
                    &format!("{percent}%"),
                    scene.theme().ink,
                    false,
                )?;
            }
            if let Some(button) = &mut self.button {
                let enabled = card
                    .row_action(index)
                    .is_some_and(|action| card.action_enabled(action));
                button.set_enabled(animator, enabled)?;
            }
            return Ok(());
        }
        let height = ROW - 4.0;
        let next = scene.compositor().CreateContainerVisual()?;
        next.SetSize(Vector2::new(SLOT, height))?;
        next.SetOffset(xy(WIDTH - PAD - SLOT, self.top))?;
        self.percent = None;
        self.button = None;
        let right = SLOT;
        let middle = height / 2.0 - 8.0;
        match &slot {
            Slot::Text(text) => {
                FadeLabel::new(
                    scene,
                    &next,
                    Vector2::new(right, middle),
                    Align::Right,
                    SLOT,
                    (Font::Regular, 12.0),
                    &text.render(language),
                    scene.theme().muted,
                )?;
            }
            Slot::Saved => {
                let label = FadeLabel::new(
                    scene,
                    &next,
                    Vector2::new(right, middle),
                    Align::Right,
                    SLOT,
                    (Font::Semibold, 12.0),
                    &copiago_core::i18n::tr!(language, "已保存"),
                    scene.theme().accent,
                )?;
                glyph(
                    scene,
                    &next,
                    Vector2::new(right - label.width() - 10.0, middle + 8.0),
                    '\u{E73E}',
                    12.0,
                    scene.theme().accent,
                )?;
            }
            Slot::Percent(percent) => {
                self.percent = Some(FadeLabel::new(
                    scene,
                    &next,
                    Vector2::new(right, middle),
                    Align::Right,
                    SLOT,
                    (Font::Semibold, 12.0),
                    &format!("{percent}%"),
                    scene.theme().ink,
                )?);
            }
            Slot::Busy(text) => {
                let busy = scene.compositor().CreateContainerVisual()?;
                busy.SetSize(Vector2::new(SLOT, height))?;
                next.Children()?.InsertAtTop(&busy)?;
                let label = FadeLabel::new(
                    scene,
                    &busy,
                    Vector2::new(right, middle),
                    Align::Right,
                    SLOT,
                    (Font::Regular, 12.0),
                    &text.render(language),
                    scene.theme().muted,
                )?;
                glyph(
                    scene,
                    &busy,
                    Vector2::new(right - label.width() - 10.0, middle + 8.0),
                    '\u{E823}',
                    12.0,
                    scene.theme().muted,
                )?;
                pulse(animator, &busy)?;
            }
            Slot::Action(action) => {
                let caption = action.label().render(language);
                let width = (caption
                    .chars()
                    .map(|c| if c.is_ascii() { 7.0 } else { 12.5 })
                    .sum::<f32>()
                    + 22.0)
                    .min(SLOT);
                let enabled = card
                    .row_action(index)
                    .is_some_and(|action| card.action_enabled(action));
                let button = Button::text(
                    scene,
                    Rect::new(right - width, (height - 26.0) / 2.0, width, 26.0),
                    ButtonStyle::Neutral,
                    &caption,
                    scene.theme(),
                )?
                .with_enabled(enabled)?;
                if card.row_action(index).is_some() {
                    next.Children()?.InsertAtTop(button.visual())?;
                    self.button = Some(button);
                }
            }
        }
        let parent = self.parent.clone();
        let children = parent.Children()?;
        let old = std::mem::replace(&mut self.slot, next);
        children.InsertAbove(&self.slot, &old)?;
        if fade && animator.policy().allows_motion() {
            self.slot.SetOpacity(0.0)?;
            animator.opacity(&self.slot, 1.0, Tween::delayed(140, 90).enter())?;
            animator.detach_after(&parent, &old, || {
                animator.opacity(&old, 0.0, Tween::new(90).exit())
            })?;
        } else {
            children.Remove(&old)?;
        }
        self.slot_key = key;
        Ok(())
    }

    /// The slot's button rect relative to the card.
    fn button_rect(&self) -> Option<Rect> {
        let button = self.button.as_ref()?;
        let bounds = button.bounds();
        Some(bounds.translated(Vector2::new(WIDTH - PAD - SLOT, self.top)))
    }
}

impl CardVisual {
    pub(super) fn file_links(&self, language: Language) -> Vec<super::items::Link> {
        let origin = self.offset();
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let (width, underline) = row.open_link.clone()?;
                Some(super::items::Link {
                    underline,
                    target: HistoryTarget::Action(HistoryAction::OpenFile(FileTarget::Card {
                        card: self.card_id,
                        index,
                    })),
                    label: format!(
                        "{} · {} · {}",
                        tr!(language, "打开文件"),
                        index + 1,
                        row.name
                    ),
                    rect: Rect::new(PAD, row.top + 7.0, width, ICON + 1.0).translated(origin),
                })
            })
            .collect()
    }

    fn action_target(&self) -> HistoryTarget {
        HistoryTarget::Action(match self.shape.action {
            Some(CardAction::UpdateShortcut) => HistoryAction::UpdateShortcut(self.task),
            _ => HistoryAction::CancelUpload(self.task),
        })
    }

    /// Hit rectangles of enabled buttons, relative to the card's parent.
    pub(super) fn hits(&self) -> Vec<(Rect, HistoryTarget)> {
        let origin = self.offset();
        let mut hits = Vec::new();
        if let Some(button) = &self.action
            && button.enabled()
        {
            hits.push((button.bounds().translated(origin), self.action_target()));
        }
        for (index, row) in self.rows.iter().enumerate() {
            if let Some(button) = &row.files_button
                && button.enabled()
            {
                hits.push((
                    button.bounds().translated(origin),
                    HistoryTarget::Action(HistoryAction::RetryAsFile(self.task, index)),
                ));
            }
            if let Some(rect) = row.button_rect()
                && row.button.as_ref().is_some_and(Button::enabled)
            {
                hits.push((
                    rect.translated(origin),
                    HistoryTarget::CardRow(self.card_id, index),
                ));
            }
        }
        hits
    }

    /// All buttons with their bounds relative to the card's parent, for focus.
    pub(super) fn controls(&self, language: Language) -> Vec<(HistoryTarget, String, Rect, bool)> {
        let origin = self.offset();
        let mut controls = Vec::new();
        if let (Some(button), Some(action)) = (&self.action, self.shape.action) {
            controls.push((
                self.action_target(),
                action.label().render(language).into_owned(),
                button.bounds().translated(origin),
                button.enabled(),
            ));
        }
        for (index, row) in self.rows.iter().enumerate() {
            if let Some(button) = &row.files_button {
                controls.push((
                    HistoryTarget::Action(HistoryAction::RetryAsFile(self.task, index)),
                    format!(
                        "{} · {} · {}",
                        tr!(language, "改发文件"),
                        index + 1,
                        row.name
                    ),
                    button.bounds().translated(origin),
                    button.enabled(),
                ));
            }
            if let (Some(rect), Some(SlotKey::Action(caption))) =
                (row.button_rect(), Some(&row.slot_key))
            {
                controls.push((
                    HistoryTarget::CardRow(self.card_id, index),
                    format!("{caption} · {} · {}", index + 1, row.name),
                    rect.translated(origin),
                    row.button.as_ref().is_some_and(Button::enabled),
                ));
            }
        }
        controls
    }
}

fn label_centered(
    scene: &PopupScene,
    parent: &ContainerVisual,
    x: f32,
    y: f32,
    value: &str,
) -> Result<()> {
    let surface =
        crate::components::text(scene, value, Font::Bold, 8.5, ICON, scene.theme().white)?;
    surface.visual.SetOffset(xy(
        (x - surface.size.X / 2.0).round(),
        (y - surface.size.Y / 2.0).round(),
    ))?;
    parent.Children()?.InsertAtTop(&surface.visual)
}
