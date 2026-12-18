//! Header (connection, filter, settings), the blocking banner and the composer.
//! Every part changes in place; nothing here rebuilds on a status update.

use std::time::Instant;

use copiago_core::{
    history::Source,
    i18n::{Language, tr},
};
use windows::{
    UI::Composition::ContainerVisual,
    core::{Interface, Result},
};
use windows_numerics::Vector2;

use super::{
    BANNER, COMPOSER, HEADER, PAD, PanelLayout, WIDTH,
    items::{TIP_CLEAR, TIP_SETTINGS},
    widgets::{Align, FadeLabel, group, shape},
};
use crate::{
    animation::{Animator, Tween},
    components::{Button, ButtonStyle, Interaction, Rect, Status, xy},
    composition::{Font, PopupScene, RoundedRectangle, TextMeasurer, TextStyle},
    history::{HistoryAction, HistoryPage, HistoryTarget},
    page_transition::{crossfade, slide_indicator},
    stream::{Filter, batch::CardAction, composer_hint},
};

const FILTERS: [(Filter, &str); 3] = [
    (Filter::All, "全部"),
    (Filter::Phone, "iPhone"),
    (Filter::Pc, "电脑"),
];
const SEGMENT_HEIGHT: f32 = 28.0;

pub(super) struct ChromeButton {
    pub(super) target: HistoryTarget,
    pub(super) button: Button,
    pub(super) label: String,
    pub(super) tooltip: Option<usize>,
}

