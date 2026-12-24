//! Reuse a single local photo without creating a second plaintext paste file.
use std::{
    fs::File,
    io::Read,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use copiago_core::files::local::{LocalFile, PinnedPath};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

use super::{MAX_IMAGE_BYTES, PreparedImage, prepare_image_write};

/// File-list publication with an optional bitmap prepared on the image worker.
pub struct PreparedFiles {
    pub(super) paths: Vec<PathBuf>,
    _saved: Option<PinnedPath>,
    pub(super) image: Option<(PreparedImage, File)>,
}

impl PreparedFiles {
    pub fn is_image_path(path: &Path) -> bool {
        path.extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| {
                [
                    "png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp", "heic", "heif",
                ]
                .iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate))
            })
    }

    /// Only probe local files with a supported extension. The decoder checks
    /// the actual container and pixel limits independently.
    pub fn new(paths: Vec<PathBuf>) -> Self {
        if let [path] = paths.as_slice()
            && Self::is_image_path(path)
            && let Some(local) = LocalFile::capture(path)
            && let Some(copy) = Self::from_local(local, None)
        {
            return copy;
        }
        Self::plain(paths)
    }

    pub fn plain(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            image: None,
            _saved: None,
        }
    }

    /// Hold the original file through CF_HDROP publication even when the
    /// optional bitmap is unavailable. Never fall back to an unchecked path.
    pub fn saved(file: LocalFile) -> std::io::Result<Self> {
        let pin = file.clone().pin()?;
        let mut prepared = Self::from_local(file, None)
            .unwrap_or_else(|| Self::plain(vec![pin.path().to_owned()]));
        prepared._saved = Some(pin);
        Ok(prepared)
    }

    /// Revalidate a history target. For snapshots also compare the contents:
    /// editing a file in place need not change its Windows file identity.
    pub fn from_local(local: LocalFile, snapshot: Option<&[u8]>) -> Option<Self> {
        let pin = local.pin().ok()?;
        let path = pin.path();
        if !Self::is_image_path(path) {
            return None;
        }
        let mut file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .ok()?;
        let len = file.metadata().ok()?.len();
        if len > MAX_IMAGE_BYTES as u64 {
            return None;
        }
        let mut bytes = Vec::with_capacity(len as usize);
        (&mut file).take(len).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 != len || snapshot.is_some_and(|original| original != bytes) {
            return None;
        }
        let (dib, png) = prepare_image_write(&bytes).ok()?;
        let image = PreparedImage {
            dib,
            png,
            file: None,
        };
        Some(Self {
            paths: vec![path.to_owned()],
            image: Some((image, file)),
            _saved: None,
        })
    }
}
