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
    items::{TIP_CLEAR, TIP_GITHUB, TIP_SETTINGS, TOOLTIPS},
    widgets::{Align, FadeLabel, group, shape},
};
use crate::{
    animation::{Animator, Tween},
    components::{Button, ButtonStyle, Interaction, Rect, Status, xy},
    composition::{Font, PopupScene, RoundedRectangle, TextMeasurer, TextStyle},
    history::{ContentFilter, HistoryAction, HistoryPage, HistoryTarget, SyncBanner},
    page_transition::crossfade,
    stream::{Filter, batch::CardAction, composer_hint},
};

mod devices;
mod segments;
use segments::Segments;

const SOURCES: [(HistoryTarget, &str); 3] = [
    (HistoryTarget::Filter(Filter::All), "全部"),
    (HistoryTarget::Filter(Filter::Phone), "iPhone"),
    (HistoryTarget::Filter(Filter::Pc), "电脑"),
];
const CONTENT: [(HistoryTarget, &str); 3] = [
    (HistoryTarget::Content(ContentFilter::Text), "文本"),
    (HistoryTarget::Content(ContentFilter::Image), "图片"),
    (HistoryTarget::Content(ContentFilter::File), "文件"),
];
const SEGMENT_HEIGHT: f32 = 28.0;
const GITHUB_BUTTON: f32 = 32.0;
const HINT_X: f32 = PAD + GITHUB_BUTTON + 10.0;

fn github_button(scene: &PopupScene, top: f32) -> Result<Button> {
    // Invertocat from https://brand.github.com/foundations/logo, stored as a 49×48
    // alpha mask so both the black and white marks use the same outline.
    const MASK: &[u8; 49 * 48] = include_bytes!("../../../../assets/github-invertocat.a8");
    let ink = if scene.theme().surface.R < 128 {
        255
    } else {
        0
    };
    let pixels: Vec<u8> = MASK.iter().flat_map(|&a| [ink, ink, ink, a]).collect();
    let mark = scene.thumbnail(49, 48, &pixels, Vector2::new(18.0, 18.0 * 48.0 / 49.0))?;
    let bounds = Rect::new(
        PAD,
        top + (COMPOSER - GITHUB_BUTTON) / 2.0,
        GITHUB_BUTTON,
        GITHUB_BUTTON,
    );
    Button::image_icon(scene, bounds, mark, 8.0)
}

pub(super) struct ChromeButton {
    pub(super) target: HistoryTarget,
    pub(super) button: Button,
    pub(super) label: String,
    pub(super) tooltip: Option<usize>,
}

