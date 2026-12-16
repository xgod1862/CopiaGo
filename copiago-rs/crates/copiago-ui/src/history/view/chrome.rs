use std::{borrow::Cow, time::Instant};

use copiago_core::{
    history::Source,
    i18n::{Language, Message, tr},
};
use windows::{
    UI::{Color, Composition::ContainerVisual},
    core::Result,
};
use windows_numerics::Vector2;

use crate::{
    animation::{Animator, Tween},
    components::{
        Button, ButtonStyle, Interaction, LiveLabel, Rect, ScrollView, Theme, center, text, xy,
    },
    composition::{PopupScene, rgb, rounded_rectangle},
};

use super::*;
use crate::history::{FileHint, FileHintAction, FileResult, FileRetry, HistoryOffer};
mod file_hint;

#[derive(Clone, PartialEq)]
pub(super) struct ChromeState {
    pub(super) tab: Source,
    language: Language,
    phone_count: usize,
    pc_count: usize,
    enabled: bool,
    clear: bool,
    pub(super) detail: Vec<String>,
    pub(super) activity: Option<String>,
    tone: StatusTone,
    retry_width: Option<f32>,
    retry_enabled: bool,
    upload_id: Option<u64>,
    awaiting_receipt: bool,
    pub(super) result: Option<FileResult>,
    result_lines: Vec<String>,
    pub(super) copied: bool,
    pub(super) file_hint: Option<(FileHint, f32)>,
    offer: Option<HistoryOffer>,
    offer_lines: Vec<String>,
    footer_lines: Vec<String>,
    update: Option<crate::settings_page::UpdateState>,
}

impl ChromeState {
    pub(super) fn new(page: &HistoryPage, measure: &TextMeasurer) -> Result<Self> {
        let language = page.language;
        let value = page
            .status
            .detail
            .as_ref()
            .map_or(Cow::Borrowed(""), |detail| detail.render(language));
        let hide = value.is_empty()
            || (page.status.tone == StatusTone::Success
                && value.starts_with(tr!(language, "已连接").as_ref()));
        let uploading = page.status.upload_id.is_some();
        let retry_width =
            if !hide && (uploading || page.status.can_retry || page.status.retry_hint.is_some()) {
                Some(
                    measure
                        .width(
                            &tr!(
                                language,
                                if page.status.awaiting_receipt {
                                    "停止等待"
                                } else if uploading {
                                    "取消发送"
                                } else {
                                    "继续连接"
                                }
                            ),
                            Font::Regular,
                            NOTE_SIZE,
                        )?
                        .ceil()
                        + 24.0,
                )
            } else {
                None
            };
        let activity = match page.status.progress {
            ProgressState::Waiting => Some("等待下一次自动重试"),
            ProgressState::Indeterminate if page.status.retry_hint.is_some() => {
                Some("正在重新连接…")
            }
            _ => None,
        }
        .map(|caption| tr!(language, caption).into_owned());
        let mut detail = if hide {
            Vec::new()
        } else {
            let width = INNER - retry_width.map_or(0.0, |w| w + 8.0);
            // Instructions such as enabling Developer Mode need three lines; never cut them off.
            measure.lines(&value, width - 4.0, Font::Regular, NOTE_SIZE)?
        };
        if let Some(hint) = &page.status.retry_hint {
            let hint = hint.render(language);
            if !value.starts_with(hint.as_ref()) {
                let width = INNER - retry_width.map_or(0.0, |w| w + 8.0);
                let mut lines = measure.lines(&hint, width - 4.0, Font::Regular, NOTE_SIZE)?;
                lines.append(&mut detail);
                detail = lines;
            }
        }
        // Transfers alternate between short receipt messages and two-line
        // progress. Keep both live labels so each item updates in place,
        // instead of moving the tabs and crossfading the entire panel.
        if uploading && detail.len() == 1 {
            detail.push(String::new());
        }
        let offer_lines = if let Some(offer) = page.current_offer() {
            measure.lines(
                &offer.reason.render(language),
                INNER - 32.0,
                Font::Regular,
                NOTE_SIZE,
            )?
        } else {
            Vec::new()
        };
        let mut state = Self {
            tab: page.tab,
            language,
            phone_count: page.phone.records.len(),
            pc_count: page.pc.records.len(),
            enabled: page.list(page.tab).enabled,
            clear: page.clear_until.is_some(),
            detail,
            tone: page.status.tone,
            activity,
            retry_enabled: uploading || page.status.can_retry,
            upload_id: page.status.upload_id,
            awaiting_receipt: page.status.awaiting_receipt,
            result: page.status.file_result.clone(),
            result_lines: match &page.status.file_result {
                Some(result) => measure.lines(
                    &result.notice.render(language),
                    INNER - 4.,
                    Font::Regular,
                    NOTE_SIZE,
                )?,
                None => Vec::new(),
            },
            copied: page.status.copied,
            retry_width,
            file_hint: None,
            offer: page.current_offer().cloned(),
            update: page.update.clone(),
            offer_lines,
            footer_lines: Vec::new(),
        };
        let count = state.count(state.tab);
        let clear_width = if count == 0 {
            0.0
        } else {
            button_width(
                measure,
                &tr!(
                    language,
                    if state.clear {
                        "确认清空"
                    } else {
                        "清空"
                    }
                ),
                28.0,
            )? + 8.0
        };
        state.footer_lines = measure.lines(
            &state.footer_note(),
            INNER - 8.0 - clear_width,
            Font::Regular,
            NOTE_SIZE,
        )?;
        Ok(state)
    }

