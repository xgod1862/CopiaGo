//! Read a plain-text representation that isn't the primary type of its item.
use std::time::Duration;

use copiago_core::clip::Clip;
use plist::Value;
use tokio::time::{Instant, timeout_at};

use super::{
    INLINE_TEXT, PasteboardBackend, PasteboardError, PullPolicy, PullReply, Snapshot, Update,
    WEB_ARCHIVE, is_video, pull, remote_update,
};

const INITIAL_BYTES: i64 = 256 * 1024;
// A threshold applies to each representation, not the whole reply. Keep the
// existing 2 MiB metadata and 66 MiB content limits in file_transfer::pull_policy.
const MAX_RETRY_BYTES: u64 = 1024 * 1024;
const MAX_TEXT_BYTES: u64 = 64 * 1024 * 1024;
const TEXT_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) fn decode(data: Value) -> Option<String> {
    let text = match data {
        Value::Data(bytes) => String::from_utf8(bytes).ok()?,
        Value::String(text) => text,
        _ => return None,
    };
    (!text.contains('\0')
        && !text
            .trim_matches(['\u{fffc}', ' ', '\t', '\r', '\n'])
            .is_empty())
    .then_some(text)
}

pub(super) struct Target {
    index: usize,
    uti: &'static str,
}

pub(super) fn secondary(listing: &Snapshot) -> Option<Target> {
    // promiseSecondary returns each item's first representation. Keep the
    // existing fast path for Notes and never preempt a raster or file copy.
    if listing.change.is_none()
        || listing.declares_image()
        || listing.declares_file()
        || listing.types().any(is_video)
        || listing.items.iter().any(|item| {
            item.types
                .first()
                .is_some_and(|t| INLINE_TEXT.contains(&t.as_str()))
        })
    {
        return None;
    }
    listing.items.iter().find_map(|item| {
        let uti = INLINE_TEXT.into_iter().find(|uti| item.declares(uti))?;
        Some(Target {
            index: item.index,
            uti,
        })
    })
}

pub(super) async fn read(
    backend: &mut impl PasteboardBackend,
    listing: Snapshot,
    target: Target,
) -> Result<Update, PasteboardError> {
    let deadline = Instant::now() + TEXT_TIMEOUT;
    // A primary web archive may be the only representation of an image.
    // Probe it as before, even if it's too large for the text threshold.
    let primary_archive = listing
        .items
        .iter()
        .any(|item| item.types.first().is_some_and(|t| t == WEB_ARCHIVE));
    let mut policy = if primary_archive {
        PullPolicy::PromiseSecondary
    } else {
        PullPolicy::Threshold(INITIAL_BYTES)
    };
    let mut expected = None;
    loop {
        let mut current = match timeout_at(deadline, pull(backend, policy)).await {
            Ok(Ok(PullReply::Snapshot(snapshot))) => snapshot,
            Ok(Ok(PullReply::TooLarge)) => {
                return Ok(listing.read_failed("text reply too large", false));
            }
            Err(_) | Ok(Err(PasteboardError::RequestTimeout)) => return Ok(listing.timed_out()),
            Ok(Err(error)) => return Err(error),
        };
        if current.remote {
            return Ok(remote_update());
        }
        // Don't consume an intervening copy. A subsequent poll must dispatch
        // it from its own listing (in particular if the user switched to Files).
        if current.change != listing.change
            || !current
                .items
                .iter()
                .map(|i| &i.types)
                .eq(listing.items.iter().map(|i| &i.types))
        {
            return Ok(listing.skip());
        }
        if policy == PullPolicy::PromiseSecondary {
            if let Some((_, image)) = current.take_image() {
                return Ok(current.into_update(Some(image)));
            }
            if let Some(text) = current.take_text() {
                return Ok(current.into_update(Some(text)));
            }
            policy = PullPolicy::Threshold(INITIAL_BYTES);
            continue;
        }

        let Some(mut entry) = current.items[target.index].take_entry(target.uti) else {
            return Ok(listing.read_failed("text unavailable", false));
        };
        if let Some(data) = entry.remove("data") {
            let Some(text) = decode(data) else {
                return Ok(listing.read_failed("invalid text", false));
            };
            if let Some(size) = expected
                && text.len() as u64 != size
            {
                return Ok(listing.read_failed("text size mismatch", false));
            }
            return Ok(current.into_update(Some(Clip::Text(text))));
        }
        // thresholdData excludes an exact match. Retry only once, using the
        // size of this same representation, never an adjacent URL or metadata.
        let size = entry.get("size").and_then(Value::as_unsigned_integer);
        let Some(size) = size.filter(|&n| {
            expected.is_none() && (INITIAL_BYTES as u64..=MAX_TEXT_BYTES).contains(&n)
        }) else {
            return Ok(listing.read_failed("text unavailable", false));
        };
        expected = Some(size);
        policy = if size <= MAX_RETRY_BYTES {
            PullPolicy::Threshold(size as i64 + 1)
        } else {
            PullPolicy::AllResolved
        };
    }
}
