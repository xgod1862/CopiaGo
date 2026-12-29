//! The settings page: the connected iPhone, then five groups named after what
//! the user wants to do. Every row says in one line what it changes.

use copiago_core::settings::FILE_ASK_MB_CHOICES;

use super::{super::SyncDirection, *};
use crate::components::ButtonStyle;

const ROW_HEIGHT: f32 = 48.0;
const TEXT_X: f32 = PAD + 16.0;
/// Radio rows indent their title past the dot.
const RADIO_INDENT: f32 = 28.0;
const TITLE_SIZE: f32 = 13.5;
const NOTE_SIZE: f32 = 12.0;

enum Row {
    /// A switch with its title and one-line effect.
    Switch(SettingSwitch, &'static str, &'static str),
    Choices(ChoiceRow, &'static str, &'static str),
    /// How files reach the iPhone: automatic save or manual paste.
    FileModes,
    /// A one-off action with its title, effect and button caption.
    Command(SettingsAction, &'static str, &'static str, &'static str),
    /// Shown only with a paired iPhone.
    Forget,
}

#[derive(Clone, Copy)]
enum ChoiceRow {
    Language,
    Theme,
    Content(SyncDirection),
    FileSize,
    ReceiveFolder,
}

const FILE_SECTION: (&str, &[Row]) = ("文件怎么存到 iPhone", &[Row::FileModes]);

// Before pairing, keep the PC switch and a way back to setup together.
const LOCAL_SECTION: (&str, &[Row]) = (
    "这台电脑",
    &[
        Row::Switch(
            SettingSwitch::PcHistory,
            "保留电脑剪贴板历史",
            "仅在本机加密保存。关闭后仍可查看已有记录。",
        ),
        Row::Command(
            SettingsAction::OpenPairingGuide,
            "连接 iPhone",
            "用数据线连接并解锁 iPhone",
            "查看连接步骤",
        ),
    ],
);

const FORM: [(&str, &[Row]); 7] = [
    (
        "自动同步",
        &[
            Row::Switch(
                SettingSwitch::Pull,
                "自动同步到电脑",
                "任意手机复制，电脑直接粘贴",
            ),
            Row::Switch(
                SettingSwitch::Push,
                "自动同步到 iPhone",
                "电脑复制，所有已连接的手机都能粘贴",
            ),
            Row::Switch(
                SettingSwitch::Relay,
                "手机之间自动同步",
                "通过电脑转发文字和图片，遵循下方内容设置",
            ),
        ],
    ),
    (
        "剪贴板历史",
        &[Row::Switch(
            SettingSwitch::AllHistory,
            "记录剪贴板历史",
            "在本机保存电脑和手机的复制记录",
        )],
    ),
    (
        "从 iPhone 到电脑",
        &[
            Row::Choices(ChoiceRow::Content(SyncDirection::ToPc), "同步哪些内容", ""),
            Row::Choices(
                ChoiceRow::FileSize,
                "大文件先问我",
                "超过这个大小，先问要不要同步",
            ),
            Row::Choices(
                ChoiceRow::ReceiveFolder,
                "接收文件夹",
                "所有手机共用，只影响之后接收的文件",
            ),
            Row::Switch(
                SettingSwitch::History,
                "记住 iPhone 复制过的内容",
                "加密保存在本机，可随时清空",
            ),
        ],
    ),
    (
        "从电脑到 iPhone",
        &[
            Row::Choices(
                ChoiceRow::Content(SyncDirection::ToPhone),
                "同步哪些内容",
                "",
            ),
            Row::Switch(
                SettingSwitch::PushImageFiles,
                "包括多选的图片文件",
                "开启图片同步后，复制多张本机图片时整组发送",
            ),
            Row::Switch(
                SettingSwitch::PushMarked,
                "包括密码管理器复制的内容",
                "这类内容不会记在电脑历史里",
            ),
            Row::Switch(
                SettingSwitch::PcHistory,
                "记住电脑复制过的内容",
                "之后可以一键发到 iPhone",
            ),
        ],
    ),
    FILE_SECTION,
    (
        "通用",
        &[
            Row::Switch(SettingSwitch::Startup, "开机自动启动", ""),
            Row::Switch(
                SettingSwitch::ExplorerMenu,
                "右键菜单显示「发送到手机」",
                "在资源管理器中选好文件，右键发送",
            ),
            Row::Switch(
                SettingSwitch::Notifications,
                "弹出通知",
                "同步、断开和出错时提醒",
            ),
            Row::Switch(SettingSwitch::UpdateCheck, "启动时检查新版本", ""),
            Row::Choices(ChoiceRow::Theme, "主题", ""),
            Row::Choices(ChoiceRow::Language, "语言", ""),
        ],
    ),
    (
        "遇到问题",
        &[
            Row::Command(
                SettingsAction::CopyDiagnostics,
                "复制诊断信息",
                "发给开发者，帮助定位问题",
                "复制",
            ),
            Row::Command(
                SettingsAction::ReportIssue,
                "反馈问题",
                "复制诊断信息并打开 GitHub",
                "反馈",
            ),
            Row::Forget,
        ],
    ),
];

impl Builder<'_> {
    pub(super) fn settings(&mut self, confirming: bool, start: f32) -> Result<f32> {
        let (scene, language) = (self.scene, self.language);
        if self.frame {
            let back = Button::icon(
                scene,
                Rect::new(PAD, 18.0, 32.0, 32.0),
                ButtonStyle::Neutral,
                '\u{E72B}',
                16.0,
                self.scene.theme(),
            )?;
            self.add_button(
                back,
                tr!(language, "返回").into_owned(),
                SettingsAction::Back,
                false,
                ControlRole::Button,
            )?;
            label(
                scene,
                self.target(false),
                &tr!(language, "设置"),
                Rect::new(PAD + 44.0, 18.0, 135.0, 32.0),
                Font::Bold,
                20.0,
                self.scene.theme().ink,
            )?;
            let (status, pill_text) = settings_pill(self.state, self.state.connection_status());
            let pill = StatusPill::new(
                scene,
                self.animator,
                Vector2::new(WIDTH - PAD, 20.0),
                135.0,
                status,
                &pill_text,
                self.scene.theme(),
            )?;
            self.target(false).Children()?.InsertAtTop(pill.visual())?;
            self.body.pill = Some(pill);
        }
        let mut y = start + 4.0;
        let state = self.state;
        if let Some(update) = state.update() {
            y += self.row(
                "update".into(),
                format!("{:?}", update.layout_key()),
                y,
                |draw| {
                    draw.body.update_detail = None;
                    draw.body.update_progress = None;
                    draw.update_card(update, 0.)
                },
            )? + 14.;
        }
        if !state.phones.is_empty() {
            y += self.row(
                "devices".into(),
                format!("{}", state.can_activate(SettingsAction::AddPhone)),
                y,
                |draw| {
                    let y = 0.;
                    label(
                        scene,
                        draw.target(true),
                        &tr!(language, "我的设备"),
                        Rect::new(PAD + 6., y + 5., 156., 22.),
                        Font::Semibold,
                        13.,
                        scene.theme().muted,
                    )?;
                    let add = tr!(language, "＋ 添加设备").into_owned();
                    let button = Button::text(
                        scene,
                        Rect::new(WIDTH - PAD - 126., y, 126., 30.),
                        ButtonStyle::Tinted,
                        &add,
                        scene.theme(),
                    )?;
                    draw.add_button(
                        button,
                        add,
                        SettingsAction::AddPhone,
                        true,
                        ControlRole::Button,
                    )?;

                    Ok(36.)
                },
            )?;
            for phone in &state.phones {
                let expanded = state.managing == Some(phone.key);
                y += self.row(
                    format!("phone:{}", phone.key),
                    format!("{phone:?}{expanded}"),
                    y,
                    |draw| {
                        let y = 0.;
                        let rect = Rect::new(PAD, y, INNER, 62.);
                        background(scene, draw.target(true), rect, 14., scene.theme().card)?;
                        let tile = Rect::new(PAD + 12., y + 13., 36., 36.);
                        background(scene, draw.target(true), tile, 10., scene.theme().tint)?;
                        icon(
                            scene,
                            draw.target(true),
                            tile,
                            '\u{E8EA}',
                            18.,
                            scene.theme().accent,
                        )?;
                        label(
                            scene,
                            draw.target(true),
                            &phone.title,
                            Rect::new(PAD + 60., y + 9., INNER - 140., 22.),
                            Font::Semibold,
                            14.,
                            scene.theme().ink,
                        )?;
                        label(
                            scene,
                            draw.target(true),
                            &phone.detail,
                            Rect::new(PAD + 60., y + 31., INNER - 140., 20.),
                            Font::Regular,
                            12.,
                            scene.theme().muted,
                        )?;
                        background(
                            scene,
                            draw.target(true),
                            Rect::new(WIDTH - PAD - 69., y + 27., 8., 8.),
                            4.,
                            if phone.online {
                                scene.theme().accent
                            } else {
                                scene.theme().muted
                            },
                        )?;
                        let manage = Button::icon(
                            scene,
                            Rect::new(WIDTH - PAD - 44., y + 14., 34., 34.),
                            ButtonStyle::Neutral,
                            if expanded { '\u{E70E}' } else { '\u{E76C}' },
                            8.,
                            scene.theme(),
                        )?;
                        draw.add_button(
                            manage,
                            phone.title.clone(),
                            SettingsAction::ManagePhone(phone.key),
                            true,
                            ControlRole::Button,
                        )?;

                        Ok(68.)
                    },
                )?;
                if expanded {
                    y = self.form_section(FILE_SECTION, y + 6., confirming)? + 2.;
                    if state.can_activate(SettingsAction::Retry) {
                        let caption = continue_label(state.connection().phase);
                        y +=
                            self.row(format!("retry:{}", phone.key), caption.into(), y, |draw| {
                                draw.command_row(SettingsAction::Retry, caption, "", "重试", 0.)
                            })?;
                    }
                    y += self.row(
                        format!("forget:{}", phone.key),
                        format!(
                            "{confirming}{}",
                            state.can_activate(SettingsAction::ForgetDevice)
                        ),
                        y,
                        |draw| draw.forget_row(confirming, 0.),
                    )?;
                }
            }
            y += 8.;
        } else if let Some(device) = &state.connection().device {
            let retry = state.can_activate(SettingsAction::Retry);
            let phase = state.connection().phase;
            y += self.row(
                "device".into(),
                format!("{device:?}{retry}{}", continue_label(phase)),
                y,
                |draw| draw.device_card(device, 0.),
            )? + 14.;
        } else {
            y = self.form_section(LOCAL_SECTION, y, confirming)? + 14.;
        }
        for mut group in FORM {
            if state.unpaired() {
                // The local section owns the only PC toggle; do not ask to
                // enable both sources while the phone hasn't been paired.
                match group.1 {
                    [Row::Switch(SettingSwitch::AllHistory, ..)] => continue,
                    [rest @ .., Row::Switch(SettingSwitch::PcHistory, ..)] => group.1 = rest,
                    _ => {}
                }
            }
            // Expanded phones own their file controls. Keep the original section
            // for a single phone when its device card is collapsed.
            if matches!(group.1, [Row::FileModes])
                && (state.managing.is_some()
                    || state.phones.len() > 1
                    || (!state.phones.is_empty() && state.connection().device.is_none()))
            {
                continue;
            }
            y = self.form_section(group, y, confirming)? + 14.0;
        }
        let bottom = y - 14.0;
        let footer_bottom = if self.body.scroll_all {
            bottom + 62.0
        } else {
            self.body.height
        };
        if self.body.scroll_all {
            self.row("footer".into(), String::new(), bottom, |draw| {
                draw.settings_footer(62.)?;
                Ok(62.)
            })?;
        } else if self.frame {
            self.settings_footer(footer_bottom)?;
        }
        Ok(if self.body.scroll_all {
            footer_bottom
        } else {
            bottom
        })
    }

