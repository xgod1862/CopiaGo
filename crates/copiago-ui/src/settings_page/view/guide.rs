use super::{
    form::{continue_label, version_label},
    *,
};
use crate::components::ButtonStyle;

const STEPS: [(&str, &str); 4] = [
    (
        "用数据线连接并解锁 iPhone",
        "使用 USB 数据线连接这台电脑，并保持手机解锁。",
    ),
    (
        "点「连接 iPhone」并信任此电脑",
        "手机弹出提示时点「信任」，并输入锁屏密码。",
    ),
    (
        "连接并检查 iPhone 服务",
        "请保持电脑联网、iPhone 解锁和数据线连接。",
    ),
    (
        "确认连接方式",
        "通过 USB 即可同步，确认已无线连接后可拔线。",
    ),
];

const PRIVACY: [(char, &str, &[&str]); 3] = [
    (
        '\u{E943}',
        "为什么需要开发者模式？",
        &[
            "用于调用苹果的系统剪贴板服务，",
            "实现双向同步，无需在手机上安装 App。",
        ],
    ),
    (
        '\u{E890}',
        "会访问哪些数据？",
        &[
            "仅用于设备连接、剪贴板同步和文件传输，",
            "不主动读取其他无关内容。",
        ],
    ),
    (
        '\u{EA18}',
        "我的数据安全吗？",
        &[
            "同步内容在已配对设备间加密直传，不经过云端。",
            "同一局域网内未配对的设备无法读取。",
            "无遥测，不上传个人内容。",
        ],
    ),
];
const TRUST_REMINDER: &str = "请仅与信任的电脑配对，不再使用时可随时关闭开发者模式。";

/// Shown after CopiaGo asked the phone to reveal the switch, which iOS hides until a
/// developer tool requests it.
pub(super) const DEVELOPER_HELP: &str = concat!(
    "打开 iPhone「设置 → 隐私与安全性」，在底部找到「开发者模式」并打开，按提示重启。",
    "重启后解锁，在弹窗中点「打开」，再点下方按钮。若仍没有该开关，可能是公司或学校管理的设备。"
);
const DRIVER_HELP: &str = "连接 iPhone 需要 Apple 组件，电脑历史不需要。选择安装后，Windows 包管理器将安装 Apple Mobile Device Support，并代表你接受其许可协议。";
const SERVICE_HELP: &str = "Apple 连接服务不可用或无法读取设备。修复将请求管理员权限，启动或重启该服务并恢复为自动启动，可能暂时中断其他 Apple 软件的设备连接。";
const USB_DRIVER_HELP: &str = "电脑检测到了 iPhone，但 Apple 的 USB 驱动没有正常工作。修复将请求管理员权限，为这台电脑重新安装 Apple 自带的驱动。";
const APPLE_DEVICES_HELP: &str = "这台电脑使用 Microsoft Store 版 Apple Devices，它的设备连接进程没有运行。打开 Apple Devices 即可启动它，不需要管理员权限，也不需要另外安装组件。";

pub(super) fn driver_help(driver: DriverState) -> &'static str {
    match driver {
        DriverState::ServiceUnavailable => SERVICE_HELP,
        DriverState::UsbDriver => USB_DRIVER_HELP,
        DriverState::AppleDevicesApp => APPLE_DEVICES_HELP,
        DriverState::Installing => "正在处理…",
        _ => DRIVER_HELP,
    }
}

