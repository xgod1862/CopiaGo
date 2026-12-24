//! Naming, storage and retention for received iPhone files.

use std::{
    fs::{self, File, Metadata},
    io::{self, ErrorKind},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{self, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

use windows_sys::Win32::{
    Foundation::SYSTEMTIME,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
    },
    System::SystemInformation::GetLocalTime,
};

use crate::{
    i18n::Language,
    paths,
    settings::{Settings, SyncKind},
    tr,
};

pub mod local;
pub mod save;
mod unique;
use unique::take_bounded_utf16;

const MIB: u64 = 1024 * 1024;
/// The pasteboard reply carries a file as XPC data inside dictionaries and arrays, all
/// with 32-bit lengths. The outermost one also holds keys, type tags, padding and the
/// other fields, which the receiver allows up to 2 MiB, so leave 4 MiB of headroom.
pub const MAX_FILE_BYTES: u64 = (1 << 32) - 4 * MIB;
const KEEP_FOR: Duration = Duration::from_secs(24 * 3600);
const KEEP_BYTES: u64 = 2 * 1024 * MIB;
const RECEIVED: &str = "received";
const STAGING_PREFIX: &str = ".incoming-";
static NEXT_TRANSFER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OfferDecision {
    Ignore,
    TooLarge,
    Receive,
    Confirm(Confirmation),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confirmation {
    AutoSyncOff,
    UnknownSize,
    OverThreshold,
}

pub fn decide_offer(settings: &Settings, size: u64) -> OfferDecision {
    if !settings.pull_types.contains(&SyncKind::File) {
        OfferDecision::Ignore
    } else if size > MAX_FILE_BYTES {
        OfferDecision::TooLarge
    } else if !settings.pull {
        OfferDecision::Confirm(Confirmation::AutoSyncOff)
    } else if settings.file_ask_mb == 0 {
        OfferDecision::Receive
    } else if size == 0 {
        OfferDecision::Confirm(Confirmation::UnknownSize)
    } else if size > u64::from(settings.file_ask_mb) * MIB {
        OfferDecision::Confirm(Confirmation::OverThreshold)
    } else {
        OfferDecision::Receive
    }
}

pub fn human_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const GIB: u64 = 1024 * MIB;
    match bytes {
        GIB.. => format!("{:.1} GB", bytes as f64 / GIB as f64),
        MIB.. => format!("{:.1} MB", bytes as f64 / MIB as f64),
        KIB.. => format!("{:.0} KB", bytes as f64 / KIB as f64),
        _ => format!("{bytes} B"),
    }
}

pub fn short_name(name: &str) -> String {
    const LIMIT: usize = 16;
    if name.chars().count() <= LIMIT {
        return name.to_owned();
    }
    if let Some((stem, suffix)) = name.rsplit_once('.')
        && suffix.chars().count() <= 6
    {
        let keep = (LIMIT - suffix.chars().count() - 2).max(4);
        let mut short: String = stem.chars().take(keep).collect();
        short.push_str("….");
        short.push_str(suffix);
        short
    } else {
        name.chars().take(LIMIT - 1).chain(['…']).collect()
    }
}

/// Materializes a file from history for CF_HDROP, using the transfer storage policy.
pub fn restore_received(data_dir: &Path, name: &str, bytes: &[u8]) -> io::Result<ReceivedFile> {
    use io::Write;

    let name = safe_name(name, "bin").ok_or(io::ErrorKind::InvalidInput)?;
    let mut staged = StagedFile::new(data_dir, name)?;
    staged.writer().write_all(bytes)?;
    staged.sync(bytes.len() as u64)?.publish()
}

fn is_invalid_filename_char(character: char) -> bool {
    character <= '\u{1f}' || "<>:\"/\\|?*".contains(character)
}

fn sanitize_filename_chars(raw: &str) -> String {
    raw.replace(is_invalid_filename_char, "_")
}

fn is_reserved_dos_name(stem: &str) -> bool {
    let Some(device) = stem.split('.').next() else {
        return false;
    };
    let device = device.trim_end_matches(' ').to_ascii_uppercase();
    matches!(
        device.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || device
        .strip_prefix("COM")
        .or_else(|| device.strip_prefix("LPT"))
        .is_some_and(|number| {
            matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

/// Validates an already-stored received filename without applying the truncation
/// rules used when generating new names (so pre-upgrade files with longer suffixes remain readable).
fn is_valid_received_name(name: &str) -> bool {
    const MAX_NAME_UTF16: usize = 255;

    if name.is_empty()
        || name.encode_utf16().count() > MAX_NAME_UTF16
        || name.chars().any(is_invalid_filename_char)
        || name.trim_matches([' ', '.']) != name
    {
        return false;
    }
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && !extension.is_empty() && !is_reserved_dos_name(stem)
}

/// Preserves the original suffix, substituting the file type's extension when missing.
pub fn safe_name(name: &str, fallback_extension: &str) -> Option<String> {
    const MAX_EXT_UTF16: usize = 32;
    const MAX_STEM_CHARS: usize = 120;
    const MAX_NAME_UTF16: usize = 255;

    let cleaned = sanitize_filename_chars(name);
    let cleaned = cleaned.trim_matches([' ', '.']);
    let (stem, raw_ext) = cleaned.rsplit_once('.').unwrap_or((cleaned, ""));
    if stem.is_empty() {
        return None;
    }

    let cleaned_fallback = sanitize_filename_chars(fallback_extension);
    let fallback = take_bounded_utf16(
        cleaned_fallback.trim_matches([' ', '.']).chars(),
        MAX_EXT_UTF16,
        MAX_EXT_UTF16,
    );
    let fallback = fallback.trim_end_matches([' ', '.']);
    let fallback = if fallback.is_empty() { "bin" } else { fallback };

    let bounded_ext = take_bounded_utf16(
        raw_ext.trim_matches([' ', '.']).chars(),
        MAX_EXT_UTF16,
        MAX_EXT_UTF16,
    );
    let trimmed_ext = bounded_ext.trim_end_matches([' ', '.']);
    let extension = if trimmed_ext.is_empty() {
        fallback
    } else {
        trimmed_ext
    };

    // The component before the first dot is also checked for DOS device names.
    let reserved = is_reserved_dos_name(stem);
    let max_stem_utf16 = MAX_NAME_UTF16
        .saturating_sub(1)
        .saturating_sub(extension.encode_utf16().count());
    let stem = take_bounded_utf16(
        reserved.then_some('_').into_iter().chain(stem.chars()),
        MAX_STEM_CHARS,
        max_stem_utf16,
    );
    if stem.is_empty() {
        return None;
    }
    Some(format!("{stem}.{extension}"))
}

pub fn fallback_name(language: Language, extension: &str) -> String {
    tr!(
        language,
        "iPhone 文件 {timestamp}.{extension}",
        timestamp = local_timestamp(),
        extension = extension
    )
    .into_owned()
}

fn local_timestamp() -> String {
    let mut local = std::mem::MaybeUninit::<SYSTEMTIME>::uninit();
    // SAFETY: GetLocalTime initializes the SYSTEMTIME at this writable pointer.
    let local = unsafe {
        GetLocalTime(local.as_mut_ptr());
        local.assume_init()
    };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute, local.wSecond,
    )
}

/// The file handle is closed before its private staging directory is removed on drop.
pub struct StagedFile {
    file: File,
    directory: TransferDirectory,
    final_directory: PathBuf,
    name: String,
}

impl StagedFile {
    pub fn new(data_dir: &Path, name: String) -> io::Result<Self> {
        if safe_name(&name, "bin").as_deref() != Some(name.as_str())
            || name.encode_utf16().count() > 255
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid received file name",
            ));
        }
        let root = path::absolute(data_dir)?.join(RECEIVED);
        paths::ensure_data_dir(&root)?;
        let root = plain_directory(&root)?;

        let timestamp = local_timestamp();
        let (directory, final_directory) = loop {
            let id = NEXT_TRANSFER.fetch_add(1, Ordering::Relaxed);
            let title = format!("{timestamp}-{}-{id}", std::process::id());
            let final_directory = root.join(&title);
            let staging = root.join(format!("{STAGING_PREFIX}{title}"));
            match paths::create_private_dir(&staging) {
                Ok(()) => {
                    break (
                        TransferDirectory {
                            path: staging,
                            keep: false,
                        },
                        final_directory,
                    );
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let file = File::create_new(directory.path.join(&name))?;
        Ok(Self {
            file,
            directory,
            final_directory,
            name,
        })
    }

    pub fn writer(&mut self) -> &mut File {
        &mut self.file
    }

    /// Validates the staged length and synchronizes the contents before the rename.
    pub fn sync(self, bytes: u64) -> io::Result<SyncedFile> {
        if bytes > MAX_FILE_BYTES || self.file.metadata()?.len() != bytes {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "invalid received file length",
            ));
        }
        self.file.sync_all()?;
        let Self {
            file,
            directory,
            final_directory,
            name,
        } = self;
        drop(file);
        Ok(SyncedFile {
            directory,
            final_directory,
            name,
            bytes,
        })
    }
}

pub struct SyncedFile {
    directory: TransferDirectory,
    final_directory: PathBuf,
    name: String,
    bytes: u64,
}

impl SyncedFile {
    /// Makes the complete transfer visible under its timestamped name in one rename.
    pub fn publish(self) -> io::Result<ReceivedFile> {
        self.publish_at(SystemTime::now(), KEEP_BYTES)
    }

    fn publish_at(mut self, now: SystemTime, limit: u64) -> io::Result<ReceivedFile> {
        let root = self
            .final_directory
            .parent()
            .expect("transfer has a parent");
        set_modified(&self.directory.path, now)?;
        cleanup_at(root, now, limit.saturating_sub(self.bytes))?;
        fs::rename(&self.directory.path, &self.final_directory)?;
        self.directory.path = self.final_directory;
        Ok(ReceivedFile {
            path: self.directory.path.join(self.name),
            storage: Storage::Temporary(self.directory),
            bytes: self.bytes,
        })
    }
}

// Only temporary transfers can own a recursive cleanup guard. A saved file
// survives lost events, a busy clipboard and every history/retention decision.
enum Storage {
    Temporary(TransferDirectory),
    Saved(Option<local::LocalFile>),
}

/// A completed transfer. Call `keep` to retain a temporary copy for pasting.
pub struct ReceivedFile {
    path: PathBuf,
    storage: Storage,
    bytes: u64,
}

impl ReceivedFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn keep(mut self) {
        if let Storage::Temporary(directory) = &mut self.storage {
            directory.keep = true;
        }
    }

    pub fn is_saved(&self) -> bool {
        matches!(self.storage, Storage::Saved(_))
    }

    /// A durable file whose identity was captured before releasing the writer.
    /// Never reacquire an unavailable identity by trusting the name alone.
    pub fn saved_file(&self) -> Option<&local::LocalFile> {
        match &self.storage {
            Storage::Saved(file) => file.as_ref(),
            Storage::Temporary(_) => None,
        }
    }

    /// The path relative to the received directory, for reopening with [`open_received`].
    pub fn location(&self) -> Option<String> {
        let Storage::Temporary(directory) = &self.storage else {
            return None;
        };
        let title = directory.path.file_name()?.to_str()?;
        let name = self.path.file_name()?.to_str()?;
        Some(format!("{title}/{name}"))
    }
}

/// Reopens a kept transfer by its [`ReceivedFile::location`] and extends its retention.
/// The transfer stays kept even when the result is dropped without [`ReceivedFile::keep`].
pub fn open_received(data_dir: &Path, location: &str) -> io::Result<ReceivedFile> {
    let (directory, path) = received_path(data_dir, location)?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_file() || is_reparse(&metadata) {
        return Err(ErrorKind::NotFound.into());
    }
    set_modified(&directory, SystemTime::now())?;
    Ok(ReceivedFile {
        path,
        storage: Storage::Temporary(TransferDirectory {
            path: directory,
            keep: true,
        }),
        bytes: metadata.len(),
    })
}

/// Give a reused history snapshot the same retention as a reopened transfer.
/// Only refresh our own transfer directory, never the parent of a PC file.
pub fn refresh_received(data_dir: &Path, file: &local::LocalFile) -> io::Result<()> {
    file.with_path(|path| {
        let directory = path.parent().ok_or(ErrorKind::InvalidInput)?;
        let root = path::absolute(data_dir)?.join(RECEIVED);
        if directory.parent() != Some(plain_directory(&root)?) {
            return Err(ErrorKind::InvalidInput.into());
        }
        set_modified(plain_directory(directory)?, SystemTime::now())
    })?
}

/// Whether a kept transfer is still present, without changing its retention.
pub fn received_exists(data_dir: &Path, location: &str) -> bool {
    received_file_path(data_dir, location).is_ok()
}

/// Resolve a kept transfer without extending its lifetime or restoring a copy.
pub fn received_file_path(data_dir: &Path, location: &str) -> io::Result<PathBuf> {
    let (_, path) = received_path(data_dir, location)?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_file() || is_reparse(&metadata) {
        return Err(ErrorKind::NotFound.into());
    }
    Ok(path)
}

pub(crate) fn received_path(data_dir: &Path, location: &str) -> io::Result<(PathBuf, PathBuf)> {
    let invalid = || io::Error::new(ErrorKind::InvalidInput, "invalid received location");
    let (title, name) = location.split_once('/').ok_or_else(invalid)?;
    let plain_title = !title.is_empty()
        && !title.starts_with('.')
        && !title.contains(['/', '\\', ':'])
        && !title.starts_with(STAGING_PREFIX);
    if !plain_title || !is_valid_received_name(name) {
        return Err(invalid());
    }
    let root = path::absolute(data_dir)?.join(RECEIVED);
    let directory = plain_directory(&root)?.join(title);
    plain_directory(&directory)?;
    let path = directory.join(name);
    Ok((directory, path))
}

struct TransferDirectory {
    path: PathBuf,
    keep: bool,
}

impl Drop for TransferDirectory {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Applies Python's retention policy to an existing received directory without creating it.
pub fn cleanup(data_dir: &Path) -> io::Result<()> {
    cleanup_at(&data_dir.join(RECEIVED), SystemTime::now(), KEEP_BYTES)
}

fn cleanup_at(root: &Path, now: SystemTime, limit: u64) -> io::Result<()> {
    let root = match plain_directory(root) {
        Ok(root) => root,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut transfers = Vec::new();
    let mut total = 0u64;
    for entry in fs::read_dir(root)?.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() || is_reparse(&metadata) {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if now.duration_since(modified).is_ok_and(|age| age > KEEP_FOR) {
            let _ = fs::remove_dir_all(&path);
        } else if !entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(STAGING_PREFIX.as_bytes())
            && let Ok(size) = directory_size(&path)
        {
            total = total.saturating_add(size);
            transfers.push((modified, path, size));
        }
    }
    transfers.sort_unstable();
    for (_, path, size) in transfers {
        if total <= limit {
            break;
        }
        if fs::remove_dir_all(&path).is_ok() {
            total -= size;
        }
    }
    Ok(())
}

fn plain_directory(path: &Path) -> io::Result<&Path> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || is_reparse(&metadata) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "invalid received directory",
        ));
    }
    Ok(path)
}

fn is_reparse(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn directory_size(path: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if is_reparse(&metadata) {
            continue;
        }
        let size = if metadata.is_dir() {
            directory_size(&entry.path())?
        } else {
            metadata.len()
        };
        total = total.saturating_add(size);
    }
    Ok(total)
}

fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    File::options()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?
        .set_modified(time)
}

#[cfg(test)]
mod tests;