    fn footer_note(&self) -> Cow<'_, str> {
        let language = self.language;
        let count = self.count(self.tab);
        if let Some(update) = &self.update {
            crate::history::update_note(language, update)
        } else if self.enabled && count != 0 {
            tr!(language, "{count} 条 · 加密保存在本机", count = count)
        } else if self.enabled {
            tr!(language, "已开启 · 加密保存在本机")
        } else {
            tr!(
                language,
                if self.tab == Source::Phone {
                    "未保留 iPhone 剪贴板历史"
                } else {
                    "未保留电脑剪贴板历史"
                }
            )
        }
    }

    /// True when the two states draw the same chrome apart from progress text and the
    /// transfer percentage, which [`Chrome::update_live`] changes in place.
    pub(super) fn same_frame(&self, other: &Self) -> bool {
        fn frame(state: &ChromeState) -> ChromeState {
            let mut state = state.clone();
            state.detail.iter_mut().for_each(String::clear);
            state.offer_lines.iter_mut().for_each(String::clear);
            if let Some(offer) = &mut state.offer {
                offer.reason = Message::new("");
                offer.percent = None;
            }
            state
        }
        frame(self) == frame(other)
    }

    pub(super) fn result_height(&self) -> f32 {
        if self.result.is_some() {
            self.result_lines.len() as f32 * 18. + 42.
        } else {
            0.
        }
    }

    pub(super) fn footer_height(&self) -> f32 {
        (self.footer_lines.len() as f32 * 18.0).max(32.0) + 30.0
    }

    pub(super) fn offer_height(&self) -> f32 {
        self.offer.as_ref().map_or(0.0, |offer| {
            56.0 + self.offer_lines.len() as f32 * 18.0 + if offer.busy { 24.0 } else { 46.0 }
        })
    }

    fn count(&self, source: Source) -> usize {
        match source {
            Source::Phone => self.phone_count,
            Source::Pc => self.pc_count,
        }
    }
}

struct Control {
    target: HistoryTarget,
    bounds: Rect,
    clipped: bool,
    button: Option<Button>,
}

pub(super) struct Chrome {
    pub(super) frame: ContainerVisual,
    pub(super) scrolled: ContainerVisual,
    pub(super) state: ChromeState,
    pub(super) inline_height: f32,
    pub(super) footer_top: f32,
    controls: Vec<Control>,
    detail_labels: Vec<LiveLabel>,
    offer_labels: Vec<LiveLabel>,
    /// The layer holding the transfer bar's fill, and the bar's track.
    offer_fill: Option<(ContainerVisual, Rect)>,
    /// The file card, drawn in its own layer inside `scrolled`.
    offer_card: Option<ContainerVisual>,
}

impl Chrome {
    /// Detaches the file card when `next` no longer shows this offer, so the caller can
    /// fade it out at once instead of leaving it under the chrome crossfade.
    pub(super) fn take_departing_offer(
        &mut self,
        next: &ChromeState,
    ) -> Result<Option<ContainerVisual>> {
        let id = |state: &ChromeState| state.offer.as_ref().map(|offer| offer.id);
        if id(&self.state).is_none() || id(&self.state) == id(next) {
            return Ok(None);
        }
        let Some(card) = self.offer_card.take() else {
            return Ok(None);
        };
        self.scrolled.Children()?.Remove(&card)?;
        Ok(Some(card))
    }

