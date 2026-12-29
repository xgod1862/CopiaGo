//! One retained visual per stream item. Items are built once and repainted
//! only when their revision changes; the file card updates its rows in place.

use chrono::NaiveDate;
use copiago_core::{
    history::Source,
    i18n::{Language, tr},
};
use windows::{
    UI::{
        Color,
        Composition::{ContainerVisual, InsetClip, ShapeVisual},
    },
    core::{Interface, Result, h},
};
use windows_numerics::Vector2;

use super::{
    INNER, MOVE, PAD, WIDTH,
    card::{self, CardVisual},
    selection::TextBody,
    widgets::{Align, Bar, FadeLabel, glyph, group, label, shape},
};
use crate::{
    animation::{Animator, Tween},
    components::{Button, ButtonStyle, Rect, Theme, holder, xy},
    composition::{Font, PopupScene, RoundedRectangle, TextMeasurer, TextStyle},
    history::{
        FileHint, HistoryAction, HistoryOffer, HistoryPage, HistoryRowId, HistoryTarget, SendMark,
    },
    stream::{self, Key, Tone, fold_text, human_size},
};

/// Room for the device glyph beside each bubble.
const GUTTER: f32 = 28.0;
const BUBBLE_MAX: f32 = 300.0;
const BUBBLE_PAD: f32 = 12.0;
const TEXT_SIZE: f32 = 13.5;
const LINK_HEIGHT: f32 = 18.0;
const FOOTER_OFFSET: f32 = LINK_HEIGHT + 6.0;
const ACTION: f32 = 28.0;

pub(super) const TIP_COPY: usize = 0;
pub(super) const TIP_SEND: usize = 1;
pub(super) const TIP_DELETE: usize = 2;
pub(super) const TIP_SETTINGS: usize = 3;
pub(super) const TIP_CLEAR: usize = 4;
const TIP_REVEAL_FILE: usize = 5;
pub(super) const TIP_GITHUB: usize = 6;
/// Tooltip labels, indexed by the constants above.
pub(super) const TOOLTIPS: [&str; 7] = [
    "复制",
    "发到 iPhone",
    "删除",
    "设置",
    "清空",
    "在文件资源管理器中显示",
    "在 GitHub 上查看 CopiaGo",
];

/// A button inside an item. Bounds are relative to the item's root.
pub(super) struct ItemButton {
    pub(super) target: HistoryTarget,
    pub(super) button: Button,
    pub(super) label: String,
    /// Shown only while its row is hovered or selected.
    pub(super) hover: bool,
    pub(super) tooltip: Option<usize>,
}

/// A clickable text, such as "Show all". Bounds are relative to the item's root.
pub(super) struct Link {
    pub(super) rect: Rect,
    pub(super) underline: ShapeVisual,
    pub(super) target: HistoryTarget,
    pub(super) label: String,
}

pub(super) fn underline(
    scene: &PopupScene,
    parent: &ContainerVisual,
    x: f32,
    y: f32,
    width: f32,
) -> Result<ShapeVisual> {
    let line = shape(
        scene,
        parent,
        Rect::new(x, y, width, 1.0),
        0.5,
        scene.theme().accent,
    )?;
    line.visual.SetIsVisible(false)?;
    Ok(line.visual)
}

impl Link {
    // File icons and names stay at the top of the item. Text folding links
    // follow the bottom edge as the bubble resizes.
    pub(super) fn bounds(&self, height_delta: f32) -> Rect {
        match self.target {
            HistoryTarget::Action(HistoryAction::OpenFile(_)) => self.rect,
            _ => self.rect.translated(Vector2::new(0.0, height_delta)),
        }
    }

    pub(super) fn hit(&self, point: Vector2, height_delta: f32) -> bool {
        let rect = self.bounds(height_delta);
        rect.contains(point)
            && (!matches!(
                self.target,
                HistoryTarget::Action(HistoryAction::OpenFile(_))
            ) || point.X < rect.x + 32.0
                || point.Y < rect.y + 19.0)
    }
}

pub(super) struct Image {
    pub(super) tile: Rect,
    pub(super) holder: ContainerVisual,
    pub(super) loaded: bool,
    pub(super) invalid: bool,
}

pub(super) struct OfferProgress {
    id: u64,
    bar: Bar,
    percent: FadeLabel,
    reason: FadeLabel,
}

pub(super) struct ItemVisual {
    pub(super) root: ContainerVisual,
    pub(super) height: f32,
    pub(super) row: Option<HistoryRowId>,
    pub(super) name: String,
    pub(super) buttons: Vec<ItemButton>,
    pub(super) links: Vec<Link>,
    pub(super) actions: Option<ContainerVisual>,
    pub(super) actions_shown: bool,
    pub(super) image: Option<Image>,
    pub(super) text: Option<TextBody>,
    pub(super) card: Option<CardVisual>,
    pub(super) offer: Option<OfferProgress>,
    pub(super) bubble: Option<BubbleParts>,
}

/// The parts of a history bubble that `resize_bubble` animates.
pub(super) struct BubbleParts {
    shape: RoundedRectangle,
    pub(super) selection: RoundedRectangle,
    /// The bubble in item coordinates.
    rect: Rect,
    /// The body, offset to the bubble's left edge.
    content: ContainerVisual,
    /// Text controls stay at the bubble's moving bottom edge.
    footer: Option<ContainerVisual>,
    /// The status line under the bubble, offset to its bottom edge.
    below: Option<ContainerVisual>,
}

pub(super) struct Context<'a> {
    pub(super) scene: &'a PopupScene,
    pub(super) animator: &'a Animator,
    pub(super) measure: &'a TextMeasurer,
    pub(super) page: &'a HistoryPage,
    pub(super) language: Language,
    pub(super) today: NaiveDate,
}

impl Context<'_> {
    fn tr(&self, source: &'static str) -> String {
        tr!(self.language, source).into_owned()
    }
}

