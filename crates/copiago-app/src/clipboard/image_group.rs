//! The desktop modes share one bounded, all-or-nothing conversion path.
use super::*;
use copiago_core::{
    clip::{ImageItem, MAX_IMAGE_BATCH_BYTES, MAX_IMAGES, valid_images},
    files::local::{LocalFile, PinnedPath},
};
use copiago_win::clipboard::PreparedFiles;
use std::{fs::File, io::Read, path::PathBuf};

pub(crate) fn read_local_image(
    pin: &PinnedPath,
    remaining: usize,
) -> Result<Vec<u8>, ClipboardError> {
    use std::os::windows::fs::OpenOptionsExt;
    if !PreparedFiles::is_image_path(pin.path()) {
        return Err(ClipboardError::InvalidImage);
    }
    // Exclude concurrent writes for this read. LocalFile already checked
    // local-drive syntax, reparse points and the file's recorded identity.
    let file = File::options()
        .read(true)
        .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
        .open(pin.path())?;
    let len = file.metadata()?.len();
    if len == 0 || len > remaining as u64 {
        return Err(ClipboardError::ImageTooLarge);
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(len).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != len {
        return Err(ClipboardError::InvalidImage);
    }
    Ok(bytes)
}

/// Pins stay live through thumbnail preparation and capture of history origins.
pub(crate) fn local_images(
    paths: &[PathBuf],
) -> Result<(Vec<ImageItem>, Vec<PinnedPath>), ClipboardError> {
    if !(2..=MAX_IMAGES).contains(&paths.len()) {
        return Err(ClipboardError::ImageTooLarge);
    }
    let mut remaining = MAX_IMAGE_BATCH_BYTES;
    let mut pins = Vec::with_capacity(paths.len());
    let mut images = Vec::with_capacity(paths.len());
    for path in paths {
        let local = LocalFile::capture(path).ok_or(ClipboardError::InvalidFileList)?;
        let pin = local.pin()?;
        let bytes = read_local_image(&pin, remaining)?;
        remaining -= bytes.len();
        images.push(ImageItem {
            bytes,
            uti: String::new(),
        });
        pins.push(pin);
    }
    Ok((images, pins))
}

pub(crate) fn normalized_images(items: &[ImageItem]) -> Result<Vec<ImageItem>, ClipboardError> {
    if !valid_images(items) {
        return Err(ClipboardError::ImageTooLarge);
    }
    let mut remaining = MAX_IMAGE_BATCH_BYTES;
    let mut result = Vec::with_capacity(items.len());
    for item in items {
        // Force a real decode, including PNGs. Never pass through a raw file
        // with a misleading extension or trailing non-picture data.
        let mut image = PreparedImage::in_memory(&item.bytes)?;
        let bytes = image.with_png(|png| {
            if png.len() > remaining {
                return Err(ClipboardError::ImageTooLarge);
            }
            remaining -= png.len();
            Ok(png.to_vec())
        })??;
        result.push(ImageItem {
            bytes,
            uti: "public.png".into(),
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversion_rejects_the_whole_group_if_one_image_is_invalid() {
        let jpeg = include_bytes!("../../../copiago-win/src/image/fixtures/two-colors.jpg");
        let item = ImageItem {
            bytes: jpeg.to_vec(),
            uti: "public.jpeg".into(),
        };
        let mut items = vec![item; 3];
        let result = normalized_images(&items).unwrap();
        assert_eq!(result.len(), 3);
        assert!(
            result.iter().all(
                |item| item.uti == "public.png" && item.bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            )
        );
        assert!(result[0].bytes == result[1].bytes && result[1].bytes == result[2].bytes);
        items[1].bytes.truncate(3);
        assert!(normalized_images(&items).is_err());
    }

    #[test]
    fn file_group_holds_distinct_references_and_rejects_mixed_or_missing_files() {
        let root =
            std::env::temp_dir().join(format!("copiago-image-selection-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let one = root.join("one.png");
        let two = root.join("two.JPG");
        let three = root.join("three.pdf");
        let paths = [one, two, three];
        for (index, path) in paths.iter().enumerate() {
            std::fs::write(path, [index as u8 + 1]).unwrap();
        }
        let (items, pins) = local_images(&paths[..2]).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].bytes, [1]);
        assert_eq!(items[1].bytes, [2]);
        assert!(std::fs::rename(&paths[0], root.join("moved.png")).is_err());
        assert!(local_images(&paths).is_err());
        drop(pins);
        std::fs::remove_file(&paths[0]).unwrap();
        assert!(local_images(&paths[..2]).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