#[derive(Clone, PartialEq)]
struct BannerKey {
    text: String,
    retry: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum ClearKey {
    Hidden,
    Ready(Source),
    Confirm(Source),
}

pub(super) struct Chrome {
    language: Language,
    root: ContainerVisual,
    dot: RoundedRectangle,
    pill: RoundedRectangle,
    status: Status,
    device: FadeLabel,
    segments: Vec<(Filter, Rect)>,
    filter_hover: RoundedRectangle,
    indicator: ContainerVisual,
    marker: RoundedRectangle,
    filter: Filter,
    filters_left: f32,
    gear: ChromeButton,
    clear: Option<ChromeButton>,
    clear_key: ClearKey,
    clear_holder: ContainerVisual,
    banner: ContainerVisual,
    banner_content: ContainerVisual,
    banner_key: Option<BannerKey>,
    banner_retry: Option<ChromeButton>,
    hint: FadeLabel,
    send: ChromeButton,
}

fn status_label(page: &HistoryPage, language: Language) -> String {
    let status = page.status();
    match status.connection {
        Status::Connected if !status.device_name.is_empty() => status.device_name.clone(),
        Status::Connected => tr!(language, "已连接").into_owned(),
        Status::Connecting => tr!(language, "连接中").into_owned(),
        Status::Reconnecting => tr!(language, "正在重连").into_owned(),
        Status::Disconnected => tr!(language, "未连接").into_owned(),
    }
}

impl Chrome {
    pub(super) fn new(
        scene: &PopupScene,
        animator: &Animator,
        measure: &TextMeasurer,
        parent: &ContainerVisual,
        page: &HistoryPage,
        layout: &PanelLayout,
        now: Instant,
    ) -> Result<Self> {
        let language = page.language();
        let root = group(scene, parent, Rect::new(0.0, 0.0, WIDTH, layout.height))?;

        // Connection: a colored dot and the device name in a soft pill.
        let status = page.status().connection;
        let colors = status.colors(scene.theme());
        let label = status_label(page, language);
        let pill = shape(
            scene,
            &root,
            Rect::new(PAD, 14.0, 150.0, SEGMENT_HEIGHT),
            14.0,
            colors.background,
        )?;
        let dot = shape(
            scene,
            &root,
            Rect::new(PAD + 12.0, 25.0, 7.0, 7.0),
            3.5,
            colors.dot,
        )?;
        let device = FadeLabel::new(
            scene,
            &root,
            Vector2::new(PAD + 26.0, 19.0),
            Align::Left,
            130.0,
            (Font::Semibold, 12.0),
            &label,
            colors.text,
        )?;
        let width = device.width().ceil() + 40.0;
        pill.visual.SetSize(Vector2::new(width, SEGMENT_HEIGHT))?;
        pill.geometry.SetSize(Vector2::new(width, SEGMENT_HEIGHT))?;

        // Settings, then the segmented filter to its left.
        let caption = tr!(language, "设置").into_owned();
        let gear = Button::icon(
            scene,
            Rect::new(WIDTH - PAD - 32.0, 12.0, 32.0, 32.0),
            ButtonStyle::Neutral,
            '\u{E713}',
            8.0,
            scene.theme(),
        )?;
        root.Children()?.InsertAtTop(gear.visual())?;
        let gear = ChromeButton {
            target: HistoryTarget::Action(HistoryAction::OpenSettings),
            button: gear,
            label: caption,
            tooltip: Some(TIP_SETTINGS),
        };
        let widths: Vec<f32> = FILTERS
            .iter()
            .map(|(_, source)| {
                measure
                    .width(&tr!(language, source), Font::Regular, 12.5)
                    .map(|w| w.ceil() + 22.0)
            })
            .collect::<Result<_>>()?;
        let total: f32 = widths.iter().sum::<f32>() + 4.0;
        let filters_left = WIDTH - PAD - 32.0 - 8.0 - total;
        let track = group(
            scene,
            &root,
            Rect::new(filters_left, 14.0, total, SEGMENT_HEIGHT),
        )?;
        shape(
            scene,
            &track,
            Rect::new(0.0, 0.0, total, SEGMENT_HEIGHT),
            9.0,
            scene.theme().control,
        )?;
        let mut x = 2.0;
        let mut segments = Vec::new();
        let filter = page.filter();
        let mut selected = Rect::new(2.0, 2.0, widths[0], SEGMENT_HEIGHT - 4.0);
        for ((value, source), width) in FILTERS.iter().zip(&widths) {
            let rect = Rect::new(x, 2.0, *width, SEGMENT_HEIGHT - 4.0);
            if *value == filter {
                selected = rect;
            }
            segments.push((*value, rect.translated(Vector2::new(filters_left, 14.0))));
            x += width;
            let _ = source;
        }
        let filter_hover = shape(scene, &track, selected, 7.0, scene.theme().control_hover)?;
        filter_hover.visual.SetIsVisible(false)?;
        let indicator = group(
            scene,
            &track,
            Rect::new(selected.x, 2.0, selected.width, selected.height),
        )?;
        let marker = shape(
            scene,
            &indicator,
            Rect::new(0.0, 0.0, selected.width, selected.height),
            7.0,
            scene.theme().selected,
        )?;
        // Allow the animated geometry to grow past its initial segment.
        marker
            .visual
            .SetSize(Vector2::new(total, selected.height))?;
        for ((_, source), (_, rect)) in FILTERS.iter().zip(&segments) {
            let surface = crate::components::text(
                scene,
                &tr!(language, source),
                Font::Regular,
                12.5,
                rect.width,
                scene.theme().ink,
            )?;
            surface.visual.SetOffset(xy(
                (rect.x - filters_left + (rect.width - surface.size.X) / 2.0).round(),
                ((SEGMENT_HEIGHT - surface.size.Y) / 2.0).round(),
            ))?;
            track.Children()?.InsertAtTop(&surface.visual)?;
        }
        let clear_holder = group(scene, &root, Rect::new(0.0, 0.0, WIDTH, HEADER))?;

        // The banner slides down from under the header; the stream moves with it.
        let banner = group(scene, &root, Rect::new(0.0, HEADER, WIDTH, BANNER))?;
        banner.SetOpacity(0.0)?;
        let banner_content = group(scene, &banner, Rect::new(0.0, 0.0, WIDTH, BANNER))?;

        // Composer.
        let top = layout.height - COMPOSER;
        shape(
            scene,
            &root,
            Rect::new(0.0, top, WIDTH, 1.0),
            0.0,
            scene.theme().control_hover,
        )?;
        let caption = tr!(language, "发送文件").into_owned();
        let send_width = measure.width(&caption, Font::Semibold, 14.0)?.ceil() + 40.0;
        let send = Button::text(
            scene,
            Rect::new(WIDTH - PAD - send_width, top + 12.0, send_width, 36.0),
            ButtonStyle::Primary,
            &caption,
            scene.theme(),
        )?;
        root.Children()?.InsertAtTop(send.visual())?;
        let hint = FadeLabel::new(
            scene,
            &root,
            Vector2::new(PAD, top + 21.0),
            Align::Left,
            WIDTH - 3.0 * PAD - send_width,
            (Font::Regular, 12.0),
            "",
            scene.theme().muted,
        )?;
        let mut chrome = Self {
            language,
            root,
            dot,
            pill,
            status,
            device,
            segments,
            filter_hover,
            indicator,
            marker,
            filter,
            filters_left,
            gear,
            clear: None,
            clear_key: ClearKey::Hidden,
            clear_holder,
            banner,
            banner_content,
            banner_key: None,
            banner_retry: None,
            hint,
            send: ChromeButton {
                target: HistoryTarget::Action(HistoryAction::ChooseFiles),
                button: send,
                label: caption,
                tooltip: None,
            },
        };
        chrome.update(scene, animator, measure, page, layout, now)?;
        Ok(chrome)
    }