impl ItemVisual {
    fn empty(scene: &PopupScene, height: f32) -> Result<Self> {
        let root = holder(scene, Rect::new(0.0, 0.0, WIDTH, height.max(1.0)))?;
        root.SetClip(&scene.compositor().CreateInsetClip()?)?;
        Ok(Self {
            root,
            height,
            row: None,
            name: String::new(),
            buttons: Vec::new(),
            links: Vec::new(),
            actions: None,
            actions_shown: false,
            image: None,
            text: None,
            card: None,
            offer: None,
            bubble: None,
        })
    }

    fn resize(&mut self, height: f32) -> Result<()> {
        self.height = height;
        self.root.SetSize(Vector2::new(WIDTH, height.max(1.0)))
    }

    fn add_button(&mut self, item: ItemButton, parent: &ContainerVisual) -> Result<()> {
        parent.Children()?.InsertAtTop(item.button.visual())?;
        self.buttons.push(item);
        Ok(())
    }
}

/// Builds the visual for one stream item, or `None` if its data is gone.
pub(super) fn build(ctx: &Context<'_>, item: &stream::Item) -> Result<Option<ItemVisual>> {
    match item.key {
        Key::Time(_) => item.at.map(|at| time(ctx, at)).transpose(),
        Key::Tip(id) => ctx
            .page
            .tip(id)
            .map(|tip| {
                self::tip(
                    ctx,
                    id,
                    &tip.text.render(ctx.language),
                    tip.tone,
                    tip.action,
                )
            })
            .transpose(),
        Key::Entry { source, id } => {
            let id = HistoryRowId {
                source: match source {
                    stream::Source::Phone => Source::Phone,
                    stream::Source::Pc => Source::Pc,
                },
                id,
            };
            bubble(ctx, id)
        }
        Key::Batch(id) => ctx
            .page
            .card(id)
            .map(|card| card_item(ctx, card))
            .transpose(),
        Key::Offer(id) => ctx
            .page
            .offer(id)
            .map(|offer| offer_item(ctx, offer))
            .transpose(),
    }
}

fn time(ctx: &Context<'_>, at: chrono::NaiveDateTime) -> Result<ItemVisual> {
    let mut item = ItemVisual::empty(ctx.scene, 26.0)?;
    let value = stream::time_label(at, ctx.today, ctx.language);
    let surface = crate::components::text(
        ctx.scene,
        &value,
        Font::Regular,
        11.5,
        INNER,
        ctx.scene.theme().muted,
    )?;
    surface.visual.SetOffset(crate::components::xy(
        ((WIDTH - surface.size.X) / 2.0).round(),
        6.0,
    ))?;
    item.root.Children()?.InsertAtTop(&surface.visual)?;
    item.name = value;
    Ok(item)
}

fn tone_colors(theme: &Theme, tone: Tone) -> (char, Color, Color) {
    match tone {
        Tone::Info => ('\u{E946}', theme.control, theme.muted),
        Tone::Success => ('\u{E73E}', theme.tint, theme.accent),
        Tone::Warning => (
            '\u{E7BA}',
            theme.disconnected.background,
            theme.disconnected.text,
        ),
    }
}

/// A centered system tip: one sentence and at most one action.
fn tip(
    ctx: &Context<'_>,
    id: u64,
    text: &str,
    tone: Tone,
    action: Option<stream::TipAction>,
) -> Result<ItemVisual> {
    let (icon, fill, ink) = tone_colors(ctx.scene.theme(), tone);
    let action_text = action.map(|action| action.label().render(ctx.language).into_owned());
    let action_width = match &action_text {
        Some(caption) => ctx.measure.width(caption, Font::Semibold, 12.0)?.ceil() + 12.0,
        None => 0.0,
    };
    let max_text = INNER - 24.0 - 20.0 - action_width;
    // Use the actual wrapped surface, including DirectWrite's padding. An
    // exact-width estimate can wrap the final glyph onto an unplanned line.
    let surface = ctx.scene.wrapped_text(
        text,
        TextStyle {
            font: Font::Regular,
            size: 12.0,
            max_width: max_text,
            color: ctx.scene.theme().soft_ink,
        },
        6,
    )?;
    let pill_height = (surface.size.Y + 6.0).ceil().max(26.0);
    let width = (surface.size.X + 44.0 + action_width).ceil().min(INNER);
    let mut item = ItemVisual::empty(ctx.scene, pill_height + 4.0)?;
    let x = ((WIDTH - width) / 2.0).round();
    shape(
        ctx.scene,
        &item.root,
        Rect::new(x, 2.0, width, pill_height),
        13.0,
        fill,
    )?;
    glyph(
        ctx.scene,
        &item.root,
        Vector2::new(x + 18.0, 2.0 + pill_height / 2.0),
        icon,
        12.0,
        ink,
    )?;
    surface.visual.SetOffset(crate::components::xy(
        x + 30.0,
        (2.0 + (pill_height - surface.size.Y) / 2.0).round(),
    ))?;
    item.root.Children()?.InsertAtTop(&surface.visual)?;
    if let Some(caption) = action_text {
        let left = x + 30.0 + surface.size.X + 8.0;
        let link = label(
            ctx.scene,
            &item.root,
            left,
            2.0 + (pill_height - 17.0) / 2.0,
            action_width,
            &caption,
            (Font::Semibold, 12.0),
            ctx.scene.theme().accent,
        )?;
        item.links.push(Link {
            rect: Rect::new(left - 4.0, 2.0, link.size.X + 8.0, pill_height),
            underline: underline(
                ctx.scene,
                &item.root,
                left,
                2.0 + (pill_height + 17.0) / 2.0,
                link.size.X,
            )?,
            target: HistoryTarget::Tip(id),
            label: caption,
        });
    }
    item.name = text.to_owned();
    Ok(item)
}

/// Left edge for a bubble of `width` on `source`'s side.
fn bubble_x(source: Source, width: f32) -> f32 {
    match source {
        Source::Phone => PAD + GUTTER,
        Source::Pc => WIDTH - PAD - GUTTER - width,
    }
}

fn device_glyph(ctx: &Context<'_>, parent: &ContainerVisual, source: Source, y: f32) -> Result<()> {
    let (x, icon) = match source {
        Source::Phone => (PAD + 10.0, '\u{E8EA}'),
        Source::Pc => (WIDTH - PAD - 10.0, '\u{E7F4}'),
    };
    glyph(
        ctx.scene,
        parent,
        Vector2::new(x, y),
        icon,
        13.0,
        ctx.scene.theme().muted,
    )?;
    Ok(())
}

