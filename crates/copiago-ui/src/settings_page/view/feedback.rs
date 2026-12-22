use super::*;
use crate::composition::TextMeasurer;

#[derive(Clone, PartialEq)]
pub struct SettingsLayout {
    pub(super) lines: Vec<(String, bool)>,
    activity: Option<String>,
    driver: Option<DriverState>,
    connected: bool,
    help: bool,
    pub(super) height: f32,
    header: f32,
    pub(super) viewport: Rect,
    pub(super) inline: bool,
    pub(super) scroll_all: bool,
}

impl SettingsLayout {
    pub fn measure(
        state: &SettingsState,
        screen: SettingsScreen,
        available_height: f32,
    ) -> Result<Self> {
        let measure = TextMeasurer::new()?;
        let connection = state.connection();
        let phase = connection.phase;
        let guide = screen == SettingsScreen::PairingGuide;
        let driver =
            (guide && !connection.pairing_complete() && connection.driver != DriverState::Ready)
                .then_some(connection.driver);
        let language = state.language();
        let mut messages = Vec::new();
        let mut add = |value: String, warning| {
            if !value.is_empty() && !messages.iter().any(|(text, _)| text == &value) {
                messages.push((value, warning));
            }
        };
        let default = connection.default_detail();
        let detail = connection.detail.as_ref().unwrap_or(&default);
        if let Some(reason) = state.diagnosis() {
            add(reason.render(language).into_owned(), true);
        }
        if let Some(hint) = state.retry_hint() {
            add(hint.render(language).into_owned(), true);
        } else if (state.diagnosis().is_none() || connection.detail.is_some())
            && !(guide
                && connection.pairing_complete()
                && matches!(phase, ConnectionPhase::Connected { .. }))
            && (guide_detail_visible(state) || !guide && connection.device.is_some())
            && !(phase.busy() && detail == &default)
        {
            add(
                detail.render(language).into_owned(),
                !phase.busy() && !matches!(phase, ConnectionPhase::Connected { .. }),
            );
        }
        if guide && phase == ConnectionPhase::DeveloperMode && connection.detail.is_none() {
            add(tr!(language, guide::DEVELOPER_HELP).into_owned(), true);
        }
        if let Some(error) = state.repair_error() {
            add(error.render(language).into_owned(), true);
        }
        if let Some(notice) = state.notice() {
            add(notice.render(language).into_owned(), true);
        }
        if let Some(driver) = driver {
            add(tr!(language, guide::driver_help(driver)).into_owned(), true);
        }
        let activity = if state.connection_status() == Status::Reconnecting {
            Some(tr!(language, "正在重连").into_owned())
        } else if phase == ConnectionPhase::Waiting {
            Some(tr!(language, "等待下一次自动重试").into_owned())
        } else if phase.busy() {
            Some(default.render(language).into_owned())
        } else {
            None
        };
        let mut lines = Vec::new();
        for (message, warn) in messages {
            let wrapped = measure.lines(&message, INNER - 8.0, Font::Regular, 12.0)?;
            lines.extend(wrapped.into_iter().map(|line| (line, warn)));
        }
        let help = guide && (connection.needs_help() || state.retry_hint().is_some());
        let connected = matches!(phase, ConnectionPhase::Connected { .. });
        let header = lines.len() as f32 * 18.0
            + if activity.is_some() {
                34.0
            } else if connected {
                8.0
            } else {
                0.0
            }
            + if driver.is_some() { 40.0 } else { 0.0 }
            + if help { 40.0 } else { 0.0 };
        let header = if header > 0.0 { header + 8.0 } else { 0.0 };
        // Same height as the panel. Status lines take room from the scrolled
        // settings below them rather than making the popup taller.
        let height = crate::panel::popup_height(available_height);
        let footer = if guide { 75.0 } else { 62.0 };
        // In a very small work area a single scroll surface starts with the errors.
        // There is never a second scroll area inside the pairing steps.
        // Reserve enough room for a full action button and the adjacent text.
        let scroll_all = height < 64.0 + footer + 64.0;
        let inline = 64.0 + header + footer + 64.0 > height;
        let viewport = if scroll_all {
            Rect::new(0.0, 0.0, WIDTH, height)
        } else {
            let top = 64.0 + if inline { 0.0 } else { header };
            Rect::new(0.0, top, WIDTH, height - footer - top)
        };
        Ok(Self {
            lines,
            activity,
            connected,
            driver,
            help,
            height,
            header,
            viewport,
            inline,
            scroll_all,
        })
    }

    pub(super) fn activity(&self) -> Option<&str> {
        self.activity.as_deref()
    }

    /// True when the two layouts place the same feedback lines and differ only in their
    /// text, as download or connection progress does several times a second.
    pub(super) fn same_frame(&self, other: &Self) -> bool {
        self.lines.len() == other.lines.len()
            && self
                .lines
                .iter()
                .zip(&other.lines)
                .all(|((_, a), (_, b))| a == b)
            && self.activity.is_some() == other.activity.is_some()
            && self.driver == other.driver
            && self.connected == other.connected
            && self.help == other.help
            && self.height == other.height
            && self.header == other.header
            && self.viewport == other.viewport
            && self.inline == other.inline
            && self.scroll_all == other.scroll_all
    }

    pub fn bounds(&self) -> PopupBounds {
        PopupBounds::new(WIDTH, self.height, 24.0)
    }
}

impl Builder<'_> {
    pub(super) fn feedback(&mut self, layout: &SettingsLayout) -> Result<f32> {
        let scrolled = layout.inline;
        let mut y = if scrolled && !layout.scroll_all {
            0.0
        } else {
            60.0
        };
        for (line, warning) in &layout.lines {
            let label = LiveLabel::new(
                self.scene,
                self.target(scrolled),
                Rect::new(PAD + 2.0, y, INNER - 4.0, 18.0),
                line,
                (Font::Regular, 12.0),
                if *warning {
                    self.scene.theme().disconnected.text
                } else {
                    self.scene.theme().muted
                },
            )?;
            self.body.live_lines.push(label);
            y += 18.0;
        }
        if let Some(activity) = &layout.activity {
            let label = LiveLabel::new(
                self.scene,
                self.target(scrolled),
                Rect::new(PAD + 2.0, y, INNER - 4.0, 18.0),
                activity,
                (Font::Regular, 12.0),
                self.scene.theme().muted,
            )?;
            self.body.live_activity = Some(label);
            self.add_progress(y + 22.0, scrolled)?;
            y += 34.0;
        } else if layout.connected {
            self.add_progress(y, scrolled)?;
            y += 8.0;
        }
        if let Some(driver) = layout.driver {
            self.driver_buttons(driver, y + 4.0, scrolled)?;
            y += 40.0;
        }
        if layout.help {
            self.help_row(y + 4.0, scrolled)?;
        }
        Ok(if layout.scroll_all {
            64.0 + layout.header
        } else if scrolled {
            layout.header
        } else {
            0.0
        })
    }
}
