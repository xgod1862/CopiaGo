use std::{io::Cursor, time::Duration};

use copiago_core::{
    clip::{Clip, PasteboardChange},
    diagnostic,
    i18n::{Language, Message},
};
use plist::{Dictionary, Value};
use tokio::time::timeout;

use crate::DeviceEvent;

use super::{
    MAX_ALTERNATE_IMAGE_BYTES, PasteboardBackend, PasteboardError, PullPolicy, PullReply,
    file_offer, pull,
};

mod image_trace;
mod text;
use image_trace::Alternative;
pub use image_trace::ImageTrace;

pub(super) const INLINE_TEXT: [&str; 3] =
    ["public.utf8-plain-text", "public.plain-text", "public.text"];
pub(super) const PNG_UTI: &str = "public.png";
const JPEG_UTI: &str = "public.jpeg";
const HEIC_UTI: &str = "public.heic";
// JPEG first: converting a camera photo to PNG on the phone takes far longer and
// yields several times the bytes (a 12 MP photo is roughly 20-35 MB as PNG).
const HEIC_ALTERNATIVES: [&str; 2] = [JPEG_UTI, PNG_UTI];
// The phone transcodes a HEIC photo on request. Two seconds was too short for a
// full-resolution camera photo; these budgets are estimates pending device timing.
pub(super) const ALTERNATE_TIMEOUT: Duration = Duration::from_secs(12);
pub(super) const RESOLVE_TIMEOUT: Duration = Duration::from_secs(8);
// These justify a content request but aren't themselves UTF-8 text.
const DECLARED_TEXT: [&str; 3] = [
    "public.utf16-plain-text",
    "public.utf16-external-plain-text",
    "public.url",
];
const IMAGE_FORMATS: [(&str, &str); 6] = [
    (PNG_UTI, "image/png"),
    (JPEG_UTI, "image/jpeg"),
    (HEIC_UTI, "image/heic"),
    ("public.tiff", "image/tiff"),
    ("com.compuserve.gif", "image/gif"),
    ("org.webmproject.webp", "image/webp"),
];
const WEB_ARCHIVE: &str = "com.apple.webarchive";
pub(super) const DESCRIPTION_BYTES: i64 = 256 * 1024;

#[derive(Default)]
pub(super) struct Snapshot {
    pub change: Option<PasteboardChange>,
    items: Vec<Item>,
    /// The phone refused the request because the pasteboard holds Universal Clipboard
    /// content from another Apple device. Such a snapshot has no items and no change ID.
    pub remote: bool,
}

/// CoreDevice refuses to sync a pasteboard that carries `com.apple.is-remote-clipboard`,
/// the marker iOS puts on content handed off from a Mac or another Apple device. The
/// refusal persists until something on the phone copies anew, even after pasting.
const REMOTE_CLIPBOARD_DOMAIN: &str = "com.apple.dt.CoreDeviceError";
const REMOTE_CLIPBOARD_CODE: i64 = 26006;

/// Whether a pasteboard reply is the refusal described at [`REMOTE_CLIPBOARD_CODE`].
pub(super) fn is_remote_refusal(reply: &Value) -> bool {
    let Some(error) = reply
        .as_dictionary()
        .and_then(|reply| reply.get("error"))
        .and_then(Value::as_dictionary)
    else {
        return false;
    };
    error.get("domain").and_then(Value::as_string) == Some(REMOTE_CLIPBOARD_DOMAIN)
        && error.get("code").and_then(Value::as_signed_integer) == Some(REMOTE_CLIPBOARD_CODE)
}

struct Item {
    index: usize,
    types: Vec<String>,
    entries: Dictionary,
}

impl Snapshot {
    pub(super) fn remote() -> Self {
        Self {
            remote: true,
            ..Self::default()
        }
    }