    pub(super) fn visual(&self) -> &ContainerVisual {
        &self.root
    }

    pub(super) fn update(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        measure: &TextMeasurer,
        page: &HistoryPage,
        layout: &PanelLayout,
        now: Instant,
    ) -> Result<()> {
        let language = self.language;
        let status = page.status();

        // Connection pill.
        let colors = status.connection.colors(scene.theme());
        let label = status_label(page, language);
        if status.connection != self.status {
            self.status = status.connection;
            animator.animate_color(&self.dot.brush, colors.dot, Tween::new(200))?;
            animator.animate_color(&self.pill.brush, colors.background, Tween::new(200))?;
        }
        if self.device.value() != label {
            self.device
                .set(scene, animator, &label, colors.text, true)?;
            let width = self.device.width().ceil() + 40.0;
            let size = Vector2::new(width, SEGMENT_HEIGHT);
            animator.animate_v2(
                &self.pill.geometry.cast()?,
                windows::core::h!("Size"),
                size,
                Tween::new(200),
                |size| self.pill.geometry.SetSize(size),
            )?;
            self.pill
                .visual
                .SetSize(Vector2::new(width.max(150.0), SEGMENT_HEIGHT))?;
        }

        // Filter indicator.
        if page.filter() != self.filter {
            self.filter = page.filter();
            if let Some((_, rect)) = self.segments.iter().find(|(f, _)| *f == self.filter) {
                slide_indicator(animator, &self.indicator, rect.x - self.filters_left)?;
                self.indicator.SetSize(rect.size())?;
                let geometry = &self.marker.geometry;
                animator.animate_v2(
                    &geometry.cast()?,
                    windows::core::h!("Size"),
                    rect.size(),
                    crate::page_transition::INDICATOR_MOTION,
                    |size| geometry.SetSize(size),
                )?;
            }
        }

        // Clear: offered only while one source is shown; a second click confirms.
        let clear_key = [Source::Phone, Source::Pc]
            .into_iter()
            .find(|&source| page.can_clear(source))
            .map_or(ClearKey::Hidden, |source| {
                if page.clear_pending() {
                    ClearKey::Confirm(source)
                } else {
                    ClearKey::Ready(source)
                }
            });
        if clear_key != self.clear_key {
            self.clear_key = clear_key;
            self.rebuild_clear(scene, animator, measure)?;
        }

        // Banner.
        let banner = page.banner(now).map(|banner| BannerKey {
            text: banner.text.render(language).into_owned(),
            retry: status.can_retry,
        });
        if banner != self.banner_key {
            let shown_before = self.banner_key.is_some();
            if let Some(key) = &banner {
                self.rebuild_banner(scene, animator, measure, key, shown_before)?;
            }
            if banner.is_some() != shown_before {
                let (opacity, y) = if banner.is_some() {
                    (1.0, HEADER)
                } else {
                    (0.0, HEADER - 12.0)
                };
                if banner.is_some() {
                    self.banner.SetOffset(xy(0.0, HEADER - 12.0))?;
                }
                animator.opacity(&self.banner, opacity, Tween::new(220))?;
                animator.offset(&self.banner, xy(0.0, y), Tween::new(240).enter())?;
            }
            self.banner_key = banner;
        }

        // Composer.
        let connected = status.connection == Status::Connected;
        let sending = status.upload_id.is_some() || status.upload_detail.is_some();
        // When the card cannot fit, expose progress and cancellation even
        // while the user is reading another part of the stream.
        let mut hint = composer_hint(connected, sending)
            .render(language)
            .into_owned();
        let mut target = HistoryTarget::Action(HistoryAction::ChooseFiles);
        let mut caption = tr!(language, "发送文件").into_owned();
        let mut enabled = connected && !sending;
        if let Some(id) = page.upload_without_card() {
            let action = if status.awaiting_receipt {
                CardAction::StopWaiting
            } else {
                CardAction::Cancel
            };
            target = HistoryTarget::Action(HistoryAction::CancelUpload(id));
            caption = action.label().render(language).into_owned();
            enabled = true;
            if let Some(detail) = &status.upload_detail {
                hint = detail.render(language).into_owned();
            }
        } else if let Some(card) = page.active_batch()
            && status.upload_id == Some(card.task)
            && super::card::Shape::of(card, language, measure)?.height() > layout.viewport().height
            && let Some(action) = card.action()
        {
            target = HistoryTarget::CancelBatch(card.task);
            caption = action.label().render(language).into_owned();
            enabled = true;
            hint = card.header().render(language).into_owned();
            if let Some(i) = card.current()
                && let crate::stream::batch::Slot::Percent(percent) = card.slot(&card.rows[i])
            {
                hint.push_str(&format!(" · {percent}%"));
            }
        }
        if self.send.target != target || self.send.label != caption {
            let width = measure.width(&caption, Font::Semibold, 14.0)?.ceil() + 40.0;
            let button = Button::text(
                scene,
                Rect::new(
                    WIDTH - PAD - width,
                    self.send.button.bounds().y,
                    width,
                    36.0,
                ),
                ButtonStyle::Primary,
                &caption,
                scene.theme(),
            )?;
            self.root.Children()?.Remove(self.send.button.visual())?;
            self.root.Children()?.InsertAtTop(button.visual())?;
            self.send = ChromeButton {
                target,
                button,
                label: caption,
                tooltip: None,
            };
            self.hint.set_max_width(scene, WIDTH - 3.0 * PAD - width)?;
        }
        self.hint
            .set(scene, animator, &hint, scene.theme().muted, !sending)?;
        self.send.button.set_enabled(animator, enabled)?;
        Ok(())
    }