    pub(super) fn new(
        scene: &PopupScene,
        animator: &Animator,
        layout: &HistoryLayout,
        previous_tab: Source,
    ) -> Result<Self> {
        let mut chrome = Self {
            frame: scene.compositor().CreateContainerVisual()?,
            scrolled: scene.compositor().CreateContainerVisual()?,
            state: layout.state.clone(),
            inline_height: layout.inline_height,
            footer_top: layout.footer_top(),
            controls: Vec::new(),
            detail_labels: Vec::new(),
            offer_labels: Vec::new(),
            offer_fill: None,
            offer_card: None,
        };
        let style = &layout.state;
        let language = style.language;
        label(
            scene,
            chrome.layer(layout.scroll_all),
            Rect::new(PAD, 16.0, 160.0, 36.0),
            &tr!(language, "剪贴板"),
            (Font::Bold, 20.0),
            LIGHT_THEME.ink,
            false,
        )?;
        let bounds = Rect::new(WIDTH - PAD - 32.0, 18.0, 32.0, 32.0);
        let button = Button::icon(
            scene,
            bounds,
            ButtonStyle::Neutral,
            '\u{E9E9}',
            16.0,
            &LIGHT_THEME,
        )?;
        let settings = HistoryTarget::Action(HistoryAction::OpenSettings);
        chrome.button(button, Some(settings), layout.scroll_all)?;
        let detail_width = INNER - style.retry_width.map_or(0.0, |width| width + 8.0);
        let tone = match style.tone {
            StatusTone::Muted => LIGHT_THEME.muted,
            StatusTone::Success => LIGHT_THEME.connected.text,
            StatusTone::Warning => LIGHT_THEME.disconnected.text,
        };
        let scrolls = layout.scrolls_feedback();
        let top = if scrolls && !layout.scroll_all {
            4.0
        } else {
            61.0
        };
        if let Some(result) = &style.result {
            let color = match result.tone {
                StatusTone::Success => LIGHT_THEME.connected.text,
                StatusTone::Warning => LIGHT_THEME.disconnected.text,
                StatusTone::Muted => LIGHT_THEME.muted,
            };
            for (index, line) in style.result_lines.iter().enumerate() {
                label(
                    scene,
                    chrome.layer(scrolls),
                    Rect::new(PAD, top + index as f32 * 18., INNER, 18.),
                    line,
                    (Font::Regular, NOTE_SIZE),
                    color,
                    false,
                )?;
            }
            let mut x = PAD;
            let mut actions = Vec::new();
            match result.retry {
                Some(FileRetry::Item(i, multiple)) => {
                    if multiple {
                        actions.push((
                            HistoryAction::SelectItem(result.id, false),
                            "上一项",
                            ButtonStyle::Neutral,
                        ));
                        actions.push((
                            HistoryAction::SelectItem(result.id, true),
                            "下一项",
                            ButtonStyle::Neutral,
                        ));
                    }
                    actions.push((
                        HistoryAction::RetryItem(result.id, i),
                        "重试此项",
                        ButtonStyle::Tinted,
                    ));
                }
                Some(retry) => actions.push((
                    HistoryAction::RetryFile(result.id),
                    if retry == FileRetry::Zip {
                        "改发 ZIP"
                    } else {
                        "重试"
                    },
                    ButtonStyle::Tinted,
                )),
                None => {}
            }
            actions.push((
                HistoryAction::DismissFile(result.id),
                "关闭",
                ButtonStyle::Neutral,
            ));
            for (action, source, kind) in actions {
                let title = tr!(language, source);
                let width = button_width(&layout.measure, &title, 24.)?;
                let bounds = Rect::new(x, top + style.result_height() - 37., width, 28.);
                let button = Button::text(scene, bounds, kind, &title, &LIGHT_THEME)?;
                chrome.button(button, Some(HistoryTarget::Action(action)), scrolls)?;
                x += width + 8.;
            }
        }
        let top = top + style.result_height();
        for (index, line) in style.detail.iter().enumerate() {
            let label = LiveLabel::new(
                scene,
                chrome.layer(scrolls),
                Rect::new(PAD, top + index as f32 * 18.0, detail_width, 18.0),
                line,
                (Font::Regular, NOTE_SIZE),
                tone,
            )?;
            chrome.detail_labels.push(label);
        }
        if let Some(width) = style.retry_width {
            let button = Button::text(
                scene,
                Rect::new(WIDTH - PAD - width, top - 3.0, width, 26.0),
                ButtonStyle::Neutral,
                &tr!(
                    language,
                    if style.awaiting_receipt {
                        "停止等待"
                    } else if style.upload_id.is_some() {
                        "取消发送"
                    } else {
                        "继续连接"
                    }
                ),
                &LIGHT_THEME,
            )?
            .with_enabled(style.retry_enabled)?;
            chrome.button(
                button,
                style.retry_enabled.then_some(HistoryTarget::Action(
                    style
                        .upload_id
                        .map_or(HistoryAction::Retry, HistoryAction::CancelUpload),
                )),
                scrolls,
            )?;
        }
        if style.copied {
            label(
                scene,
                if scrolls {
                    &chrome.scrolled
                } else {
                    &chrome.frame
                },
                Rect::new(PAD, top + style.detail.len() as f32 * 18.0, INNER, 18.0),
                &tr!(language, "已复制"),
                (Font::Semibold, NOTE_SIZE),
                LIGHT_THEME.connected.text,
                false,
            )?;
        }
        if let Some(caption) = &style.activity {
            label(
                scene,
                if scrolls {
                    &chrome.scrolled
                } else {
                    &chrome.frame
                },
                Rect::new(PAD, layout.feedback_bottom() - 37.0, INNER, 18.0),
                caption,
                (Font::Regular, NOTE_SIZE),
                LIGHT_THEME.muted,
                false,
            )?;
        }
        chrome.tabs(scene, animator, layout, previous_tab)?;
        chrome.footer(scene, layout)?;
        if let Some((hint, top)) = style.file_hint {
            chrome.file_hint(scene, &layout.measure, hint, top)?;
        }
        if let Some(offer) = &style.offer {
            chrome.offer(scene, &layout.measure, offer)?;
        } else if style.count(style.tab) == 0 {
            chrome.empty(scene, &layout.measure)?;
        }
        Ok(chrome)
    }