    pub(super) fn from_reply(reply: Value) -> Result<Self, PasteboardError> {
        let mut reply = reply
            .into_dictionary()
            .ok_or(PasteboardError::RequestFailed)?;
        let Some(mut board) = reply.remove("pasteboard").and_then(Value::into_dictionary) else {
            return Ok(Self::default());
        };
        let change = change_id(&board);
        let items = board
            .remove("items")
            .and_then(Value::into_array)
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(index, value)| {
                // Keep the wire position for comparisons across PULL replies.
                let mut item = value.into_dictionary().unwrap_or_default();
                Item {
                    index,
                    types: item
                        .remove("types")
                        .and_then(Value::into_array)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(Value::into_string)
                        .collect(),
                    entries: item
                        .remove("data")
                        .and_then(Value::into_dictionary)
                        .unwrap_or_default(),
                }
            })
            .collect();
        Ok(Self {
            change,
            items,
            remote: false,
        })
    }

    pub(super) fn types(&self) -> impl Iterator<Item = &str> {
        self.items
            .iter()
            .flat_map(|item| item.types.iter().map(String::as_str))
    }

    pub(super) fn has_different_change(&self, other: &Self) -> bool {
        matches!((&self.change, &other.change), (Some(left), Some(right)) if left != right)
    }

    pub(super) fn file_item_index(&self, uti: &str) -> Option<usize> {
        self.items.iter().find_map(|item| {
            item.entries.get(uti)?.as_dictionary()?;
            Some(item.index)
        })
    }

    pub(super) fn into_item_types(self) -> Vec<Vec<String>> {
        self.items.into_iter().map(|item| item.types).collect()
    }

    pub(super) fn take_entry(&mut self, uti: &str) -> Option<Dictionary> {
        self.items.iter_mut().find_map(|item| item.take_entry(uti))
    }

    /// A mixed or truncated selection cannot confirm a PNG batch.
    pub(super) fn png_count(&self) -> usize {
        if self.items.iter().all(|item| item.declares(PNG_UTI)) {
            self.items.len()
        } else {
            0
        }
    }

    fn declares_image(&self) -> bool {
        self.types()
            .any(|name| IMAGE_FORMATS.iter().any(|(uti, _)| *uti == name))
    }

    fn declares_text(&self) -> bool {
        self.types()
            .any(|name| INLINE_TEXT.contains(&name) || DECLARED_TEXT.contains(&name))
    }

    fn declares_file(&self) -> bool {
        // A web link may carry plain text, whereas a file URL points at a file.
        self.types().any(|t| is_file_like(t) && t != "public.url")
            || file_offer::content_type(self).is_some()
    }

    fn item_at(&self, index: usize) -> Option<&Item> {
        self.items.iter().find(|item| item.index == index)
    }

    /// Require one representation per wire item. A partial PromiseSecondary
    /// reply must be replaced in full, never combined with another snapshot.
    fn take_images(&mut self, expected: usize) -> Option<Clip> {
        use copiago_core::clip::{ImageItem, MAX_IMAGES, valid_images};
        if !(2..=MAX_IMAGES).contains(&expected) || self.items.len() != expected {
            return None;
        }
        let mut images = Vec::with_capacity(expected);
        for item in &mut self.items {
            let Clip::Image { bytes, uti } = IMAGE_FORMATS
                .into_iter()
                .find_map(|(uti, _)| item.take_image(uti))
                .or_else(|| archive_image(item.take_inline(WEB_ARCHIVE)?.into_data()?))?
            else {
                return None;
            };
            images.push(ImageItem { bytes, uti });
        }
        valid_images(&images).then_some(Clip::Images(images))
    }

    fn take_image(&mut self) -> Option<(usize, Clip)> {
        for item in &mut self.items {
            if let Some(image) = IMAGE_FORMATS
                .into_iter()
                .find_map(|(uti, _)| item.take_image(uti))
            {
                return Some((item.index, image));
            }
        }

        self.items.iter_mut().find_map(|item| {
            let archive = item.take_inline(WEB_ARCHIVE)?.into_data()?;
            Some((item.index, archive_image(archive)?))
        })
    }

    fn take_text(&mut self) -> Option<Clip> {
        self.items.iter_mut().find_map(|item| {
            INLINE_TEXT
                .into_iter()
                .find_map(|uti| text::decode(item.take_inline(uti)?))
                .map(Clip::Text)
        })
    }

    fn unsupported_kind(&self) -> Option<Message> {
        if self.types().any(is_video) {
            Some(Message::new("视频"))
        } else if self.types().any(is_file_like) {
            Some(Message::new("文件"))
        } else {
            self.types().next().map(|_| Message::new("文件或其他内容"))
        }
    }

    /// What the user copied, for a failure message. Declared types are enough here;
    /// the data itself may be missing.
    fn copied_kind(&self) -> Message {
        Message::new(if self.declares_image() {
            "图片"
        } else if self.declares_file() {
            "文件"
        } else if self.declares_text() {
            "文本"
        } else {
            "内容"
        })
    }

    fn read_failed(self, stage: &str, timed_out: bool) -> Update {
        self.log_types(stage);
        Update {
            event: Some(DeviceEvent::ReadFailed {
                kind: self.copied_kind(),
                image: self.declares_image(),
                image_group: self.items.len() > 1 && self.declares_image(),
                timed_out,
            }),
            change: self.change,
            skipped: true,
        }
    }

    fn log_types(&self, stage: &str) {
        // UTI strings come from the peer. Only emit fixed categories and counts.
        let mut counts = [0_u32; 5];
        for name in self.types() {
            let kind = if INLINE_TEXT.contains(&name) || DECLARED_TEXT.contains(&name) {
                0
            } else if IMAGE_FORMATS.iter().any(|(uti, _)| *uti == name) || name == WEB_ARCHIVE {
                1
            } else if is_video(name) {
                2
            } else if is_file_like(name) {
                3
            } else {
                4
            };
            counts[kind] += 1;
        }
        let [text, image, video, file, other] = counts;
        diagnostic::event(format_args!(
            "{stage} types=text:{text},image:{image},video:{video},file:{file},other:{other}"
        ));
    }

    fn into_update(self, clip: Option<Clip>) -> Update {
        if diagnostic::verbose() && clip.is_some() {
            self.log_types("event=pasteboard_types");
        }
        let event = match clip {
            Some(Clip::File(offer)) => {
                Some(DeviceEvent::FileOffer(offer, std::time::Instant::now()))
            }
            Some(clip) => Some(DeviceEvent::Clip {
                clip,
                while_disconnected: false,
                observed_at: std::time::Instant::now(),
                image_trace: ImageTrace::default(),
            }),
            None if self.change.is_some() && self.types().next().is_none() => {
                Some(DeviceEvent::ClipboardCleared)
            }
            None => self.unsupported_kind().map(|kind| {
                self.log_types("unsupported");
                DeviceEvent::Unsupported { kind }
            }),
        };
        Update {
            change: self.change,
            event,
            skipped: false,
        }
    }

    /// Abandons this change but tells the user, instead of dropping it silently.
    fn timed_out(self) -> Update {
        self.read_failed("pull timeout", true)
    }

    fn skip(self) -> Update {
        Update {
            change: self.change,
            event: None,
            skipped: true,
        }
    }
}