    fn form_section(
        &mut self,
        (section, rows): (&str, &[Row]),
        mut y: f32,
        confirming: bool,
    ) -> Result<f32> {
        let paired = self.state.connection().device.is_some() && self.state.phones.is_empty();
        let id = if matches!(rows, [Row::FileModes]) {
            format!("file:{:?}", self.state.managing)
        } else {
            section.to_owned()
        };
        y += self.row(format!("title:{id}"), String::new(), y, |draw| {
            label(
                draw.scene,
                draw.target(true),
                &tr!(draw.language, section),
                Rect::new(PAD + 6., 0., INNER - 12., 18.),
                Font::Semibold,
                12.,
                draw.scene.theme().muted,
            )?;
            Ok(24.)
        })?;
        let top = y;
        for (index, row) in rows
            .iter()
            .filter(|row| paired || !matches!(row, Row::Forget))
            .enumerate()
        {
            if matches!(row, Row::FileModes) {
                y += self.file_modes(y, &id)?;
                continue;
            }
            let sig = self.row_sig(row, confirming);
            y += self.row(format!("row:{id}:{index}"), sig, y, |draw| {
                if index > 0 {
                    draw.divider(0., 0.)?;
                }
                match *row {
                    Row::Switch(setting, title, note) => {
                        draw.switch_row(setting, title, note, 0., 0.)
                    }
                    Row::Choices(kind, title, note) => {
                        let height = draw.choice_row(kind, section, title, note, 0.)?;
                        if matches!(kind, ChoiceRow::ReceiveFolder)
                            && let Some(path) = &draw.state.settings().receive_folder
                        {
                            return draw.folder_controls(&path.to_string_lossy(), height);
                        }
                        Ok(height)
                    }
                    Row::Command(action, title, note, caption) => {
                        draw.command_row(action, title, note, caption, 0.)
                    }
                    Row::Forget => draw.forget_row(confirming, 0.),
                    Row::FileModes => unreachable!(),
                }
            })?;
        }
        self.group_card(format!("card:{id}"), Rect::new(PAD, top, INNER, y - top))?;
        Ok(y)
    }

