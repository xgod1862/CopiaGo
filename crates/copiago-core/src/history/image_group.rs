//! Keep one row per photo, in selection order. Never infer a group from time
//! or fingerprint: independent copies and repeated images must stay distinct.
use super::*;
use crate::clip::{ImageItem, valid_images};
use crate::files::local::PinnedPath;

struct ImageRow {
    payload: Vec<u8>,
    preview: Vec<u8>,
    origins: Vec<u8>,
    thumb: Vec<u8>,
}

/// Prepare DPAPI data off the UI thread. The caller can discard it on history
/// clear, pause or a superseding copy before committing any part of the batch.
pub struct ImageGroup {
    source: Source,
    rows: Vec<ImageRow>,
}

impl ImageGroup {
    /// Phone history stores the original encoded image. For Explorer copies,
    /// only the encrypted file reference, identity and thumbnail are retained.
    pub fn prepare(
        items: &[ImageItem],
        local: Option<&[PinnedPath]>,
        mut thumbnail: impl FnMut(&[u8]) -> io::Result<Vec<u8>>,
    ) -> io::Result<Self> {
        if !valid_images(items) || local.is_some_and(|paths| paths.len() != items.len()) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut rows = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let preview = Zeroizing::new(thumbnail(&item.bytes)?);
            let row = if let Some(paths) = local {
                let path = paths[i].path();
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or(ErrorKind::InvalidInput)?;
                let selection = [path.to_owned()];
                // Seal the exact source length together with the thumbnail.
                let mut thumb = Zeroizing::new((item.bytes.len() as u64).to_le_bytes().to_vec());
                thumb.extend_from_slice(&preview);
                ImageRow {
                    payload: protect_history(&Zeroizing::new(serde_json::to_vec(&selection)?))?,
                    preview: protect_history(name.as_bytes())?,
                    origins: local_files::origins(None, &selection)?,
                    thumb: protect_history(&thumb)?,
                }
            } else {
                if item.bytes.len() > MAX_ITEM_BYTES {
                    return Err(ErrorKind::FileTooLarge.into());
                }
                ImageRow {
                    payload: protect_history(&item.bytes)?,
                    preview: protect_history(&preview)?,
                    origins: Vec::new(),
                    thumb: Vec::new(),
                }
            };
            rows.push(row);
        }
        Ok(Self {
            source: if local.is_some() {
                Source::Pc
            } else {
                Source::Phone
            },
            rows,
        })
    }
}

impl History {
    /// Commit the batch atomically, including pruning. The UI enumerates the
    /// remaining IDs in ascending order after eviction or manual deletion.
    pub fn add_image_group(&self, group: ImageGroup) -> io::Result<bool> {
        let db = self.connect(true)?;
        let source = group.source;
        let (key, kind) = match source {
            Source::Pc => (0, "pc_files"),
            Source::Phone => (self.device_key, "image"),
        };
        let (created, observed_ns) = history_time(self.observed.unwrap_or_else(Instant::now));
        db.transaction(|db| {
            let id = {
                let mut query = db.prepare(c"SELECT random() | 1", &[])?;
                query.next()?.ok_or(ErrorKind::UnexpectedEof)?.integer(0)?
            };
            for row in group.rows {
                db.execute(
                    c"INSERT INTO items (created, kind, preview, payload, source, origins, device_key,
                        observed_ns, image_group, image_thumb)
                      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    &[
                        Param::Text(&created), Param::Text(kind), Param::Blob(&row.preview),
                        Param::Blob(&row.payload), Param::Text(source.as_str()), Param::Blob(&row.origins),
                        Param::Integer(key), Param::Integer(observed_ns), Param::Integer(id),
                        Param::Blob(&row.thumb),
                    ],
                )?;
            }
            prune(db, source)?;
            Ok(true)
        })
    }
}
