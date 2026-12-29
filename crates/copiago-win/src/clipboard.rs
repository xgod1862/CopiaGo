//! Read and write the current Windows clipboard without exposing its contents to logs.

mod file_image;
mod memory;
pub use file_image::PreparedFiles;
pub use paste_file::{cleanup_after_exit, cleanup_paste_files};
mod paste_file;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::fmt;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HWND, SetLastError};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, EnumClipboardFormats,
    GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows_sys::Win32::System::Ole::{
    CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, DROPEFFECT_LINK,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetWindowThreadProcessId, HWND_MESSAGE,
};
use windows_sys::core::PCWSTR;
use windows_sys::w;

pub use windows_sys::Win32::UI::WindowsAndMessaging::WM_CLIPBOARDUPDATE;

use crate::image::{self, ImageError};
pub use crate::image::{MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS};
pub use crate::read_sequence::ReadSequence;

use self::memory::{LockedMemory, OwnedMemory};
use self::paste_file::PasteFile;

#[derive(Debug)]
pub enum ClipboardError {
    Win32(io::Error),
    ImageCodec(i32),
    InvalidText,
    InvalidFileList,
    InvalidImage,
    ImageTooLarge,
}

impl fmt::Display for ClipboardError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Win32(error) => write!(formatter, "Windows clipboard operation failed ({error})"),
            Self::ImageCodec(code) => {
                write!(formatter, "Clipboard image codec failed ({code:#010x})")
            }
            Self::InvalidText => formatter.write_str("Invalid Windows clipboard text"),
            Self::InvalidFileList => formatter.write_str("Invalid Windows clipboard file list"),
            Self::InvalidImage => formatter.write_str("Invalid or unsupported clipboard image"),
            Self::ImageTooLarge => formatter.write_str("Clipboard image exceeds the size limit"),
        }
    }
}

impl std::error::Error for ClipboardError {}

impl ClipboardError {
    /// Keep numeric OS errors but never format arbitrary io::Error messages in a report.
    pub fn diagnostic_fields(&self) -> String {
        match self {
            Self::Win32(e) => format!("error=win32 os_code={:?}", e.raw_os_error()),
            Self::ImageCodec(code) => format!(
                "error=codec code={code:#010x} missing_codec={}",
                self.is_missing_codec()
            ),
            Self::InvalidText => "error=invalid_text".into(),
            Self::InvalidFileList => "error=invalid_files".into(),
            Self::InvalidImage => "error=invalid_image".into(),
            Self::ImageTooLarge => "error=image_too_large".into(),
        }
    }

    /// Whether decoding failed because an optional Windows codec is absent, as with
    /// HEIC photos when the HEIF/HEVC Store extensions are not installed.
    pub fn is_missing_codec(&self) -> bool {
        matches!(self, Self::ImageCodec(code) if image::missing_codec(*code))
    }
}

impl From<io::Error> for ClipboardError {
    fn from(error: io::Error) -> Self {
        Self::Win32(error)
    }
}

impl From<windows::core::Error> for ClipboardError {
    fn from(error: windows::core::Error) -> Self {
        Self::ImageCodec(error.code().0)
    }
}

impl From<ImageError> for ClipboardError {
    fn from(error: ImageError) -> Self {
        match error {
            ImageError::InvalidImage => Self::InvalidImage,
            ImageError::ImageTooLarge => Self::ImageTooLarge,
            ImageError::Codec(code) => Self::ImageCodec(code),
        }
    }
}

type Result<T> = std::result::Result<T, ClipboardError>;

pub enum ClipboardRead {
    /// The whole selection carries an explicit copy effect. Unknown effects,
    /// cuts and mixed file types stay on the regular file-reference path.
    ImageFiles(Vec<PathBuf>),
    Files(Vec<PathBuf>),
    Empty,
    /// CopiaGo wrote this itself, usually a copy from the phone. Never send it back.
    Own,
    Text(String),
    Png(Vec<u8>),
}

pub struct ClipboardCopy {
    pub content: ClipboardRead,
    /// Another app marked this copy as not for clipboard history, cloud sync or
    /// monitors. Password managers do this for every secret they copy.
    pub marked: bool,
}