    /// Applies a state that differs only in progress text or percentage (see
    /// [`ChromeState::same_frame`]) without rebuilding or crossfading the chrome.
    pub(super) fn update_live(&mut self, scene: &PopupScene, state: &ChromeState) -> Result<()> {
        for (label, line) in self.detail_labels.iter_mut().zip(&state.detail) {
            label.set(scene, line)?;
        }
        for (label, line) in self.offer_labels.iter_mut().zip(&state.offer_lines) {
            label.set(scene, line)?;
        }
        let percent = |state: &ChromeState| state.offer.as_ref().and_then(|offer| offer.percent);
        if let Some((layer, track)) = &self.offer_fill
            && percent(&self.state) != percent(state)
        {
            layer.Children()?.RemoveAll()?;
            progress_fill(scene, layer, *track, percent(state))?;
        }
        self.state = state.clone();
        Ok(())
    }

    fn layer(&self, scrolled: bool) -> &ContainerVisual {
        if scrolled {
            &self.scrolled
        } else {
            &self.frame
        }
    }

    fn button(
        &mut self,
        button: Button,
        target: Option<HistoryTarget>,
        clipped: bool,
    ) -> Result<()> {
        let parent = if clipped {
            self.scrolled.clone()
        } else {
            self.frame.clone()
        };
        self.button_in(&parent, button, target, clipped)
    }

    fn button_in(
        &mut self,
        parent: &ContainerVisual,
        button: Button,
        target: Option<HistoryTarget>,
        clipped: bool,
    ) -> Result<()> {
        parent.Children()?.InsertAtTop(button.visual())?;
        if let Some(target) = target {
            self.controls.push(Control {
                target,
                bounds: button.bounds(),
                clipped,
                button: Some(button),
            });
        }
        Ok(())
    }

    pub(super) fn hit(
        &self,
        point: Vector2,
        scroll: &ScrollView,
        now: Instant,
    ) -> Option<HistoryTarget> {
        self.controls.iter().rev().find_map(|control| {
            let point = if control.clipped {
                if !scroll
                    .layout()
                    .fully_visible(control.bounds, scroll.offset_at(now))
                {
                    return None;
                }
                scroll.content_point(point, now)?
            } else {
                point
            };
            control.bounds.contains(point).then_some(control.target)
        })
    }