    /// Everything a row draws that can change while the page stays open.
    fn row_sig(&self, row: &Row, confirming: bool) -> String {
        match *row {
            Row::Switch(SettingSwitch::AllHistory, ..) => {
                let settings = self.state.settings();
                format!("{}:{}", settings.history, settings.pc_history)
            }
            Row::Switch(setting, ..) => format!("{:?}", self.state.switch(setting)),
            Row::Choices(ChoiceRow::ReceiveFolder, ..) => {
                format!("{:?}", self.state.settings().receive_folder)
            }
            Row::Choices(kind, ..) => kind
                .options(self.state)
                .iter()
                .map(|(_, name, selected)| format!("{name}={selected};"))
                .collect(),
            Row::Forget => format!(
                "{confirming}{}",
                self.state.can_activate(SettingsAction::ForgetDevice)
            ),
            Row::Command(action, ..) => format!("{}", self.state.can_activate(action)),
            Row::FileModes => String::new(),
        }
    }

    fn divider(&self, y: f32, indent: f32) -> Result<()> {
        background(
            self.scene,
            self.target(true),
            Rect::new(PAD + 16.0 + indent, y, INNER - 32.0 - indent, 1.0),
            0.0,
            self.scene.theme().divider,
        )
    }

    /// Draws a title and its optional note starting at `x`, and returns the
    /// row height. A title without a note is centered in a standard row.
    fn texts(
        &self,
        title: &str,
        note: &str,
        x: f32,
        y: f32,
        width: f32,
        enabled: bool,
    ) -> Result<f32> {
        let target = self.target(true);
        let title = self.scene.wrapped_text(
            &tr!(self.language, title),
            TextStyle {
                font: Font::Regular,
                size: TITLE_SIZE,
                max_width: width,
                color: if enabled {
                    self.scene.theme().ink
                } else {
                    self.scene.theme().muted
                },
            },
            2,
        )?;
        let note = if note.is_empty() {
            None
        } else {
            Some(self.scene.wrapped_text(
                &tr!(self.language, note),
                TextStyle {
                    font: Font::Regular,
                    size: NOTE_SIZE,
                    max_width: width,
                    color: self.scene.theme().muted,
                },
                2,
            )?)
        };
        let content = title.size.Y + note.as_ref().map_or(0.0, |note| note.size.Y + 2.0);
        let height = (content + 22.0).max(ROW_HEIGHT).ceil();
        let top = y + ((height - content) / 2.0).round();
        title.visual.SetOffset(xy(x, top))?;
        target.Children()?.InsertAtTop(&title.visual)?;
        if let Some(note) = note {
            note.visual.SetOffset(xy(x, top + title.size.Y + 2.0))?;
            target.Children()?.InsertAtTop(&note.visual)?;
        }
        Ok(height)
    }

