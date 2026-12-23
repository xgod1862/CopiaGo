//! Validate literal local paths and pin the file, not just its name.
use super::{
    File, MetadataExt, OpenOptionsExt, Path, PathBuf, fs, io, is_invalid_filename_char, is_reparse,
    is_reserved_dos_name,
};
use std::{mem::MaybeUninit, os::windows::io::AsRawHandle};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_OFFLINE, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetFileInformationByHandle,
};

pub(crate) type Identity = [u64; 3];

#[derive(Clone, Eq, PartialEq)]
pub struct LocalFile {
    path: PathBuf,
    identity: Identity,
}

/// A revalidated local path whose file cannot be renamed or replaced while pinned.
pub struct PinnedPath {
    path: PathBuf,
    _guard: File,
}

impl PinnedPath {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl std::fmt::Debug for LocalFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LocalFile")
    }
}

impl LocalFile {
    pub fn capture(path: &Path) -> Option<Self> {
        let (_, identity) = checked_file(path).ok()?;
        Some(Self {
            path: path.to_owned(),
            identity,
        })
    }

    /// Restore the recorded identity without probing a possibly sleeping drive.
    /// Only `pin` and `with_path` may expose the path, after checking it again.
    pub(crate) fn from_history(path: &Path, identity: Identity) -> Option<Self> {
        local_syntax(path).then(|| Self {
            path: path.to_owned(),
            identity,
        })
    }

    /// Display name only; does not imply the file is currently available.
    pub fn file_name(&self) -> &std::ffi::OsStr {
        self.path.file_name().expect("literal local file path")
    }

    /// Bind a published copy to the still-exclusive writer, not a fresh path lookup.
    pub(super) fn published(path: &Path, file: &File) -> io::Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            identity: file_identity(file)?,
        })
    }

    pub(crate) fn identity(&self) -> Identity {
        self.identity
    }

    /// Deny deletion/replacement until the shell has consumed the checked path.
    pub fn with_path<T>(&self, use_path: impl FnOnce(&Path) -> T) -> io::Result<T> {
        let _guard = self.checked_handle()?;
        Ok(use_path(&self.path))
    }

    /// Keep the identity check valid across a batch of Shell operations.
    pub fn pin(self) -> io::Result<PinnedPath> {
        let guard = self.checked_handle()?;
        Ok(PinnedPath {
            path: self.path,
            _guard: guard,
        })
    }

    fn checked_handle(&self) -> io::Result<File> {
        let (guard, identity) = checked_file(&self.path)?;
        if identity != self.identity {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(guard)
    }
}

pub(super) fn literal_drive_path(path: &Path) -> bool {
    let Some(s) = path.to_str() else { return false };
    let b = s.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && &b[1..3] == b":\\"
        && (b.len() == 3
            || s[3..].split('\\').all(|part| {
                !part.is_empty()
                    && !part.ends_with([' ', '.'])
                    && !part.chars().any(is_invalid_filename_char)
                    && !is_reserved_dos_name(part)
            }))
}

pub(super) fn local_syntax(path: &Path) -> bool {
    let Some(s) = path.to_str() else { return false };
    s.len() > 3 && literal_drive_path(path)
        // Shell shortcuts may resolve to a URL, command or network resource.
        && !s.rsplit_once('.').is_some_and(|(_, ext)| {
            ["lnk", "url", "website", "scf", "appref-ms"]
                .iter().any(|e| ext.eq_ignore_ascii_case(e))
        })
}

pub(super) fn local_drive(path: &Path) -> bool {
    if !literal_drive_path(path) {
        return false;
    }
    let drive = [path.as_os_str().as_encoded_bytes()[0] as u16, 58, 92, 0];
    // SAFETY: drive is a NUL-terminated drive root. No mapped network drives.
    matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3)
}

fn checked_file(path: &Path) -> io::Result<(File, Identity)> {
    let invalid = io::ErrorKind::InvalidInput;
    if !local_syntax(path) || !local_drive(path) {
        return Err(invalid.into());
    }
    for component in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let meta = fs::symlink_metadata(component)?;
        if is_reparse(&meta)
            || meta.file_attributes() & FILE_ATTRIBUTE_OFFLINE != 0
            || (component == path && !meta.is_file())
        {
            return Err(invalid.into());
        }
    }
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_reparse(&meta) || meta.file_attributes() & FILE_ATTRIBUTE_OFFLINE != 0
    {
        return Err(invalid.into());
    }
    let identity = file_identity(&file)?;
    Ok((file, identity))
}

fn file_identity(file: &File) -> io::Result<Identity> {
    let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: the file remains open and the output buffer has the required size.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: GetFileInformationByHandle succeeded.
    let info = unsafe { info.assume_init() };
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    let created = u64::from(info.ftCreationTime.dwHighDateTime) << 32
        | u64::from(info.ftCreationTime.dwLowDateTime);
    Ok([u64::from(info.dwVolumeSerialNumber), index, created])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDir;

    #[test]
    fn shell_targets_are_literal_local_paths() {
        for path in [
            r"C:relative.txt",
            r"\rooted",
            r"\\server\share\a",
            r"\\?\C:\a",
            "https://example.org",
            "file:///C:/file",
            r"C:\a.txt:stream",
            r"C:\..\a",
            r"C:\NUL.txt",
            r"C:\a.LnK",
            r"C:\b.uRL",
            "C:\\a.exe\" /arg",
            "C:\\a\0b",
        ] {
            assert!(!local_syntax(Path::new(path)), "{path:?}");
        }
        assert!(local_syntax(Path::new(r"C:\测试\Q&A 100% #1.txt")));
    }

    #[test]
    fn refuses_directory_missing_and_same_name_replacement() {
        let dir = TestDir::new();
        let path = dir.path().join("a.txt");
        assert!(LocalFile::capture(dir.path()).is_none());
        assert!(LocalFile::capture(&path).is_none());
        fs::write(&path, "a").unwrap();
        let local = LocalFile::capture(&path).unwrap();
        local.with_path(|p| assert_eq!(p, path)).unwrap();
        fs::rename(&path, dir.path().join("moved.txt")).unwrap();
        assert!(local.with_path(|_| panic!()).is_err());
        fs::write(&path, "b").unwrap();
        assert!(local.with_path(|_| panic!()).is_err());
    }
}