    fn rebuild_clear(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        measure: &TextMeasurer,
    ) -> Result<()> {
        if let Some(old) = self.clear.take() {
            let visual = old.button.visual().clone();
            animator.detach_after(&self.clear_holder, &visual, || {
                animator.opacity(&visual, 0.0, Tween::new(120))
            })?;
        }
        let right = self.filters_left - 6.0;
        let (button, label, tooltip, source) = match self.clear_key {
            ClearKey::Hidden => return Ok(()),
            ClearKey::Ready(source) => (
                Button::icon(
                    scene,
                    Rect::new(right - 30.0, 13.0, 30.0, 30.0),
                    ButtonStyle::Neutral,
                    '\u{E74D}',
                    8.0,
                    scene.theme(),
                )?,
                tr!(self.language, "清空").into_owned(),
                Some(TIP_CLEAR),
                source,
            ),
            ClearKey::Confirm(source) => {
                let caption = tr!(self.language, "确认清空").into_owned();
                let width = measure.width(&caption, Font::Regular, 12.5)?.ceil() + 24.0;
                (
                    Button::text(
                        scene,
                        Rect::new(right - width, 14.0, width, 28.0),
                        ButtonStyle::Danger,
                        &caption,
                        scene.theme(),
                    )?,
                    caption,
                    None,
                    source,
                )
            }
        };
        button.visual().SetOpacity(0.0)?;
        self.clear_holder.Children()?.InsertAtTop(button.visual())?;
        animator.opacity(button.visual(), 1.0, Tween::new(160))?;
        self.clear = Some(ChromeButton {
            target: HistoryTarget::Action(HistoryAction::Clear(source)),
            button,
            label,
            tooltip,
        });
        Ok(())
    }

    fn rebuild_banner(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        measure: &TextMeasurer,
        key: &BannerKey,
        animate: bool,
    ) -> Result<()> {
        let next = scene.compositor().CreateContainerVisual()?;
        next.SetSize(Vector2::new(WIDTH, BANNER))?;
        let colors = Status::Disconnected.colors(scene.theme());
        shape(
            scene,
            &next,
            Rect::new(PAD, 2.0, WIDTH - 2.0 * PAD, BANNER - 6.0),
            10.0,
            colors.background,
        )?;
        super::widgets::glyph(
            scene,
            &next,
            Vector2::new(PAD + 16.0, BANNER / 2.0 - 1.0),
            '\u{E7BA}',
            12.0,
            colors.text,
        )?;
        let mut text_width = WIDTH - 2.0 * PAD - 40.0;
        self.banner_retry = None;
        if key.retry {
            let caption = tr!(self.language, "继续连接").into_owned();
            let width = measure.width(&caption, Font::Regular, 12.5)?.ceil() + 22.0;
            let button = Button::text(
                scene,
                Rect::new(WIDTH - PAD - 6.0 - width, 7.0, width, BANNER - 16.0),
                ButtonStyle::Neutral,
                &caption,
                scene.theme(),
            )?;
            next.Children()?.InsertAtTop(button.visual())?;
            text_width -= width + 8.0;
            self.banner_retry = Some(ChromeButton {
                target: HistoryTarget::Action(HistoryAction::Retry),
                button,
                label: caption,
                tooltip: None,
            });
        }
        let surface = scene.wrapped_text(
            &key.text,
            TextStyle {
                font: Font::Regular,
                size: 12.0,
                max_width: text_width,
                color: colors.text,
            },
            2,
        )?;
        surface.visual.SetOffset(xy(
            PAD + 30.0,
            ((BANNER - 4.0 - surface.size.Y) / 2.0).round(),
        ))?;
        next.Children()?.InsertAtTop(&surface.visual)?;
        if animate {
            crossfade(animator, &self.banner, &self.banner_content, &next)?;
        } else {
            let children = self.banner.Children()?;
            children.InsertAbove(&next, &self.banner_content)?;
            children.Remove(&self.banner_content)?;
        }
        self.banner_content = next;
        Ok(())
    }