fn bubble_fill(theme: &Theme, source: Source) -> Color {
    match source {
        Source::Phone => theme.card,
        Source::Pc => theme.tint,
    }
}

enum Body {
    Text { text: String, link: bool },
    Image,
    File { name: String, meta: String },
}

fn body(entry: &copiago_core::history::Entry, language: Language) -> Body {
    let preview = String::from_utf8_lossy(&entry.preview);
    match entry.kind.as_str() {
        "image" => Body::Image,
        "pc_files" => Body::File {
            name: preview.into_owned(),
            meta: tr!(language, "只在电脑上").into_owned(),
        },
        "file" => {
            let mut lines = preview.lines();
            let name = lines.next().unwrap_or_default().to_owned();
            let meta = human_size(
                lines
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(entry.size),
            );
            Body::File { name, meta }
        }
        _ => Body::Text {
            link: preview.starts_with("http://") || preview.starts_with("https://"),
            text: preview.into_owned(),
        },
    }
}

#[test]
fn phone_file_metadata_shows_units_and_uses_the_exact_size() {
    for (preview, expected) in [
        ("a.txt\n13", "13 B"),
        ("a.txt\n0", "0 B"),
        ("a.txt\n2048", "2 KB"),
        ("a.txt", "22 B"),
    ] {
        let entry = copiago_core::history::Entry {
            device_key: 0,
            kind: "file".into(),
            size: 22,
            preview: preview.into(),
            ..Default::default()
        };
        let Body::File { meta, .. } = body(&entry, Language::ZhCn) else {
            panic!()
        };
        assert_eq!(meta, expected);
    }
}

fn mark_text(theme: &Theme, mark: SendMark) -> (&'static str, Color) {
    match mark {
        SendMark::Sending => ("正在发送到 iPhone…", theme.muted),
        SendMark::Sent => ("已发送到 iPhone", theme.accent),
        SendMark::Saved => ("已保存到 iPhone", theme.accent),
        SendMark::PartiallySaved => ("部分已保存，请核对后重试", theme.disconnected.text),
        SendMark::CheckBatch => ("请逐项核对发送结果", theme.disconnected.text),
        SendMark::SaveFailed => ("已发送，iPhone 保存失败", theme.danger),
        SendMark::SaveUnconfirmed => ("已发送，保存未确认", theme.disconnected.text),
        SendMark::DeliveryUnconfirmed => ("发送结果未确认", theme.disconnected.text),
        SendMark::Failed => ("发送到 iPhone 失败", theme.danger),
    }
}

