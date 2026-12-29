//! The installation target is common to all phones. It says nothing about the
//! shortcut installed on any one phone or its transfer protocol.

use std::{fs::File, io::Read, path::Path};

use serde::Deserialize;

const CACHE_FILE: &str = "shortcut-latest.json";

/// Only a validated iCloud share identifier can reach a QR renderer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShortcutId([u8; 32]);

impl ShortcutId {
    /// Independently pinned, iPhone-tested V2 workflow. Changing the online
    /// manifest alone must not change the fallback in a later client build.
    pub const BUILTIN: Self = Self(*b"774e8d2061d14a9197c4d320588b9b17");

    pub fn share_url(self) -> String {
        let id = std::str::from_utf8(&self.0).expect("validated ASCII share ID");
        format!("https://www.icloud.com/shortcuts/{id}")
    }
}

/// Keep the entire validated document for offline use, not a redirect URL.
#[derive(Debug, Eq, PartialEq)]
pub struct ShortcutConfig {
    id: ShortcutId,
    pub available: [u32; 3],
    pub minimum: [u32; 3],
    bytes: Vec<u8>,
}

impl ShortcutConfig {
    pub const MAX_BYTES: usize = 8192;

    /// The repository and local cache have exactly the same trust boundary.
    pub fn parse(bytes: Vec<u8>) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct Manifest {
            version: String,
            minimum_version: String,
            shortcut_id: String,
            changelog: String,
        }

        // Serde also accepts positional arrays for structs; require a JSON object.
        if bytes.len() > Self::MAX_BYTES || !bytes.trim_ascii_start().starts_with(b"{") {
            return None;
        }
        let manifest: Manifest = serde_json::from_slice(&bytes).ok()?;
        if version(&manifest.minimum_version)? > version(&manifest.version)?
            || manifest.changelog.trim().is_empty()
            || manifest.changelog.len() > 2048
            || manifest
                .changelog
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return None;
        }
        let id: [u8; 32] = manifest.shortcut_id.as_bytes().try_into().ok()?;
        if id == [b'0'; 32] || !id.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        Some(Self {
            id: ShortcutId(id),
            available: version(&manifest.version)?,
            minimum: version(&manifest.minimum_version)?,
            bytes,
        })
    }

    pub fn id(&self) -> ShortcutId {
        self.id
    }

    /// Ignore missing, damaged and oversized caches without modifying them.
    pub fn load(data_dir: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        File::open(data_dir.join(CACHE_FILE))
            .ok()?
            .take(Self::MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        Self::parse(bytes)
    }

    /// A failed replacement leaves the last valid cache intact.
    #[cfg(windows)]
    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        crate::atomic::write(&data_dir.join(CACHE_FILE), &self.bytes)
    }
}

// Plain release numbers only. Do not apply the more permissive app tag rules.
/// Strict shortcut release number, independent of app and protocol versions.
pub fn version(text: &str) -> Option<[u32; 3]> {
    let mut parts = text.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        if !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

#[cfg(test)]
mod tests;
