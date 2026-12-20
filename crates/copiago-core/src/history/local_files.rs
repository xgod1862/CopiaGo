//! Additional encrypted metadata only. The clipboard payload, preview and large
//! transfer location stay readable by older versions.
use super::*;
use crate::files::local::{Identity, LocalFile};

#[derive(PartialEq, Eq)]
pub struct FileItem {
    pub name: String,
    pub local: Option<LocalFile>,
}

// Received files use the existing relative location syntax. PC paths already
// live in the encrypted payload. Never derive a path from a preview.
type Origins = (Option<String>, Vec<Option<Identity>>);

pub(super) fn origins(location: Option<String>, paths: &[PathBuf]) -> io::Result<Vec<u8>> {
    let ids: Vec<_> = paths
        .iter()
        .map(|p| LocalFile::capture(p).map(|f| f.identity()))
        .collect();
    protect_history(&Zeroizing::new(serde_json::to_vec(&(location, ids))?))
}

pub(super) fn received_origins(file: &ReceivedFile) -> io::Result<Vec<u8>> {
    origins(file.location(), &[file.path().to_owned()])
}

fn decode(blob: &[u8]) -> Option<Origins> {
    serde_json::from_slice(&Zeroizing::new(unprotect_history(blob).ok()?)).ok()
}

pub(super) fn same_origins(old: &[u8], new: &[u8]) -> bool {
    if old.is_empty() || new.is_empty() {
        return old.is_empty() && new.is_empty();
    }
    decode(old).is_some_and(|o| Some(o) == decode(new))
}

fn item(path: &Path, expected: Option<Option<Identity>>) -> FileItem {
    // Legacy rows without origins pin the current file at listing time.
    // An explicitly unavailable selection must never acquire a replacement.
    let local = match expected {
        Some(None) => None,
        Some(Some(id)) => LocalFile::capture(path).filter(|f| f.identity() == id),
        None => LocalFile::capture(path),
    };
    FileItem {
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        local,
    }
}

pub(super) fn pc(payload: &[u8], blob: &[u8]) -> Vec<FileItem> {
    let Ok(raw) = unprotect_history(payload) else {
        return vec![];
    };
    let Ok(paths) = serde_json::from_slice::<Vec<PathBuf>>(&Zeroizing::new(raw)) else {
        return vec![];
    };
    if !(1..=128).contains(&paths.len()) {
        return vec![];
    }
    let ids = match decode(blob) {
        Some((None, ids)) if ids.len() == paths.len() => ids,
        _ if blob.is_empty() => Vec::new(),
        _ => return vec![],
    };
    paths
        .iter()
        .enumerate()
        .map(|(i, path)| item(path, ids.get(i).copied()))
        .collect()
}

pub(super) fn phone(data_dir: &Path, location: &[u8], blob: &[u8]) -> Vec<FileItem> {
    let (relative, id) = match decode(blob) {
        Some((Some(relative), ids)) if ids.len() == 1 => (relative, Some(ids[0])),
        _ if blob.is_empty() && !location.is_empty() => {
            let Some(relative) = unprotect_history(location)
                .ok()
                .and_then(|s| String::from_utf8(s).ok())
            else {
                return vec![];
            };
            (relative, None)
        }
        _ => return vec![],
    };
    let Ok((_, path)) = files::received_path(data_dir, &relative) else {
        // Retention may already have removed the whole transfer directory.
        // The original encrypted payload is still available for copying.
        return vec![FileItem {
            name: relative.rsplit('/').next().unwrap_or_default().to_owned(),
            local: None,
        }];
    };
    vec![item(&path, id)]
}