fn bubble(ctx: &Context<'_>, id: HistoryRowId) -> Result<Option<ItemVisual>> {
    let Some(entry) = ctx.page.entry(id) else {
        return Ok(None);
    };
    let mut item = ItemVisual::empty(ctx.scene, 1.0)?;
    item.row = Some(id);
    let source = id.source;
    let body = body(entry, ctx.language);
    let inner = BUBBLE_MAX - 2.0 * BUBBLE_PAD;
    let content = ctx.scene.compositor().CreateContainerVisual()?;
    let mut footer = None;
    let (bubble_width, bubble_height) = match &body {
        Body::Text { text, link } => {
            let page = ctx.page.text_page(id);
            let truncated = entry.chars.is_none_or(|count| count > text.chars().count());
            let (text, back, more) = page.unwrap_or((text.as_str(), false, false));
            // Match the two device pixels reserved by the drawing surface.
            let lines = ctx.measure.lines(
                text,
                inner - 2.0 / ctx.scene.scale(),
                Font::Regular,
                TEXT_SIZE,
            )?;
            let fold = fold_text(lines.len(), entry.chars, page.is_some(), truncated);
            let surface = ctx.scene.wrapped_text(
                text,
                TextStyle {
                    font: Font::Regular,
                    size: TEXT_SIZE,
                    max_width: inner,
                    color: if *link {
                        ctx.scene.theme().link_ink
                    } else {
                        ctx.scene.theme().ink
                    },
                },
                fold.visible_lines.map_or(128, |n| n as u8),
            )?;
            surface
                .visual
                .SetOffset(crate::components::xy(BUBBLE_PAD, BUBBLE_PAD - 2.0))?;
            content.Children()?.InsertAtTop(&surface.visual)?;
            if entry.kind == "text" {
                item.text = Some(TextBody::new(
                    &content,
                    &surface,
                    ctx.scene.scale(),
                    ctx.scene.theme().accent,
                )?);
            }
            let mut height = surface.size.Y + 2.0 * BUBBLE_PAD - 4.0;
            let mut width = surface.size.X + 2.0 * BUBBLE_PAD;
            if let Some(toggle) = fold.toggle {
                let links = ctx.scene.compositor().CreateContainerVisual()?;
                let mut left = BUBBLE_PAD;
                for (shown, target, caption) in [
                    (
                        true,
                        HistoryTarget::Expand(id),
                        toggle.render(ctx.language).into_owned(),
                    ),
                    (
                        back,
                        HistoryTarget::TextPage {
                            row: id,
                            forward: false,
                        },
                        ctx.tr("上一页"),
                    ),
                    (
                        more,
                        HistoryTarget::TextPage {
                            row: id,
                            forward: true,
                        },
                        ctx.tr("下一页"),
                    ),
                ] {
                    if !shown {
                        continue;
                    }
                    let link = label(
                        ctx.scene,
                        &links,
                        left,
                        0.0,
                        inner,
                        &caption,
                        (Font::Semibold, 12.0),
                        ctx.scene.theme().accent,
                    )?;
                    width = width.max(left + link.size.X + BUBBLE_PAD);
                    item.links.push(Link {
                        underline: underline(ctx.scene, &links, left, 17.0, link.size.X)?,
                        rect: Rect::new(left - 6.0, height - 8.0, link.size.X + 12.0, 24.0),
                        target,
                        label: caption,
                    });
                    left += link.size.X + 18.0;
                }
                footer = Some(links);
                height += LINK_HEIGHT;
            }
            item.name = text.chars().take(80).collect();
            if item.name.trim().is_empty() {
                item.name = ctx.tr("文字");
            }
            (width.max(48.0), height)
        }
        Body::Image => {
            let aspect = png_aspect(&entry.preview).unwrap_or(1.5);
            let tile_width = 200.0;
            let tile_height = (tile_width / aspect).clamp(90.0, 220.0).round();
            let tile = Rect::new(6.0, 6.0, tile_width, tile_height);
            shape(ctx.scene, &content, tile, 8.0, ctx.scene.theme().card_hover)?;
            let holder = group(ctx.scene, &content, tile)?;
            let members = ctx.page.image_group(id);
            let caption = if members.len() > 1 {
                let index = members.partition_point(|other| *other <= id.id);
                format!(
                    "{} {index}/{} · {}",
                    ctx.tr("图片"),
                    members.len(),
                    human_size(entry.size)
                )
            } else {
                format!("{} · {}", ctx.tr("图片"), human_size(entry.size))
            };
            label(
                ctx.scene,
                &content,
                10.0,
                tile.bottom() + 4.0,
                tile_width,
                &caption,
                (Font::Regular, 11.5),
                ctx.scene.theme().muted,
            )?;
            item.image = Some(Image {
                tile,
                holder,
                loaded: false,
                invalid: false,
            });
            item.name = caption;
            let mut height = tile.bottom() + 24.0;
            if members.last() == Some(&id.id) && (members.len() > 1 || source == Source::Pc) {
                use crate::history::ImageGroupAction;
                let mut left = 10.0;
                for (show, action, title) in [
                    (source == Source::Phone, ImageGroupAction::Copy, "复制整组"),
                    (
                        source == Source::Pc && members.len() > 1,
                        ImageGroupAction::Send,
                        "发送整组",
                    ),
                    (
                        source == Source::Pc,
                        ImageGroupAction::Originals,
                        "发送原文件",
                    ),
                ] {
                    if !show {
                        continue;
                    }
                    let caption = ctx.tr(title);
                    let link = label(
                        ctx.scene,
                        &content,
                        left,
                        height,
                        tile_width - left,
                        &caption,
                        (Font::Semibold, 12.0),
                        ctx.scene.theme().accent,
                    )?;
                    item.links.push(Link {
                        underline: underline(
                            ctx.scene,
                            &content,
                            left,
                            height + 17.0,
                            link.size.X,
                        )?,
                        rect: Rect::new(left - 5.0, height - 3.0, link.size.X + 10.0, 23.0),
                        target: HistoryTarget::Action(HistoryAction::ImageGroup(id, action)),
                        label: caption,
                    });
                    left += link.size.X + 18.0;
                }
                height += 24.0;
            }
            (tile_width + 12.0, height)
        }
        Body::File { name, meta } => {
            let width = if source == Source::Pc {
                BUBBLE_MAX
            } else {
                260.0
            };
            let count = entry.files.len().max(1);
            for index in 0..count {
                let top = index as f32 * 52.0;
                let target = ctx.page.file_target(id, index);
                let file = entry.files.get(index);
                let name = file.map_or(name.as_str(), |f| f.name.as_str());
                let meta = if file.is_some() && target.is_none() {
                    ctx.tr("文件不可用或无法访问")
                } else if count > 1 {
                    format!("{} / {count} · {meta}", index + 1)
                } else {
                    meta.clone()
                };
                let (extension, color) = file_badge(name);
                shape(
                    ctx.scene,
                    &content,
                    Rect::new(10.0, top + 10.0, 32.0, 32.0),
                    7.0,
                    color,
                )?;
                let badge = crate::components::text(
                    ctx.scene,
                    &extension,
                    Font::Bold,
                    8.5,
                    32.0,
                    ctx.scene.theme().white,
                )?;
                badge.visual.SetOffset(crate::components::xy(
                    (26.0 - badge.size.X / 2.0).round(),
                    top + (26.0 - badge.size.Y / 2.0).round(),
                ))?;
                content.Children()?.InsertAtTop(&badge.visual)?;
                let text_width = width - 68.0;
                let title = label(
                    ctx.scene,
                    &content,
                    50.0,
                    top + 9.0,
                    text_width,
                    name,
                    (Font::Semibold, 12.5),
                    if target.is_some() {
                        ctx.scene.theme().link_ink
                    } else {
                        ctx.scene.theme().ink
                    },
                )?;
                if let Some(target) = target {
                    item.links.push(Link {
                        target,
                        underline: underline(
                            ctx.scene,
                            &content,
                            50.0,
                            top + 26.0,
                            title.size.X.min(text_width),
                        )?,
                        rect: Rect::new(10.0, top + 9.0, 40.0 + title.size.X.min(text_width), 33.0),
                        label: format!("{} · {} · {name}", ctx.tr("打开文件"), index + 1),
                    });
                }
                label(
                    ctx.scene,
                    &content,
                    50.0,
                    top + 28.0,
                    text_width,
                    &meta,
                    (Font::Regular, 11.5),
                    ctx.scene.theme().muted,
                )?;
            }
            item.name = name.clone();
            (width, 52.0 * count as f32)
        }
    };
    let x = bubble_x(source, bubble_width);
    let top = if ctx.page.phones.len() > 1 || ctx.page.device_filter().is_some() {
        let title = if source == Source::Pc {
            ctx.tr("电脑")
        } else {
            ctx.page
                .phone_title(entry.device_key)
                .map(str::to_owned)
                .unwrap_or_else(|| ctx.tr("历史 iPhone"))
        };
        let width = (ctx.measure.width(&title, Font::Regular, 11.5)?.ceil() + 4.).min(BUBBLE_MAX);
        let left = if source == Source::Pc {
            WIDTH - PAD - GUTTER - width
        } else {
            x
        };
        label(
            ctx.scene,
            &item.root,
            left,
            1.,
            width,
            &title,
            (Font::Regular, 11.5),
            ctx.scene.theme().muted,
        )?;
        item.name = format!("{title} · {}", item.name);
        21.
    } else {
        0.
    };
    if let Some(text) = &mut item.text {
        text.bounds.x += x;
        text.bounds.y += top;
    }
    let rect = Rect::new(x, top, bubble_width, bubble_height);
    let bubble_shape = shape(
        ctx.scene,
        &item.root,
        rect,
        14.0,
        bubble_fill(ctx.scene.theme(), source),
    )?;
    content.SetOffset(crate::components::xy(x, top))?;
    content.SetSize(Vector2::new(bubble_width, bubble_height))?;
    item.root.Children()?.InsertAtTop(&content)?;
    if let Some(links) = &footer {
        links.SetOffset(xy(x, top + bubble_height - FOOTER_OFFSET))?;
        item.root.Children()?.InsertAtTop(links)?;
    }
    // Inline links were laid out relative to the bubble.
    for link in &mut item.links {
        link.rect = link.rect.translated(Vector2::new(x, top));
    }
    device_glyph(ctx, &item.root, source, if top > 0. { 9. } else { 14. })?;
    if let Some(image) = &mut item.image {
        image.tile = image.tile.translated(Vector2::new(x, top));
    }

    // Hover actions sit beside the bubble, on the side away from the edge.
    let mut actions = vec![(
        HistoryAction::Copy(id),
        '\u{E8C8}',
        TIP_COPY,
        ButtonStyle::Neutral,
    )];
    if ctx.page.can_send(id) {
        actions.push((
            HistoryAction::Send(id),
            '\u{E724}',
            TIP_SEND,
            ButtonStyle::Neutral,
        ));
    }
    actions.push((
        HistoryAction::Delete(id),
        '\u{E74D}',
        TIP_DELETE,
        ButtonStyle::Danger,
    ));
    if ctx.page.can_reveal_file(id) {
        // Grow away from the bubble so existing buttons keep their positions.
        let index = if source == Source::Pc {
            0
        } else {
            actions.len()
        };
        actions.insert(
            index,
            (
                HistoryAction::RevealFile(id),
                '\u{E838}',
                TIP_REVEAL_FILE,
                ButtonStyle::Neutral,
            ),
        );
    }
    let span = actions.len() as f32 * (ACTION + 2.0) - 2.0;
    let left = match source {
        Source::Phone => x + bubble_width + 6.0,
        Source::Pc => x - 6.0 - span,
    };
    let layer = ctx.scene.compositor().CreateContainerVisual()?;
    layer.SetSize(Vector2::new(WIDTH, ACTION))?;
    layer.SetOpacity(0.0)?;
    item.root.Children()?.InsertAtTop(&layer)?;
    for (index, (action, icon, tooltip, style)) in actions.into_iter().enumerate() {
        let copied = matches!(action, HistoryAction::Copy(_)) && ctx.page.is_copied(id);
        let button = Button::icon(
            ctx.scene,
            Rect::new(left + index as f32 * (ACTION + 2.0), top, ACTION, ACTION),
            style,
            if copied { '\u{E73E}' } else { icon },
            8.0,
            ctx.scene.theme(),
        )?;
        let label = ctx.tr(TOOLTIPS[tooltip]);
        item.add_button(
            ItemButton {
                target: HistoryTarget::Action(action),
                button,
                label,
                hover: true,
                tooltip: Some(tooltip),
            },
            &layer,
        )?;
    }
    item.actions = Some(layer);

    let mut height = top + bubble_height;
    let mut below = None;
    // One status line under the bubble: copy feedback or the send result.
    let status = if ctx.page.is_copied(id) {
        Some(("已复制", ctx.scene.theme().accent))
    } else {
        ctx.page
            .send_mark_for(id)
            .map(|mark| mark_text(ctx.scene.theme(), mark))
    };
    if let Some((source_text, color)) = status {
        let value = ctx.tr(source_text);
        let width = ctx.measure.width(&value, Font::Regular, 11.5)?.ceil() + 2.0;
        let left = match source {
            Source::Phone => x + 4.0,
            Source::Pc => x + bubble_width - 4.0 - width,
        };
        let line = group(ctx.scene, &item.root, Rect::new(0.0, height, WIDTH, 20.0))?;
        label(
            ctx.scene,
            &line,
            left,
            3.0,
            width,
            &value,
            (Font::Regular, 11.5),
            color,
        )?;
        below = Some(line);
        height += 20.0;
    }
    if let Some((row, hint)) = ctx.page.file_hint_row()
        && row == id
    {
        height += 6.0;
        height += hint_block(ctx, &mut item, hint, height)?;
    }
    // Keep the keyboard target visible even when another row is hovered.
    let edge = if source == Source::Phone {
        x - 7.0
    } else {
        x + bubble_width + 4.0
    };
    let selection = shape(
        ctx.scene,
        &item.root,
        Rect::new(edge, top + 4.0, 3.0, bubble_height - 8.0),
        1.5,
        ctx.scene.theme().accent,
    )?;
    item.bubble = Some(BubbleParts {
        shape: bubble_shape,
        selection,
        rect,
        content: content.clone(),
        footer,
        below,
    });
    item.resize(height)?;
    Ok(Some(item))
}

