//! Only per-process sequence numbers, fixed categories and timings cross into the host.
//! Never retain a pasteboard change ID, a peer-supplied type or a payload.
use std::{
    fmt,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use super::{HEIC_UTI, IMAGE_FORMATS, JPEG_UTI, PNG_UTI, Snapshot, diagnostic};

#[derive(Default, Debug)]
pub(super) enum Alternative {
    #[default]
    Absent,
    Offered,
    Skipped,
    Requested,
    Invalid,
    Failed,
    Timeout,
    Selected,
}

/// Carried by value to the actual clipboard write, independent of newer copies.
/// A non-image copy has an empty suffix and consumes no sequence number.
#[derive(Default)]
pub struct ImageTrace {
    id: u64,
    heic: bool,
    jpeg: Alternative,
    png: Alternative,
    pub(super) fallback: &'static str,
    format: &'static str,
    read_ms: u64,
    prepare_ms: Option<u64>,
    write_ms: Option<u64>,
    pending: Option<&'static str>,
}

impl ImageTrace {
    fn identify(&mut self) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if self.id == 0 {
            self.id = NEXT.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn observe(&mut self, listing: &Snapshot) {
        if !listing.declares_image() {
            return;
        }
        self.identify();
        self.pending = Some("read");
        for uti in listing.types() {
            match uti {
                HEIC_UTI => self.heic = true,
                JPEG_UTI => self.jpeg = Alternative::Offered,
                PNG_UTI => self.png = Alternative::Offered,
                _ => {}
            }
        }
    }

    pub(super) fn candidate(&mut self, uti: &str) -> &mut Alternative {
        match uti {
            JPEG_UTI => &mut self.jpeg,
            PNG_UTI => &mut self.png,
            _ => unreachable!("only internal HEIC alternatives"),
        }
    }

    pub(super) fn read(&mut self, elapsed: Duration, uti: Option<&str>) {
        self.pending = None;
        self.read_ms = elapsed.as_millis() as u64;
        if let Some(uti) = uti {
            self.identify();
            self.format = IMAGE_FORMATS
                .iter()
                .find(|(known, _)| *known == uti)
                .map_or("other", |(_, mime)| *mime);
        }
    }

    pub(super) fn read_group(&mut self, elapsed: Duration) {
        self.read(elapsed, None);
        self.identify();
        self.format = "image/group";
    }

    pub(super) fn is_image(&self) -> bool {
        self.id != 0
    }

    /// A newer copy or a session change can drop the queued closure without a callback.
    pub fn queued(&mut self) {
        self.pending = Some("prepare");
    }

    pub fn prepared(&mut self, elapsed: Duration) {
        self.prepare_ms = Some(elapsed.as_millis() as u64);
        self.pending = None;
    }

    pub fn published(&mut self, elapsed: Duration) {
        self.write_ms = Some(elapsed.as_millis() as u64);
    }
}

impl fmt::Display for ImageTrace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.id == 0 {
            return Ok(());
        }
        write!(
            f,
            " image_id={} heic={} jpeg={:?} png={:?} fallback={} format={} read_ms={}",
            self.id,
            self.heic,
            self.jpeg,
            self.png,
            if self.fallback.is_empty() {
                "none"
            } else {
                self.fallback
            },
            if self.format.is_empty() {
                "-"
            } else {
                self.format
            },
            self.read_ms
        )?;
        if let Some(ms) = self.prepare_ms {
            write!(f, " prepare_ms={ms}")?;
            if let Some(write) = self.write_ms {
                write!(f, " stage=publish write_ms={write}")?;
            } else {
                f.write_str(" stage=prepare")?;
            }
        }
        Ok(())
    }
}

impl Drop for ImageTrace {
    fn drop(&mut self) {
        if let Some(stage) = self.pending {
            diagnostic::event(format_args!(
                "event=image_discarded stage={stage} reason=cancelled{self}"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_peer_type_is_never_formatted_and_text_has_no_fields() {
        let mut image = ImageTrace::default();
        assert_eq!(image.to_string(), "");
        image.read(Duration::from_millis(12), Some("private.filename\nsecret"));
        image.prepared(Duration::from_millis(8));
        assert!(
            image
                .to_string()
                .ends_with("format=other read_ms=12 prepare_ms=8 stage=prepare")
        );
        image.published(Duration::from_millis(2));
        assert!(image.to_string().ends_with("stage=publish write_ms=2"));
        assert!(!image.to_string().contains("private"));
    }
}
