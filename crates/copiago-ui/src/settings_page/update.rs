//! What the update card and the history footer show. The host owns the download and the
//! installer; it publishes a fresh snapshot after every change.

use copiago_core::i18n::Message;

/// How this copy of CopiaGo can take the new version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdatePackage {
    /// Download the setup program, then run it; it replaces this installation in place.
    Installer,
    /// Save the portable ZIP where the user chooses; the user extracts it over this folder.
    Portable,
    /// No verified package for this copy: offer the release page only.
    Page,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateStage {
    Available,
    /// The Save As dialog for the portable ZIP is open.
    Choosing,
    Downloading {
        received: u64,
    },
    /// The setup program is on disk and verified.
    Ready,
    /// Waiting for the user to confirm that CopiaGo may close for the installer.
    Confirming,
    /// The installer was started and CopiaGo is exiting.
    Installing,
    /// The portable ZIP is saved at this path.
    Saved {
        path: String,
    },
    Failed(Message),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateState {
    pub version: String,
    /// Package size in bytes; zero for [UpdatePackage::Page].
    pub size: u64,
    pub package: UpdatePackage,
    pub stage: UpdateStage,
}

impl UpdateState {
    pub fn available(version: impl Into<String>, package: UpdatePackage, size: u64) -> Self {
        Self {
            version: version.into(),
            size,
            package,
            stage: UpdateStage::Available,
        }
    }

    /// The same state without the byte count, so download progress does not rebuild a page.
    pub fn layout_key(&self) -> Self {
        let mut key = self.clone();
        if let UpdateStage::Downloading { received } = &mut key.stage {
            *received = 0;
        }
        key
    }

    /// Fraction of the package received while downloading.
    pub fn progress(&self) -> Option<f32> {
        match self.stage {
            UpdateStage::Downloading { received } if self.size > 0 => {
                Some(received.min(self.size) as f32 / self.size as f32)
            }
            _ => None,
        }
    }
}

/// Formats a byte count the way the update card shows it, such as "3.6 MB".
pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}
