//! The software update card at the top of Settings: one step of the update at a time,
//! with the buttons that step offers.

use super::super::{UpdatePackage, UpdateStage, format_size};
use super::*;
use crate::components::ButtonStyle;

const BUTTON_HEIGHT: f32 = 32.0;

impl Builder<'_> {
    pub(super) fn update_card(&mut self, update: &UpdateState, y: f32) -> Result<f32> {
        let (scene, language) = (self.scene, self.language);
        let text_x = PAD + 60.0;
        let text_width = WIDTH - PAD - 14.0 - text_x;
        let title = tr!(
            language,
            "发现新版本 {version}",
            version = update.version.as_str()
        );
        let detail = detail(language, update);
        let downloading = matches!(update.stage, UpdateStage::Downloading { .. });
        // The progress line is rewritten in place, so it keeps one line in both languages.
        let lines = if downloading {
            vec![detail.clone()]
        } else {
            self.measure
                .lines(&detail, text_width - 4.0, Font::Regular, 12.0)?
        };
        let detail_y = y + 35.0;
        let mut bottom = detail_y + lines.len() as f32 * 18.0;
        let progress_y = bottom + 8.0;
        if downloading {
            bottom = progress_y + ProgressBar::HEIGHT;
        }
        let buttons = buttons(update);
        let actions_y = bottom + 10.0;
        let height = if buttons.is_empty() {
            bottom + 14.0 - y
        } else {
            actions_y + BUTTON_HEIGHT + 14.0 - y
        };

        let parent = self.target(true).clone();
        background(
            scene,
            &parent,
            Rect::new(PAD, y, INNER, height),
            16.0,
            self.scene.theme().card,
        )?;
        let badge = Rect::new(PAD + 12.0, y + 14.0, 36.0, 36.0);
        background(scene, &parent, badge, 10.0, self.scene.theme().tint)?;
        icon(
            scene,
            &parent,
            badge,
            '\u{E896}',
            18.0,
            self.scene.theme().accent,
        )?;
        label(
            scene,
            &parent,
            &title,
            Rect::new(text_x, y + 12.0, text_width, 21.0),
            Font::Semibold,
            13.5,
            self.scene.theme().ink,
        )?;
        if downloading {
            self.body.update_detail = Some(LiveLabel::new(
                scene,
                &parent,
                Rect::new(text_x, detail_y, text_width, 18.0),
                &detail,
                (Font::Regular, 12.0),
                self.scene.theme().muted,
            )?);
            let mut bar = ProgressBar::new(
                scene,
                Vector2::new(text_x, progress_y),
                text_width,
                self.scene.theme(),
            )?;
            let progress = update
                .progress()
                .map_or(ProgressState::Indeterminate, ProgressState::Determinate);
            bar.set_state(self.animator, progress)?;
            parent.Children()?.InsertAtTop(bar.visual())?;
            self.body.update_progress = Some(bar);
        } else {
            let color = if matches!(update.stage, UpdateStage::Failed(_)) {
                self.scene.theme().danger
            } else {
                self.scene.theme().muted
            };
            for (index, line) in lines.iter().enumerate() {
                label(
                    scene,
                    &parent,
                    line,
                    Rect::new(text_x, detail_y + index as f32 * 18.0, text_width, 18.0),
                    Font::Regular,
                    12.0,
                    color,
                )?;
            }
        }

        let count = buttons.len() as f32;
        let width = (INNER - 24.0 - 8.0 * (count - 1.0).max(0.0)) / count.max(1.0);
        for (index, (action, source, style)) in buttons.into_iter().enumerate() {
            let text = tr!(language, source).into_owned();
            let bounds = Rect::new(
                PAD + 12.0 + index as f32 * (width + 8.0),
                actions_y,
                width,
                BUTTON_HEIGHT,
            );
            let button = Button::text(scene, bounds, style, &text, self.scene.theme())?;
            self.add_button(button, text, action, true, ControlRole::Button)?;
        }
        Ok(y + height)
    }
}

fn buttons(update: &UpdateState) -> Vec<(SettingsAction, &'static str, ButtonStyle)> {
    use ButtonStyle::{Neutral, Primary, Tinted};
    match (&update.stage, update.package) {
        (UpdateStage::Available, UpdatePackage::Page) => {
            vec![(SettingsAction::OpenUpdate, "在 GitHub 下载", Tinted)]
        }
        (UpdateStage::Available, _) => vec![
            (SettingsAction::DownloadUpdate, "下载", Primary),
            (SettingsAction::OpenUpdate, "更新说明", Neutral),
        ],
        (UpdateStage::Downloading { .. }, _) => {
            vec![(SettingsAction::CancelUpdate, "取消下载", Neutral)]
        }
        (UpdateStage::Ready, _) => vec![
            (SettingsAction::InstallUpdate, "安装", Primary),
            (SettingsAction::OpenUpdate, "更新说明", Neutral),
        ],
        (UpdateStage::Confirming, _) => vec![
            (SettingsAction::ConfirmInstall, "继续安装", Primary),
            (SettingsAction::CancelUpdate, "取消", Neutral),
        ],
        (UpdateStage::Saved { .. }, _) => vec![
            (SettingsAction::RevealUpdate, "在文件夹中显示", Primary),
            (SettingsAction::QuitForUpdate, "退出 CopiaGo", Neutral),
        ],
        (UpdateStage::Failed(_), UpdatePackage::Page) => {
            vec![(SettingsAction::OpenUpdate, "在 GitHub 下载", Tinted)]
        }
        (UpdateStage::Failed(_), _) => vec![
            (SettingsAction::DownloadUpdate, "重试", Primary),
            (SettingsAction::OpenUpdate, "在 GitHub 下载", Neutral),
        ],
        (UpdateStage::Choosing | UpdateStage::Installing, _) => Vec::new(),
    }
}

/// The line under the card title for the current step.
pub(super) fn detail(language: Language, update: &UpdateState) -> String {
    let size = format_size(update.size);
    match &update.stage {
        UpdateStage::Available => match update.package {
            UpdatePackage::Installer => {
                tr!(
                    language,
                    "安装包 {size}，下载后即可安装",
                    size = size.as_str()
                )
            }
            UpdatePackage::Portable => tr!(
                language,
                "便携版压缩包 {size}，下载时可以选择保存位置",
                size = size.as_str()
            ),
            UpdatePackage::Page => tr!(language, "请在 GitHub 下载这个版本"),
        },
        UpdateStage::Choosing => tr!(language, "请在弹出的窗口中选择保存位置…"),
        UpdateStage::Downloading { received } => tr!(
            language,
            "正在下载 {received} / {total}",
            received = format_size(*received).as_str(),
            total = size.as_str()
        ),
        UpdateStage::Ready => tr!(language, "已下载并校验通过，可以安装"),
        UpdateStage::Confirming => {
            tr!(
                language,
                "安装时 CopiaGo 会先关闭，安装完成后会自动重新打开。"
            )
        }
        UpdateStage::Installing => tr!(language, "正在启动安装程序…"),
        UpdateStage::Saved { path } => tr!(
            language,
            "已保存到 {path}。退出 CopiaGo 后，把压缩包中的文件解压覆盖到当前文件夹，数据会保留。",
            path = path.as_str()
        ),
        UpdateStage::Failed(reason) => return reason.render(language).into(),
    }
    .into_owned()
}