/// Replaces `old` with `new` when only the bubble's size changed, as when
/// long text expands or collapses. The new bubble starts at the old size and
/// eases to its own. The text clips to the moving edge and the controls
/// and status line move with it. Returns false, and
/// leaves both alone, when this does not apply.
pub(super) fn resize_bubble(
    animator: &Animator,
    parent: &ContainerVisual,
    old: &ItemVisual,
    new: &mut ItemVisual,
    current_height: f32,
) -> Result<bool> {
    let (Some(from), Some(to)) = (&old.bubble, &new.bubble) else {
        return Ok(false);
    };
    if !animator.policy().allows_motion() || from.rect == to.rect || old.row != new.row {
        return Ok(false);
    }
    let (mut a, b) = (from.rect, to.rect);
    // A second click can reverse an in-flight resize.
    a.height += current_height - old.height;
    let children = parent.Children()?;
    children.InsertAbove(&new.root, &old.root)?;
    // Reveal a single copy of the full paragraph in both directions. Drawing
    // the preview over it makes the shared lines flash bold.
    let folding = from.footer.is_some() && to.footer.is_some();
    let keep_old = !folding || from.rect.height > b.height;
    if keep_old {
        old.root.Children()?.Remove(&from.content)?;
        new.root
            .Children()?
            .InsertBelow(&from.content, &to.content)?;
    }
    children.Remove(&old.root)?;

    let geometry = &to.shape.geometry;
    let visual = &to.shape.visual;
    geometry.SetSize(a.size())?;
    visual.SetSize(Vector2::new(a.width.max(b.width), a.height.max(b.height)))?;
    visual.SetOffset(xy(a.x, a.y))?;
    animator.animate_v2(&geometry.cast()?, h!("Size"), b.size(), MOVE, |size| {
        geometry.SetSize(size)
    })?;
    animator.offset(visual, xy(b.x, b.y), MOVE)?;
    if let Some(links) = &to.footer {
        links.SetOffset(xy(b.x, a.bottom() - FOOTER_OFFSET))?;
        animator.offset(links, xy(b.x, b.bottom() - FOOTER_OFFSET), MOVE)?;
    }
    let marker = &to.selection;
    let size = Vector2::new(3.0, b.height - 8.0);
    marker
        .visual
        .SetSize(Vector2::new(3.0, a.height.max(b.height) - 8.0))?;
    marker.geometry.SetSize(Vector2::new(3.0, a.height - 8.0))?;
    animator.animate_v2(&marker.geometry.cast()?, h!("Size"), size, MOVE, |size| {
        marker.geometry.SetSize(size)
    })?;

    // Each copy shows only what lies inside the bubble at that moment.
    let clip = |visual: &ContainerVisual,
                start: [f32; 3],
                end: [f32; 3],
                timing: Tween|
     -> Result<InsetClip> {
        let clip = animator.compositor().CreateInsetClip()?;
        clip.SetLeftInset(start[0])?;
        clip.SetRightInset(start[1])?;
        clip.SetBottomInset(start[2])?;
        visual.SetClip(&clip)?;
        let target = clip.cast()?;
        animator.animate_scalar(&target, h!("LeftInset"), end[0], timing, |v| {
            clip.SetLeftInset(v)
        })?;
        animator.animate_scalar(&target, h!("RightInset"), end[1], timing, |v| {
            clip.SetRightInset(v)
        })?;
        animator.animate_scalar(&target, h!("BottomInset"), end[2], timing, |v| {
            clip.SetBottomInset(v)
        })?;
        Ok(clip)
    };
    let footer = if to.footer.is_some() {
        LINK_HEIGHT + BUBBLE_PAD - 2.0
    } else {
        0.0
    };
    let new_insets = [
        (a.x - b.x).max(0.0),
        (b.right() - a.right()).max(0.0),
        (b.height - a.height).max(0.0) + footer,
    ];
    clip(&to.content, new_insets, [0.0, 0.0, footer], MOVE)?;
    if keep_old {
        // Only switch to the ellipsized preview once the last line has folded.
        let (fade_in, fade_out) = if folding {
            let swap = Tween::delayed(1, MOVE.duration_ms - 1);
            (swap, swap)
        } else {
            (
                crate::page_transition::CROSSFADE_IN,
                crate::page_transition::CROSSFADE_OUT,
            )
        };
        to.content.SetOpacity(0.0)?;
        animator.opacity(&to.content, 1.0, fade_in)?;
        let old_insets = [
            (b.x - a.x).max(0.0),
            (a.right() - b.right()).max(0.0),
            (from.rect.height - b.height).max(0.0) + footer,
        ];
        animator.detach_after(&new.root, &from.content, || {
            clip(
                &from.content,
                [0.0, 0.0, (from.rect.height - a.height).max(0.0) + footer],
                old_insets,
                MOVE,
            )?;
            animator.opacity(&from.content, 0.0, fade_out)
        })?;
    }

    match (&from.below, &to.below) {
        (Some(_), Some(line)) => {
            line.SetOffset(xy(0.0, a.bottom()))?;
            animator.offset(line, xy(0.0, b.bottom()), MOVE)?;
        }
        (None, Some(line)) => {
            line.SetOpacity(0.0)?;
            animator.opacity(line, 1.0, Tween::delayed(180, 80))?;
        }
        _ => {}
    }
    // Hover actions that were showing stay shown.
    if old.actions_shown
        && let Some(actions) = &new.actions
    {
        actions.SetOpacity(1.0)?;
        new.actions_shown = true;
    }
    Ok(true)
}