/// Clipboard access for a window on the calling thread.
///
/// The window receives WM_CLIPBOARDUPDATE through its normal message loop.
/// Drop the Clipboard before destroying that window. Changes made through
/// this object carry a private marker and read as [`ClipboardRead::Own`].
pub struct Clipboard {
    owner: HWND,
    formats: Formats,
    paste_file: RefCell<Option<PasteFile>>,
}

/// Registered format numbers only. No HWND or open clipboard crosses threads.
pub struct ClipboardReader {
    formats: Formats,
}

/// One CF_HDROP list backed by the entire set of normalized temporary PNGs.
/// Dropping an incomplete or superseded preparation removes every staged file.
pub struct PreparedImages(PasteFile);

impl PreparedImages {
    pub fn new(images: &[copiago_core::clip::ImageItem]) -> Result<Self> {
        if !copiago_core::clip::valid_images(images)
            || images.iter().any(|image| {
                image.uti != "public.png" || !image.bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            })
        {
            return Err(ClipboardError::InvalidImage);
        }
        Ok(Self(PasteFile::group(images)?))
    }
}

/// A completed conversion, ready to transfer to Windows on the owner thread.
pub struct PreparedImage {
    dib: OwnedMemory,
    png: OwnedMemory,
    file: Option<(PasteFile, OwnedMemory)>,
}

// SAFETY: These are exclusively owned, unlocked process-wide HGLOBALs. All
// GlobalLock guards and WIC/COM objects have been dropped before construction.
unsafe impl Send for PreparedImage {}

impl PreparedImage {
    /// Borrow the already normalized PNG on the preparation thread.
    pub fn with_png<T>(&mut self, read: impl FnOnce(&[u8]) -> T) -> io::Result<T> {
        self.png.with_bytes(|bytes| read(bytes))
    }

    /// Scale the prepared PNG without decoding the original HEIC again. Only
    /// the locally owned copy can use the larger clipboard encoding budget.
    pub fn thumbnail_png(&mut self, width: u32, height: u32) -> Result<Vec<u8>> {
        Ok(self.with_png(|png| image::prepared_png_thumbnail(png, width, height))??)
    }

    /// Prepare the bitmap and PNG without creating or cleaning Explorer paste files.
    pub fn in_memory(encoded: &[u8]) -> Result<Self> {
        let (dib, png) = prepare_image_write(encoded)?;
        Ok(Self {
            dib,
            png,
            file: None,
        })
    }

    pub fn new(encoded: &[u8]) -> Result<Self> {
        let mut image = Self::in_memory(encoded)?;
        // The encoded PNG already has the same orientation and alpha as the
        // bitmap. Do all disk work here, before opening the system clipboard.
        image.file = PasteFile::prepare(&mut image.png).ok();
        Ok(image)
    }
}

/// Explorer may also allow creating a shortcut. Only accept an explicit
/// COPY with no MOVE bit. An absent or unreadable effect never opts in.
fn is_copy_effect(bytes: &[u8]) -> bool {
    bytes.starts_with(&DROPEFFECT_COPY.to_le_bytes())
        || bytes.starts_with(&(DROPEFFECT_COPY | DROPEFFECT_LINK).to_le_bytes())
}

fn current_sequence() -> u32 {
    // SAFETY: This query takes no pointers and does not open the clipboard.
    unsafe { GetClipboardSequenceNumber() }
}

impl Clipboard {
    pub fn new(owner: HWND) -> Result<Self> {
        check_owner(owner)?;
        let formats = Formats::register()?;
        cleanup_paste_files();
        add_listener(owner)?;
        Ok(Self {
            owner,
            formats,
            paste_file: RefCell::default(),
        })
    }

    /// Drop the paste-only PNG on an external copy, even with history and
    /// outgoing sync disabled. Reading a synthesized format can change the
    /// sequence while the same clipboard owner still needs the file.
    pub fn clipboard_changed(&self) {
        // SAFETY: Only compare the owner HWND, never dereference it.
        if unsafe { windows_sys::Win32::System::DataExchange::GetClipboardOwner() } != self.owner {
            self.paste_file.take();
        }
    }

    /// Current clipboard sequence, or zero if the window station denies access.
    pub fn sequence_number(&self) -> u32 {
        current_sequence()
    }

    pub fn read(&self) -> Result<ClipboardCopy> {
        ClipboardReader {
            formats: self.formats,
        }
        .read_for(self.owner, None)
    }