    pub(super) fn controls(&self, scroll: &ScrollView, now: Instant) -> Vec<HistoryControl> {
        let language = self.state.language;
        self.controls
            .iter()
            .map(|control| {
                let source = match control.target {
                    HistoryTarget::Tab(Source::Phone) => "iPhone",
                    HistoryTarget::Tab(Source::Pc) => "电脑",
                    HistoryTarget::Action(action) => match action {
                        HistoryAction::ChooseFiles => "发送文件",
                        HistoryAction::RetryFile(_)
                            if self.state.result.as_ref().and_then(|r| r.retry)
                                == Some(FileRetry::Zip) =>
                        {
                            "改发 ZIP"
                        }
                        HistoryAction::RetryFile(_) => "重试",
                        HistoryAction::SelectItem(_, false) => "上一项",
                        HistoryAction::SelectItem(_, true) => "下一项",
                        HistoryAction::RetryItem(..) => "重试此项",
                        HistoryAction::DismissFile(_) => "关闭",
                        HistoryAction::FileHint(a) => file_hint::button_label(a),
                        HistoryAction::OpenSettings => "连接与设置",
                        HistoryAction::OpenUpdate => "发现新版本 {version}，点击查看",
                        HistoryAction::Retry => "继续连接",
                        HistoryAction::CancelUpload(_) if self.state.awaiting_receipt => "停止等待",
                        HistoryAction::CancelUpload(_) => "取消发送",
                        HistoryAction::Clear(_) if self.state.clear => "确认清空",
                        HistoryAction::Clear(_) => "清空",
                        HistoryAction::Enable(Source::Phone) => "开启 iPhone 剪贴板历史",
                        HistoryAction::Enable(Source::Pc) => "开启电脑剪贴板历史",
                        HistoryAction::RespondToOffer { accept: true, .. } => "同步到电脑",
                        HistoryAction::RespondToOffer { accept: false, .. } => "忽略",
                        HistoryAction::Copy(_)
                        | HistoryAction::Send(_)
                        | HistoryAction::Delete(_) => {
                            unreachable!("row actions are published by the history view")
                        }
                    },
                    HistoryTarget::Row(_) => unreachable!("rows are published by the history view"),
                };
                let label = match &self.state.update {
                    Some(update)
                        if control.target == HistoryTarget::Action(HistoryAction::OpenUpdate) =>
                    {
                        crate::history::update_note(language, update)
                    }
                    _ => tr!(language, source),
                };
                let bounds = if control.clipped {
                    scroll
                        .layout()
                        .visible_bounds(control.bounds, scroll.offset_at(now))
                } else {
                    Some(control.bounds)
                };
                HistoryControl {
                    target: control.target,
                    label: label.into_owned(),
                    bounds,
                }
            })
            .collect()
    }

    pub(super) fn scrolled_bounds(&self, target: HistoryTarget) -> Option<Rect> {
        self.controls
            .iter()
            .find(|control| control.clipped && control.target == target)
            .map(|control| control.bounds)
    }

    pub(super) fn interact(
        &mut self,
        animator: &Animator,
        state: impl Fn(HistoryTarget) -> Interaction,
    ) -> Result<()> {
        for control in &mut self.controls {
            if let Some(button) = &mut control.button {
                button.set_interaction(animator, state(control.target))?;
            }
        }
        Ok(())
    }

