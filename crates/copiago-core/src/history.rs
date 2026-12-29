//! The current user's Python-compatible clipboard history.

use std::ffi::CStr;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime};

use chrono::{DateTime, Local};
use zeroize::Zeroizing;

use crate::clip::Clip;
use crate::dpapi::{protect_history, unprotect_history};
use crate::files::{self, ReceivedFile};
use crate::settings::SyncKind;
use crate::win32::parent_dir;

use self::sqlite::{Connection, Param};

mod image_group;
mod local_files;
pub use image_group::ImageGroup;
mod sqlite;
pub use local_files::FileItem;
#[cfg(test)]
mod tests;

const FILE_NAME: &str = "history.sqlite3";
const MAX_ITEMS: usize = 50;
const MAX_BYTES: i64 = 128 * 1024 * 1024;
pub const MAX_ITEM_BYTES: usize = 32 * 1024 * 1024;
const TEXT_PREVIEW_CHARS: usize = 96;
// Count characters only for texts whose encrypted cell is at most this large.
const COUNT_TEXT_BYTES: i64 = 1024 * 1024;
pub const THUMBNAIL_WIDTH: u32 = 88;
pub const THUMBNAIL_HEIGHT: u32 = 56;

/// The list in which a clip was recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Phone,
    Pc,
}

impl Source {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Phone => "phone",
            Self::Pc => "pc",
        }
    }
}

/// List metadata and the decrypted preview. `created` is local time to the minute.
/// `preview` is UTF-8 text, a PNG thumbnail, or UTF-8 `name\nsize` for a file.
#[derive(Default)]
pub struct Entry {
    /// Local pairing key. Zero denotes the PC or unattributed legacy rows.
    pub device_key: i64,
    /// Nonzero only for members of one explicit image selection.
    pub image_group: i64,
    /// In original selection order, including unavailable siblings.
    pub files: Vec<FileItem>,
    pub id: i64,
    pub created: String,
    /// Time first seen, independent of when thumbnail and payload writes completed.
    pub observed_ns: i64,
    pub kind: String,
    pub preview: Vec<u8>,
    /// Payload size in bytes, estimated from the encrypted cell to within a cipher block.
    pub size: u64,
    /// Character count of a text item, when it is small enough to read while listing.
    pub chars: Option<usize>,
}

/// The full stored payload. The database schema does not keep pasteboard UTIs or offer metadata.
#[derive(PartialEq, Eq)]
pub enum StoredClip {
    /// Windows history keeps encrypted references, not a snapshot of the files.
    PcFiles(Vec<PathBuf>),
    /// User-owned receipt, never reopened through the managed cache.
    Saved(files::local::LocalFile),
    Text(String),
    Image(Vec<u8>),
    File {
        name: String,
        bytes: Vec<u8>,
    },
    /// A file over the per-item limit, kept in the received directory instead of the database.
    /// Reopen it with [`files::open_received`].
    Received {
        location: String,
    },
}

/// Opens a short-lived connection for each operation so both app versions can share the database.
#[derive(Clone)]
pub struct History {
    observed: Option<Instant>,
    device_key: i64,
    path: PathBuf,
    data_dir: PathBuf,
}