    fn device_card(&mut self, device: &DeviceInfo, y: f32) -> Result<f32> {
        let (scene, language) = (self.scene, self.language);
        let (title, summary) = device_strings(device);
        let phase = self.state.connection().phase;
        let retry = self.state.can_activate(SettingsAction::Retry);
        let text_x = PAD + 60.0;
        let text_width = WIDTH - PAD - 14.0 - text_x;
        let title_lines = self
            .measure
            .lines(&title, text_width - 4.0, Font::Semibold, 13.5)?;
        let summary_lines = if summary.is_empty() {
            Vec::new()
        } else {
            self.measure
                .lines(&summary, text_width - 4.0, Font::Regular, 12.0)?
        };
        let summary_y = y + 14.0 + title_lines.len() as f32 * 21.0;
        let actions_y = (summary_y + summary_lines.len() as f32 * 18.0).max(y + 50.0);
        let height = actions_y - y + if retry { 50.0 } else { 14.0 };
        let phone = Rect::new(PAD + 12.0, y + 14.0, 36.0, 36.0);
        background(
            scene,
            self.target(true),
            Rect::new(PAD, y, INNER, height),
            16.0,
            self.scene.theme().card,
        )?;
        background(
            scene,
            self.target(true),
            phone,
            10.0,
            self.scene.theme().tint,
        )?;
        icon(
            scene,
            self.target(true),
            phone,
            '\u{E8EA}',
            18.0,
            self.scene.theme().accent,
        )?;
        for (i, line) in title_lines.iter().enumerate() {
            label(
                scene,
                self.target(true),
                line,
                Rect::new(text_x, y + 12.0 + i as f32 * 21.0, text_width, 21.0),
                Font::Semibold,
                13.5,
                self.scene.theme().ink,
            )?;
        }
        for (i, line) in summary_lines.iter().enumerate() {
            label(
                scene,
                self.target(true),
                line,
                Rect::new(text_x, summary_y + i as f32 * 18.0, text_width, 18.0),
                Font::Regular,
                12.0,
                self.scene.theme().muted,
            )?;
        }
        if retry {
            let action = tr!(language, continue_label(phase)).into_owned();
            let retry = Button::text(
                scene,
                Rect::new(PAD + 12.0, actions_y + 5.0, INNER - 24.0, 32.0),
                ButtonStyle::Tinted,
                &action,
                self.scene.theme(),
            )?;
            self.add_button(
                retry,
                action,
                SettingsAction::Retry,
                true,
                ControlRole::Button,
            )?;
        }
        Ok(y + height)
    }

    fn switch_row(
        &mut self,
        setting: SettingSwitch,
        title: &str,
        note: &str,
        y: f32,
        indent: f32,
    ) -> Result<f32> {
        let (checked, enabled) = self.state.switch(setting);
        let settings = self.state.settings();
        let note = match (setting, settings.history, settings.pc_history) {
            (SettingSwitch::AllHistory, true, false) => "仅记录 iPhone，可在下方分开设置",
            (SettingSwitch::AllHistory, false, true) => "仅记录电脑，可在下方分开设置",
            _ => note,
        };
        let x = PAD + INNER - 16.0 - Toggle::WIDTH;
        let height = self.texts(
            title,
            note,
            TEXT_X + indent,
            y,
            x - TEXT_X - indent - 12.0,
            enabled,
        )?;
        let row = Rect::new(PAD + indent, y, INNER - indent, height);
        let hover = shape(
            self.scene,
            Rect::new(row.x + 4.0, y + 4.0, row.width - 8.0, height - 8.0),
            12.0,
            transparent(self.scene.theme().card_hover),
        )?;
        self.target(true)
            .Children()?
            .InsertAtBottom(&hover.visual)?;
        let toggle = Toggle::new(
            self.scene,
            Vector2::new(x, y + ((height - Toggle::HEIGHT) / 2.0).round()),
            row,
            checked,
            enabled,
            self.scene.theme(),
        )?;
        self.target(true).Children()?.InsertAtTop(toggle.visual())?;
        self.body.controls.push(Control {
            action: SettingsAction::Toggle(setting),
            label: tr!(self.language, title).into_owned(),
            scrolled: true,
            input: Input::Toggle {
                toggle,
                hover,
                hovered: false,
                policy: self.animator.policy(),
            },
        });
        Ok(height)
    }