    /// Buttons in reading order, for pointer state and focus.
    pub(super) fn buttons(&mut self) -> impl Iterator<Item = &mut ChromeButton> {
        self.clear
            .iter_mut()
            .chain(std::iter::once(&mut self.gear))
            .chain(self.banner_retry.iter_mut())
            .chain(std::iter::once(&mut self.send))
    }

    pub(super) fn button_list(&self) -> Vec<&ChromeButton> {
        self.clear
            .iter()
            .chain(std::iter::once(&self.gear))
            .chain(self.banner_retry.iter())
            .chain(std::iter::once(&self.send))
            .collect()
    }

    /// Banner buttons live in the banner's coordinates.
    fn button_bounds(&self, button: &ChromeButton) -> Rect {
        let bounds = button.button.bounds();
        if button.target == HistoryTarget::Action(HistoryAction::Retry) {
            bounds.translated(Vector2::new(0.0, HEADER))
        } else {
            bounds
        }
    }

    pub(super) fn hit(&self, point: Vector2) -> Option<HistoryTarget> {
        for button in self.button_list() {
            if button.target == HistoryTarget::Action(HistoryAction::Retry)
                && self.banner_key.is_none()
            {
                continue;
            }
            let bounds = self.button_bounds(button);
            if bounds.contains(point) && button.button.enabled() {
                return Some(button.target);
            }
        }
        self.segments
            .iter()
            .find(|(_, rect)| rect.contains(point))
            .map(|(filter, _)| HistoryTarget::Filter(*filter))
    }

    pub(super) fn set_interaction(
        &mut self,
        animator: &Animator,
        hovered: Option<HistoryTarget>,
        pressed: Option<HistoryTarget>,
    ) -> Result<()> {
        let highlight = self.segments.iter().find(|(filter, _)| {
            *filter != self.filter && hovered == Some(HistoryTarget::Filter(*filter))
        });
        self.filter_hover.visual.SetIsVisible(highlight.is_some())?;
        if let Some((_, rect)) = highlight {
            self.filter_hover
                .visual
                .SetOffset(xy(rect.x - self.filters_left, 2.0))?;
            self.filter_hover.geometry.SetSize(rect.size())?;
            self.filter_hover.visual.SetSize(rect.size())?;
        }
        for button in self.buttons() {
            let interaction = if pressed == Some(button.target) {
                Interaction::Pressed
            } else if hovered == Some(button.target) {
                Interaction::Hovered
            } else {
                Interaction::Idle
            };
            button.button.set_interaction(animator, interaction)?;
        }
        Ok(())
    }

    /// Tooltip key and anchor for an icon button under the pointer.
    pub(super) fn tooltip(&self, hovered: Option<HistoryTarget>) -> Option<(usize, Rect)> {
        let hovered = hovered?;
        self.button_list()
            .into_iter()
            .find(|button| button.target == hovered)
            .and_then(|button| Some((button.tooltip?, self.button_bounds(button))))
    }

    /// Focusable controls with their labels and panel bounds.
    pub(super) fn controls(&self) -> Vec<(HistoryTarget, String, Rect, bool)> {
        let mut controls: Vec<_> = FILTERS
            .iter()
            .zip(&self.segments)
            .map(|((filter, source), (_, rect))| {
                (
                    HistoryTarget::Filter(*filter),
                    tr!(self.language, source).into_owned(),
                    *rect,
                    true,
                )
            })
            .collect();
        for button in self.button_list() {
            if button.target == HistoryTarget::Action(HistoryAction::Retry)
                && self.banner_key.is_none()
            {
                continue;
            }
            controls.push((
                button.target,
                button.label.clone(),
                self.button_bounds(button),
                button.button.enabled(),
            ));
        }
        controls
    }
}