impl Item {
    fn take_entry(&mut self, uti: &str) -> Option<Dictionary> {
        self.entries.remove(uti)?.into_dictionary()
    }

    fn take_inline(&mut self, uti: &str) -> Option<Value> {
        self.take_entry(uti)?.remove("data")
    }

    fn take_image(&mut self, uti: &str) -> Option<Clip> {
        let bytes = self.take_inline(uti)?.into_data()?;
        (!bytes.is_empty()).then(|| Clip::Image {
            bytes,
            uti: uti.to_owned(),
        })
    }

    fn declares(&self, uti: &str) -> bool {
        self.types.iter().any(|ty| ty == uti)
    }

    fn permits_alternate(&self, uti: &str) -> bool {
        self.declares(uti)
            && self
                .entries
                .get(uti)
                .and_then(Value::as_dictionary)
                .and_then(|entry| entry.get("size"))
                .and_then(Value::as_unsigned_integer)
                .is_none_or(|size| size <= MAX_ALTERNATE_IMAGE_BYTES as u64)
    }
}

pub(super) fn change_id(board: &Dictionary) -> Option<PasteboardChange> {
    let metadata = board.get("metadata")?.as_dictionary()?;
    metadata_change_id(metadata)
}

pub(super) fn metadata_change_id(metadata: &Dictionary) -> Option<PasteboardChange> {
    let count = metadata.get("changeCount")?.as_signed_integer()?;
    // Keep a typed representation: equal-looking text and binary nonces are
    // different. RemoteXPC maps XPC null to an empty plist string.
    let nonce = metadata
        .get("nonce")
        .filter(|value| value.as_string() != Some(""))
        .and_then(|value| {
            let mut binary = Vec::new();
            value.to_writer_binary(&mut binary).ok()?;
            Some(binary)
        });
    Some(PasteboardChange { nonce, count })
}