    /// Choices sit beside the title when they fit, otherwise on their own line.
    fn choice_row(
        &mut self,
        kind: ChoiceRow,
        section: &str,
        title: &str,
        note: &str,
        y: f32,
    ) -> Result<f32> {
        let language = self.language;
        let single = !matches!(kind, ChoiceRow::Content(_));
        let options = kind.options(self.state);
        let mut choices_width = 0.0;
        for (_, option, selected) in &options {
            choices_width += self
                .measure
                .width(
                    &tr!(language, option.as_str()),
                    if *selected {
                        Font::Semibold
                    } else {
                        Font::Regular
                    },
                    if single { 12.0 } else { 12.5 },
                )?
                .ceil()
                + if single { 23.0 } else { 39.0 };
        }
        let mut text_width =
            self.measure
                .width(&tr!(language, title), Font::Regular, TITLE_SIZE)?;
        if !note.is_empty() {
            text_width = text_width.max(self.measure.width(
                &tr!(language, note),
                Font::Regular,
                NOTE_SIZE,
            )?);
        }
        let inline = text_width + 16.0 + choices_width <= INNER - 32.0;
        let (height, center) = if inline {
            let height = self.texts(title, note, TEXT_X, y, INNER - 48.0 - choices_width, true)?;
            (height, y + height / 2.0)
        } else {
            let text = self.texts(title, note, TEXT_X, y, INNER - 32.0, true)? - 6.0;
            (text + 38.0, y + text + 16.0)
        };
        let group = tr!(language, section);
        let title = tr!(language, title);
        let mut right = WIDTH - PAD - 14.0;
        let first_control = self.body.controls.len();
        for (action, choice, selected) in options.into_iter().rev() {
            let choice = tr!(language, choice.as_str());
            let button = Button::choice(
                self.scene,
                Vector2::new(right, center),
                &choice,
                selected,
                single,
                self.scene.theme(),
            )?;
            right = button.bounds().x - if single { 4.0 } else { 6.0 };
            let name = format!("{group} · {title} · {choice}");
            self.add_button(button, name, action, true, ControlRole::Choice { selected })?;
        }
        self.body.controls[first_control..].reverse();
        Ok(height)
    }

    fn folder_controls(&mut self, path: &str, mut y: f32) -> Result<f32> {
        let text = self.scene.wrapped_text(
            path,
            TextStyle {
                font: Font::Regular,
                size: NOTE_SIZE,
                max_width: INNER - 32.,
                color: self.scene.theme().ink,
            },
            3,
        )?;
        text.visual.SetOffset(xy(TEXT_X, y))?;
        self.target(true).Children()?.InsertAtTop(&text.visual)?;
        y += text.size.Y.ceil() + 8.;
        let mut x = TEXT_X;
        for (action, source) in [
            (SettingsAction::ChangeReceiveFolder, "更改文件夹"),
            (SettingsAction::OpenReceiveFolder, "打开文件夹"),
        ] {
            let caption = tr!(self.language, source);
            let width = self.measure.width(&caption, Font::Regular, 12.5)?.ceil() + 32.;
            let button = Button::text(
                self.scene,
                Rect::new(x, y, width, 30.),
                ButtonStyle::Neutral,
                &caption,
                self.scene.theme(),
            )?;
            self.add_button(
                button,
                format!("{caption} · {path}"),
                action,
                true,
                ControlRole::Button,
            )?;
            x += width + 8.;
        }
        Ok(y + 42.)
    }