impl Builder<'_> {
    pub(super) fn guide(&mut self, complete: bool, start: f32) -> Result<f32> {
        let (scene, language) = (self.scene, self.language);
        let title = tr!(
            language,
            if complete {
                "配对完成"
            } else {
                "连接 iPhone"
            }
        );
        label(
            scene,
            self.target(false),
            &title,
            Rect::new(PAD, 18.0, INNER - 90.0, 32.0),
            Font::Bold,
            20.0,
            self.scene.theme().ink,
        )?;
        for (position, glyph, source, action) in [
            (
                WIDTH - PAD - 72.0,
                '\u{E713}',
                "设置",
                SettingsAction::OpenSettings,
            ),
            (
                WIDTH - PAD - 32.0,
                '\u{E711}',
                "关闭",
                SettingsAction::Close,
            ),
        ] {
            let button = Button::icon(
                scene,
                Rect::new(position, 18.0, 32.0, 32.0),
                ButtonStyle::Neutral,
                glyph,
                16.0,
                self.scene.theme(),
            )?;
            self.add_button(
                button,
                tr!(language, source).into_owned(),
                action,
                false,
                ControlRole::Button,
            )?;
        }

        let connection = self.state.connection();
        let phase = connection.phase;
        let bottom = if complete {
            self.guide_done(start)?
        } else {
            self.guide_steps(phase, start)?
        };
        let (caption, action) = if complete {
            ("开始使用", SettingsAction::FinishPairing)
        } else if phase.busy() {
            ("正在连接…", SettingsAction::RequestPair)
        } else if phase.can_continue() {
            (continue_label(phase), SettingsAction::Retry)
        } else {
            ("连接 iPhone", SettingsAction::RequestPair)
        };
        let footer_bottom = if self.body.scroll_all {
            bottom + 75.0
        } else {
            self.body.height
        };
        let mut actions = vec![(caption, action, ButtonStyle::Primary)];
        if self.state.can_activate(SettingsAction::OpenPcHistory) {
            actions.push((
                "使用电脑历史",
                SettingsAction::OpenPcHistory,
                ButtonStyle::Tinted,
            ));
        }
        let stride = (INNER + 8.0) / actions.len() as f32;
        for (index, (caption, action, style)) in actions.into_iter().enumerate() {
            let title = tr!(language, caption).into_owned();
            let x = PAD + index as f32 * stride;
            let button = Button::text(
                scene,
                Rect::new(x, footer_bottom - 67.0, stride - 8.0, 44.0),
                style,
                &title,
                scene.theme(),
            )?;
            self.add_button(button, title, action, false, ControlRole::Button)?;
        }
        let version = scene.text(
            &version_label(self.state.version()),
            TextStyle {
                font: Font::Regular,
                size: 12.0,
                max_width: INNER,
                color: self.scene.theme().muted,
            },
        )?;
        center(&version, Rect::new(PAD, footer_bottom - 21.0, INNER, 19.0))?;
        self.target(false)
            .Children()?
            .InsertAtTop(&version.visual)?;
        Ok(if self.body.scroll_all {
            footer_bottom
        } else {
            bottom
        })
    }

    fn guide_steps(&mut self, phase: ConnectionPhase, start: f32) -> Result<f32> {
        let (scene, language) = (self.scene, self.language);
        let current = match phase {
            ConnectionPhase::Pairing => 1,
            ConnectionPhase::Connecting
            | ConnectionPhase::DeveloperMode
            | ConnectionPhase::RetryRequired => 2,
            _ => 0,
        };
        let width = INNER - 66.0;
        let description = self.measure.lines(
            &tr!(language, if current==0 && !self.state.phones.is_empty() && self.state.connection().device.is_none(){
                "用数据线连接新 iPhone 并解锁。添加后沿用当前同步设置，包括已允许的密码管理器内容。"
            }else{STEPS[current].1}),
            width - 4.0,
            Font::Regular,
            12.0,
        )?;
        let expansion = description.len() as f32 * 18.0 + 6.0;
        let mut steps = Vec::new();
        for (index, (title, _)) in STEPS.into_iter().enumerate() {
            let active = index == current;
            let font = if active {
                Font::Semibold
            } else {
                Font::Regular
            };
            let source = if active && phase == ConnectionPhase::DeveloperMode {
                "开启开发者模式并重启手机"
            } else {
                title
            };
            let lines = self
                .measure
                .lines(&tr!(language, source), width - 4.0, font, 13.5)?;
            let title_height = (lines.len() as f32 * 20.0 + 12.0).max(46.0);
            steps.push((lines, font, title_height));
        }
        let card_height = steps.iter().map(|(_, _, h)| h).sum::<f32>() + expansion + 12.0;
        background(
            scene,
            self.target(true),
            Rect::new(PAD, start + 2.0, INNER, card_height),
            16.0,
            self.scene.theme().card,
        )?;
        let mut y = start + 8.0;
        for (index, (titles, font, base_height)) in steps.into_iter().enumerate() {
            let active = index == current;
            let height = base_height + if active { expansion } else { 0.0 };
            if active {
                background(
                    scene,
                    self.target(true),
                    Rect::new(PAD + 6.0, y, INNER - 12.0, height),
                    12.0,
                    self.scene.theme().surface,
                )?;
            }
            self.step_number(index, current, y)?;
            let title_y = y + (base_height - titles.len() as f32 * 20.0) / 2.0;
            for (i, line) in titles.iter().enumerate() {
                label(
                    scene,
                    self.target(true),
                    line,
                    Rect::new(PAD + 54.0, title_y + i as f32 * 20.0, width, 20.0),
                    font,
                    13.5,
                    if index < current {
                        self.scene.theme().muted
                    } else {
                        self.scene.theme().ink
                    },
                )?;
            }
            if active {
                for (i, line) in description.iter().enumerate() {
                    label(
                        scene,
                        self.target(true),
                        line,
                        Rect::new(
                            PAD + 54.0,
                            y + base_height - 4.0 + i as f32 * 18.0,
                            width,
                            18.0,
                        ),
                        Font::Regular,
                        12.0,
                        self.scene.theme().muted,
                    )?;
                }
            }
            y += height;
        }
        let bottom = y + 8.0;
        if self.state.unpaired() {
            self.pairing_privacy(bottom + 16.0)
        } else {
            Ok(bottom)
        }
    }

    /// Keep the icons and copy aligned with the step numbers and titles.
    /// The returned bottom includes every wrapped line in the scroll range.
    fn pairing_privacy(&self, mut y: f32) -> Result<f32> {
        let (scene, target) = (self.scene, self.target(true));
        let theme = scene.theme();
        let width = INNER - 66.0;
        let paragraph = |top: f32, source: &str, font, size, height, color| -> Result<f32> {
            let mut y = top;
            for line in self
                .measure
                .lines(&tr!(self.language, source), width - 4.0, font, size)?
            {
                label(
                    scene,
                    target,
                    &line,
                    Rect::new(PAD + 54.0, y, width, height),
                    font,
                    size,
                    color,
                )?;
                y += height;
            }
            Ok(y)
        };
        let glyph_bounds = |top| Rect::new(PAD + 18.0, top, 24.0, 20.0);
        for (glyph, question, answers) in PRIVACY {
            icon(scene, target, glyph_bounds(y), glyph, 17.0, theme.accent)?;
            y = paragraph(y, question, Font::Semibold, 14.0, 20.0, theme.ink)? + 3.0;
            for answer in answers {
                y = paragraph(y, answer, Font::Regular, 13.0, 19.0, theme.muted)?;
            }
            y += 12.0;
        }
        icon(
            scene,
            target,
            glyph_bounds(y),
            '\u{E946}',
            14.0,
            theme.muted,
        )?;
        paragraph(y, TRUST_REMINDER, Font::Regular, 12.0, 18.0, theme.muted)
    }

    /// Two equal buttons: copy a diagnostic report, or copy it and open a GitHub issue.
    /// Returns the bottom of the row.
    pub(super) fn help_row(&mut self, y: f32, scrolled: bool) -> Result<f32> {
        let (scene, language) = (self.scene, self.language);
        let width = (INNER - 8.0) / 2.0;
        let buttons = [
            ("复制诊断信息", SettingsAction::CopyDiagnostics),
            ("反馈问题", SettingsAction::ReportIssue),
        ];
        for (index, (source, action)) in buttons.into_iter().enumerate() {
            let name = tr!(language, source).into_owned();
            let button = Button::text(
                scene,
                Rect::new(PAD + index as f32 * (width + 8.0), y, width, 32.0),
                ButtonStyle::Neutral,
                &name,
                self.scene.theme(),
            )?;
            self.add_button(button, name, action, scrolled, ControlRole::Button)?;
        }
        Ok(y + 32.0)
    }

    fn step_number(&self, index: usize, current: usize, y: f32) -> Result<()> {
        let (scene, target) = (self.scene, self.target(true));
        let bounds = Rect::new(PAD + 18.0, y + 11.0, 24.0, 24.0);
        if index < current {
            background(scene, target, bounds, 12.0, self.scene.theme().accent)?;
            return icon(
                scene,
                target,
                bounds,
                '\u{E73E}',
                14.0,
                self.scene.theme().on_accent,
            );
        }
        let active = index == current;
        if active {
            background(
                scene,
                target,
                Rect::new(bounds.x - 5.0, bounds.y - 5.0, 34.0, 34.0),
                17.0,
                self.scene.theme().tint,
            )?;
        }
        let border = if active {
            self.scene.theme().accent
        } else {
            self.scene.theme().switch_off
        };
        background(scene, target, bounds, 12.0, border)?;
        let inset = if active { 2.0 } else { 1.5 };
        background(
            scene,
            target,
            Rect::new(
                bounds.x + inset,
                bounds.y + inset,
                24.0 - 2.0 * inset,
                24.0 - 2.0 * inset,
            ),
            12.0 - inset,
            if active {
                self.scene.theme().surface
            } else {
                self.scene.theme().card
            },
        )?;
        let surface = scene.text(
            &(index + 1).to_string(),
            TextStyle {
                font: if active {
                    Font::Semibold
                } else {
                    Font::Regular
                },
                size: 12.0,
                max_width: bounds.width,
                color: if active {
                    self.scene.theme().accent
                } else {
                    self.scene.theme().muted
                },
            },
        )?;
        center(&surface, bounds)?;
        target.Children()?.InsertAtTop(&surface.visual)
    }

    pub(super) fn driver_buttons(
        &mut self,
        driver: DriverState,
        buttons_y: f32,
        scrolled: bool,
    ) -> Result<()> {
        let (scene, language) = (self.scene, self.language);
        let name = tr!(
            language,
            match driver {
                DriverState::Installing => "正在处理…",
                DriverState::ServiceUnavailable => "修复连接服务",
                DriverState::UsbDriver => "修复 Apple 驱动",
                DriverState::AppleDevicesApp => "打开 Apple Devices",
                _ => "安装连接组件",
            },
        )
        .into_owned();
        let install = Button::text(
            scene,
            Rect::new(PAD, buttons_y, (INNER - 8.0) / 2.0, 32.0),
            ButtonStyle::Neutral,
            &name,
            self.scene.theme(),
        )?;
        self.add_button(
            install,
            name,
            SettingsAction::InstallDriver,
            scrolled,
            ControlRole::Button,
        )?;
        if matches!(
            driver,
            DriverState::Missing
                | DriverState::Failed
                | DriverState::ServiceUnavailable
                | DriverState::UsbDriver
        ) {
            // Microsoft Store when present, otherwise Apple's own installer: works on
            // systems without winget or the Store.
            let name = tr!(language, "手动下载安装").into_owned();
            let store = Button::text(
                scene,
                Rect::new(
                    PAD + (INNER + 8.0) / 2.0,
                    buttons_y,
                    (INNER - 8.0) / 2.0,
                    32.0,
                ),
                ButtonStyle::Neutral,
                &name,
                self.scene.theme(),
            )?;
            self.add_button(
                store,
                name,
                SettingsAction::OpenAppleDevicesStore,
                scrolled,
                ControlRole::Button,
            )?;
        }
        Ok(())
    }

    fn guide_done(&mut self, start: f32) -> Result<f32> {
        let (scene, language) = (self.scene, self.language);
        let check = Rect::new((WIDTH - 72.0) / 2.0, start + 22.0, 72.0, 72.0);
        background(
            scene,
            self.target(true),
            check,
            36.0,
            self.scene.theme().tint,
        )?;
        icon(
            scene,
            self.target(true),
            check,
            '\u{E73E}',
            34.0,
            self.scene.theme().accent,
        )?;
        let (title, hint) = self.state.connection().pairing_result();
        let title = scene.text(
            &tr!(language, title),
            TextStyle {
                font: Font::Bold,
                size: 16.0,
                max_width: INNER,
                color: self.scene.theme().ink,
            },
        )?;
        center(&title, Rect::new(PAD, start + 111.0, INNER, 30.0))?;
        self.target(true).Children()?.InsertAtTop(&title.visual)?;
        if hint.is_empty() {
            return Ok(start + 158.0);
        }
        let hint_width = INNER - 24.0;
        let hint =
            self.measure
                .lines(&tr!(language, hint), hint_width - 4.0, Font::Regular, 12.0)?;
        let mut y = start + 158.0;
        for line in hint {
            let surface = scene.text(
                &line,
                TextStyle {
                    font: Font::Regular,
                    size: 12.0,
                    max_width: hint_width,
                    color: self.scene.theme().muted,
                },
            )?;
            center(&surface, Rect::new(PAD + 12.0, y, hint_width, 18.0))?;
            self.target(true).Children()?.InsertAtTop(&surface.visual)?;
            y += 18.0;
        }
        Ok(y + 18.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        composition::{CompositionThread, DEFAULT_DPI},
        settings_page::{ConnectionState, PhoneView, tests::Fixture},
    };

    #[test]
    fn first_pairing_notes_scroll_above_actions_in_both_languages() -> Result<()> {
        let _thread = CompositionThread::new()?;
        let fixture = Fixture::new();
        let now = Instant::now();
        for dpi in [96, 120, 144, 168, 192, 240] {
            // Simulate a fixed physical work area as scaling reduces usable DIPs.
            let height = crate::panel::popup_height(1000.0 * DEFAULT_DPI as f32 / dpi as f32);
            let bounds = PopupBounds {
                height,
                ..SettingsView::BOUNDS
            };
            let scene = PopupScene::offscreen_at_dpi(bounds, dpi)?;
            let animator = Animator::new(scene.compositor(), MotionPolicy::Reduced)?;
            for language in [LanguagePreference::ZhCn, LanguagePreference::En] {
                let mut state = SettingsState::load(fixture.path(), "test");
                state.settings.language = language;
                let mut view = SettingsView::new(
                    &scene,
                    &animator,
                    &state,
                    SettingsScreen::PairingGuide,
                    now,
                )?;
                let layout = view.body.scroll.layout();
                if height == HEIGHT {
                    assert_eq!(layout.limit(), 0.0, "{language:?} {dpi}");
                } else if height <= 500.0 {
                    assert!(layout.limit() > 0.0);
                }
                view.restore_scroll(layout.limit(), now)?;
                for action in [SettingsAction::RequestPair, SettingsAction::OpenPcHistory] {
                    let button = view.controls(now).find(|c| c.action == action).unwrap();
                    let rect = button.bounds.unwrap();
                    assert!(rect.y >= layout.viewport().bottom() && rect.bottom() <= height);
                }
                state.set_connection(ConnectionState {
                    phase: ConnectionPhase::DeveloperMode,
                    ..Default::default()
                });
                view.update(&scene, &animator, &state, now)?;
                assert_eq!(view.scroll_offset(), 0.0);
                let first = view.body.scroll.layout().limit();
                assert!(
                    view.controls(now)
                        .any(|c| c.action == SettingsAction::Retry && c.bounds.is_some())
                );

                // Switching to another phone can leave the phase and buttons unchanged.
                state.phones.push(PhoneView {
                    key: 1,
                    title: "iPhone".into(),
                    detail: String::new(),
                    online: true,
                    file_busy: false,
                });
                view.update(&scene, &animator, &state, now)?;
                if height <= 500.0 {
                    assert!(first > view.body.scroll.layout().limit() + 150.0);
                }
            }
        }
        Ok(())
    }
}