    fn tabs(
        &mut self,
        scene: &PopupScene,
        animator: &Animator,
        layout: &HistoryLayout,
        previous: Source,
    ) -> Result<()> {
        let y = layout.tabs_top();
        let title = tr!(self.state.language, "发送文件");
        let width = button_width(&layout.measure, &title, 26.)?;
        let bounds = Rect::new(WIDTH - PAD - width, y, width, 32.);
        let button = Button::text(scene, bounds, ButtonStyle::Tinted, &title, &LIGHT_THEME)?;
        self.button(
            button,
            Some(HistoryTarget::Action(HistoryAction::ChooseFiles)),
            layout.scroll_all,
        )?;
        let tabs_width = INNER - width - 8.;
        shape(
            scene,
            self.layer(layout.scroll_all),
            Rect::new(PAD, y, tabs_width, 32.0),
            16.0,
            LIGHT_THEME.control,
        )?;
        let x = |tab| {
            PAD + if tab == Source::Phone {
                0.0
            } else {
                tabs_width / 2.0
            }
        };
        let indicator = rounded_rectangle(
            scene.compositor(),
            Vector2::new(tabs_width / 2.0 - 6.0, 26.0),
            13.0,
            LIGHT_THEME.white,
        )?;
        indicator.visual.SetOffset(xy(x(previous) + 3.0, y + 3.0))?;
        self.layer(layout.scroll_all)
            .Children()?
            .InsertAtTop(&indicator.visual)?;
        animator.offset(
            &indicator.visual,
            xy(x(self.state.tab) + 3.0, y + 3.0),
            Tween::new(280),
        )?;
        for (tab, name) in [(Source::Phone, "iPhone"), (Source::Pc, "电脑")] {
            let name = tr!(self.state.language, name);
            let count = self.state.count(tab);
            let name = if count == 0 {
                name
            } else {
                Cow::Owned(format!("{name} · {count}"))
            };
            let selected = self.state.tab == tab;
            let bounds = Rect::new(x(tab), y, tabs_width / 2.0, 32.0);
            label(
                scene,
                self.layer(layout.scroll_all),
                bounds,
                &name,
                (
                    if selected {
                        Font::Semibold
                    } else {
                        Font::Regular
                    },
                    12.5,
                ),
                if selected {
                    LIGHT_THEME.ink
                } else {
                    LIGHT_THEME.muted
                },
                true,
            )?;
            self.controls.push(Control {
                target: HistoryTarget::Tab(tab),
                bounds,
                clipped: layout.scroll_all,
                button: None,
            });
        }
        Ok(())
    }

    fn footer(&mut self, scene: &PopupScene, layout: &HistoryLayout) -> Result<()> {
        let state = &layout.state;
        let language = state.language;
        let count = state.count(state.tab);
        let top = layout.footer_top() + 12.0;
        let mut right = WIDTH - PAD;
        if count != 0 {
            let value = tr!(
                language,
                if state.clear {
                    "确认清空"
                } else {
                    "清空"
                }
            );
            let width = button_width(&layout.measure, &value, 28.0)?;
            let theme = if state.clear {
                Theme {
                    control: LIGHT_THEME.danger_tint,
                    soft_ink: LIGHT_THEME.danger,
                    control_hover: LIGHT_THEME.danger_tint,
                    ..LIGHT_THEME
                }
            } else {
                LIGHT_THEME
            };
            let button = Button::text(
                scene,
                Rect::new(right - width, top, width, 32.0),
                ButtonStyle::Neutral,
                &value,
                &theme,
            )?;
            self.button(
                button,
                Some(HistoryTarget::Action(HistoryAction::Clear(state.tab))),
                layout.scroll_all,
            )?;
            right -= width + 8.0;
        }
        let is_link = state.update.is_some();
        let width = right - PAD - 4.0;
        let text_height = state.footer_lines.len() as f32 * 18.0;
        let y = top + (32.0 - text_height).max(0.0) / 2.0;
        for (index, line) in state.footer_lines.iter().enumerate() {
            label(
                scene,
                self.layer(layout.scroll_all),
                Rect::new(PAD + 4.0, y + index as f32 * 18.0, width, 18.0),
                line,
                (Font::Regular, NOTE_SIZE),
                if is_link {
                    LIGHT_THEME.accent
                } else {
                    LIGHT_THEME.muted
                },
                false,
            )?;
        }
        if is_link {
            self.controls.push(Control {
                target: HistoryTarget::Action(HistoryAction::OpenUpdate),
                bounds: Rect::new(PAD, top, width, text_height.max(32.0)),
                clipped: layout.scroll_all,
                button: None,
            });
        }
        Ok(())
    }