#[derive(Clone, PartialEq)]
struct BannerKey {
    text: String,
    action: Option<(HistoryAction, &'static str)>,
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
    connection: ContainerVisual,
    sources: Segments,
    menu: devices::Menu,
    content: Segments,
    gear: ChromeButton,
    clear: Option<ChromeButton>,
    clear_key: ClearKey,
    clear_holder: ContainerVisual,
    banner: ContainerVisual,
    banner_content: ContainerVisual,
    banner_key: Option<BannerKey>,
    banner_retry: Option<ChromeButton>,
    github: ChromeButton,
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

        // Lay out from the right so both filters stay fixed as the status changes.
        let content = Segments::new(
            scene,
            measure,
            &root,
            language,
            WIDTH - PAD - 32.0 - 8.0,
            CONTENT,
            page.content_filter().map(HistoryTarget::Content),
        )?;
        let sources = Segments::new(
            scene,
            measure,
            &root,
            language,
            content.left - 8.0,
            SOURCES,
            Some(HistoryTarget::Filter(page.filter())),
        )?;
        let connection = group(scene, &root, Rect::new(0., 0., sources.left, HEADER))?;
        let device_space = sources.label_width(false);
        // Connection: a colored dot and the device name in a soft pill.
        let status = page.status().connection;
        let colors = status.colors(scene.theme());
        let label = status_label(page, language);
        let pill = shape(
            scene,
            &connection,
            Rect::new(PAD, 14.0, 150.0, SEGMENT_HEIGHT),
            14.0,
            colors.background,
        )?;
        let dot = shape(
            scene,
            &connection,
            Rect::new(PAD + 12.0, 25.0, 7.0, 7.0),
            3.5,
            colors.dot,
        )?;
        let device = FadeLabel::new(
            scene,
            &connection,
            Vector2::new(PAD + 26.0, 19.0),
            Align::Left,
            device_space,
            (Font::Semibold, 12.0),
            &label,
            colors.text,
        )?;
        let width = device.width().ceil() + 40.0;
        pill.visual.SetSize(Vector2::new(width, SEGMENT_HEIGHT))?;
        pill.geometry.SetSize(Vector2::new(width, SEGMENT_HEIGHT))?;

        // Settings.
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
        let github = github_button(scene, top)?;
        root.Children()?.InsertAtTop(github.visual())?;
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
            Vector2::new(HINT_X, top + 21.0),
            Align::Left,
            send.bounds().x - PAD - HINT_X,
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
            connection,
            menu: devices::Menu::default(),
            sources,
            content,
            gear,
            clear: None,
            clear_key: ClearKey::Hidden,
            clear_holder,
            banner,
            banner_content,
            banner_key: None,
            banner_retry: None,
            github: ChromeButton {
                target: HistoryTarget::Action(HistoryAction::OpenGitHub),
                button: github,
                label: tr!(language, TOOLTIPS[TIP_GITHUB]).into_owned(),
                tooltip: Some(TIP_GITHUB),
            },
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
        // During confirmation the red button temporarily occupies the status area.
        let before = self.device.width();
        if clear_key != self.clear_key {
            self.connection
                .SetIsVisible(!matches!(clear_key, ClearKey::Confirm(_)))?;
            self.device.set_max_width(
                scene,
                self.sources.label_width(clear_key != ClearKey::Hidden),
            )?;
        }

        // Connection pill.
        let colors = status.connection.colors(scene.theme());
        let label = status_label(page, language);
        if status.connection != self.status {
            self.status = status.connection;
            animator.animate_color(&self.dot.brush, colors.dot, Tween::new(200))?;
            animator.animate_color(&self.pill.brush, colors.background, Tween::new(200))?;
        }
        if self.device.value() != label || self.device.width() != before {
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

        self.sources
            .select(animator, Some(HistoryTarget::Filter(page.filter())))?;
        self.content
            .select(animator, page.content_filter().map(HistoryTarget::Content))?;

        if clear_key != self.clear_key {
            self.clear_key = clear_key;
            self.rebuild_clear(scene, animator, measure)?;
        }

        // Banner.
        let banner = page.banner(now).map(|banner| BannerKey {
            text: banner.text.render(language).into_owned(),
            action: match &status.sync_banner {
                Some(SyncBanner::Paused(_)) => Some((HistoryAction::ResumeSync, "立即恢复")),
                Some(SyncBanner::Resuming) => None,
                None => status.can_retry.then_some((
                    HistoryAction::Retry,
                    crate::stream::retry_label(status.connection == Status::Reconnecting),
                )),
            },
        });
        if banner != self.banner_key {
            let shown_before = self.banner_key.is_some();
            if let Some(key) = &banner {
                self.rebuild_banner(scene, animator, measure, key, shown_before)?;
            } else {
                self.banner_retry = None;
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
            self.hint
                .set_max_width(scene, self.send.button.bounds().x - PAD - HINT_X)?;
        }
        if !sending && (page.sources_open || page.device_filter().is_some()) {
            hint = tr!(language, "筛选只影响历史显示").into_owned();
        } else if !sending && page.local_only() && page.filter() == Filter::Pc {
            hint =
                crate::stream::pc_history_hint(page.enabled(Source::Pc), page.is_empty(Source::Pc))
                    .render(language)
                    .into_owned();
        }
        self.hint
            .set(scene, animator, &hint, scene.theme().muted, !sending)?;
        self.send.button.set_enabled(animator, enabled)?;
        self.sources.track.SetIsVisible(
            page.phones.len() < 2 && !page.overlay_open() && page.device_filter().is_none(),
        )?;
        self.menu.update(
            scene,
            &self.root,
            page,
            layout.height,
            self.sources.left,
            self.content.left - 8.0,
        )?;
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
            // The status pill can immediately reclaim this space.
            self.clear_holder.Children()?.Remove(&visual)?;
        }
        let right = self.sources.left - 6.0;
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
        if let Some((action, label)) = key.action {
            let caption = tr!(self.language, label).into_owned();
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
                target: HistoryTarget::Action(action),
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
            .chain([&mut self.github, &mut self.send])
    }

    fn header_buttons(&self) -> impl Iterator<Item = &ChromeButton> {
        self.clear
            .iter()
            .chain(std::iter::once(&self.gear))
            .chain(self.banner_retry.iter())
    }

    pub(super) fn composer_buttons(&self) -> [&ChromeButton; 2] {
        [&self.github, &self.send]
    }

    fn button_list(&self) -> impl Iterator<Item = &ChromeButton> {
        self.header_buttons().chain(self.composer_buttons())
    }

    /// Banner buttons live in the banner's coordinates.
    fn button_bounds(&self, button: &ChromeButton) -> Rect {
        let bounds = button.button.bounds();
        if matches!(
            button.target,
            HistoryTarget::Action(HistoryAction::Retry | HistoryAction::ResumeSync)
        ) {
            bounds.translated(Vector2::new(0.0, HEADER))
        } else {
            bounds
        }
    }

    pub(super) fn hit(&self, point: Vector2) -> Option<HistoryTarget> {
        if let Some(target) = self.menu.hit(point) {
            return Some(target);
        }
        for button in self.button_list() {
            let bounds = self.button_bounds(button);
            if bounds.contains(point) && button.button.enabled() {
                return Some(button.target);
            }
        }
        self.content.hit(point).or_else(|| {
            if self.menu.displayed() {
                None
            } else {
                self.sources.hit(point)
            }
        })
    }

    pub(super) fn overlay_open(&self) -> bool {
        self.menu.open()
    }
    pub(super) fn set_interaction(
        &mut self,
        animator: &Animator,
        hovered: Option<HistoryTarget>,
        pressed: Option<HistoryTarget>,
    ) -> Result<()> {
        self.menu.interaction(animator, hovered, pressed)?;
        self.sources.hover(hovered)?;
        self.content.hover(hovered)?;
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
            .find(|button| button.target == hovered)
            .and_then(|button| Some((button.tooltip?, self.button_bounds(button))))
    }

    /// The overlay replaces the normal header and captures focus while open.
    pub(super) fn header_controls(&self) -> Vec<(HistoryTarget, String, Rect, bool)> {
        let mut controls: Vec<_> = self
            .sources
            .controls()
            .chain(self.content.controls())
            .collect();
        if self.menu.open() {
            return self.menu.controls();
        }
        if self.menu.displayed() {
            controls.retain(|(target, _, _, _)| !matches!(target, HistoryTarget::Filter(_)));
            controls.extend(self.menu.controls());
        }
        for button in self.header_buttons() {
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