fn archive_image(archive: Vec<u8>) -> Option<Clip> {
    let mut archive = Value::from_reader(Cursor::new(archive))
        .ok()?
        .into_dictionary()?;
    let resources = archive.remove("WebSubresources")?.into_array()?;
    resources.into_iter().find_map(|resource| {
        let mut resource = resource.into_dictionary()?;
        let mime = resource.get("WebResourceMIMEType")?.as_string()?;
        let (uti, _) = IMAGE_FORMATS.iter().find(|(_, format)| *format == mime)?;
        let bytes = resource.remove("WebResourceData")?.into_data()?;
        (!bytes.is_empty()).then(|| Clip::Image {
            bytes,
            uti: (*uti).to_owned(),
        })
    })
}

fn is_video(uti: &str) -> bool {
    uti.contains("movie")
        || uti.contains("video")
        || matches!(uti, "public.mpeg-4" | "public.avi" | "public.mpeg")
}

fn is_file_like(uti: &str) -> bool {
    matches!(uti, "public.file-url" | "public.url")
        || uti.starts_with("com.adobe.pdf")
        || uti.starts_with("public.zip")
}

/// A failed representation can fall back to the original HEIC. A later
/// pasteboard change invalidates every representation, including the HEIC.
enum HeicAlternative {
    Selected(Clip),
    Changed,
    Unconfirmed { timed_out: bool },
}

async fn heic_alternate(
    backend: &mut impl PasteboardBackend,
    item: &Item,
    change: &PasteboardChange,
    trace: &mut ImageTrace,
) -> Option<HeicAlternative> {
    let mut candidates = HEIC_ALTERNATIVES
        .into_iter()
        .filter(|uti| item.declares(uti))
        .peekable();
    trace.fallback = "unavailable";
    candidates.peek()?;
    let result = timeout(ALTERNATE_TIMEOUT, async {
        trace.fallback = "metadata_failed";
        let Ok(mut current) = backend.alternate_listing().await else {
            return Some(HeicAlternative::Unconfirmed { timed_out: false });
        };
        if current.change.as_ref() != Some(change) {
            trace.fallback = "changed";
            return Some(HeicAlternative::Changed);
        }
        trace.fallback = "unavailable";
        for uti in candidates {
            if !current.item_at(item.index)?.permits_alternate(uti) {
                *trace.candidate(uti) = Alternative::Skipped;
                continue;
            }
            let candidate = trace.candidate(uti);
            *candidate = Alternative::Requested;
            let bytes =
                match timeout(RESOLVE_TIMEOUT, backend.resolve_alternate(item.index, uti)).await {
                    Ok(Ok(data)) if looks_like_alternate(uti, &data) => Some(data),
                    Ok(Ok(_)) => {
                        *candidate = Alternative::Invalid;
                        None
                    }
                    Err(_) | Ok(Err(PasteboardError::RequestTimeout)) => {
                        *candidate = Alternative::Timeout;
                        None
                    }
                    Ok(Err(_)) => {
                        *candidate = Alternative::Failed;
                        None
                    }
                };
            // A RESOLVE DATA reply does not carry the change ID. Check it again
            // even after the last failed resolve, before using the original HEIC.
            trace.fallback = "metadata_failed";
            let Ok(listing) = backend.alternate_listing().await else {
                return Some(HeicAlternative::Unconfirmed { timed_out: false });
            };
            current = listing;
            if current.change.as_ref() != Some(change) {
                trace.fallback = "changed";
                return Some(HeicAlternative::Changed);
            }
            trace.fallback = "unavailable";
            if let Some(bytes) = bytes
                && current.item_at(item.index)?.declares(uti)
            {
                *trace.candidate(uti) = Alternative::Selected;
                trace.fallback = "selected";
                return Some(HeicAlternative::Selected(Clip::Image {
                    bytes,
                    uti: uti.to_owned(),
                }));
            }
        }
        None
    })
    .await;
    result.unwrap_or_else(|_| {
        trace.fallback = "timeout";
        Some(HeicAlternative::Unconfirmed { timed_out: true })
    })
}