    fn offer(
        &mut self,
        scene: &PopupScene,
        measure: &TextMeasurer,
        offer: &HistoryOffer,
    ) -> Result<()> {
        let language = self.state.language;
        // Its own layer, so the card can leave on its own when the transfer ends.
        let card = scene.compositor().CreateContainerVisual()?;
        self.scrolled.Children()?.InsertAtTop(&card)?;
        self.offer_card = Some(card.clone());
        let top = self.inline_height;
        shape(
            scene,
            &card,
            Rect::new(PAD, top + 4.0, INNER, self.state.offer_height()),
            16.0,
            rgb(240, 214, 170),
        )?;
        shape(
            scene,
            &card,
            Rect::new(
                PAD + 1.0,
                top + 5.0,
                INNER - 2.0,
                self.state.offer_height() - 2.0,
            ),
            15.0,
            LIGHT_THEME.file_tint,
        )?;
        let tile = Rect::new(PAD + 12.0, top + 16.0, 36.0, 36.0);
        shape(scene, &card, tile, 10.0, LIGHT_THEME.white)?;
        let color = LIGHT_THEME.disconnected.text;
        icon(scene, &card, tile, '\u{E7C3}', 18.0, color)?;
        label(
            scene,
            &card,
            Rect::new(PAD + 60.0, top + 15.0, INNER - 74.0, 20.0),
            &offer.name,
            (Font::Semibold, TEXT_SIZE),
            LIGHT_THEME.ink,
            false,
        )?;
        label(
            scene,
            &card,
            Rect::new(PAD + 60.0, top + 34.0, INNER - 74.0, 20.0),
            &offer.metadata,
            (Font::Regular, NOTE_SIZE),
            LIGHT_THEME.muted,
            false,
        )?;
        for (index, line) in self.state.offer_lines.iter().enumerate() {
            let label = LiveLabel::new(
                scene,
                &card,
                Rect::new(
                    PAD + 14.0,
                    top + 54.0 + index as f32 * 18.0,
                    INNER - 28.0,
                    18.0,
                ),
                line,
                (Font::Regular, NOTE_SIZE),
                color,
            )?;
            self.offer_labels.push(label);
        }
        let actions_y = top + 60.0 + self.state.offer_lines.len() as f32 * 18.0;
        if offer.busy {
            let track = Rect::new(PAD + 14.0, actions_y, INNER - 28.0, 5.0);
            shape(scene, &card, track, 2.5, LIGHT_THEME.tint)?;
            let layer = scene.compositor().CreateContainerVisual()?;
            card.Children()?.InsertAtTop(&layer)?;
            progress_fill(scene, &layer, track, offer.percent)?;
            self.offer_fill = Some((layer, track));
            return Ok(());
        }
        let mut right = WIDTH - PAD - 12.0;
        for (accept, text, style) in [
            (true, "同步到电脑", ButtonStyle::Primary),
            (false, "忽略", ButtonStyle::Neutral),
        ] {
            let value = tr!(language, text);
            let width = button_width(measure, &value, 28.0)?;
            let button = Button::text(
                scene,
                Rect::new(right - width, actions_y, width, 30.0),
                style,
                &value,
                &LIGHT_THEME,
            )?;
            let action = HistoryAction::RespondToOffer {
                id: offer.id,
                accept,
            };
            self.button_in(&card, button, Some(HistoryTarget::Action(action)), true)?;
            right -= width + 8.0;
        }
        Ok(())
    }

    fn empty(&mut self, scene: &PopupScene, measure: &TextMeasurer) -> Result<()> {
        let top = self.inline_height;
        let state = &self.state;
        let language = state.language;
        let (title, hint, enable) = match (state.tab, state.enabled) {
            (Source::Phone, true) => (
                "等待从 iPhone 同步",
                "在 iPhone 上复制的文字和图片会出现在这里",
                None,
            ),
            (Source::Phone, false) => (
                "iPhone 剪贴板历史未开启",
                "开启后加密保存之后从手机收到的内容，可在设置中随时关闭",
                Some("开启 iPhone 剪贴板历史"),
            ),
            (Source::Pc, true) => (
                "等待你在电脑上复制",
                "在电脑上复制的文字、图片和文件会出现在这里",
                None,
            ),
            (Source::Pc, false) => (
                "电脑剪贴板历史未开启",
                "开启后记录文字、图片和本机文件位置",
                Some("开启电脑剪贴板历史"),
            ),
        };
        let tile = Rect::new(WIDTH / 2.0 - 28.0, top + 48.0, 56.0, 56.0);
        shape(scene, &self.scrolled, tile, 28.0, LIGHT_THEME.tint)?;
        icon(
            scene,
            &self.scrolled,
            tile,
            '\u{E77F}',
            26.0,
            LIGHT_THEME.accent,
        )?;
        label(
            scene,
            &self.scrolled,
            Rect::new(PAD, top + 120.0, INNER, 24.0),
            &tr!(language, title),
            (Font::Semibold, 14.0),
            LIGHT_THEME.ink,
            true,
        )?;
        let width = WIDTH - 4.0 * PAD;
        let hint_lines =
            measure.lines(&tr!(language, hint), width - 4.0, Font::Regular, NOTE_SIZE)?;
        for (index, line) in hint_lines.iter().enumerate() {
            label(
                scene,
                &self.scrolled,
                Rect::new(PAD * 2.0, top + 148.0 + index as f32 * 20.0, width, 20.0),
                line,
                (Font::Regular, NOTE_SIZE),
                LIGHT_THEME.muted,
                true,
            )?;
        }
        if let Some(enable) = enable {
            let value = tr!(language, enable);
            let width = (measure.width(&value, Font::Semibold, 14.0)?.ceil() + 40.0).min(INNER);
            let bounds = Rect::new(
                (WIDTH - width) / 2.0,
                top + 168.0 + hint_lines.len() as f32 * 20.0,
                width,
                38.0,
            );
            let button = Button::text(scene, bounds, ButtonStyle::Primary, &value, &LIGHT_THEME)?;
            self.button(
                button,
                Some(HistoryTarget::Action(HistoryAction::Enable(state.tab))),
                true,
            )?;
        }
        Ok(())
    }
}

