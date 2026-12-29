//! Explorer needs a real file for CF_HDROP. Only the current clipboard image
//! owns a file. No history record or received-file cleanup depends on it.
use std::{
    fs::{self, File},
    io::{self, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use windows::core::GUID;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use super::{OwnedMemory, Result, encode_file_list};

pub(super) struct PasteFile {
    pub(super) path: PathBuf,
    siblings: Vec<PasteFile>,
    guard: Option<File>,
    _directory: File,
    remove_on_drop: bool,
}

impl PasteFile {
    pub(super) fn prepare(png: &mut OwnedMemory) -> Result<(Self, OwnedMemory)> {
        let root = paste_root()?;
        let file = png.with_bytes(|bytes| Self::create(&root, bytes))??;
        let list = encode_file_list(std::slice::from_ref(&file.path))?;
        Ok((file, OwnedMemory::from_bytes(&list)?))
    }

    fn create(root: &Path, png: &[u8]) -> Result<Self> {
        Self::create_named(root, png, GUID::new()?.to_u128())
    }

    pub(super) fn group(images: &[copiago_core::clip::ImageItem]) -> Result<Self> {
        let root = paste_root()?;
        // Keep managed_name compatible with stale-file collection. A common
        // random prefix and ordered suffix preserve order when sorted by name.
        let base = GUID::new()?.to_u128() & !0xff;
        let mut first = Self::create_named(&root, &images[0].bytes, base)?;
        for (i, image) in images.iter().enumerate().skip(1) {
            first
                .siblings
                .push(Self::create_named(&root, &image.bytes, base + i as u128)?);
        }
        Ok(first)
    }

    pub(super) fn paths(&self) -> Vec<PathBuf> {
        std::iter::once(self.path.clone())
            .chain(self.siblings.iter().map(|file| file.path.clone()))
            .collect()
    }

    pub(super) fn multiple(&self) -> bool {
        !self.siblings.is_empty()
    }

    fn create_named(root: &Path, png: &[u8], id: u128) -> Result<Self> {
        let directory = open_directory(root, true)?;
        cleanup_if_unused(root);
        let path = root.join(format!("CopiaGo-{id:032x}.png"));
        let writer = File::options()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)?;
        let mut file = Self {
            path,
            siblings: Vec::new(),
            guard: Some(writer),
            _directory: directory,
            remove_on_drop: true,
        };
        file.guard.as_mut().unwrap().write_all(png)?;
        // Keep the name pinned while switching from the writer to a read-only
        // handle. Explorer may open the file without sharing write/delete.
        let pin = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&file.path)?;
        file.guard = None;
        file.guard = Some(
            File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&file.path)?,
        );
        drop(pin);
        Ok(file)
    }

    pub(super) fn defer_cleanup(mut self) {
        self.remove_on_drop = false;
        for file in &mut self.siblings {
            file.remove_on_drop = false;
        }
    }
}

fn paste_root() -> io::Result<PathBuf> {
    let local =
        std::env::var_os("LOCALAPPDATA").ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let root = PathBuf::from(local).join("CopiaGo-Paste");
    Ok(root)
}

/// Startup and uninstall also retry deletion after crashes or sharing violations.
/// Never create a directory just to clean it, or follow a redirected paste root.
pub fn cleanup_paste_files() {
    if let Ok(root) = paste_root()
        && let Ok(_directory) = open_directory(&root, false)
    {
        cleanup_if_unused(&root);
    }
}

