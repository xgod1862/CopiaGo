//! Clipboard payloads shared by the device and desktop integrations.

use sha2::{Digest, Sha256};

/// One item ready to sync, or a file advertised by the phone.
#[derive(Clone, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    Image {
        bytes: Vec<u8>,
        uti: String,
    },
    File(FileOffer),
    /// Prepared only after a user requests a send from PC history.
    OutboundFile {
        bytes: Vec<u8>,
        delivery: FileDelivery,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDelivery {
    Direct(&'static str),
    Zip,
    Shortcut,
}

impl FileDelivery {
    pub fn uti(self) -> &'static str {
        match self {
            Self::Direct(uti) => uti,
            Self::Shortcut | Self::Zip => "public.zip-archive",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Direct(_) => "direct",
            Self::Shortcut => "shortcut",
            Self::Zip => "zip",
        }
    }

    /// Only public, locally defined identifiers may appear in diagnostics.
    pub fn diagnostic_type(self) -> &'static str {
        let uti = self.uti();
        if uti == "public.data" || FILE_TYPES.iter().any(|&(_, known)| uti == known) {
            uti
        } else {
            "other"
        }
    }
}

/// Bound inline RemoteXPC messages, including ZIP metadata.
pub const MAX_OUTBOUND_BYTES: usize = 32 * 1024 * 1024;

impl Clip {
    /// SHA-256 of the payload bytes, matching Python's clipboard fingerprint.
    pub fn fingerprint(&self) -> [u8; 32] {
        let bytes = match self {
            Self::Text(text) => text.as_bytes(),
            Self::Image { bytes, .. } | Self::OutboundFile { bytes, .. } => bytes,
            Self::File(offer) => offer.data.as_deref().unwrap_or_default(),
        };
        Sha256::digest(bytes).into()
    }
}

/// Identifies the phone pasteboard state an offer was created from.
#[derive(Clone, PartialEq, Eq)]
pub struct PasteboardChange {
    /// Opaque bytes representing the nonce when the phone supplies one.
    pub nonce: Option<Vec<u8>>,
    pub count: i64,
}

/// A file advertised by the phone, with inline data when available.
#[derive(Clone, PartialEq, Eq)]
pub struct FileOffer {
    pub name: String,
    pub uti: String,
    /// Size in bytes, or zero if the phone has not reported a size.
    pub size: u64,
    pub change: Option<PasteboardChange>,
    pub data: Option<Vec<u8>>,
}

// The first matching entry is preferred in each direction.
pub const FILE_TYPES: &[(&str, &str)] = &[
    ("pdf", "com.adobe.pdf"),
    ("docx", "org.openxmlformats.wordprocessingml.document"),
    ("xlsx", "org.openxmlformats.spreadsheetml.sheet"),
    ("pptx", "org.openxmlformats.presentationml.presentation"),
    ("doc", "com.microsoft.word.doc"),
    ("xls", "com.microsoft.excel.xls"),
    ("ppt", "com.microsoft.powerpoint.ppt"),
    ("key", "com.apple.keynote.key"),
    ("pages", "com.apple.iwork.pages.pages"),
    ("numbers", "com.apple.iwork.numbers.numbers"),
    ("zip", "public.zip-archive"),
    ("html", "public.html"),
    ("txt", "public.plain-text"),
    ("rtf", "public.rtf"),
    ("json", "public.json"),
    ("yaml", "public.yaml"),
    ("yml", "public.yaml"),
    ("csv", "public.comma-separated-values-text"),
    ("mp4", "public.mpeg-4"),
    ("mov", "com.apple.quicktime-movie"),
    ("mp3", "public.mp3"),
    ("m4a", "public.mpeg-4-audio"),
    ("jpg", "public.jpeg"),
    ("png", "public.png"),
    ("heic", "public.heic"),
    ("gif", "com.compuserve.gif"),
    ("webp", "org.webmproject.webp"),
    ("xml", "public.xml"),
    ("svg", "public.svg-image"),
    ("md", "net.daringfireball.markdown"),
    ("txt", "public.utf8-plain-text"),
    ("jpeg", "public.jpeg"),
    ("htm", "public.html"),
];