/// The in-bubble guidance under a PC file, with its buttons.
fn hint_block(ctx: &Context<'_>, item: &mut ItemVisual, hint: FileHint, top: f32) -> Result<f32> {
    let width = INNER - GUTTER;
    let x = WIDTH - PAD - GUTTER - width;
    let qr = hint.shows_qr();
    let height = if qr { 136.0 } else { 104.0 };
    let block = group(ctx.scene, &item.root, Rect::new(x, top, width, height))?;
    let fill = if hint == FileHint::BundleSent {
        ctx.scene.theme().file_tint
    } else {
        ctx.scene.theme().tint
    };
    shape(
        ctx.scene,
        &block,
        Rect::new(0.0, 0.0, width, height),
        12.0,
        fill,
    )?;
    let text_x = if qr {
        crate::shortcut::draw_qr(ctx.scene, &block, ctx.page.shortcut_id, 8.0, 8.0)?;
        136.0
    } else {
        12.0
    };
    let text_width = width - text_x - 12.0;
    for (i, source) in hint.lines().into_iter().enumerate() {
        if source.is_empty() {
            continue;
        }
        let surface = ctx.scene.wrapped_text(
            &ctx.tr(source),
            TextStyle {
                font: if i == 0 {
                    Font::Semibold
                } else {
                    Font::Regular
                },
                size: 12.0,
                max_width: text_width,
                color: if i == 0 {
                    ctx.scene.theme().ink
                } else {
                    ctx.scene.theme().muted
                },
            },
            1,
        )?;
        surface
            .visual
            .SetOffset(crate::components::xy(text_x, 10.0 + 19.0 * i as f32))?;
        block.Children()?.InsertAtTop(&surface.visual)?;
    }
    let mut right = width - 12.0;
    let button_y = height - 38.0;
    let main = hint.action();
    let buttons = [
        Some((
            main,
            if qr {
                ButtonStyle::Primary
            } else {
                ButtonStyle::Neutral
            },
        )),
        hint.secondary().map(|a| (a, ButtonStyle::Neutral)),
    ];
    for (action, style) in buttons.into_iter().flatten() {
        let caption = ctx.tr(action.label());
        let button_width = ctx.measure.width(&caption, Font::Regular, 12.5)?.ceil() + 26.0;
        right -= button_width;
        let button = Button::text(
            ctx.scene,
            Rect::new(x + right, top + button_y, button_width, 28.0),
            style,
            &caption,
            ctx.scene.theme(),
        )?;
        right -= 8.0;
        item.add_button(
            ItemButton {
                target: HistoryTarget::Action(HistoryAction::FileHint(action)),
                button,
                label: caption,
                hover: false,
                tooltip: None,
            },
            &item.root.clone(),
        )?;
    }
    Ok(height)
}