    /// Restrict a synchronous listener read to the observed copy, including
    /// delayed text rendering, without sampling again after CloseClipboard.
    pub fn read_if_current(&self, sequence: &ReadSequence) -> Result<ClipboardCopy> {
        ClipboardReader {
            formats: self.formats,
        }
        .read_for(self.owner, Some(sequence))
    }

    pub fn image_reader(&self) -> Option<ClipboardReader> {
        // SAFETY: Format availability can be queried without opening the clipboard.
        let available = |format| unsafe { IsClipboardFormatAvailable(format) != 0 };
        (!available(self.formats.owner)
            && !available(CF_HDROP.into())
            && [self.formats.png, CF_DIBV5.into(), CF_DIB.into()]
                .into_iter()
                .any(available))
        .then_some(ClipboardReader {
            formats: self.formats,
        })
    }
}

/// Windows can let two OpenClipboard(NULL) calls share an open clipboard.
/// Give each background read a distinct handle so another monitor cannot
/// close it during GetClipboardData. The worker never calls EmptyClipboard.
struct MessageWindow(HWND);

impl MessageWindow {
    fn new() -> io::Result<Self> {
        // SAFETY: STATIC is a built-in class. HWND_MESSAGE creates a message-only
        // window on this thread. The optional arguments are null.
        let handle = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        // SAFETY: This non-Send guard owns the window on its creating thread.
        unsafe { DestroyWindow(self.0) };
    }
}

impl ClipboardReader {
    pub fn read(&self) -> Result<ClipboardCopy> {
        let window = MessageWindow::new()?;
        self.read_for(window.0, None)
    }

    /// Track delayed rendering while the clipboard is open, not while the
    /// image is being decoded. A different copy is left for its own listener.
    pub fn read_if_current(&self, sequence: &ReadSequence) -> Result<ClipboardCopy> {
        let window = MessageWindow::new()?;
        self.read_for(window.0, Some(sequence))
    }

    /// Shell file references take precedence over any text fallback. The registered PNG
    /// format takes precedence over bitmaps and text, falling back to lower-priority
    /// formats if a higher-priority payload is malformed or unreadable.
    fn read_for(&self, owner: HWND, sequence: Option<&ReadSequence>) -> Result<ClipboardCopy> {
        let mut min_tier = ReadTier::Png;
        let mut first_error: Option<ClipboardError> = None;

        loop {
            let mut marked = false;
            let mut candidate_error: Option<ClipboardError> = None;
            let mut read = |clipboard: &OpenClipboardGuard| {
                if clipboard.available(self.formats.owner) {
                    return Ok(Some(ReadData::Own));
                }
                marked = self.formats.marked(clipboard);
                if clipboard.available(CF_HDROP.into()) {
                    return if marked {
                        Ok(Some(ReadData::Empty))
                    } else {
                        let paths = clipboard.file_list()?;
                        let images = paths.len() >= 2
                            && paths.iter().all(|p| PreparedFiles::is_image_path(p))
                            && clipboard.available(self.formats.drop_effect)
                            && clipboard
                                .with_data(self.formats.drop_effect, |bytes| {
                                    Ok(is_copy_effect(bytes))
                                })
                                .unwrap_or(false);
                        Ok(Some(ReadData::Files(paths, images)))
                    };
                }
                self.read_candidate(clipboard, min_tier, &mut candidate_error)
            };
            let data = OpenClipboardGuard::run(owner, |clipboard| match sequence {
                Some(sequence) => sequence
                    .track(current_sequence, || read(clipboard))
                    .unwrap_or(Ok(Some(ReadData::Empty))),
                None => read(clipboard),
            })?;

            let Some(data) = data else {
                return match first_error.or(candidate_error) {
                    Some(error) => Err(error),
                    None => Ok(ClipboardCopy {
                        content: ClipboardRead::Empty,
                        marked,
                    }),
                };
            };
            if first_error.is_none() {
                first_error = candidate_error;
            }

            // Decode or encode after closing the clipboard.
            match data {
                ReadData::Files(paths, images) => {
                    return Ok(ClipboardCopy {
                        content: if images {
                            ClipboardRead::ImageFiles(paths)
                        } else {
                            ClipboardRead::Files(paths)
                        },
                        marked,
                    });
                }
                ReadData::Own => {
                    return Ok(ClipboardCopy {
                        content: ClipboardRead::Own,
                        marked: false,
                    });
                }
                ReadData::Empty => {
                    return Ok(ClipboardCopy {
                        content: ClipboardRead::Empty,
                        marked,
                    });
                }
                ReadData::Text(text) => {
                    return Ok(ClipboardCopy {
                        content: ClipboardRead::Text(text),
                        marked,
                    });
                }
                ReadData::Png(png) => match image::validate_png(&png) {
                    Ok(()) => {
                        return Ok(ClipboardCopy {
                            content: ClipboardRead::Png(png),
                            marked,
                        });
                    }
                    Err(ImageError::ImageTooLarge) => return Err(ImageError::ImageTooLarge.into()),
                    Err(error) => {
                        first_error.get_or_insert_with(|| error.into());
                        min_tier = ReadTier::Bitmap;
                    }
                },
                ReadData::Bitmap(bmp) => match image::bmp_to_png(&bmp) {
                    Ok(png) => {
                        return Ok(ClipboardCopy {
                            content: ClipboardRead::Png(png),
                            marked,
                        });
                    }
                    Err(ImageError::ImageTooLarge) => return Err(ImageError::ImageTooLarge.into()),
                    Err(error) => {
                        first_error.get_or_insert_with(|| error.into());
                        min_tier = ReadTier::Text;
                    }
                },
            }
        }
    }

