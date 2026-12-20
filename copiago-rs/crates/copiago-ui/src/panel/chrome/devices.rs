//! Source filter and manual file destinations are separate interactions.
//! All pointer and keyboard actions carry a pairing key, never a list position.
use super::*;
use crate::history::Recipients;
use crate::panel::widgets::{glyph, label};
use crate::settings_page::PhoneView;

#[derive(PartialEq)]
struct State {
    phones: Vec<PhoneView>,
    filter: Filter,
    device: Option<i64>,
    sources: bool,
    send: Option<Recipients>,
    page: usize,
    height: f32,
}

#[derive(Default)]
pub(super) struct Menu {
    state: Option<State>,
    layer: Option<ContainerVisual>,
    buttons: Vec<ChromeButton>,
    body: Option<Rect>,
}

impl Menu {
    pub(super) fn open(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| s.sources || s.send.is_some())
    }
    pub(super) fn displayed(&self) -> bool {
        self.state.is_some()
    }
    pub(super) fn hit(&self, point: Vector2) -> Option<HistoryTarget> {
        self.buttons
            .iter()
            .rev()
            .filter(|b| {
                !(b.target == HistoryTarget::Sources
                    && self.state.as_ref().is_some_and(|s| s.send.is_some()))
            })
            .find(|b| b.button.bounds().contains(point))
            .map(|b| {
                if b.button.enabled() {
                    b.target
                } else {
                    HistoryTarget::OverlayBody
                }
            })
            .or_else(|| {
                self.body
                    .filter(|rect| rect.contains(point))
                    .map(|_| HistoryTarget::OverlayBody)
            })
            .or_else(|| self.open().then_some(HistoryTarget::DismissOverlay))
    }
    pub(super) fn controls(&self) -> Vec<(HistoryTarget, String, Rect, bool)> {
        self.buttons
            .iter()
            .filter(|b| !self.open() || b.target != HistoryTarget::Sources)
            .map(|b| {
                (
                    b.target,
                    b.label.clone(),
                    b.button.bounds(),
                    b.button.enabled(),
                )
            })
            .collect()
    }
    pub(super) fn interaction(
        &mut self,
        a: &Animator,
        hover: Option<HistoryTarget>,
        press: Option<HistoryTarget>,
    ) -> Result<()> {
        for b in &mut self.buttons {
            let i = if press == Some(b.target) {
                Interaction::Pressed
            } else if hover == Some(b.target) {
                Interaction::Hovered
            } else {
                Interaction::Idle
            };
            b.button.set_interaction(a, i)?;
        }
        Ok(())
    }
    fn button(
        &mut self,
        scene: &PopupScene,
        rect: Rect,
        style: ButtonStyle,
        name: &str,
        target: HistoryTarget,
        enabled: bool,
    ) -> Result<()> {
        let button = if target == HistoryTarget::Sources {
            Button::dropdown(
                scene,
                rect,
                name,
                self.state.as_ref().is_some_and(|s| s.sources),
            )?
        } else {
            Button::text(scene, rect, style, name, scene.theme())?
        }
        .with_enabled(enabled)?;
        self.layer
            .as_ref()
            .unwrap()
            .Children()?
            .InsertAtTop(button.visual())?;
        self.buttons.push(ChromeButton {
            target,
            button,
            label: name.into(),
            tooltip: None,
        });
        Ok(())
    }
    pub(super) fn update(
        &mut self,
        scene: &PopupScene,
        root: &ContainerVisual,
        page: &HistoryPage,
        height: f32,
        left: f32,
        right: f32,
    ) -> Result<()> {
        let next = (page.phones.len() >= 2
            || page.overlay_open()
            || page.device_filter().is_some())
        .then(|| State {
            phones: page.phones.clone(),
            filter: page.filter(),
            device: page.device_filter(),
            sources: page.sources_open,
            send: page.recipients.clone(),
            page: page.overlay_page,
            height,
        });
        if self.state == next {
            return Ok(());
        }
        if let Some(old) = self.layer.take() {
            root.Children()?.Remove(&old)?;
        }
        self.buttons.clear();
        self.body = None;
        self.state = next;
        if self.state.is_none() {
            return Ok(());
        }
        let language = page.language();
        let theme = scene.theme();
        let layer = group(scene, root, Rect::new(0., 0., WIDTH, height))?;
        self.layer = Some(layer.clone());
        let title = match page.filter() {
            Filter::All => tr!(language, "全部设备"),
            Filter::Phone => page
                .device_filter()
                .and_then(|k| page.phone_title(k))
                .map(Into::into)
                .unwrap_or_else(|| tr!(language, "所有 iPhone")),
            Filter::Pc => tr!(language, "电脑"),
        };
        self.button(
            scene,
            Rect::new(left, 14., right - left, 28.),
            ButtonStyle::Neutral,
            &title,
            HistoryTarget::Sources,
            true,
        )?;
        if page.sources_open {
            let mut choices = vec![
                (
                    HistoryTarget::Filter(Filter::All),
                    tr!(language, "全部设备").into_owned(),
                ),
                (
                    HistoryTarget::Filter(Filter::Pc),
                    tr!(language, "电脑").into_owned(),
                ),
                (
                    HistoryTarget::Filter(Filter::Phone),
                    tr!(language, "所有 iPhone").into_owned(),
                ),
            ];
            choices.extend(
                page.phones
                    .iter()
                    .map(|p| (HistoryTarget::Device(p.key), p.title.clone())),
            );
            let current = page
                .device_filter()
                .map(HistoryTarget::Device)
                .unwrap_or(HistoryTarget::Filter(page.filter()));
            let width = 208.;
            let count = (((height - 110.) / 36.).floor() as usize).max(1);
            let (start, end, paged) = bounds(choices.len(), page.overlay_page, count);
            let h = (end - start) as f32 * 36. + 12. + if paged { 36. } else { 0. };
            shape(
                scene,
                &layer,
                Rect::new(left - 1., 45., width + 2., h + 2.),
                13.,
                theme.divider,
            )?;
            shape(
                scene,
                &layer,
                Rect::new(left, 46., width, h),
                12.,
                theme.surface,
            )?;
            self.body = Some(Rect::new(left, 46., width, h));
            let mut y = 52.;
            for (target, name) in &choices[start..end] {
                let (style, text) = if *target == current {
                    (ButtonStyle::Tinted, format!("✓  {name}"))
                } else {
                    (ButtonStyle::Neutral, name.clone())
                };
                self.button(
                    scene,
                    Rect::new(left + 6., y, width - 12., 32.),
                    style,
                    &text,
                    *target,
                    true,
                )?;
                y += 36.;
            }
            if paged {
                self.pages(scene, left + 6., y, start > 0, end < choices.len())?;
            }
        }
        if let Some(pick) = &page.recipients {
            let count = (((height - 204.) / 58.).floor() as usize).max(1);
            let (start, end, paged) = bounds(pick.keys.len(), page.overlay_page, count);
            let h = (end - start) as f32 * 58. + 174.0 + if paged { 36. } else { 0. };
            let y = height - h;
            self.body = Some(Rect::new(0., y, WIDTH, h));
            let mut shade = crate::composition::rgb(18, 28, 40);
            shade.A = 48;
            shape(scene, &layer, Rect::new(0., 0., WIDTH, height), 0., shade)?;
            // Keep only the sheet's upper corners rounded.
            shape(
                scene,
                &layer,
                Rect::new(0., y, WIDTH, h + 22.),
                22.,
                theme.surface,
            )?;
            label(
                scene,
                &layer,
                22.,
                y + 18.,
                WIDTH - 85.,
                &tr!(language, "选择接收设备"),
                (Font::Bold, 18.),
                theme.ink,
            )?;
            self.button(
                scene,
                Rect::new(WIDTH - 54., y + 13., 34., 32.),
                ButtonStyle::Neutral,
                "×",
                HistoryTarget::DismissOverlay,
                true,
            )?;
            shape(
                scene,
                &layer,
                Rect::new(20., y + 55., WIDTH - 40., 44.),
                10.,
                theme.card,
            )?;
            let (extension, color) = super::super::items::file_badge(&pick.title);
            shape(scene, &layer, Rect::new(27., y + 61., 32., 32.), 7., color)?;
            let badge =
                crate::components::text(scene, &extension, Font::Bold, 8.5, 32., theme.white)?;
            badge.visual.SetOffset(crate::components::xy(
                (43. - badge.size.X / 2.).round(),
                (y + 77. - badge.size.Y / 2.).round(),
            ))?;
            layer.Children()?.InsertAtTop(&badge.visual)?;
            label(
                scene,
                &layer,
                64.,
                y + 67.,
                WIDTH - 96.,
                &pick.title,
                (Font::Semibold, 14.),
                theme.ink,
            )?;
            let mut pos = y + 106.;
            for &key in &pick.keys[start..end] {
                let view = page.phones.iter().find(|p| p.key == key);
                let name = view.map_or_else(
                    || tr!(language, "未连接").into_owned(),
                    |p| {
                        if p.file_busy && p.online {
                            format!("{}   ·   {}", p.title, tr!(language, "正在发送文件"))
                        } else {
                            format!("{}   ·   {}", p.title, p.detail)
                        }
                    },
                );
                let on = pick.checked.contains(&key);
                let online = view.is_some_and(PhoneView::can_receive_file);
                self.button(
                    scene,
                    Rect::new(20., pos, WIDTH - 40., 52.),
                    if on {
                        ButtonStyle::Tinted
                    } else {
                        ButtonStyle::Neutral
                    },
                    " ",
                    HistoryTarget::Recipient(key),
                    online,
                )?;
                self.buttons.last_mut().unwrap().label =
                    format!("{}  {name}", if on { "✓" } else { "□" });
                let ink = if online { theme.ink } else { theme.muted };
                glyph(
                    scene,
                    &layer,
                    Vector2::new(46., pos + 26.),
                    '\u{E8EA}',
                    19.,
                    if online { theme.accent } else { theme.muted },
                )?;
                let title = view.map_or(name.as_str(), |v| &v.title);
                label(
                    scene,
                    &layer,
                    70.,
                    pos + 6.,
                    WIDTH - 148.,
                    title,
                    (Font::Semibold, 14.),
                    ink,
                )?;
                if let Some(view) = view {
                    let detail = if view.file_busy && view.online {
                        tr!(language, "正在发送文件")
                    } else {
                        std::borrow::Cow::Borrowed(view.detail.as_str())
                    };
                    label(
                        scene,
                        &layer,
                        70.,
                        pos + 26.,
                        WIDTH - 148.,
                        &detail,
                        (Font::Regular, 12.),
                        theme.muted,
                    )?;
                }
                shape(
                    scene,
                    &layer,
                    Rect::new(WIDTH - 59., pos + 15., 22., 22.),
                    5.,
                    if on { theme.accent } else { theme.switch_off },
                )?;
                if on {
                    glyph(
                        scene,
                        &layer,
                        Vector2::new(WIDTH - 48., pos + 26.),
                        '\u{E73E}',
                        13.,
                        theme.on_accent,
                    )?;
                } else {
                    shape(
                        scene,
                        &layer,
                        Rect::new(WIDTH - 57.5, pos + 16.5, 19., 19.),
                        4.,
                        theme.surface,
                    )?;
                }
                pos += 58.;
            }
            if paged {
                self.pages(scene, 20., pos, start > 0, end < pick.keys.len())?;
            }
            let n = pick.checked.len();
            let send = tr!(language, "发送到 {count} 台设备", count = n);
            self.button(
                scene,
                Rect::new(20., height - 53., 90., 38.),
                ButtonStyle::Neutral,
                &tr!(language, "取消"),
                HistoryTarget::DismissOverlay,
                true,
            )?;
            self.button(
                scene,
                Rect::new(WIDTH - 252., height - 53., 232., 38.),
                ButtonStyle::Primary,
                &send,
                HistoryTarget::Action(HistoryAction::ConfirmRecipients),
                n > 0,
            )?;
        }
        Ok(())
    }
    fn pages(&mut self, scene: &PopupScene, x: f32, y: f32, back: bool, next: bool) -> Result<()> {
        self.button(
            scene,
            Rect::new(x, y, 92., 30.),
            ButtonStyle::Neutral,
            "‹",
            HistoryTarget::PageOverlay(false),
            back,
        )?;
        self.button(
            scene,
            Rect::new(x + 100., y, 92., 30.),
            ButtonStyle::Neutral,
            "›",
            HistoryTarget::PageOverlay(true),
            next,
        )
    }
}
fn bounds(len: usize, page: usize, count: usize) -> (usize, usize, bool) {
    let start = page.min(len.saturating_sub(1) / count) * count;
    (start, (start + count).min(len), len > count)
}