fn card_item(ctx: &Context<'_>, card: &crate::stream::batch::Card) -> Result<ItemVisual> {
    let shape = card::Shape::of(card, ctx.language, ctx.measure)?;
    let mut item = ItemVisual::empty(ctx.scene, shape.height())?;
    let x = WIDTH - PAD - GUTTER - card::WIDTH;
    let visual = CardVisual::new(
        ctx.scene,
        ctx.animator,
        ctx.measure,
        &item.root,
        x,
        card,
        shape,
    )?;
    device_glyph(ctx, &item.root, Source::Pc, 14.0)?;
    item.name = card.header().render(ctx.language).into_owned();
    item.links = visual.file_links(ctx.language);
    item.card = Some(visual);
    Ok(item)
}

/// Updates a card item in place when only its contents changed.
pub(super) fn update_card(
    ctx: &Context<'_>,
    item: &mut ItemVisual,
    card: &crate::stream::batch::Card,
) -> Result<bool> {
    let Some(visual) = &mut item.card else {
        return Ok(false);
    };
    // Changed retry destinations and retired file links both affect hit targets.
    if !visual.matches_rows(card)
        || item.links.len()
            != card
                .rows
                .iter()
                .filter(|row| row.local_file.is_some())
                .count()
    {
        return Ok(false);
    }
    let shape = card::Shape::of(card, ctx.language, ctx.measure)?;
    if visual.shape == shape {
        visual.update(ctx.scene, ctx.animator, card, ctx.language)?;
    } else if visual.reshape(ctx.scene, ctx.animator, ctx.measure, card, ctx.language)? {
        item.resize(shape.height())?;
    } else {
        return Ok(false);
    }
    item.name = card.header().render(ctx.language).into_owned();
    Ok(true)
}

fn offer_item(ctx: &Context<'_>, offer: &HistoryOffer) -> Result<ItemVisual> {
    let width = BUBBLE_MAX;
    let reason = offer.reason.render(ctx.language);
    let reason_lines = ctx
        .measure
        .lines(&reason, width - 24.0, Font::Regular, 12.0)?
        .len()
        .clamp(1, 2);
    let height = 54.0 + 18.0 * reason_lines as f32 + 42.0;
    let mut item = ItemVisual::empty(ctx.scene, height)?;
    let x = bubble_x(Source::Phone, width);
    let content = group(ctx.scene, &item.root, Rect::new(x, 0.0, width, height))?;
    shape(
        ctx.scene,
        &content,
        Rect::new(0.0, 0.0, width, height),
        14.0,
        ctx.scene.theme().file_tint,
    )?;
    device_glyph(ctx, &item.root, Source::Phone, 14.0)?;
    let (extension, color) = file_badge(&offer.name);
    shape(
        ctx.scene,
        &content,
        Rect::new(12.0, 12.0, 32.0, 32.0),
        7.0,
        color,
    )?;
    let badge = crate::components::text(
        ctx.scene,
        &extension,
        Font::Bold,
        8.5,
        32.0,
        ctx.scene.theme().white,
    )?;
    badge.visual.SetOffset(crate::components::xy(
        (28.0 - badge.size.X / 2.0).round(),
        (28.0 - badge.size.Y / 2.0).round(),
    ))?;
    content.Children()?.InsertAtTop(&badge.visual)?;
    label(
        ctx.scene,
        &content,
        52.0,
        11.0,
        width - 64.0,
        &offer.name,
        (Font::Semibold, 12.5),
        ctx.scene.theme().ink,
    )?;
    label(
        ctx.scene,
        &content,
        52.0,
        30.0,
        width - 64.0,
        &offer.metadata,
        (Font::Regular, 11.5),
        ctx.scene.theme().muted,
    )?;
    let bottom = height - 38.0;
    if offer.busy {
        let reason = FadeLabel::new(
            ctx.scene,
            &content,
            Vector2::new(12.0, 52.0),
            Align::Left,
            width - 24.0,
            (Font::Regular, 12.0),
            &reason,
            ctx.scene.theme().soft_ink,
        )?;
        let bar = Bar::new(
            ctx.scene,
            &content,
            Rect::new(12.0, bottom + 12.0, width - 80.0, 4.0),
            ctx.scene.theme().control_hover,
            ctx.scene.theme().accent,
        )?;
        let percent = FadeLabel::new(
            ctx.scene,
            &content,
            Vector2::new(width - 12.0, bottom + 5.0),
            Align::Right,
            56.0,
            (Font::Semibold, 12.0),
            &offer.percent.map_or(String::new(), |p| format!("{p}%")),
            ctx.scene.theme().ink,
        )?;
        let mut progress = OfferProgress {
            id: offer.id,
            bar,
            percent,
            reason,
        };
        update_offer_progress(ctx, &mut progress, offer)?;
        item.offer = Some(progress);
    } else {
        let surface = ctx.scene.wrapped_text(
            &reason,
            TextStyle {
                font: Font::Regular,
                size: 12.0,
                max_width: width - 24.0,
                color: ctx.scene.theme().soft_ink,
            },
            2,
        )?;
        surface
            .visual
            .SetOffset(crate::components::xy(12.0, 52.0))?;
        content.Children()?.InsertAtTop(&surface.visual)?;
        let mut right = width - 12.0;
        for (accept, source, style) in [
            (
                true,
                if offer.downloaded {
                    "复制"
                } else {
                    "同步到电脑"
                },
                ButtonStyle::Primary,
            ),
            (false, "忽略", ButtonStyle::Neutral),
        ] {
            let caption = ctx.tr(source);
            let button_width = ctx.measure.width(&caption, Font::Regular, 12.5)?.ceil() + 28.0;
            right -= button_width;
            let button = Button::text(
                ctx.scene,
                Rect::new(x + right, bottom + 2.0, button_width, 28.0),
                style,
                &caption,
                ctx.scene.theme(),
            )?;
            right -= 8.0;
            let root = item.root.clone();
            item.add_button(
                ItemButton {
                    target: HistoryTarget::Action(HistoryAction::RespondToOffer {
                        id: offer.id,
                        accept,
                    }),
                    button,
                    label: caption,
                    hover: false,
                    tooltip: None,
                },
                &root,
            )?;
        }
    }
    item.name = offer.name.clone();
    Ok(item)
}