fn label(
    scene: &PopupScene,
    parent: &ContainerVisual,
    bounds: Rect,
    value: &str,
    (font, size): (Font, f32),
    color: Color,
    centered: bool,
) -> Result<()> {
    let surface = text(scene, value, font, size, bounds.width, color)?;
    if centered {
        center(&surface, bounds)?;
    } else {
        surface.visual.SetOffset(xy(
            bounds.x,
            bounds.y + (bounds.height - surface.size.Y) / 2.0,
        ))?;
    }
    parent.Children()?.InsertAtTop(&surface.visual)
}

fn button_width(measure: &TextMeasurer, value: &str, padding: f32) -> Result<f32> {
    Ok(measure.width(value, Font::Regular, 12.5)?.ceil() + padding)
}

fn icon(
    scene: &PopupScene,
    parent: &ContainerVisual,
    bounds: Rect,
    glyph: char,
    size: f32,
    color: Color,
) -> Result<()> {
    let sprite = scene.icon(glyph, size, color)?;
    center(&sprite, bounds)?;
    parent.Children()?.InsertAtTop(&sprite.visual)
}

fn progress_fill(
    scene: &PopupScene,
    layer: &ContainerVisual,
    track: Rect,
    percent: Option<u8>,
) -> Result<()> {
    if let Some(percent) = percent.filter(|&percent| percent != 0) {
        let width = track.width * f32::from(percent.min(100)) / 100.0;
        let fill = Rect::new(track.x, track.y, width, track.height);
        shape(
            scene,
            layer,
            fill,
            2.5_f32.min(width / 2.0),
            LIGHT_THEME.accent,
        )?;
    }
    Ok(())
}

fn shape(
    scene: &PopupScene,
    parent: &ContainerVisual,
    bounds: Rect,
    radius: f32,
    color: Color,
) -> Result<()> {
    let shape = rounded_rectangle(scene.compositor(), bounds.size(), radius, color)?;
    shape.visual.SetOffset(xy(bounds.x, bounds.y))?;
    parent.Children()?.InsertAtTop(&shape.visual)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistoryStatus;
    use copiago_core::i18n::message;

    #[test]
    fn batch_item_transitions_keep_the_live_labels_and_tab_positions() {
        let measure = TextMeasurer::new().unwrap();
        for language in [Language::ZhCn, Language::En] {
            let frame = |detail| {
                let mut page = HistoryPage::new(language);
                page.set_status(HistoryStatus {
                    upload_id: Some(9),
                    detail: Some(detail),
                    progress: ProgressState::Indeterminate,
                    ..Default::default()
                });
                ChromeState::new(&page, &measure).unwrap()
            };
            let waiting = frame(message!(
                "等待 iPhone 下载。请解锁手机，如提示连接，请点「允许」"
            ));
            for status in [
                message!("已发送，等待 iPhone 确认保存"),
                message!("正在发送到 iPhone…"),
                message!(
                    "发送中 {percent}% · {sent} / {total} · {speed}/秒",
                    percent = 75,
                    sent = "192 MB",
                    total = "256 MB",
                    speed = "23.5 MB"
                ),
            ] {
                let active = frame(message!(
                    "第 {item}/{total} 项 · {status}",
                    item = 105,
                    total = 128,
                    status = status
                ));
                assert!(waiting.same_frame(&active));
            }
        }
    }
}
