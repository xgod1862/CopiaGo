//! Clipboard payloads shared by the device and desktop integrations.

use sha2::{Digest, Sha256};
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

/// One decision per inline file. The tray may withdraw it while it waits in
/// either queue. Once the writer claims it, SET can no longer be revoked.
#[derive(Clone, Default)]
pub struct FileWrite(Arc<AtomicU8>, u64);

impl FileWrite {
    const QUEUED: u8 = 0;
    const WRITING: u8 = 1;
    const CANCELLED: u8 = 2;
    const LAUNCHING: u8 = 3;

    /// A process-local generation changes only when the paired phone changes.
    pub fn for_target(epoch: u64) -> Self {
        Self(Arc::default(), epoch)
    }

    pub fn matches_target(&self, epoch: u64) -> bool {
        self.1 == epoch
    }

    pub fn queued(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::QUEUED
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::CANCELLED
    }

    /// A false result means the worker already committed to the write.
    pub fn cancel(&self) -> bool {
        self.decide(Self::CANCELLED) || self.cancelled()
    }

    /// Only the winning writer may issue SET, even if the clip was cloned.
    pub fn start(&self) -> bool {
        self.decide(Self::WRITING)
    }

    /// The legacy ZIP has been verified and the launch request may reach iOS.
    /// A timeout or a dropped worker cannot rule out a completed save.
    pub fn launching_shortcut(&self) {
        self.0.store(Self::LAUNCHING, Ordering::Release);
    }

    pub fn shortcut_rejected(&self) {
        self.0.store(Self::WRITING, Ordering::Release);
    }

    pub fn shortcut_may_have_run(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::LAUNCHING
    }

    fn decide(&self, outcome: u8) -> bool {
        self.0
            .compare_exchange(Self::QUEUED, outcome, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

impl PartialEq for FileWrite {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for FileWrite {}

/// One pasteboard item. Multiple encodings of one item never create extra photos.
#[derive(Clone, PartialEq, Eq)]
pub struct ImageItem {
    pub bytes: Vec<u8>,
    pub uti: String,
}

/// A batch must fit in one pasteboard reply and one history source.
pub const MAX_IMAGES: usize = 50;
pub const MAX_IMAGE_BATCH_BYTES: usize = 64 * 1024 * 1024;

/// Reject partial and oversized batches at both wire boundaries.
pub fn valid_images(images: &[ImageItem]) -> bool {
    (2..=MAX_IMAGES).contains(&images.len())
        && images.iter().all(|image| !image.bytes.is_empty())
        && images
            .iter()
            .try_fold(0_usize, |n, image| n.checked_add(image.bytes.len()))
            .is_some_and(|bytes| bytes <= MAX_IMAGE_BATCH_BYTES)
}

/// One copy operation ready to sync, or a file advertised by the phone.
#[derive(Clone, PartialEq, Eq)]
pub enum Clip {
    Text(String),
    Image {
        bytes: Vec<u8>,
        uti: String,
    },
    Images(Vec<ImageItem>),
    File(FileOffer),
    /// Prepared only after an explicit tray or PC history send.
    OutboundFile {
        bytes: Vec<u8>,
        delivery: FileDelivery,
        write: FileWrite,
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
            Self::Images(items) => {
                // Length-prefix every element so different splits, duplicate
                // items and order are distinguishable during echo filtering.
                let mut digest = Sha256::new();
                digest.update(b"CopiaGo images\0");
                for item in items {
                    digest.update((item.bytes.len() as u64).to_le_bytes());
                    digest.update(&item.bytes);
                }
                return digest.finalize().into();
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn photos(values: &[&[u8]]) -> Vec<ImageItem> {
        values
            .iter()
            .map(|bytes| ImageItem {
                bytes: bytes.to_vec(),
                uti: "public.png".into(),
            })
            .collect()
    }

    #[test]
    fn image_batch_fingerprint_preserves_order_counts_and_item_boundaries() {
        let fingerprint = |parts: &[&[u8]]| Clip::Images(photos(parts)).fingerprint();
        assert_ne!(fingerprint(&[b"a", b"bc"]), fingerprint(&[b"ab", b"c"]));
        assert_ne!(fingerprint(&[b"a", b"b"]), fingerprint(&[b"b", b"a"]));
        assert_ne!(fingerprint(&[b"a", b"a"]), fingerprint(&[b"a", b"a", b"a"]));
        assert_eq!(fingerprint(&[b"x", b"x"]), fingerprint(&[b"x", b"x"]));
    }

    #[test]
    fn image_batch_is_whole_or_rejected_at_count_and_total_limits() {
        assert!(!valid_images(&photos(&[b"a"])));
        assert!(!valid_images(&photos(&[b"a", b"", b"b"])));
        for count in [2, 3, 10, MAX_IMAGES, MAX_IMAGES + 1] {
            let images = vec![photos(&[b"repeat"]).pop().unwrap(); count];
            assert_eq!(valid_images(&images), count <= MAX_IMAGES);
        }
        let mut images = photos(&[b"a", b"b"]);
        images[0].bytes = vec![0; MAX_IMAGE_BATCH_BYTES - 1];
        assert!(valid_images(&images));
        images[1].bytes.push(0);
        assert!(!valid_images(&images));
    }

    #[test]
    fn queued_file_only_starts_if_not_cancelled() {
        let write = FileWrite::default();
        let queued = write.clone();
        assert!(write.queued());
        assert!(write.cancel());
        assert!(queued.cancelled());
        assert!(!queued.start());

        let write = FileWrite::default();
        assert!(write.start());
        assert!(!write.queued());
        assert!(!write.cancel());
        assert!(!write.start());
        assert!(!write.cancelled());
    }

    #[test]
    fn lost_launch_reply_does_not_imply_rejection() {
        let host = FileWrite::default();
        let worker = host.clone();
        assert!(worker.start());
        assert!(!host.shortcut_may_have_run());
        worker.launching_shortcut();
        assert!(!host.cancel());
        assert!(host.shortcut_may_have_run());
        worker.shortcut_rejected();
        assert!(!host.shortcut_may_have_run());
        assert!(!host.start());
    }

    #[test]
    fn simultaneous_cancel_and_write_have_exactly_one_winner() {
        for _ in 0..32 {
            let write = FileWrite::default();
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                let device = scope.spawn(|| {
                    barrier.wait();
                    write.start()
                });
                barrier.wait();
                let cancelled = write.cancel();
                assert_ne!(device.join().unwrap(), cancelled);
                assert_eq!(write.cancelled(), cancelled);
            });
        }
    }
}