fn update_offer_progress(
    ctx: &Context<'_>,
    progress: &mut OfferProgress,
    offer: &HistoryOffer,
) -> Result<()> {
    progress.bar.set(
        ctx.animator,
        f32::from(offer.percent.unwrap_or_default()) / 100.0,
    )?;
    progress.reason.set(
        ctx.scene,
        ctx.animator,
        &offer.reason.render(ctx.language),
        ctx.scene.theme().soft_ink,
        false,
    )?;
    progress.percent.set(
        ctx.scene,
        ctx.animator,
        &offer.percent.map_or(String::new(), |p| format!("{p}%")),
        ctx.scene.theme().ink,
        false,
    )
}

/// Moves the incoming file's bar without rebuilding the item.
pub(super) fn update_offer(ctx: &Context<'_>, item: &mut ItemVisual) -> Result<()> {
    if let Some(progress) = &mut item.offer
        && let Some(offer) = ctx.page.offer(progress.id)
    {
        update_offer_progress(ctx, progress, offer)?;
    }
    Ok(())
}

pub(super) fn file_badge(name: &str) -> (String, Color) {
    let extension = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_uppercase())
        .filter(|ext| !ext.is_empty() && ext.len() <= 4 && ext.is_ascii())
        .unwrap_or_else(|| "FILE".into());
    let color = Theme::file_badge_color(&extension);
    (extension, color)
}

pub(super) fn bounded_png(bytes: &[u8]) -> bool {
    // Both history writers store PNG previews no larger than 88 × 56.
    if bytes.len() < 33
        || bytes.len() > 64 * 1024
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")
    {
        return false;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (1..=88).contains(&width) && (1..=56).contains(&height)
}

fn png_aspect(bytes: &[u8]) -> Option<f32> {
    if !bounded_png(bytes) {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some(width as f32 / height as f32)
}

pub(super) fn no_matches(ctx: &Context<'_>) -> Result<ItemVisual> {
    let item = ItemVisual::empty(ctx.scene, 64.0)?;
    let line = crate::components::text(
        ctx.scene,
        &ctx.tr("没有匹配的记录，再点一次所选类型可取消筛选"),
        Font::Regular,
        12.5,
        INNER,
        ctx.scene.theme().muted,
    )?;
    line.visual.SetOffset(crate::components::xy(
        ((WIDTH - line.size.X) / 2.0).round(),
        24.0,
    ))?;
    item.root.Children()?.InsertAtTop(&line.visual)?;
    Ok(item)
}

/// Empty-state block for a source whose history is off, with its enable button.
pub(super) fn disabled_source(ctx: &Context<'_>, source: Source) -> Result<ItemVisual> {
    let (title, note, action) = match source {
        Source::Phone => (
            "iPhone 剪贴板历史未开启",
            "开启后加密保存之后从手机收到的内容，可在设置中随时关闭",
            "开启 iPhone 剪贴板历史",
        ),
        Source::Pc => (
            "电脑剪贴板历史未开启",
            "在本机加密保存新复制的文字、图片和本机文件位置。跳过标记为敏感的内容，不共享历史记录。",
            "开启电脑剪贴板历史",
        ),
    };
    let mut item = ItemVisual::empty(ctx.scene, 118.0)?;
    let x = PAD + 24.0;
    let width = INNER - 48.0;
    shape(
        ctx.scene,
        &item.root,
        Rect::new(x, 0.0, width, 110.0),
        14.0,
        ctx.scene.theme().card,
    )?;
    let title = ctx.tr(title);
    let center = |surface: &crate::composition::TextSurface, y: f32| {
        surface.visual.SetOffset(crate::components::xy(
            ((WIDTH - surface.size.X) / 2.0).round(),
            y,
        ))
    };
    let heading = crate::components::text(
        ctx.scene,
        &title,
        Font::Semibold,
        13.0,
        width - 24.0,
        ctx.scene.theme().ink,
    )?;
    center(&heading, 12.0)?;
    item.root.Children()?.InsertAtTop(&heading.visual)?;
    let body = ctx.scene.wrapped_text(
        &ctx.tr(note),
        TextStyle {
            font: Font::Regular,
            size: 11.5,
            max_width: width - 32.0,
            color: ctx.scene.theme().muted,
        },
        2,
    )?;
    center(&body, 34.0)?;
    item.root.Children()?.InsertAtTop(&body.visual)?;
    let caption = ctx.tr(action);
    let button_width = ctx.measure.width(&caption, Font::Regular, 12.5)?.ceil() + 28.0;
    let button = Button::text(
        ctx.scene,
        Rect::new(
            ((WIDTH - button_width) / 2.0).round(),
            72.0,
            button_width,
            28.0,
        ),
        ButtonStyle::Tinted,
        &caption,
        ctx.scene.theme(),
    )?;
    let root = item.root.clone();
    item.add_button(
        ItemButton {
            target: HistoryTarget::Action(HistoryAction::Enable(source)),
            button,
            label: caption,
            hover: false,
            tooltip: None,
        },
        &root,
    )?;
    item.name = title;
    Ok(item)
}