impl History {
    /// Selects `history.sqlite3` in the resolved CopiaGo data directory.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            observed: None,
            device_key: 0,
            path: data_dir.join(FILE_NAME),
            data_dir: data_dir.to_path_buf(),
        }
    }

    /// Scope only phone writes and deduplication. Reading always returns the unified history.
    pub fn for_phone(&self, key: i64) -> Self {
        Self {
            device_key: key,
            ..self.clone()
        }
    }

    /// Preserve the time of the original copy across asynchronous processing.
    pub fn observed_at(mut self, time: Instant) -> Self {
        self.observed = Some(time);
        self
    }

    pub fn clear_phone(&self, key: i64) -> io::Result<()> {
        self.delete(
            c"DELETE FROM items WHERE source = 'phone' AND device_key = ?",
            &[Param::Integer(key)],
        )
    }

    /// Records a clip for the selected source. The caller checks the corresponding save setting.
    /// Returns true for an inserted clip or a duplicate of that source's latest clip.
    /// Returns false for an empty clip, a file pending receipt, or a payload over 32 MiB.
    /// For images, `thumbnail` returns a PNG scaled to fit the supplied width and height.
    pub fn add(
        &self,
        source: Source,
        clip: &Clip,
        thumbnail: impl FnOnce(&[u8], u32, u32) -> io::Result<Vec<u8>>,
    ) -> io::Result<bool> {
        let (kind, raw) = match clip {
            Clip::OutboundFile { .. } | Clip::Images(_) => return Ok(false),
            Clip::Text(text) => (SyncKind::Text, text.as_bytes()),
            Clip::Image { bytes, .. } => (SyncKind::Image, bytes.as_slice()),
            Clip::File(offer) => match offer.data.as_deref() {
                Some(bytes) => (SyncKind::File, bytes),
                None => return Ok(false),
            },
        };
        if raw.len() > MAX_ITEM_BYTES || (raw.is_empty() && kind != SyncKind::File) {
            return Ok(false);
        }

        let preview = Zeroizing::new(match clip {
            Clip::OutboundFile { .. } | Clip::Images(_) => unreachable!(),
            Clip::Text(text) => text_preview(text),
            Clip::Image { .. } => thumbnail(raw, THUMBNAIL_WIDTH, THUMBNAIL_HEIGHT)?,
            Clip::File(offer) => format!("{}\n{}", offer.name, raw.len()).into_bytes(),
        });
        self.insert(source, kind.as_str(), raw, &preview, &[])
            .map(|_| true)
    }

    /// Returns false when this is already the newest entry. No duplicate is inserted.
    pub fn add_pc_files(&self, paths: &[PathBuf]) -> io::Result<bool> {
        if !(1..=128).contains(&paths.len()) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let first = paths[0]
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(ErrorKind::InvalidInput)?;
        let preview = if paths.len() == 1 {
            first.to_owned()
        } else {
            format!("×{} · {first}", paths.len())
        };
        let raw = Zeroizing::new(serde_json::to_vec(paths)?);
        let origins = local_files::origins(None, paths)?;
        self.insert(Source::Pc, "pc_files", &raw, preview.as_bytes(), &origins)
    }

    fn insert(
        &self,
        source: Source,
        kind: &str,
        raw: &[u8],
        preview: &[u8],
        origins: &[u8],
    ) -> io::Result<bool> {
        let db = self.connect(true)?;
        db.transaction(|db| {
            let key = if source == Source::Phone {
                self.device_key
            } else {
                0
            };
            if is_duplicate(db, source, key, kind, raw, origins)? {
                return Ok(false);
            }
            let protected = protect_history(raw)?;
            let protected_preview = protect_history(preview)?;
            let (created, observed_ns) = history_time(self.observed.unwrap_or_else(Instant::now));
            db.execute(
                c"INSERT INTO items (created, kind, preview, payload, source, origins, device_key, observed_ns)
                  VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    Param::Text(&created),
                    Param::Text(kind),
                    Param::Blob(&protected_preview),
                    Param::Blob(&protected),
                    Param::Text(source.as_str()),
                    Param::Blob(origins),
                    Param::Integer(key), Param::Integer(observed_ns),
                ],
            )?;
            prune(db, source)?;
            Ok(true)
        })
    }

    /// Durable receipts reference the final file at any size; never duplicate
    /// their contents on the system disk. Temporary receipts retain their
    /// existing snapshot/managed-location split at 32 MiB.
    pub fn add_received(&self, name: String, received: &ReceivedFile) -> io::Result<bool> {
        if received.is_saved() {
            let name = received
                .path()
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or(ErrorKind::InvalidInput)?;
            return self.add_location(name, received);
        }
        if received.bytes() > MAX_ITEM_BYTES as u64 {
            return self.add_location(&name, received);
        }
        let mut bytes = Vec::with_capacity(received.bytes() as usize);
        fs::File::open(received.path())?
            .take(received.bytes() + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != received.bytes() {
            return Err(ErrorKind::InvalidData.into());
        }
        let preview = Zeroizing::new(format!("{name}\n{}", received.bytes()));
        let origins = local_files::received_origins(received)?;
        self.insert(Source::Phone, "file", &bytes, preview.as_bytes(), &origins)
            .map(|_| true)
    }

    /// Older versions read the empty payload of such a row as an empty file.
    fn add_location(&self, name: &str, received: &ReceivedFile) -> io::Result<bool> {
        let location = if received.is_saved() {
            local_files::SAVED.to_owned()
        } else {
            received.location().ok_or(ErrorKind::InvalidInput)?
        };
        let origins = local_files::received_origins(received)?;
        let preview = Zeroizing::new(format!("{name}\n{}", received.bytes()).into_bytes());
        let db = self.connect(true)?;
        db.transaction(|db| {
            let protected_location = protect_history(location.as_bytes())?;
            let protected_preview = protect_history(&preview)?;
            let empty = protect_history(&[])?;
            let (created, observed_ns) = history_time(self.observed.unwrap_or_else(Instant::now));
            db.execute(
                c"INSERT INTO items (created, kind, preview, payload, source, location, origins, device_key, observed_ns)
                  VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    Param::Text(&created),
                    Param::Text(SyncKind::File.as_str()),
                    Param::Blob(&protected_preview),
                    Param::Blob(&empty),
                    Param::Text(Source::Phone.as_str()),
                    Param::Blob(&protected_location),
                    Param::Blob(&origins), Param::Integer(self.device_key), Param::Integer(observed_ns),
                ],
            )?;
            prune(db, Source::Phone)?;
            Ok(true)
        })
    }

    /// Lists the selected source newest first, skipping previews DPAPI cannot decrypt.
    /// Removes file entries whose kept transfer has since been cleaned up.
    pub fn entries(&self, source: Source) -> io::Result<Vec<Entry>> {
        let Some(db) = self.existing()? else {
            return Ok(Vec::new());
        };
        let mut statement = db.prepare(
            c"SELECT id, created, kind, preview, length(payload),
                     CASE WHEN kind = 'text' AND length(payload) <= ? THEN payload END,
                     location, origins, CASE WHEN kind = 'pc_files' THEN payload END, device_key, observed_ns,
                     image_group, image_thumb
              FROM items WHERE source = ? ORDER BY observed_ns DESC, id DESC",
            &[
                Param::Integer(COUNT_TEXT_BYTES),
                Param::Text(source.as_str()),
            ],
        )?;
        let overhead = dpapi_overhead();
        let mut entries = Vec::new();
        let mut missing = Vec::new();
        while let Some(mut row) = statement.next()? {
            let Ok(preview) = unprotect_history(row.blob(3)?) else {
                continue;
            };
            let mut stored = u64::try_from(row.integer(4)?).unwrap_or_default();
            let location = row.blob(6)?;
            let mut saved = false;
            if !location.is_empty() {
                let Ok(location) = unprotect_history(location) else {
                    continue;
                };
                // A disconnected removable drive is not a cache eviction.
                saved = location == local_files::SAVED.as_bytes();
                let present = saved
                    || std::str::from_utf8(&location)
                        .is_ok_and(|location| files::received_exists(&self.data_dir, location));
                if !present {
                    missing.push(row.integer(0)?);
                    continue;
                }
                stored = file_size(&preview).saturating_add(overhead);
            }
            let text = row.blob(5)?;
            let chars = (!text.is_empty())
                .then(|| unprotect_history(text).ok())
                .flatten()
                .map(|raw| {
                    String::from_utf8_lossy(&Zeroizing::new(raw))
                        .chars()
                        .count()
                });
            let kind = row.text(2)?.to_owned();
            let origins = row.blob(7)?.to_vec();
            let files = match (source, kind.as_str()) {
                (Source::Pc, "pc_files") => local_files::pc(row.blob(8)?, &origins),
                (Source::Phone, "file") if saved => {
                    local_files::saved(&origins).into_iter().collect()
                }
                (Source::Phone, "file") => {
                    local_files::phone(&self.data_dir, row.blob(6)?, &origins)
                }
                _ => Vec::new(),
            };
            let group = row.integer(11)?;
            let (kind, preview, size) = if group != 0 && kind == "pc_files" {
                // The payload is still an encrypted reference. Only the small
                // thumbnail is retained, and older builds see a normal file.
                let thumb = Zeroizing::new(unprotect_history(row.blob(12)?).unwrap_or_default());
                let (size, thumbnail) = thumb
                    .split_first_chunk::<8>()
                    .map(|(len, data)| (u64::from_le_bytes(*len), data.to_vec()))
                    .unwrap_or_default();
                ("image".to_owned(), thumbnail, size)
            } else {
                (kind, preview, stored.saturating_sub(overhead))
            };
            entries.push(Entry {
                image_group: group,
                device_key: row.integer(9)?,
                observed_ns: row.integer(10)?,
                files,
                id: row.integer(0)?,
                created: row.text(1)?.to_owned(),
                kind,
                preview,
                size,
                chars,
            });
        }
        drop(statement);
        for id in missing {
            db.execute(c"DELETE FROM items WHERE id = ?", &[Param::Integer(id)])?;
        }
        Ok(entries)
    }

    /// Decrypts one stored clip by its database row id. A saved receipt is
    /// an identity, not a live file; consumers must pin it off the UI thread.
    pub fn get(&self, item_id: i64) -> io::Result<Option<StoredClip>> {
        let Some(db) = self.existing()? else {
            return Ok(None);
        };
        let mut statement = db.prepare(
            c"SELECT kind, payload, preview, location, origins, image_group FROM items WHERE id = ?",
            &[Param::Integer(item_id)],
        )?;
        let Some(mut row) = statement.next()? else {
            return Ok(None);
        };
        let location = row.blob(3)?;
        if !location.is_empty() {
            let location =
                String::from_utf8(unprotect_history(location)?).map_err(|_| invalid_utf8())?;
            if location == local_files::SAVED {
                let file = local_files::saved(row.blob(4)?)
                    .and_then(|item| item.local)
                    .ok_or(ErrorKind::NotFound)?;
                return Ok(Some(StoredClip::Saved(file)));
            }
            return Ok(Some(StoredClip::Received { location }));
        }
        if row.integer(5)? != 0 && row.text(0)? == "pc_files" {
            let origins = row.blob(4)?.to_vec();
            let file = local_files::pc(row.blob(1)?, &origins)
                .into_iter()
                .next()
                .and_then(|item| item.local)
                .ok_or(ErrorKind::NotFound)?;
            return Ok(Some(StoredClip::Saved(file)));
        }
        let raw = unprotect_history(row.blob(1)?)?;
        let clip = match row.text(0)? {
            "pc_files" => StoredClip::PcFiles(serde_json::from_slice(&Zeroizing::new(raw))?),
            "image" => StoredClip::Image(raw),
            "file" => {
                let preview = Zeroizing::new(unprotect_history(row.blob(2)?)?);
                let name = std::str::from_utf8(&preview)
                    .map_err(|_| invalid_utf8())?
                    .split('\n')
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                StoredClip::File { name, bytes: raw }
            }
            _ => StoredClip::Text(String::from_utf8(raw).map_err(|_| invalid_utf8())?),
        };
        Ok(Some(clip))
    }

    pub fn remove(&self, item_id: i64) -> io::Result<()> {
        self.delete(
            c"DELETE FROM items WHERE id = ?",
            &[Param::Integer(item_id)],
        )
    }

    /// Clears the selected source, or both sources when no source is specified.
    pub fn clear(&self, source: Option<Source>) -> io::Result<()> {
        match source {
            Some(source) => self.delete(
                c"DELETE FROM items WHERE source = ?",
                &[Param::Text(source.as_str())],
            ),
            None => self.delete(c"DELETE FROM items", &[]),
        }
    }

    fn delete(&self, sql: &'static CStr, params: &[Param<'_>]) -> io::Result<()> {
        if let Some(db) = self.existing()? {
            db.execute(sql, params)?;
        }
        Ok(())
    }

    fn existing(&self) -> io::Result<Option<Connection>> {
        match fs::metadata(&self.path) {
            Ok(metadata) if metadata.is_file() => self.connect(false).map(Some),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn connect(&self, create: bool) -> io::Result<Connection> {
        if create {
            crate::paths::ensure_data_dir(parent_dir(&self.path))?;
        }
        let db = Connection::open(&self.path, create)?;
        db.execute(c"PRAGMA secure_delete = ON", &[])?;
        db.execute(
            c"CREATE TABLE IF NOT EXISTS items (
                id INTEGER PRIMARY KEY, created TEXT NOT NULL, kind TEXT NOT NULL,
                preview BLOB NOT NULL, payload BLOB NOT NULL,
                source TEXT NOT NULL DEFAULT 'phone', location BLOB, origins BLOB
            )",
            &[],
        )?;
        for (name, add) in [
            (
                "source",
                c"ALTER TABLE items ADD COLUMN source TEXT NOT NULL DEFAULT 'phone'",
            ),
            (
                "image_group",
                c"ALTER TABLE items ADD COLUMN image_group INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "image_thumb",
                c"ALTER TABLE items ADD COLUMN image_thumb BLOB",
            ),
            // Python and earlier Rust versions ignore unknown columns.
            ("location", c"ALTER TABLE items ADD COLUMN location BLOB"),
            ("origins", c"ALTER TABLE items ADD COLUMN origins BLOB"),
            (
                "observed_ns",
                c"ALTER TABLE items ADD COLUMN observed_ns INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "device_key",
                c"ALTER TABLE items ADD COLUMN device_key INTEGER NOT NULL DEFAULT 0",
            ),
        ] {
            if !has_column(&db, name)? {
                db.transaction(|db| {
                    // Another connection may have completed the migration while this one waited.
                    if !has_column(db, name)? {
                        db.execute(add, &[])?;
                    }
                    Ok(())
                })?;
            }
        }
        db.execute(
            c"CREATE INDEX IF NOT EXISTS items_by_device ON items(source, device_key, id)",
            &[],
        )?;
        Ok(db)
    }
}