fn looks_like_alternate(uti: &str, bytes: &[u8]) -> bool {
    match uti {
        PNG_UTI => bytes.len() >= 33 && bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR"),
        JPEG_UTI => bytes.len() > 3 && bytes.starts_with(b"\xff\xd8\xff"),
        _ => false,
    }
}

pub(super) struct Update {
    pub change: Option<PasteboardChange>,
    pub event: Option<DeviceEvent>,
    pub skipped: bool,
}

pub(super) async fn read_clip(
    backend: &mut impl PasteboardBackend,
    listing: Snapshot,
    language: impl FnOnce() -> Language,
) -> Result<Update, PasteboardError> {
    let started = tokio::time::Instant::now();
    let mut trace = ImageTrace::default();
    trace.observe(&listing);
    if trace.is_image() {
        diagnostic::context::mark(diagnostic::context::Step::Read);
    }
    let mut result = read_content(backend, listing, language, &mut trace).await;
    match result.as_mut().map(|update| &mut update.event) {
        Ok(Some(DeviceEvent::Clip {
            clip: Clip::Image { uti, .. },
            image_trace,
            ..
        })) => {
            trace.read(started.elapsed(), Some(uti));
            *image_trace = trace;
        }
        Ok(Some(DeviceEvent::Clip {
            clip: Clip::Images(items),
            image_trace,
            ..
        })) => {
            trace.read_group(started.elapsed());
            diagnostic::detail(format_args!("event=image_batch count={}", items.len()));
            *image_trace = trace;
        }
        other if trace.is_image() => {
            trace.read(started.elapsed(), None);
            match other {
                Ok(Some(DeviceEvent::ReadFailed { timed_out, .. })) => diagnostic::event(
                    format_args!("event=image_read_failed stage=read timed_out={timed_out}{trace}"),
                ),
                Err(error) => diagnostic::event(format_args!(
                    "event=image_read_failed stage=read error={error:?}{trace}"
                )),
                _ => diagnostic::detail(format_args!(
                    "event=image_discarded stage=read reason=skipped{trace}"
                )),
            }
        }
        _ => {}
    }
    result
}