    /// Two exclusive options. The chosen one shows its own settings below it.
    fn file_modes(&mut self, y: f32, id: &str) -> Result<f32> {
        let settings = self.state.settings();
        // Choosing automatic save first shows the shortcut setup; the mode
        // changes only when the user confirms the shortcut was added.
        let automatic = settings.file_shortcut || self.state.shortcut_setup;
        let zip = self.state.switch(SettingSwitch::ZipSingleFile);
        let mut top = y;
        for (value, title, note) in [
            (
                true,
                "自动存好（推荐）",
                "由快捷指令存进 iPhone 的「文件」，保留原名，不动剪贴板",
            ),
            (
                false,
                "手动粘贴",
                "放进 iPhone 剪贴板，在「文件」里长按粘贴",
            ),
        ] {
            let selected = value == automatic;
            top += self.row(
                format!("{id}:mode:{value}"),
                format!("{selected}"),
                top,
                |draw| {
                    let top = 0.;
                    if !value {
                        draw.divider(top, 0.0)?;
                    }
                    let height = draw.texts(
                        title,
                        note,
                        TEXT_X + RADIO_INDENT,
                        top,
                        INNER - 32.0 - RADIO_INDENT,
                        true,
                    )?;
                    draw.radio(Rect::new(TEXT_X, top + 14.0, 18.0, 18.0), selected)?;
                    let bounds = Rect::new(PAD, top, INNER, height);
                    let hover = shape(
                        draw.scene,
                        Rect::new(PAD + 4.0, top + 4.0, INNER - 8.0, height - 8.0),
                        12.0,
                        transparent(draw.scene.theme().card_hover),
                    )?;
                    draw.target(true)
                        .Children()?
                        .InsertAtBottom(&hover.visual)?;
                    draw.body.controls.push(Control {
                        action: SettingsAction::FileMode(value),
                        label: tr!(draw.language, title).into_owned(),
                        scrolled: true,
                        input: Input::Option {
                            bounds,
                            hover,
                            hovered: false,
                            selected,
                        },
                    });

                    Ok(height)
                },
            )?;
            if selected {
                let sig = if value && self.state.shortcut_setup {
                    // The row layer is retained separately from the page layout.
                    self.state.shortcut_id.share_url()
                } else if value {
                    format!(
                        "{}:{}:{}:{}:{:?}:{:?}",
                        self.state.folder_help,
                        settings.save_photos,
                        settings.save_synced_photos,
                        settings.unified_file_shortcut,
                        settings.shortcut_revision,
                        self.state.shortcut_offer
                    )
                } else {
                    format!("{zip:?}{}", self.state.phones.len() > 1)
                };
                top += self.row(format!("{id}:detail:{value}"), sig, top, |draw| {
                    let top = 0.;
                    if value {
                        draw.file_shortcut(top)
                    } else {
                        draw.switch_row(
                            SettingSwitch::ZipSingleFile,
                            "单个文件也打包成 ZIP",
                            if draw.state.phones.len() > 1 {
                                "所有手机共用，关闭后文件名可能改变"
                            } else {
                                "关掉后，iPhone 可能改文件名"
                            },
                            top,
                            RADIO_INDENT,
                        )
                    }
                })?;
            }
        }
        Ok(top - y)
    }

    fn radio(&self, bounds: Rect, selected: bool) -> Result<()> {
        let target = self.target(true);
        let ring = if selected {
            self.scene.theme().accent
        } else {
            self.scene.theme().switch_off
        };
        background(self.scene, target, bounds, bounds.width / 2.0, ring)?;
        let inset = if selected { 2.0 } else { 1.5 };
        let inner = Rect::new(
            bounds.x + inset,
            bounds.y + inset,
            bounds.width - 2.0 * inset,
            bounds.height - 2.0 * inset,
        );
        background(
            self.scene,
            target,
            inner,
            inner.width / 2.0,
            self.scene.theme().surface,
        )?;
        if selected {
            let dot = Rect::new(bounds.x + 5.0, bounds.y + 5.0, 8.0, 8.0);
            background(self.scene, target, dot, 4.0, self.scene.theme().accent)?;
        }
        Ok(())
    }