/// During upgrade or uninstall the normal startup sweep may never run again.
/// Retry short-lived Explorer locks off the UI thread. Never invalidate a live paste.
pub fn cleanup_after_exit() -> io::Result<()> {
    let root = paste_root()?;
    let _directory = match open_directory(&root, false) {
        Ok(dir) => dir,
        Err(super::ClipboardError::Win32(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(());
        }
        Err(error) => return Err(io::Error::other(error.to_string())),
    };
    retry_cleanup(|| cleanup_if_unused(&root))
}

fn retry_cleanup(mut sweep: impl FnMut() -> bool) -> io::Result<()> {
    for delay in [0, 50, 100, 200, 400] {
        std::thread::sleep(std::time::Duration::from_millis(delay));
        if sweep() {
            return Ok(());
        }
    }
    Err(io::Error::from(io::ErrorKind::WouldBlock))
}

fn open_directory(root: &Path, create: bool) -> Result<File> {
    let Some(std::path::Component::Prefix(prefix)) = root.components().next() else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    };
    let std::path::Prefix::Disk(letter) = prefix.kind() else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    };
    let drive = [u16::from(letter), 58, 92, 0];
    // SAFETY: drive is a NUL-terminated root. Keep plaintext PNGs local.
    let kind = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(drive.as_ptr()) };
    if !root.is_absolute() || kind != 3 {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    if create {
        copiago_core::paths::ensure_data_dir(root)?;
    }
    let directory = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(root)?;
    if !directory.metadata()?.is_dir()
        || root.ancestors().any(|part| {
            fs::symlink_metadata(part).map_or(true, |meta| {
                meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            })
        })
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    Ok(directory)
}

fn cleanup_if_unused(root: &Path) -> bool {
    // A previous instance may have exited with the clipboard still busy.
    // Check format availability without asking another owner to render data.
    // SAFETY: Format queries take no pointers and need no clipboard lock.
    let available = |format| unsafe { super::IsClipboardFormatAvailable(format) != 0 };
    if available(super::CF_HDROP.into()) && super::Formats::owner_format().map_or(true, available) {
        return false;
    }
    remove_stale_files(root)
}

fn remove_stale_files(root: &Path) -> bool {
    // Active files deny deletion, even across independent app instances.
    // Retry abandoned copies after a crash or a reader holding the file open.
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    let mut complete = true;
    for entry in entries {
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        if !managed_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_file() => {
                if let Err(error) = fs::remove_file(entry.path()) {
                    complete &= error.kind() == io::ErrorKind::NotFound;
                }
            }
            Err(_) => complete = false,
            _ => {}
        }
    }
    complete
}

fn managed_name(name: &str) -> bool {
    name.strip_prefix("CopiaGo-")
        .and_then(|name| name.strip_suffix(".png"))
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Drop for PasteFile {
    fn drop(&mut self) {
        self.guard = None;
        if self.remove_on_drop {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_retries_a_transient_reader_without_deleting_ordinary_files() {
        let root = std::env::temp_dir().join(format!("CopiaGo-test-{:?}", GUID::new().unwrap()));
        let file = PasteFile::create(&root, b"image").unwrap();
        let path = file.path.clone();
        file.defer_cleanup();
        let mut lock = Some(
            File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&path)
                .unwrap(),
        );
        let mut sweeps = 0;
        retry_cleanup(|| {
            sweeps += 1;
            let done = remove_stale_files(&root);
            drop(lock.take());
            done
        })
        .unwrap();
        assert_eq!(sweeps, 2);
        assert!(!path.exists());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn active_pastes_survive_cleanup_but_abandoned_copies_do_not() {
        let root = std::env::temp_dir().join(format!("CopiaGo-test-{:?}", GUID::new().unwrap()));
        assert!(open_directory(&root, false).is_err());
        assert!(!root.exists());
        let first = PasteFile::create(&root, b"one").unwrap();
        let ordinary = root.join("CopiaGo-photo.png");
        fs::write(&ordinary, b"user").unwrap();
        let abandoned = root.join("CopiaGo-0123456789abcdef0123456789abcdef.png");
        fs::write(&abandoned, b"old").unwrap();
        let locked = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&abandoned)
            .unwrap();
        remove_stale_files(&root);
        assert!(abandoned.exists());
        drop(locked);
        remove_stale_files(&root);
        assert!(!abandoned.exists());
        assert_eq!(fs::read(&ordinary).unwrap(), b"user");
        assert_eq!(fs::read(&first.path).unwrap(), b"one");
        assert!(fs::write(&first.path, b"replace").is_err());
        let other = PasteFile::create(&root, b"two").unwrap();
        assert_ne!(first.path, other.path);
        let path = other.path.clone();
        other.defer_cleanup();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        remove_stale_files(&root);
        assert!(!path.exists());
        drop(first);
        fs::remove_file(ordinary).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