async fn read_content(
    backend: &mut impl PasteboardBackend,
    listing: Snapshot,
    language: impl FnOnce() -> Language,
    trace: &mut ImageTrace,
) -> Result<Update, PasteboardError> {
    // Universal Clipboard content can replace the copy between any two requests. A
    // remote snapshot has no change ID, so `has_different_change` cannot catch it.
    if listing.remote {
        return Ok(remote_update());
    }
    if let Some(uti) = file_offer::content_type(&listing).map(str::to_owned) {
        return match pull(backend, PullPolicy::Threshold(DESCRIPTION_BYTES)).await {
            Ok(PullReply::Snapshot(described)) if described.remote => Ok(remote_update()),
            // Remember the listing's ID so the next poll can discover the
            // newer change and fetch its own description.
            Ok(PullReply::Snapshot(described)) if listing.has_different_change(&described) => {
                Ok(listing.skip())
            }
            Ok(PullReply::Snapshot(described)) => {
                let mut listing = listing;
                let offer = file_offer::describe(described, uti, listing.change.take(), language);
                listing.change.clone_from(&offer.change);
                Ok(listing.into_update(Some(Clip::File(offer))))
            }
            Ok(PullReply::TooLarge) => Ok(listing.read_failed("file description too large", false)),
            Err(PasteboardError::RequestTimeout) => Ok(listing.timed_out()),
            Err(error) => Err(error),
        };
    }

    if !listing.declares_text() && !listing.declares_image() {
        return Ok(listing.into_update(None));
    }

    if listing.items.len() > copiago_core::clip::MAX_IMAGES && listing.declares_image() {
        return Ok(listing.read_failed("image count limit", false));
    }

    if let Some(target) = text::secondary(&listing) {
        return text::read(backend, listing, target).await;
    }

    let mut secondary = match pull(backend, PullPolicy::PromiseSecondary).await {
        Ok(PullReply::Snapshot(snapshot)) => snapshot,
        Ok(PullReply::TooLarge) => {
            return Ok(listing.read_failed("pull secondary too large", false));
        }
        Err(PasteboardError::RequestTimeout) => return Ok(listing.timed_out()),
        Err(error) => return Err(error),
    };
    if secondary.remote {
        return Ok(remote_update());
    }
    if file_offer::content_type(&secondary).is_some() {
        // The phone switched to a Files copy between AllPromised and PromiseSecondary;
        // skip so the next poll handles it via Threshold(DESCRIPTION_BYTES).
        return Ok(listing.skip());
    }
    trace.observe(&secondary);
    let image = listing.declares_image() || secondary.declares_image();
    if image && listing.has_different_change(&secondary) {
        return Ok(listing.skip());
    }
    if image && (listing.items.len() > 1 || secondary.items.len() > 1) {
        let expected = listing.items.len();
        if expected > copiago_core::clip::MAX_IMAGES || expected != secondary.items.len() {
            return Ok(listing.read_failed("image count mismatch", false));
        }
        if let Some(batch) = secondary.take_images(expected) {
            return Ok(secondary.into_update(Some(batch)));
        }
        // Do not retain large primary representations during the bounded retry.
        for item in &mut secondary.items {
            item.entries.clear();
        }
        return match pull(backend, PullPolicy::AllResolved).await {
            Ok(PullReply::Snapshot(resolved)) if resolved.remote => Ok(remote_update()),
            Ok(PullReply::Snapshot(resolved))
                if secondary.has_different_change(&resolved)
                    || listing.has_different_change(&resolved)
                    || file_offer::content_type(&resolved).is_some() =>
            {
                Ok(secondary.skip())
            }
            Ok(PullReply::Snapshot(mut resolved)) => match resolved.take_images(expected) {
                Some(batch) => Ok(resolved.into_update(Some(batch))),
                None => Ok(listing.read_failed("image batch incomplete", false)),
            },
            Ok(PullReply::TooLarge) => Ok(listing.read_failed("image batch too large", false)),
            Err(PasteboardError::RequestTimeout) => Ok(listing.timed_out()),
            Err(error) => Err(error),
        };
    }
    if let Some((index, mut image)) = secondary.take_image() {
        if matches!(&image, Clip::Image { uti, .. } if uti == HEIC_UTI)
            && let Some(change) = secondary.change.as_ref()
            && let Some(item) = secondary.item_at(index)
            && let Some(alternative) = heic_alternate(backend, item, change, trace).await
        {
            match alternative {
                HeicAlternative::Selected(clip) => image = clip,
                HeicAlternative::Changed => return Ok(secondary.skip()),
                HeicAlternative::Unconfirmed { timed_out } => {
                    return Ok(secondary.read_failed("image revision unavailable", timed_out));
                }
            }
        }
        return Ok(secondary.into_update(Some(image)));
    }

    // Some apps advertise raster bytes as a secondary type. If resolution
    // fails, keep the previous Windows clipboard even if text was inline.
    if secondary.declares_image() {
        return match pull(backend, PullPolicy::AllResolved).await {
            Ok(PullReply::Snapshot(resolved)) if resolved.remote => Ok(remote_update()),
            Ok(PullReply::Snapshot(resolved))
                if secondary.has_different_change(&resolved)
                    || listing.has_different_change(&resolved)
                    || file_offer::content_type(&resolved).is_some() =>
            {
                Ok(secondary.skip())
            }
            Ok(PullReply::Snapshot(resolved)) if resolved.items.len() != 1 => {
                Ok(secondary.read_failed("image count mismatch", false))
            }
            Ok(PullReply::Snapshot(mut resolved)) => match resolved.take_image() {
                Some((_, image)) => Ok(resolved.into_update(Some(image))),
                // Declared as an image but no bytes: not an unsupported format.
                None => Ok(resolved.read_failed("image unavailable", false)),
            },
            Ok(PullReply::TooLarge) => Ok(secondary.read_failed("pull resolved too large", false)),
            Err(PasteboardError::RequestTimeout) => Ok(secondary.timed_out()),
            Err(error) => Err(error),
        };
    }

    let text = secondary.take_text();
    Ok(secondary.into_update(text))
}

fn remote_update() -> Update {
    diagnostic::event(format_args!("event=pasteboard_remote"));
    Update {
        change: None,
        event: Some(DeviceEvent::RemoteClipboard),
        skipped: false,
    }
}