    /// The shortcut's state under automatic save, or its setup steps.
    fn file_shortcut(&mut self, y: f32) -> Result<f32> {
        let scene = self.scene;
        let language = self.language;
        let x = TEXT_X + RADIO_INDENT;
        if self.state.shortcut_setup {
            crate::shortcut::draw_qr(scene, self.target(true), self.state.shortcut_id, x - 6.0, y)?;
            let text_x = x + 128.0;
            let width = WIDTH - PAD - 14.0 - text_x;
            for (line, source) in crate::shortcut::ADD_STEPS.into_iter().enumerate() {
                label(
                    scene,
                    self.target(true),
                    &tr!(language, source),
                    Rect::new(text_x, y + 4. + line as f32 * 21., width, 20.),
                    if line == 0 {
                        Font::Semibold
                    } else {
                        Font::Regular
                    },
                    12.,
                    if line == 0 {
                        self.scene.theme().ink
                    } else {
                        self.scene.theme().muted
                    },
                )?;
            }
            let half = (width - 8.0) / 2.0;
            for (i, (action, source, style)) in [
                (
                    SettingsAction::confirm_qr_shortcut(),
                    "已添加",
                    ButtonStyle::Primary,
                ),
                (
                    SettingsAction::CancelFileShortcut,
                    "取消",
                    ButtonStyle::Neutral,
                ),
                (
                    SettingsAction::ConfirmFileShortcut,
                    "使用旧版",
                    ButtonStyle::Tinted,
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let text = tr!(language, source);
                let button = Button::text(
                    scene,
                    if i == 2 {
                        Rect::new(text_x, y + 108., width, 30.)
                    } else {
                        Rect::new(text_x + i as f32 * (half + 8.0), y + 70., half, 30.)
                    },
                    style,
                    &text,
                    self.scene.theme(),
                )?;
                self.add_button(button, text.into_owned(), action, true, ControlRole::Button)?;
            }
            return Ok(150.0);
        }
        let settings = self.state.settings();
        let revision = settings.shortcut_revision;
        let hint =
            crate::shortcut::update_hint(revision, self.state.shortcut_offer, settings.save_photos);
        let caption = tr!(
            language,
            if hint.is_some() {
                "扫码更新"
            } else {
                "重新添加"
            }
        );
        let button_width = self.measure.width(&caption, Font::Regular, 12.5)?.ceil() + 28.0;
        let button = Rect::new(
            WIDTH - PAD - 14.0 - button_width,
            y - 4.0,
            button_width,
            28.0,
        );
        label(
            scene,
            self.target(true),
            &tr!(
                language,
                hint.unwrap_or(if settings.unified_file_shortcut {
                    "快捷指令已添加 · 逐项保存和回执"
                } else {
                    "快捷指令已添加 · 旧版兼容模式"
                })
            ),
            Rect::new(x, y - 4.0, button.x - x - 8.0, 28.0),
            Font::Regular,
            12.,
            self.scene.theme().accent,
        )?;
        let added = Button::text(
            scene,
            button,
            ButtonStyle::Tinted,
            &caption,
            self.scene.theme(),
        )?;
        self.add_button(
            added,
            caption.into_owned(),
            SettingsAction::ShowFileShortcut,
            true,
            ControlRole::Button,
        )?;
        let mut h = 36.;
        if settings.unified_file_shortcut {
            let status = revision.map_or_else(
                || tr!(language, "手机版本待传输确认").into_owned(),
                |[a, b, c]| {
                    tr!(
                        language,
                        "手机上次上报 {revision}",
                        revision = format!("{a}.{b}.{c}")
                    )
                    .into_owned()
                },
            );
            let status = self.state.shortcut_offer.map_or_else(
                || status.clone(),
                |([a, b, c], _)| {
                    tr!(
                        language,
                        "{status} · 线上 {revision}",
                        status = &status,
                        revision = format!("{a}.{b}.{c}")
                    )
                    .into_owned()
                },
            );
            label(
                scene,
                self.target(true),
                &status,
                Rect::new(x, y + 26., INNER - RADIO_INDENT - 32., 20.),
                Font::Regular,
                12.,
                self.scene.theme().muted,
            )?;
            h += 20.;
            h += self.switch_row(
                SettingSwitch::SavePhotos,
                "自动保存到 iPhone 相册",
                "主动发送的照片和视频存入「照片」，文档仍存入「文件」。需指令 1.2.0 及以上",
                y + h,
                RADIO_INDENT,
            )?;
            if settings.save_photos {
                h += self.switch_row(
                    SettingSwitch::SaveSyncedPhotos,
                    "也保存自动同步的图片",
                    "截图也会永久保存，可能会打开快捷指令。仍可粘贴到其他 App",
                    y + h,
                    RADIO_INDENT,
                )?;
            }
        }
        // Place the collapse control after the steps so keyboard navigation
        // and reveal() include the newly expanded instructions.
        if self.state.folder_help {
            for step in [
                "1. 解锁 iPhone，查看「快捷指令」的报错。若拒绝过访问，在「CopiaGo传文件」的详细信息 → 隐私中检查授权，再按提示允许。",
                "2. 若提示找不到目录，在「文件 → 浏览 → 我的 iPhone」新建或找到「下载」，不要选 iCloud 云盘。",
                "3. 若无法选本机根目录，编辑「CopiaGo传文件」。把创建 CopiaGo 文件夹的上级改为本机「下载」，再移除前面创建 Downloads 的动作。保留后续保存位置。",
                "4. 先用一个新文件测试，核对「我的 iPhone → 下载 → CopiaGo」。只重试确认缺少的文件。",
            ] {
                let note = scene.wrapped_text(
                    &tr!(language, step),
                    TextStyle {
                        font: Font::Regular,
                        size: NOTE_SIZE,
                        max_width: INNER - RADIO_INDENT - 32.,
                        color: scene.theme().ink,
                    },
                    10,
                )?;
                note.visual.SetOffset(xy(x, y + h))?;
                self.target(true).Children()?.InsertAtTop(&note.visual)?;
                h += note.size.Y + 8.;
            }
        }
        let help = tr!(
            language,
            if self.state.folder_help {
                "收起目录与授权帮助"
            } else {
                "目录与授权帮助"
            }
        );
        let width = self.measure.width(&help, Font::Regular, 12.5)?.ceil() + 28.;
        let control = Button::text(
            scene,
            Rect::new(x, y + h, width, 28.),
            ButtonStyle::Neutral,
            &help,
            self.scene.theme(),
        )?;
        self.add_button(
            control,
            help.into_owned(),
            SettingsAction::ToggleFolderHelp,
            true,
            ControlRole::Button,
        )?;
        Ok(h + 38.)
    }

    fn command_row(
        &mut self,
        action: SettingsAction,
        title: &str,
        note: &str,
        caption: &str,
        y: f32,
    ) -> Result<f32> {
        let caption = tr!(self.language, caption).into_owned();
        let width = self.measure.width(&caption, Font::Regular, 12.5)?.ceil() + 32.0;
        let right = WIDTH - PAD - 14.0;
        let height = self.texts(title, note, TEXT_X, y, right - width - 12.0 - TEXT_X, true)?;
        let button = Button::text(
            self.scene,
            Rect::new(
                right - width,
                y + ((height - 30.0) / 2.0).round(),
                width,
                30.0,
            ),
            ButtonStyle::Neutral,
            &caption,
            self.scene.theme(),
        )?;
        self.add_button(
            button,
            tr!(self.language, title).into_owned(),
            action,
            true,
            ControlRole::Button,
        )?;
        Ok(height)
    }

    /// Forgetting needs a second click within a few seconds.
    fn forget_row(&mut self, confirming: bool, y: f32) -> Result<f32> {
        let caption = tr!(self.language, if confirming { "确认忘记" } else { "忘记" });
        let width = self.measure.width(&caption, Font::Regular, 12.0)?.ceil() + 32.0;
        let right = WIDTH - PAD - 14.0;
        let height = self.texts(
            "忘记此 iPhone",
            "之后要用数据线重新配对",
            TEXT_X,
            y,
            right - width - 12.0 - TEXT_X,
            true,
        )?;
        let button = Button::forget(
            self.scene,
            Rect::new(
                right - width,
                y + ((height - 30.0) / 2.0).round(),
                width,
                30.0,
            ),
            &caption,
            confirming,
            self.scene.theme(),
        )?;
        let name = if confirming {
            caption.into_owned()
        } else {
            tr!(self.language, "忘记此 iPhone").into_owned()
        };
        self.add_button(
            button,
            name,
            SettingsAction::ForgetDevice,
            true,
            ControlRole::Button,
        )?;
        Ok(height)
    }

    fn settings_footer(&mut self, bottom: f32) -> Result<()> {
        label(
            self.scene,
            self.target(false),
            &version_label(self.state.version()),
            Rect::new(PAD + 4.0, bottom - 50.0, INNER - 8.0, 26.0),
            Font::Regular,
            12.0,
            self.scene.theme().muted,
        )
    }
}

impl ChoiceRow {
    fn options(self, state: &SettingsState) -> Vec<(SettingsAction, String, bool)> {
        let settings = state.settings();
        match self {
            Self::Theme => [
                (ThemePreference::System, "跟随系统"),
                (ThemePreference::Light, "浅色"),
                (ThemePreference::Dark, "深色"),
            ]
            .into_iter()
            .map(|(theme, name)| {
                (
                    SettingsAction::ChooseTheme(theme),
                    name.to_owned(),
                    settings.theme == theme,
                )
            })
            .collect(),
            Self::Language => [
                (LanguagePreference::System, "跟随系统"),
                (LanguagePreference::ZhCn, "简体中文"),
                (LanguagePreference::En, "English"),
            ]
            .into_iter()
            .map(|(language, name)| {
                (
                    SettingsAction::ChooseLanguage(language),
                    name.to_owned(),
                    settings.language == language,
                )
            })
            .collect(),
            Self::Content(direction) => direction
                .choices()
                .iter()
                .copied()
                .map(|kind| {
                    let source = match kind {
                        SyncKind::Text => "文字",
                        SyncKind::Image => "图片",
                        SyncKind::File => "文件",
                    };
                    (
                        SettingsAction::ToggleType(direction, kind),
                        source.to_owned(),
                        direction.selected(settings).contains(&kind),
                    )
                })
                .collect(),
            Self::ReceiveFolder => vec![
                (
                    SettingsAction::TemporaryReceipts,
                    "临时保存".into(),
                    settings.receive_folder.is_none(),
                ),
                (
                    SettingsAction::ChooseReceiveFolder,
                    "保存到指定文件夹".into(),
                    settings.receive_folder.is_some(),
                ),
            ],
            Self::FileSize => FILE_ASK_MB_CHOICES
                .into_iter()
                .map(|value| {
                    let source = if value == 0 {
                        "不询问".to_owned()
                    } else {
                        format!("{value}MB")
                    };
                    (
                        SettingsAction::ChooseFileAskMb(value),
                        source,
                        settings.file_ask_mb == value,
                    )
                })
                .collect(),
        }
    }
}

pub(super) fn continue_label(phase: ConnectionPhase) -> &'static str {
    match phase {
        ConnectionPhase::DeveloperMode => "我已开启，继续连接",
        _ => crate::stream::retry_label(matches!(
            phase,
            ConnectionPhase::Waiting | ConnectionPhase::Connecting
        )),
    }
}

pub(super) fn version_label(version: &str) -> String {
    if version.is_empty() {
        "CopiaGo".to_owned()
    } else {
        format!("CopiaGo {version}")
    }
}

fn device_strings(device: &DeviceInfo) -> (String, String) {
    // Match the display form in device_info.py, including names composed only of emoji.
    let name: String = device
        .name
        .chars()
        .filter(|character| {
            !matches!(
                character,
                '\u{1F000}'..='\u{10FFFF}' | '\u{200D}' | '\u{20E3}' | '\u{FE0E}' | '\u{FE0F}'
            )
        })
        .collect();
    let mut title = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        title = if device.model.is_empty() {
            "iPhone"
        } else {
            &device.model
        }
        .to_owned();
    }
    let mut parts = Vec::new();
    if !device.model.is_empty() && device.model != title {
        parts.push(device.model.clone());
    }
    if !device.os_version.is_empty() {
        parts.push(format!("iOS {}", device.os_version));
    }
    (title, parts.join(" · "))
}