fn has_column(db: &Connection, name: &str) -> io::Result<bool> {
    let mut columns = db.prepare(c"PRAGMA table_info(items)", &[])?;
    while let Some(mut column) = columns.next()? {
        if column.text(1)? == name {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The size recorded in a file preview of the form `name\nsize`.
fn file_size(preview: &[u8]) -> u64 {
    std::str::from_utf8(preview)
        .ok()
        .and_then(|preview| preview.rsplit_once('\n'))
        .and_then(|(_, size)| size.parse().ok())
        .unwrap_or_default()
}

/// Bytes DPAPI adds to a payload, so the cell length estimates the original size.
/// Cipher padding makes the result accurate to half a block either way.
fn dpapi_overhead() -> u64 {
    static OVERHEAD: OnceLock<u64> = OnceLock::new();
    *OVERHEAD.get_or_init(|| {
        // An empty input still encrypts one full padding block of 16 bytes.
        protect_history(&[]).map_or(0, |blob| (blob.len() as u64).saturating_sub(8))
    })
}

fn preview_separator(ch: char) -> bool {
    // Python str.split() also treats the four information separators as whitespace.
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}

/// Map a byte range in a folded preview back to the original text. Each
/// displayed space represents the entire run of separators between words.
pub fn preview_selection<'a>(
    text: &'a str,
    preview: &str,
    range: std::ops::Range<usize>,
) -> Option<&'a str> {
    preview.get(range.clone())?;
    if range.is_empty() {
        return None;
    }
    let mut rest = text.trim_start_matches(preview_separator);
    let mut start = None;
    for (i, ch) in preview.char_indices() {
        if i == range.start {
            start = Some(text.len() - rest.len());
        }
        if i == range.end {
            break;
        }
        rest = if ch == ' ' && rest.starts_with(preview_separator) {
            rest.trim_start_matches(preview_separator)
        } else {
            rest.strip_prefix(ch)?
        };
    }
    text.get(start?..text.len() - rest.len())
}

fn text_preview(text: &str) -> Vec<u8> {
    let mut words = text
        .split(preview_separator)
        .filter(|word| !word.is_empty());
    let first = words.next().unwrap_or_default();
    first
        .chars()
        .chain(words.flat_map(|word| std::iter::once(' ').chain(word.chars())))
        .take(TEXT_PREVIEW_CHARS)
        .collect::<String>()
        .into_bytes()
}

// All workers use the same monotonic clock. A single conversion anchor preserves
// the order of copies a few microseconds apart even if a later one finishes first.
fn history_time(at: Instant) -> (String, i64) {
    static ANCHOR: OnceLock<(Instant, SystemTime)> = OnceLock::new();
    let &(origin, wall) = ANCHOR.get_or_init(|| (Instant::now(), SystemTime::now()));
    let time = if at >= origin {
        wall + (at - origin)
    } else {
        wall - (origin - at)
    };
    let local = DateTime::<Local>::from(time);
    (
        local.format("%Y-%m-%dT%H:%M").to_string(),
        local.timestamp_nanos_opt().unwrap_or(i64::MAX),
    )
}

fn is_duplicate(
    db: &Connection,
    source: Source,
    key: i64,
    kind: &str,
    raw: &[u8],
    origins: &[u8],
) -> io::Result<bool> {
    let mut statement = db.prepare(
        c"SELECT kind, payload, location, origins, image_group FROM items WHERE source = ? AND device_key = ? ORDER BY observed_ns DESC, id DESC LIMIT 1",
        &[Param::Text(source.as_str()),Param::Integer(key)],
    )?;
    let Some(mut previous) = statement.next()? else {
        return Ok(false);
    };
    // A located file has an empty payload that would otherwise match an empty file.
    if previous.integer(4)? != 0 || previous.text(0)? != kind || !previous.blob(2)?.is_empty() {
        return Ok(false);
    }
    if !local_files::same_origins(previous.blob(3)?, origins) {
        return Ok(false);
    }
    // Older entries from an unavailable Windows user should not prevent any further recording.
    Ok(unprotect_history(previous.blob(1)?)
        .is_ok_and(|previous| Zeroizing::new(previous).as_slice() == raw))
}

fn prune(db: &Connection, source: Source) -> io::Result<()> {
    let mut rows = db.prepare(
        c"SELECT id, length(preview) + length(payload) + coalesce(length(origins), 0) + coalesce(length(image_thumb), 0), observed_ns FROM items WHERE source = ? ORDER BY observed_ns DESC, id DESC",
        &[Param::Text(source.as_str())],
    )?;
    let mut total = 0;
    for index in 0..=MAX_ITEMS {
        let Some(mut row) = rows.next()? else {
            break;
        };
        total += row.integer(1)?;
        if index == MAX_ITEMS || total > MAX_BYTES {
            let cutoff = row.integer(0)?;
            let at = row.integer(2)?;
            drop(rows);
            return db.execute(
                c"DELETE FROM items WHERE source = ? AND (observed_ns < ? OR (observed_ns = ? AND id <= ?))",
                &[Param::Text(source.as_str()), Param::Integer(at), Param::Integer(at), Param::Integer(cutoff)],
            );
        }
    }
    Ok(())
}

fn invalid_utf8() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "history contains invalid UTF-8")
}
