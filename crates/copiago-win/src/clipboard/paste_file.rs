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
    guard: Option<File>,
    _directory: File,
}

impl PasteFile {
    pub(super) fn prepare(png: &mut OwnedMemory) -> Result<(Self, OwnedMemory)> {
        let root = paste_root()?;
        let file = png.with_bytes(|bytes| Self::create(&root, bytes))??;
        let list = encode_file_list(std::slice::from_ref(&file.path))?;
        Ok((file, OwnedMemory::from_bytes(&list)?))
    }

    fn create(root: &Path, png: &[u8]) -> Result<Self> {
        let directory = clean_directory(root, true)?;
        let path = root.join(format!("CopiaGo-{:032x}.png", GUID::new()?.to_u128()));
        let writer = File::options()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)?;
        let mut file = Self {
            path,
            guard: Some(writer),
            _directory: directory,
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
    if let Ok(root) = paste_root() {
        let _ = clean_directory(&root, false);
    }
}

fn clean_directory(root: &Path, create: bool) -> Result<File> {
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
    // Active files deny deletion, even across independent app instances.
    // Retry abandoned copies after a crash or a reader holding the file open.
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if managed_name(&entry.file_name().to_string_lossy())
                && entry.file_type().is_ok_and(|kind| kind.is_file())
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(directory)
}

fn managed_name(name: &str) -> bool {
    name.strip_prefix("CopiaGo-")
        .and_then(|name| name.strip_suffix(".png"))
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Drop for PasteFile {
    fn drop(&mut self) {
        self.guard = None;
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_pastes_survive_cleanup_but_abandoned_copies_do_not() {
        let root = std::env::temp_dir().join(format!("CopiaGo-test-{:?}", GUID::new().unwrap()));
        assert!(clean_directory(&root, false).is_err());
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
        clean_directory(&root, false).unwrap();
        assert!(abandoned.exists());
        drop(locked);
        clean_directory(&root, false).unwrap();
        assert!(!abandoned.exists());
        assert_eq!(fs::read(&ordinary).unwrap(), b"user");
        assert_eq!(fs::read(&first.path).unwrap(), b"one");
        assert!(fs::write(&first.path, b"replace").is_err());
        let other = PasteFile::create(&root, b"two").unwrap();
        assert_ne!(first.path, other.path);
        drop((first, other));
        fs::remove_file(ordinary).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