    fn read_candidate(
        &self,
        clipboard: &OpenClipboardGuard,
        min_tier: ReadTier,
        first_error: &mut Option<ClipboardError>,
    ) -> Result<Option<ReadData>> {
        if min_tier <= ReadTier::Png && clipboard.available(self.formats.png) {
            match clipboard.with_data(self.formats.png, |data| {
                Ok(ReadData::Png(image::png_payload(data)?.to_vec()))
            }) {
                Ok(data) => return Ok(Some(data)),
                Err(error @ ClipboardError::ImageTooLarge) => return Err(error),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        if min_tier <= ReadTier::Bitmap {
            match clipboard.bitmap_format() {
                Ok(Some(format)) => {
                    match clipboard.with_data(format, |data| {
                        Ok(ReadData::Bitmap(image::dib_as_bmp(data)?))
                    }) {
                        Ok(data) => return Ok(Some(data)),
                        Err(error @ ClipboardError::ImageTooLarge) => return Err(error),
                        Err(error) => {
                            first_error.get_or_insert(error);
                        }
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    first_error.get_or_insert_with(|| error.into());
                }
            }
        }
        if min_tier <= ReadTier::Text && clipboard.available(CF_UNICODETEXT.into()) {
            match clipboard.with_data(CF_UNICODETEXT.into(), read_text) {
                Ok(data) => return Ok(Some(data)),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        Ok(None)
    }
}

impl Clipboard {
    pub fn write_text(&self, text: &str) -> Result<()> {
        self.write_text_if_current(text, 0)
    }

    /// Check the sequence under the clipboard lock, after loading and encoding
    /// the text. Zero preserves the unconditional write used by `write_text`.
    pub fn write_text_if_current(&self, text: &str, sequence: u32) -> Result<()> {
        let data = encode_text(text)?;
        require_published(self.write_if_current(
            [(CF_UNICODETEXT.into(), OwnedMemory::from_bytes(&data)?)],
            sequence,
            None,
            None,
        )?)
    }

    /// Publish DIBV5 and PNG together, with a temporary file when available.
    pub fn write_image(&self, encoded: &[u8]) -> Result<()> {
        let sequence = self.sequence_number();
        require_published(self.publish_image(PreparedImage::new(encoded)?, sequence)?)
    }

    /// Returns false without emptying the clipboard if another copy won the race.
    pub fn publish_image(&self, image: PreparedImage, sequence: u32) -> Result<bool> {
        self.write_if_current(
            [(CF_DIBV5.into(), image.dib), (self.formats.png, image.png)],
            sequence,
            image.file,
            None,
        )
    }

    /// Publish only the complete file list. Exposing the first DIB here would
    /// let consumers silently paste a single photo instead of the selection.
    pub fn publish_images(&self, images: PreparedImages, sequence: u32) -> Result<bool> {
        let list = OwnedMemory::from_bytes(&encode_file_list(&images.0.paths())?)?;
        self.write_if_current([], sequence, Some((images.0, list)), None)
    }

    pub fn write_files(&self, paths: &[PathBuf]) -> Result<()> {
        let sequence = self.sequence_number();
        require_published(self.publish_files(PreparedFiles::new(paths.to_vec()), sequence)?)
    }

    /// Keep the original file available even when bitmap preparation failed.
    /// The read handle stays pinned through the sequence check and publication.
    pub fn publish_files(&self, files: PreparedFiles, sequence: u32) -> Result<bool> {
        let list = encode_file_list(&files.paths)?;
        let drop_formats = [
            (CF_HDROP.into(), OwnedMemory::from_bytes(&list)?),
            (
                self.formats.drop_effect,
                OwnedMemory::from_bytes(&DROPEFFECT_COPY.to_le_bytes())?,
            ),
        ];
        let (image, _pin) = files.image.unzip();
        self.write_if_current(drop_formats, sequence, None, image)
    }

    fn write_if_current(
        &self,
        contents: impl IntoIterator<Item = (u32, OwnedMemory)>,
        sequence: u32,
        file: Option<(PasteFile, OwnedMemory)>,
        optional_image: Option<PreparedImage>,
    ) -> Result<bool> {
        // Stage every allocation before replacing the current clipboard.
        let privacy = self.privacy()?;
        let effect = file
            .as_ref()
            .and_then(|_| OwnedMemory::from_bytes(&DROPEFFECT_COPY.to_le_bytes()).ok());
        let mut previous = None;
        OpenClipboardGuard::run(self.owner, |clipboard| {
            if sequence != 0 && sequence != self.sequence_number() {
                return Ok(false);
            }
            clipboard.empty()?;
            previous = self.paste_file.take();
            clipboard.set_required(privacy)?;
            // Prefer pixels to attachments. A file copy still succeeds if a
            // consumer or the OS cannot accept the extra bitmap formats.
            if let Some(image) = optional_image {
                let _ = clipboard.set(CF_DIBV5.into(), image.dib);
                let _ = clipboard.set(self.formats.png, image.png);
            }
            clipboard.set_required(contents)?;
            if let Some((file, list)) = file {
                if let Err(error) = clipboard.set(CF_HDROP.into(), list) {
                    // Single images still have two required in-memory formats.
                    return if file.multiple() {
                        Err(error.into())
                    } else {
                        Ok(true)
                    };
                }
                self.paste_file.replace(Some(file));
                if let Some(effect) = effect {
                    let _ = clipboard.set(self.formats.drop_effect, effect);
                }
            }
            Ok(true)
        })
    }

    fn privacy(&self) -> Result<[(u32, OwnedMemory); 4]> {
        Ok([
            (self.formats.owner, OwnedMemory::from_bytes(b"1")?),
            (self.formats.excluded, OwnedMemory::from_bytes(b"1")?),
            (self.formats.history, OwnedMemory::from_bytes(&[0; 4])?),
            (self.formats.cloud, OwnedMemory::from_bytes(&[0; 4])?),
        ])
    }

    /// CF_HDROP has no single-format removal API. While still owning this
    /// exact paste, retain the two in-memory formats before unlinking its PNG.
    fn detach_paste_file(&self, file: PasteFile) {
        let mut detached = false;
        let _ = OpenClipboardGuard::run(self.owner, |clipboard| {
            // SAFETY: This only compares HWNDs while holding the clipboard lock.
            if unsafe { windows_sys::Win32::System::DataExchange::GetClipboardOwner() }
                != self.owner
                || !clipboard.available(self.formats.owner)
                || !clipboard.available(CF_HDROP.into())
                || clipboard.file_list()? != file.paths()
            {
                detached = true;
                return Ok(());
            }
            if file.multiple() {
                // No single bitmap can stand for this group. Close just this
                // paste before unlinking the currently advertised PNGs.
                clipboard.empty()?;
                detached = true;
                return Ok(());
            }
            let duplicate = |format| {
                clipboard.with_data(format, |data| Ok((format, OwnedMemory::from_bytes(data)?)))
            };
            let privacy = self.privacy()?;
            let dib = duplicate(CF_DIBV5.into())?;
            let png = duplicate(self.formats.png)?;
            clipboard.empty()?;
            detached = true;
            clipboard.set_required(privacy)?;
            clipboard.set_required([dib, png])
        });
        // Opening or emptying the clipboard can fail. Never unlink the file
        // while Explorer can still obtain its path from this paste.
        if !detached {
            file.defer_cleanup();
        }
    }
}

fn require_published(published: bool) -> Result<()> {
    if published {
        Ok(())
    } else {
        Err(io::Error::from(io::ErrorKind::Interrupted).into())
    }
}

fn prepare_image_write(encoded: &[u8]) -> Result<(OwnedMemory, OwnedMemory)> {
    // WIC can report a missing decoder during frame creation, DIB reading
    // or PNG encoding. Handle both layers of errors before publishing.
    let native = image::with_clipboard_source(encoded, |factory, source, size, original_png| {
        let mut dib = OwnedMemory::new(size.dib_bytes())?;
        dib.with_bytes(|data| image::write_dib_v5(source, size, data))??;
        let png = match original_png {
            Some(png) => OwnedMemory::from_bytes(png)?,
            None => OwnedMemory::from_bytes(&image::encode_source_png(
                factory,
                source,
                size,
                image::PngTarget::Clipboard,
            )?)?,
        };
        Ok((dib, png))
    })
    .map_err(ClipboardError::from)
    .and_then(|result| result);
    finish_image_write(encoded, native)
}

fn finish_image_write(
    encoded: &[u8],
    native: Result<(OwnedMemory, OwnedMemory)>,
) -> Result<(OwnedMemory, OwnedMemory)> {
    match native {
        Err(error) if error.is_missing_codec() && crate::heic::is_heic(encoded) => {
            // Only the clipboard fallback proves that WIC could not decode
            // this input. Preview decodes and format availability are separate.
            let result = prepare_heic(encoded);
            copiago_core::diagnostic::detail(format_args!(
                "event=clipboard_heic decoder=builtin reason=missing_codec prepared={}",
                result.is_ok()
            ));
            result
        }
        other => other,
    }
}

fn prepare_heic(encoded: &[u8]) -> Result<(OwnedMemory, OwnedMemory)> {
    let frame = image::decode_heic(encoded)?;
    let png = image::encode_bgra_png(&frame, image::PngTarget::Clipboard)?;
    let mut dib = OwnedMemory::new(frame.dib_bytes())?;
    dib.with_bytes(|data| frame.write_dib(data))??;
    drop(frame);
    Ok((dib, OwnedMemory::from_bytes(&png)?))
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        if let Some(file) = self.paste_file.take() {
            self.detach_paste_file(file);
        }
        let _ = retry(|| {
            // SAFETY: The listener is removed on the thread on which it was registered.
            check_bool(unsafe { RemoveClipboardFormatListener(self.owner) })
        });
    }
}

#[derive(Clone, Copy)]
struct Formats {
    /// CopiaGo's own marker, so its writes are told apart from other apps' markers.
    owner: u32,
    excluded: u32,
    viewer_ignore: u32,
    history: u32,
    cloud: u32,
    png: u32,
    drop_effect: u32,
}

impl Formats {
    fn owner_format() -> io::Result<u32> {
        register_format(w!("CopiaGo Clipboard Owner"))
    }

    fn register() -> io::Result<Self> {
        Ok(Self {
            owner: Self::owner_format()?,
            excluded: register_format(w!("ExcludeClipboardContentFromMonitorProcessing"))?,
            viewer_ignore: register_format(w!("Clipboard Viewer Ignore"))?,
            history: register_format(w!("CanIncludeInClipboardHistory"))?,
            cloud: register_format(w!("CanUploadToCloudClipboard"))?,
            png: register_format(w!("PNG"))?,
            drop_effect: register_format(w!("Preferred DropEffect"))?,
        })
    }

    /// Whether another app, typically a password manager, asked clipboard monitors,
    /// history or cloud sync to leave this copy alone.
    fn marked(&self, clipboard: &OpenClipboardGuard) -> bool {
        if clipboard.available(self.excluded) || clipboard.available(self.viewer_ignore) {
            return true;
        }
        for flag in [self.history, self.cloud] {
            if clipboard.available(flag)
                // Treat unreadable privacy markers fail-safe as marked so reads still succeed
                // without risking recording or syncing a password manager entry.
                && clipboard
                    .with_data(flag, |data| Ok(data.starts_with(&[0; 4])))
                    .unwrap_or(true)
            {
                return true;
            }
        }
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ReadTier {
    Png = 0,
    Bitmap = 1,
    Text = 2,
}

enum ReadData {
    Files(Vec<PathBuf>, bool),
    Empty,
    Own,
    Text(String),
    Png(Vec<u8>),
    Bitmap(Vec<u8>),
}

fn encode_text(text: &str) -> Result<Vec<u8>> {
    if text.contains('\0') {
        return Err(ClipboardError::InvalidText);
    }
    Ok(text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect())
}

fn read_text(data: &[u8]) -> Result<ReadData> {
    let (units, _) = data.as_chunks::<2>();
    let end = units
        .iter()
        .position(|unit| *unit == [0, 0])
        .ok_or(ClipboardError::InvalidText)?;
    let words = units[..end].iter().copied().map(u16::from_le_bytes);
    let text: String = char::decode_utf16(words)
        .collect::<std::result::Result<_, _>>()
        .map_err(|_| ClipboardError::InvalidText)?;
    if text.trim().is_empty() {
        Ok(ReadData::Empty)
    } else {
        Ok(ReadData::Text(text))
    }
}

fn encode_file_list(paths: &[PathBuf]) -> Result<Vec<u8>> {
    if paths.is_empty() {
        return Err(ClipboardError::InvalidFileList);
    }
    // DROPFILES layout: pFiles, POINT, fNC, fWide. The list is UTF-16LE.
    const HEADER_BYTES: usize = 20;
    let mut data = vec![0; HEADER_BYTES];
    data[..4].copy_from_slice(&(HEADER_BYTES as u32).to_le_bytes());
    data[16..20].copy_from_slice(&1u32.to_le_bytes());
    for path in paths {
        if path.as_os_str().is_empty() {
            return Err(ClipboardError::InvalidFileList);
        }
        for unit in path.as_os_str().encode_wide() {
            if unit == 0 {
                return Err(ClipboardError::InvalidFileList);
            }
            data.extend_from_slice(&unit.to_le_bytes());
        }
        data.extend_from_slice(&[0; 2]);
    }
    data.extend_from_slice(&[0; 2]);
    Ok(data)
}

fn check_owner(owner: HWND) -> io::Result<()> {
    // SAFETY: User32 validates the handle and the optional process output is null.
    let thread = unsafe { GetWindowThreadProcessId(owner, null_mut()) };
    if thread == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: This query takes no arguments.
    if thread != unsafe { GetCurrentThreadId() } {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clipboard owner belongs to another thread",
        ));
    }
    Ok(())
}

fn add_listener(owner: HWND) -> io::Result<()> {
    retry(|| {
        // SAFETY: check_owner verified that owner belongs to the calling thread.
        check_bool(unsafe { AddClipboardFormatListener(owner) })
    })
}

fn register_format(name: PCWSTR) -> io::Result<u32> {
    retry(|| {
        // SAFETY: All callers pass a static NUL-terminated UTF-16 name.
        let format = unsafe { RegisterClipboardFormatW(name) };
        if format == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(format)
        }
    })
}

fn check_bool(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn retry<T>(mut call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    // Match the Python client's schedule when the clipboard is contended.
    for attempt in 1..8 {
        if let Ok(result) = call() {
            return Ok(result);
        }
        thread::sleep(Duration::from_millis(50 * attempt));
    }
    call()
}

struct OpenClipboardGuard {
    needs_close: bool,
}

impl OpenClipboardGuard {
    fn file_list(&self) -> Result<Vec<PathBuf>> {
        // SAFETY: The open clipboard owns the HDROP handle for this entire method.
        let handle = unsafe { GetClipboardData(CF_HDROP.into()) };
        if handle.is_null() {
            return Err(ClipboardError::InvalidFileList);
        }
        // SAFETY: The guard retains ownership of the clipboard while we enumerate.
        unsafe { Self::read_hdrop(handle) }
    }

    // SAFETY: The caller must keep the shell's drop list alive for every query.
    unsafe fn read_hdrop(handle: windows_sys::Win32::Foundation::HGLOBAL) -> Result<Vec<PathBuf>> {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        use windows_sys::Win32::UI::Shell::DragQueryFileW;
        // SAFETY: MAX queries the file count without writing to a buffer.
        let count = unsafe { DragQueryFileW(handle, u32::MAX, null_mut(), 0) };
        if !(1..=128).contains(&count) {
            return Err(ClipboardError::InvalidFileList);
        }
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            // SAFETY: A null buffer queries the required number of UTF-16 units.
            let len = unsafe { DragQueryFileW(handle, index, null_mut(), 0) };
            if !(1..32768).contains(&len) {
                return Err(ClipboardError::InvalidFileList);
            }
            let mut buf = vec![0u16; len as usize + 1];
            // SAFETY: buf includes one extra unit for the terminating NUL.
            if unsafe { DragQueryFileW(handle, index, buf.as_mut_ptr(), len + 1) } != len {
                return Err(ClipboardError::InvalidFileList);
            }
            paths.push(PathBuf::from(OsString::from_wide(&buf[..len as usize])));
        }
        Ok(paths)
    }

    fn run<T>(owner: HWND, operation: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        retry(|| {
            // SAFETY: A live listener or a message-only window on this thread.
            check_bool(unsafe { OpenClipboard(owner) })
        })?;
        let mut clipboard = Self { needs_close: true };
        let result = operation(&clipboard);
        // close_clipboard already retried across contention; do not retry again on drop.
        clipboard.needs_close = false;
        let close = close_clipboard();
        let value = result?;
        close?;
        Ok(value)
    }

    fn available(&self, format: u32) -> bool {
        // SAFETY: This query examines the open clipboard without acquiring a handle.
        unsafe { IsClipboardFormatAvailable(format) != 0 }
    }

    fn bitmap_format(&self) -> io::Result<Option<u32>> {
        // Windows enumerates originals before their synthesized representations.
        // Request the first DIB format directly, avoiding a needless conversion.
        let mut previous = 0;
        loop {
            let format = retry(|| {
                // SAFETY: The guard keeps the clipboard open. Clear the last error
                // to distinguish the end of the list from an enumeration failure.
                unsafe {
                    SetLastError(ERROR_SUCCESS);
                    let next = EnumClipboardFormats(previous);
                    if next == 0 && windows_sys::Win32::Foundation::GetLastError() != ERROR_SUCCESS
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(next)
                }
            })?;
            if format == 0 {
                return Ok(None);
            }
            if format == u32::from(CF_DIB) || format == u32::from(CF_DIBV5) {
                return Ok(Some(format));
            }
            previous = format;
        }
    }

    fn with_data<T>(&self, format: u32, operation: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
        let handle = retry(|| {
            // SAFETY: The guard keeps the clipboard open during the call.
            let handle = unsafe { GetClipboardData(format) };
            if handle.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(handle)
            }
        })?;
        // SAFETY: Clipboard formats requested here are HGLOBAL data; the guard
        // keeps the borrowed handle alive until after the lock has been released.
        let locked = unsafe { LockedMemory::new(handle) }?;
        operation(locked.bytes())
    }

    fn empty(&self) -> io::Result<()> {
        retry(|| {
            // SAFETY: The clipboard was successfully opened with the owning HWND.
            check_bool(unsafe { EmptyClipboard() })
        })
    }

    fn set_required(&self, formats: impl IntoIterator<Item = (u32, OwnedMemory)>) -> Result<()> {
        for (format, data) in formats {
            if let Err(error) = self.set(format, data) {
                let _ = self.empty();
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn set(&self, format: u32, data: OwnedMemory) -> io::Result<()> {
        retry(|| {
            // SAFETY: data is an initialized, unlocked GMEM_MOVEABLE allocation.
            let written = unsafe { SetClipboardData(format, data.handle()) };
            if written.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })?;
        data.transfer();
        Ok(())
    }
}

fn close_clipboard() -> io::Result<()> {
    retry(|| {
        // SAFETY: The guard opened the clipboard on this thread.
        check_bool(unsafe { CloseClipboard() })
    })
}

impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        if self.needs_close {
            let _ = close_clipboard();
        }
    }
}
