use super::*;
use crate::shortcut::ADD_STEPS;

pub(super) fn button_label(a: FileHintAction) -> &'static str {
    match a {
        FileHintAction::Setup => "设置自动保存",
        FileHintAction::RetryZip => "改发 ZIP",
        FileHintAction::Enable => "已添加",
        FileHintAction::Help => "重新添加快捷指令",
        FileHintAction::Manual => "改用手动粘贴",
        FileHintAction::Dismiss => "关闭",
    }
}

impl Chrome {
    pub(super) fn file_hint(
        &mut self,
        scene: &PopupScene,
        measure: &TextMeasurer,
        hint: FileHint,
        y: f32,
    ) -> Result<()> {
        let lang = self.state.language;
        let parent = self.scrolled.clone();
        shape(
            scene,
            &parent,
            Rect::new(PAD, y, INNER, hint.height()),
            12.,
            if matches!(hint, FileHint::TooLarge { .. }) {
                LIGHT_THEME.file_tint
            } else {
                LIGHT_THEME.tint
            },
        )?;
        let size_title;
        let (title, note, extra) = match hint {
            FileHint::TooLarge {
                bytes,
                packed,
                multiple,
            } => {
                let size = format!("{:.1} MiB", bytes as f64 / 1048576.0);
                size_title = tr!(
                    lang,
                    if packed {
                        "打包后 {size}，上限 32 MiB"
                    } else if multiple {
                        "合计至少 {size}，上限 32 MiB"
                    } else {
                        "文件 {size}，上限 32 MiB"
                    },
                    size = size
                )
                .into_owned();
                (
                    size_title.as_str(),
                    if multiple {
                        "请减少文件数量后再发"
                    } else {
                        "文件过大，未发送到 iPhone"
                    },
                    "",
                )
            }
            FileHint::Paste => (
                "在 iPhone 的「文件」里长按空白处粘贴",
                "文件名可能会变",
                "没有「粘贴」？改发 ZIP",
            ),
            FileHint::Unzip => (
                "已把文件打包成 ZIP",
                "在 iPhone 的「文件」里长按空白处粘贴",
                "再轻点 ZIP 压缩包解压",
            ),
            FileHint::Setup => (ADD_STEPS[0], ADD_STEPS[1], ADD_STEPS[2]),
            FileHint::Enabled => (
                "下次发送时，iPhone 会自动保存文件",
                "如果 iPhone 询问能否保存文件，",
                "点「允许一次」或「始终允许」",
            ),
            FileHint::FirstSave => (
                "iPhone 提示保存文件时，点「允许一次」或「始终允许」",
                "打开「文件」，点「浏览」› 我的 iPhone › 下载 › CopiaGo",
                "还没添加「CopiaGo收文件」？",
            ),
            FileHint::Sent => (
                "请在 iPhone 上确认文件是否已保存",
                "打开「文件」，点「浏览」› 我的 iPhone › 下载 › CopiaGo",
                "还没添加「CopiaGo收文件」？",
            ),
            FileHint::Help => (ADD_STEPS[0], ADD_STEPS[1], "添加后，回电脑重新发送文件"),
            FileHint::Failed => (
                "无法启动 iPhone 上的「CopiaGo收文件」",
                "请解锁 iPhone 后重新发送",
                "还没添加「CopiaGo收文件」？",
            ),
        };
        let action = hint.action();
        let caption = tr!(lang, button_label(action));
        let w = button_width(measure, &caption, 24.)?;
        let setup = matches!(hint, FileHint::Setup | FileHint::Help);
        let x = PAD + 12. + if setup { 128. } else { 0. };
        let bottom_action = action == FileHintAction::Help;
        let top = y + if setup { 13. } else { 9. };
        for (i, source) in [title, note, extra].into_iter().enumerate() {
            if source.is_empty() {
                continue;
            }
            let beside_button = !setup && (!bottom_action || i == 2);
            let width = WIDTH - PAD - x - 12. - if beside_button { w + 6. } else { 0. };
            let line_y = if bottom_action && i == 2 {
                y + 58.
            } else {
                top + 20. * i as f32
            };
            let font = if i == 0 {
                Font::Semibold
            } else {
                Font::Regular
            };
            let value = tr!(lang, source);
            debug_assert!(
                measure.width(&value, font, 12.)? <= width,
                "File hint overflows: {value}"
            );
            label(
                scene,
                &parent,
                Rect::new(x, line_y, width, 19.),
                &value,
                (font, 12.),
                if i == 0 {
                    LIGHT_THEME.ink
                } else {
                    LIGHT_THEME.muted
                },
                false,
            )?;
        }
        let bounds = if hint == FileHint::Paste {
            let retry = FileHintAction::RetryZip;
            let label = tr!(lang, button_label(retry));
            let width = w.max(button_width(measure, &label, 24.)?);
            let left = WIDTH - PAD - 12. - width;
            let zip = Button::text(
                scene,
                Rect::new(left, y + 41., width, 30.),
                ButtonStyle::Tinted,
                &label,
                &LIGHT_THEME,
            )?;
            self.button(
                zip,
                Some(HistoryTarget::Action(HistoryAction::FileHint(retry))),
                true,
            )?;
            Rect::new(left, y + 7., width, 30.)
        } else if setup {
            crate::shortcut::draw_qr(scene, &parent, PAD + 8., y + 8.)?;
            let secondary = if hint == FileHint::Help {
                FileHintAction::Manual
            } else {
                FileHintAction::Dismiss
            };
            let close = Button::text(
                scene,
                Rect::new(x + w + 8., y + 86., WIDTH - PAD - 12. - x - w - 8., 32.),
                ButtonStyle::Neutral,
                &tr!(lang, button_label(secondary)),
                &LIGHT_THEME,
            )?;
            self.button(
                close,
                Some(HistoryTarget::Action(HistoryAction::FileHint(secondary))),
                true,
            )?;
            Rect::new(x, y + 86., w, 32.)
        } else {
            let button_y = if bottom_action {
                y + 52.
            } else {
                y + (hint.height() - 32.) / 2.
            };
            Rect::new(WIDTH - PAD - 12. - w, button_y, w, 32.)
        };
        let button = Button::text(
            scene,
            bounds,
            if setup {
                ButtonStyle::Primary
            } else {
                ButtonStyle::Neutral
            },
            &caption,
            &LIGHT_THEME,
        )?;
        self.button(
            button,
            Some(HistoryTarget::Action(HistoryAction::FileHint(action))),
            true,
        )?;
        copiago_core::diagnostic::event(format_args!(
            "event=file_hint_built hint={hint:?} action={action:?}"
        ));
        Ok(())
    }
}
