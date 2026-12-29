//! Bounded Windows Imaging Component (WIC) decoding and PNG/DIB conversion.

#[cfg(test)]
pub(crate) mod tests;

use std::fmt;
use std::ptr::{null, null_mut};

use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatGif,
    GUID_ContainerFormatHeif, GUID_ContainerFormatJpeg, GUID_ContainerFormatPng,
    GUID_ContainerFormatTiff, GUID_ContainerFormatWebp, GUID_WICPixelFormat32bppBGRA,
    IWICBitmapSource, IWICFormatConverter, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapEncoderNoCache, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Graphics::Imaging::{
    IWICBitmapFrameDecode, IWICBitmapFrameEncode, IWICBitmapSourceTransform,
    WICBitmapTransformFlipHorizontal, WICBitmapTransformFlipVertical, WICBitmapTransformOptions,
    WICBitmapTransformRotate90, WICBitmapTransformRotate180, WICBitmapTransformRotate270,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, PROPVARIANT, PropVariantClear, PropVariantToUInt16,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IStream, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::core::{GUID, Interface, w};

use crate::heic::{self, MAX_FULL_DECODE_PIXELS, Request, is_heic};
pub use crate::heic::{MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS};

#[derive(Debug)]
pub enum ImageError {
    /// Invalid dimensions, layout, or input format.
    InvalidImage,
    /// Encoded bytes or original pixel count exceed the image limits.
    ImageTooLarge,
    /// The HRESULT returned by COM or WIC, including optional codec failures.
    Codec(i32),
}

impl fmt::Display for ImageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidImage => formatter.write_str("Invalid or unsupported image"),
            Self::ImageTooLarge => formatter.write_str("Image exceeds the size limit"),
            Self::Codec(code) => write!(formatter, "WIC operation failed ({code:#010x})"),
        }
    }
}

impl std::error::Error for ImageError {}

impl From<windows::core::Error> for ImageError {
    fn from(error: windows::core::Error) -> Self {
        Self::Codec(error.code().0)
    }
}

type Result<T> = std::result::Result<T, ImageError>;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const BMP_HEADER_BYTES: usize = 14;
const DIB_V5_HEADER_BYTES: usize = 124;
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
const LCS_SRGB: u32 = 0x7352_4742;
const LCS_GM_IMAGES: u32 = 4;
const PROFILE_LINKED: u32 = 0x4c49_4e4b;
const PROFILE_EMBEDDED: u32 = 0x4d42_4544;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImageSize {
    width: u32,
    height: u32,
}

impl ImageSize {
    fn checked(width: u32, height: u32) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(ImageError::InvalidImage);
        }
        if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
            return Err(ImageError::ImageTooLarge);
        }
        Ok(Self { width, height })
    }

    fn stride(self) -> u32 {
        self.width * 4
    }

    fn pixel_bytes(self) -> usize {
        (self.stride() * self.height) as usize
    }

    pub(crate) fn dib_bytes(self) -> usize {
        DIB_V5_HEADER_BYTES + self.pixel_bytes()
    }

    /// Transpose between stored and displayed dimensions for EXIF quarter turns.
    fn oriented(self, orientation: u16) -> Self {
        if matches!(orientation, 5..=8) {
            Self {
                width: self.height,
                height: self.width,
            }
        } else {
            self
        }
    }

    fn fit_within(self, max_width: u32, max_height: u32) -> Self {
        if self.width <= max_width && self.height <= max_height {
            return self;
        }
        // Match the aspect-ratio rounding in Pillow's thumbnail operation.
        let aspect = f64::from(self.width) / f64::from(self.height);
        let width = f64::from(max_width);
        let height = f64::from(max_height);
        if width / height >= aspect {
            Self {
                width: round_aspect(height * aspect, |value| (aspect - value / height).abs()),
                height: max_height,
            }
        } else {
            Self {
                width: max_width,
                height: round_aspect(width / aspect, |value| (aspect - width / value).abs()),
            }
        }
    }
}

fn round_aspect(value: f64, difference: impl Fn(f64) -> f64) -> u32 {
    let lower = value.floor().max(1.0);
    let upper = value.ceil().max(1.0);
    if difference(lower) <= difference(upper) {
        lower as u32
    } else {
        upper as u32
    }
}

/// Tightly packed top-down BGRA pixels with straight alpha.
pub struct BgraImage {
    size: ImageSize,
    pixels: Vec<u8>,
}

impl BgraImage {
    /// Builds an image from exactly `width * height * 4` straight-alpha BGRA bytes.
    pub fn from_bgra(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self> {
        let size = ImageSize::checked(width, height)?;
        if pixels.len() != size.pixel_bytes() {
            return Err(ImageError::InvalidImage);
        }
        Ok(Self { size, pixels })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.size.width, self.size.height)
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

pub(crate) fn missing_codec(code: i32) -> bool {
    const MF_E_TOPO_CODEC_NOT_FOUND: i32 = 0xc00d5212_u32 as i32;
    [
        windows::Win32::Foundation::WINCODEC_ERR_COMPONENTNOTFOUND.0,
        windows::Win32::Foundation::WINCODEC_ERR_COMPONENTINITIALIZEFAILURE.0,
        MF_E_TOPO_CODEC_NOT_FOUND,
    ]
    .contains(&code)
}

fn builtin(bytes: &[u8], request: Request) -> Result<(BgraImage, [u32; 2])> {
    let (image, original) = heic::decode(bytes, request).map_err(|error| match error {
        heic::Failure::TooLarge => ImageError::ImageTooLarge,
        heic::Failure::Invalid => ImageError::InvalidImage,
    })?;
    Ok((
        BgraImage::from_bgra(image.width, image.height, image.into_bgra8())?,
        original,
    ))
}

pub(crate) fn decode_heic(bytes: &[u8]) -> Result<BgraImage> {
    builtin(bytes, Request::Full).map(|(image, _)| image)
}

/// Preserve WIC for supported inputs. A codec can fail as late as CopyPixels.
fn or_builtin<T>(
    bytes: &[u8],
    native: Result<T>,
    fallback: impl FnOnce() -> Result<T>,
) -> Result<T> {
    match native {
        Err(ImageError::Codec(code)) if missing_codec(code) && is_heic(bytes) => fallback(),
        other => other,
    }
}

/// Decode the first frame, with offline HEIC support when Windows lacks HEVC.
pub fn decode(encoded: &[u8]) -> Result<BgraImage> {
    let input = EncodedImage::new(encoded)?;
    let native = input.with_frame(|factory, source, size| read_bgra(factory, source, size, 1));
    or_builtin(encoded, native, || decode_heic(encoded))
}

/// Decodes the first frame to fit within a nonzero pixel box, preserving aspect
/// ratio and applying EXIF orientation. Smaller images keep their original size.
///
/// Only the target-sized BGRA buffer is materialized here. The WIC decoder's
/// scratch memory depends on the encoded input (including progressive JPEG scans).
pub fn decode_scaled(encoded: &[u8], max_width: u32, max_height: u32) -> Result<BgraImage> {
    decode_to(EncodedImage::new(encoded)?, max_width, max_height, true).map(|(image, _)| image)
}

/// Fit the original frame into the viewing area. Never substitute a potentially
/// cropped or stale EXIF thumbnail if the decoder cannot stay within budget.
pub fn decode_preview(encoded: &[u8], max_width: u32, max_height: u32) -> Result<BgraImage> {
    preview_frame(encoded, max_width, max_height).map(|(image, _)| image)
}

/// Return full display dimensions so 1:1 zoom is independent of thumbnail rounding.
pub fn preview_frame(
    encoded: &[u8],
    max_width: u32,
    max_height: u32,
) -> Result<(BgraImage, [u32; 2])> {
    decode_to(EncodedImage::new(encoded)?, max_width, max_height, false)
}

/// A locally encoded PNG may be larger than its original HEIC. Keep the
/// viewer's pixel and streaming limits when reading it back for history.
pub(crate) fn prepared_png_thumbnail(png: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let input = EncodedImage {
        bytes: png_payload_for(png, PngTarget::Clipboard)?,
        format: GUID_ContainerFormatPng,
    };
    let (thumbnail, _) = decode_to(input, width, height, false)?;
    encode_png(&thumbnail)
}

fn decode_to(
    input: EncodedImage<'_>,
    max_width: u32,
    max_height: u32,
    allow_thumbnail: bool,
) -> Result<(BgraImage, [u32; 2])> {
    if max_width == 0 || max_height == 0 {
        return Err(ImageError::InvalidImage);
    }
    let encoded = input.bytes;
    let request = if allow_thumbnail {
        Request::Thumbnail(max_width, max_height)
    } else {
        Request::Fit(max_width, max_height)
    };
    let native = input.with_frame(|factory, source, size| {
        let orientation = exif_orientation(source, &input.format).unwrap_or(1);
        let display = size.oriented(orientation);
        let original = [display.width, display.height];
        // Scale in stored coordinates before rotating so WIC can still use JPEG DCT scaling.
        let target = display
            .fit_within(max_width, max_height)
            .oriented(orientation);
        if target == size {
            return Ok((read_bgra(factory, source, size, orientation)?, original));
        }
        // WIC streams non-interlaced PNG rows into the scaler, which lets
        // the viewer handle long screenshots. Bound scanline storage too.
        // png_payload has already validated the IHDR (byte 28 is interlace).
        if !allow_thumbnail
            && input.format == GUID_ContainerFormatPng
            && input.bytes[28] == 0
            && size.width <= 32_768
        {
            return Ok((scale_to(factory, source, target, orientation)?, original));
        }
        // A decoder that cannot shrink while decoding (progressive JPEG, interlaced PNG, TIFF…)
        // materializes the whole image before the scaler sees a row: a 48 MP
        // progressive JPEG peaked at ~146 MB. Above the budget, use the preview
        // embedded in the file, or fail so the caller shows its generic icon.
        // WIC's JPEG decoder reports DCT downscaling for progressive files too,
        // but still decodes them at full size, so check the frame type itself.
        let native = if is_progressive_jpeg(encoded) {
            size.pixels()
        } else {
            native_decode_pixels(source, target).unwrap_or(size.pixels())
        };
        // A missing HEVC decoder may only fail on first pixel access.
        // Do not materialize a full native frame solely for history.
        if input.format == GUID_ContainerFormatHeif
            && (native > MAX_FULL_DECODE_PIXELS
                || (allow_thumbnail && native > heic::THUMBNAIL_PIXELS))
        {
            return builtin(encoded, request);
        }
        if native > MAX_FULL_DECODE_PIXELS {
            if !allow_thumbnail {
                return Err(ImageError::ImageTooLarge);
            }
            return Ok((
                embedded_thumbnail(factory, source, target, orientation)?,
                original,
            ));
        }
        Ok((scale_to(factory, source, target, orientation)?, original))
    });
    or_builtin(encoded, native, || builtin(encoded, request))
}

/// Read the visible rectangle in display coordinates. Cap the output even when a
/// zoomed long screenshot spans tens of thousands of source pixels.
pub fn preview_region(encoded: &[u8], [x, y, w, h]: [u32; 4], limit: u32) -> Result<BgraImage> {
    let input = EncodedImage::new(encoded)?;
    let crop = ImageSize::checked(w, h)?;
    if limit == 0 {
        return Err(ImageError::InvalidImage);
    }
    let target = crop.fit_within(limit.min(4096), limit.min(4096));
    if target.pixels() > MAX_FULL_DECODE_PIXELS {
        return Err(ImageError::ImageTooLarge);
    }
    let decode_region = || {
        builtin(
            encoded,
            Request::Crop([x, y, w, h], [target.width, target.height]),
        )
        .map(|(image, _)| image)
    };
    let native = input.with_frame(|factory, source, size| {
        let orientation = exif_orientation(source, &input.format).unwrap_or(1);
        let display = size.oriented(orientation);
        if x.saturating_add(w) > display.width || y.saturating_add(h) > display.height {
            return Err(ImageError::InvalidImage);
        }
        // As for the fitted preview, do not force WIC to materialize a
        // full 48 MP HEIC frame just to scale the visible part.
        if input.format == GUID_ContainerFormatHeif && size.pixels() > MAX_FULL_DECODE_PIXELS {
            return decode_region();
        }
        // Undo reflections in display space, then transpose back to stored coordinates.
        // Clip first so the rotator only has to process the visible, scaled pixels.
        let x = if matches!(orientation, 2 | 3 | 6 | 7) {
            display.width - x - w
        } else {
            x
        };
        let y = if matches!(orientation, 3 | 4 | 7 | 8) {
            display.height - y - h
        } else {
            y
        };
        let (x, y) = if matches!(orientation, 5..=8) {
            (y, x)
        } else {
            (x, y)
        };
        let crop = crop.oriented(orientation);
        let target = target.oriented(orientation);
        let rect = windows::Win32::Graphics::Imaging::WICRect {
            X: x as i32,
            Y: y as i32,
            Width: crop.width as i32,
            Height: crop.height as i32,
        };
        // SAFETY: This nonempty rectangle lies inside the validated frame.
        // Both COM objects stay in the same apartment for the whole read.
        let clipper = unsafe {
            let clipper = factory.CreateBitmapClipper()?;
            clipper.Initialize(source, &rect)?;
            clipper
        };
        if target == crop {
            read_bgra(factory, &clipper, target, orientation)
        } else {
            scale_to(factory, &clipper, target, orientation)
        }
    });
    or_builtin(encoded, native, decode_region)
}

/// Whether a JPEG's first frame header is progressive (SOF2, SOF6, SOF10, SOF14).
fn is_progressive_jpeg(data: &[u8]) -> bool {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return false;
    }
    let mut at = 2;
    while at + 4 <= data.len() {
        if data[at] != 0xFF {
            return false;
        }
        let marker = data[at + 1];
        match marker {
            0xFF => at += 1, // fill byte
            0xD0..=0xD7 | 0x01 => at += 2,
            0xC2 | 0xC6 | 0xCA | 0xCE => return true,
            0xC0 | 0xC1 | 0xC3 | 0xC5 | 0xC7 | 0xC9 | 0xCB | 0xCD | 0xCF | 0xDA | 0xD9 => {
                return false;
            }
            _ => at += 2 + usize::from(u16::from_be_bytes([data[at + 2], data[at + 3]])),
        }
    }
    false
}

impl ImageSize {
    fn pixels(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// Pixel count the decoder itself would produce for `target`, if it can
/// downscale natively (baseline JPEG scales by 1/2, 1/4 or 1/8 in the DCT).
fn native_decode_pixels(source: &IWICBitmapFrameDecode, target: ImageSize) -> Option<u64> {
    let transform: IWICBitmapSourceTransform = source.cast().ok()?;
    let (mut width, mut height) = (target.width, target.height);
    // SAFETY: Both out-pointers are valid u32 locations for the duration of the call.
    unsafe { transform.GetClosestSize(&mut width, &mut height).ok()? };
    Some(u64::from(width) * u64::from(height))
}

fn embedded_thumbnail(
    factory: &IWICImagingFactory,
    source: &IWICBitmapFrameDecode,
    bounds: ImageSize,
    orientation: u16,
) -> Result<BgraImage> {
    // SAFETY: The frame belongs to the active apartment; the thumbnail it
    // returns (for JPEG, the EXIF preview) is small and decoded on demand.
    let thumbnail = unsafe { source.GetThumbnail() }.map_err(|_| ImageError::ImageTooLarge)?;
    let (mut width, mut height) = (0, 0);
    // SAFETY: Both out-pointers are valid u32 locations for the duration of the call.
    unsafe { thumbnail.GetSize(&mut width, &mut height)? };
    let size = ImageSize::checked(width, height)?;
    if size.pixels() > MAX_FULL_DECODE_PIXELS {
        return Err(ImageError::ImageTooLarge);
    }
    let target = size.fit_within(bounds.width, bounds.height);
    if target == size {
        return read_bgra(factory, &thumbnail, size, orientation);
    }
    scale_to(factory, &thumbnail, target, orientation)
}

fn scale_to(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    target: ImageSize,
    orientation: u16,
) -> Result<BgraImage> {
    // SAFETY: The scaler and source are in the active COM apartment and
    // the dimensions are nonzero and bounded by the original pixel count.
    let scaler = unsafe {
        let scaler = factory.CreateBitmapScaler()?;
        // Putting the scaler immediately after the frame lets WIC use
        // the decoder's native downscaling, including the JPEG transform.
        scaler.Initialize(
            source,
            target.width,
            target.height,
            WICBitmapInterpolationModeFant,
        )?;
        scaler
    };
    read_bgra(factory, &scaler, target, orientation)
}

/// Encodes straight-alpha BGRA as PNG.
pub fn encode_png(image: &BgraImage) -> Result<Vec<u8>> {
    encode_bgra_png(image, PngTarget::Transfer)
}

/// The input and sync budgets apply to encoded data crossing device boundaries.
/// A checked 48 MP HEIC may expand beyond that in the Windows-only PNG format.
#[derive(Clone, Copy)]
pub(crate) enum PngTarget {
    Transfer,
    Clipboard,
}

impl PngTarget {
    fn limit(self, size: ImageSize) -> usize {
        match self {
            Self::Transfer => MAX_IMAGE_BYTES,
            // Allow a filter byte per row plus bounded DEFLATE and chunk overhead.
            Self::Clipboard => {
                MAX_IMAGE_BYTES.max(size.pixel_bytes() + size.height as usize + 4 * 1024 * 1024)
            }
        }
    }
}

pub(crate) fn encode_bgra_png(image: &BgraImage, target: PngTarget) -> Result<Vec<u8>> {
    with_factory(|factory| {
        encode_png_with(factory, image.size, target, |frame| {
            // SAFETY: The checked BGRA buffer covers every row at this stride.
            unsafe { frame.WritePixels(image.size.height, image.size.stride(), &image.pixels) }
        })
    })
}

/// Converts a PNG to a top-down, alpha-capable packed DIBV5.
pub fn png_to_dib_v5(png: &[u8]) -> Result<Vec<u8>> {
    check_encoded_size(png.len())?;
    with_frame(
        png_payload(png)?,
        &GUID_ContainerFormatPng,
        |factory, source, size| {
            let bgra = to_bgra(factory, source)?;
            let mut dib = vec![0; size.dib_bytes()];
            write_dib_v5(&bgra, size, &mut dib)?;
            Ok(dib)
        },
    )
}

/// Converts a packed DIB or DIBV5 to PNG.
pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>> {
    bmp_to_png(&dib_as_bmp(dib)?)
}

fn check_encoded_size(size: usize) -> Result<()> {
    if size > MAX_IMAGE_BYTES {
        return Err(ImageError::ImageTooLarge);
    }
    Ok(())
}

pub(crate) fn png_payload(data: &[u8]) -> Result<&[u8]> {
    png_payload_for(data, PngTarget::Transfer)
}

fn png_payload_for(data: &[u8], target: PngTarget) -> Result<&[u8]> {
    let Some(header) = data.get(..33) else {
        return Err(ImageError::InvalidImage);
    };
    if !header.starts_with(PNG_SIGNATURE) || &header[8..16] != b"\0\0\0\x0dIHDR" {
        return Err(ImageError::InvalidImage);
    }
    let width = u32::from_be_bytes(header[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(header[20..24].try_into().unwrap());
    let limit = target.limit(ImageSize::checked(width, height)?);

    // GlobalSize can include allocator padding. Follow chunk boundaries to IEND
    // to recover exactly the PNG bytes, within the encoded size limit.
    let mut offset = header.len();
    loop {
        let chunk = data
            .get(offset..)
            .filter(|chunk| chunk.len() >= 12)
            .ok_or(ImageError::InvalidImage)?;
        let length = u32::from_be_bytes(chunk[..4].try_into().unwrap()) as u64;
        let end = offset as u64 + length + 12;
        if end > limit as u64 {
            return Err(ImageError::ImageTooLarge);
        }
        offset = end as usize;
        if offset > data.len() {
            return Err(ImageError::InvalidImage);
        }
        if &chunk[4..8] == b"IEND" {
            if length != 0 {
                return Err(ImageError::InvalidImage);
            }
            return Ok(&data[..offset]);
        }
    }
}

/// Reuse a PNG from PC history or convert an older encoded image for SET,
/// applying any EXIF orientation transform so the phone sees the expected layout.
pub fn png_for_device(bytes: Vec<u8>) -> Result<Vec<u8>> {
    if bytes.starts_with(PNG_SIGNATURE) {
        let length = png_payload(&bytes)?.len();
        validate_png(&bytes[..length])?;
        let mut bytes = bytes;
        bytes.truncate(length);
        return Ok(bytes);
    }
    let native = with_clipboard_source(&bytes, |factory, source, size, _| {
        encode_source_png(factory, source, size, PngTarget::Transfer)
    })
    .and_then(|png| png);
    or_builtin(&bytes, native, || encode_png(&decode_heic(&bytes)?))
}

pub(crate) fn validate_png(png: &[u8]) -> Result<()> {
    with_frame(png, &GUID_ContainerFormatPng, |_, _, _| Ok(()))
}

pub(crate) fn bmp_to_png(bmp: &[u8]) -> Result<Vec<u8>> {
    with_frame(bmp, &GUID_ContainerFormatBmp, |factory, source, size| {
        let bgra = to_bgra(factory, source)?;
        encode_source_png(factory, &bgra, size, PngTarget::Transfer)
    })
}

pub(crate) fn with_clipboard_source<T>(
    encoded: &[u8],
    convert: impl FnOnce(&IWICImagingFactory, &IWICBitmapSource, ImageSize, Option<&[u8]>) -> T,
) -> Result<T> {
    let input = EncodedImage::new(encoded)?;
    let original_png = (input.format == GUID_ContainerFormatPng).then_some(input.bytes);
    input.with_frame(|factory, source, size| {
        let orientation = exif_orientation(source, &input.format).unwrap_or(1);
        let (bgra, rotated_size) = oriented_bgra(factory, source, size, orientation)?;
        Ok(convert(factory, &bgra, rotated_size, original_png))
    })
}

fn oriented_bgra(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    size: ImageSize,
    orientation: u16,
) -> Result<(IWICFormatConverter, ImageSize)> {
    let Some(transform) = exif_transform(orientation) else {
        return Ok((to_bgra(factory, source)?, size));
    };
    // SAFETY: The rotator and source are in the active apartment. The BGRA
    // converter retains the rotator until the caller finishes reading pixels.
    let rotated = unsafe {
        let rotated = factory.CreateBitmapFlipRotator()?;
        rotated.Initialize(source, transform)?;
        rotated
    };
    Ok((to_bgra(factory, &rotated)?, size.oriented(orientation)))
}

fn exif_orientation(source: &IWICBitmapFrameDecode, format: &GUID) -> Option<u16> {
    let query = if *format == GUID_ContainerFormatJpeg {
        w!("/app1/ifd/{ushort=274}")
    } else if *format == GUID_ContainerFormatTiff {
        w!("/ifd/{ushort=274}")
    } else {
        return None;
    };
    // SAFETY: The metadata interface is local to the active apartment. The
    // initialized PROPVARIANT is cleared after reading its numeric value.
    unsafe {
        let reader = source.GetMetadataQueryReader().ok()?;
        let mut value = PROPVARIANT::default();
        let orientation = reader
            .GetMetadataByName(query, &mut value)
            .and_then(|()| PropVariantToUInt16(&value));
        let _ = PropVariantClear(&mut value);
        orientation.ok()
    }
}

fn exif_transform(orientation: u16) -> Option<WICBitmapTransformOptions> {
    let transform = match orientation {
        2 => WICBitmapTransformFlipHorizontal,
        3 => WICBitmapTransformRotate180,
        4 => WICBitmapTransformFlipVertical,
        // WIC flips the source before rotating for combined transforms.
        5 => WICBitmapTransformOptions(
            WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0,
        ),
        6 => WICBitmapTransformRotate90,
        7 => WICBitmapTransformOptions(
            WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0,
        ),
        8 => WICBitmapTransformRotate270,
        _ => return None,
    };
    Some(transform)
}

fn detect_container(encoded: &[u8]) -> Result<GUID> {
    if encoded.starts_with(PNG_SIGNATURE) {
        Ok(GUID_ContainerFormatPng)
    } else if encoded.starts_with(b"\xff\xd8") {
        Ok(GUID_ContainerFormatJpeg)
    } else if encoded.starts_with(b"II*\0") || encoded.starts_with(b"MM\0*") {
        Ok(GUID_ContainerFormatTiff)
    } else if encoded.starts_with(b"GIF87a") || encoded.starts_with(b"GIF89a") {
        Ok(GUID_ContainerFormatGif)
    } else if encoded.starts_with(b"BM") {
        Ok(GUID_ContainerFormatBmp)
    } else if encoded.starts_with(b"RIFF") && encoded.get(8..12) == Some(b"WEBP") {
        Ok(GUID_ContainerFormatWebp)
    } else if is_heic(encoded) {
        Ok(GUID_ContainerFormatHeif)
    } else {
        Err(ImageError::InvalidImage)
    }
}

struct EncodedImage<'a> {
    bytes: &'a [u8],
    format: GUID,
}

impl<'a> EncodedImage<'a> {
    fn new(mut bytes: &'a [u8]) -> Result<Self> {
        check_encoded_size(bytes.len())?;
        let format = detect_container(bytes)?;
        if format == GUID_ContainerFormatPng {
            bytes = png_payload(bytes)?;
        } else if format == GUID_ContainerFormatBmp {
            let dib = bytes
                .get(BMP_HEADER_BYTES..)
                .ok_or(ImageError::InvalidImage)?;
            check_linked_profile(dib)?;
        }
        Ok(Self { bytes, format })
    }

    fn with_frame<T>(
        &self,
        convert: impl FnOnce(&IWICImagingFactory, &IWICBitmapFrameDecode, ImageSize) -> Result<T>,
    ) -> Result<T> {
        with_frame(self.bytes, &self.format, convert)
    }
}

struct ComApartment(bool);

impl ComApartment {
    fn initialize() -> windows::core::Result<Self> {
        // SAFETY: A null reserved pointer is required. Balance S_OK and
        // S_FALSE on this thread; an existing MTA can also use WIC.
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if result == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        result.ok()?;
        Ok(Self(true))
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: This instance owns a matching COM initialization on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn with_factory<T>(run: impl FnOnce(&IWICImagingFactory) -> Result<T>) -> Result<T> {
    let _apartment = ComApartment::initialize()?;
    // SAFETY: COM is initialized on this thread; the factory is used inside this apartment.
    let factory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
    run(&factory)
}

fn with_frame<T>(
    encoded: &[u8],
    format: &GUID,
    convert: impl FnOnce(&IWICImagingFactory, &IWICBitmapFrameDecode, ImageSize) -> Result<T>,
) -> Result<T> {
    // SAFETY: The stream borrows encoded bytes for reading. The decoder, frame
    // and converter are all used and dropped inside the active apartment.
    with_factory(|factory| unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(encoded)?;
        let decoder = factory.CreateDecoder(format, null())?;
        decoder.Initialize(&stream, WICDecodeMetadataCacheOnDemand)?;
        let source = decoder.GetFrame(0)?;
        let mut width = 0;
        let mut height = 0;
        source.GetSize(&mut width, &mut height)?;
        convert(factory, &source, ImageSize::checked(width, height)?)
    })
}

fn to_bgra(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
) -> windows::core::Result<IWICFormatConverter> {
    // SAFETY: Both objects belong to the active apartment. The converter
    // retains a reference to source for the duration of the conversion.
    unsafe {
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            source,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        Ok(converter)
    }
}

fn read_bgra(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    size: ImageSize,
    orientation: u16,
) -> Result<BgraImage> {
    let (bgra, size) = oriented_bgra(factory, source, size, orientation)?;
    let mut pixels = vec![0; size.pixel_bytes()];
    // SAFETY: The destination has enough space for every row at the checked stride.
    unsafe { bgra.CopyPixels(null(), size.stride(), &mut pixels)? };
    Ok(BgraImage { size, pixels })
}

pub(crate) fn encode_source_png(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    size: ImageSize,
    target: PngTarget,
) -> Result<Vec<u8>> {
    encode_png_with(factory, size, target, |frame| {
        // SAFETY: The BGRA source is live in the active apartment. Null writes the whole image.
        unsafe { frame.WriteSource(source, null()) }
    })
}

fn encode_png_with(
    factory: &IWICImagingFactory,
    size: ImageSize,
    target: PngTarget,
    write: impl FnOnce(&IWICBitmapFrameEncode) -> windows::core::Result<()>,
) -> Result<Vec<u8>> {
    // SAFETY: The stream is owned by COM, all interfaces are local to this
    // apartment and the output pointers are valid for each WIC call.
    unsafe {
        let stream = CreateStreamOnHGlobal(Default::default(), true)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, null_mut())?;
        let frame = frame.ok_or(ImageError::InvalidImage)?;
        frame.Initialize(None)?;
        frame.SetSize(size.width, size.height)?;
        let mut pixel_format = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut pixel_format)?;
        if pixel_format != GUID_WICPixelFormat32bppBGRA {
            return Err(ImageError::InvalidImage);
        }
        write(&frame)?;
        frame.Commit()?;
        encoder.Commit()?;

        read_encoded_stream(&stream, target.limit(size))
    }
}

fn read_encoded_stream(stream: &IStream, limit: usize) -> Result<Vec<u8>> {
    // SAFETY: The stream is live in the active apartment. Read is bounded by the allocated buffer.
    unsafe {
        let mut length = 0;
        stream.Seek(0, STREAM_SEEK_END, Some(&mut length))?;
        if length > limit as u64 {
            return Err(ImageError::ImageTooLarge);
        }
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut png = vec![0; length as usize];
        let mut read = 0;
        stream
            .Read(png.as_mut_ptr().cast(), length as u32, Some(&mut read))
            .ok()?;
        if u64::from(read) != length {
            return Err(ImageError::InvalidImage);
        }
        Ok(png)
    }
}

pub(crate) fn write_dib_v5(
    source: &IWICBitmapSource,
    size: ImageSize,
    data: &mut [u8],
) -> Result<()> {
    let pixels = dib_buffer(size, data)?;
    // SAFETY: The destination has enough space for every row at the checked BGRA stride.
    unsafe { source.CopyPixels(null(), size.stride(), pixels)? };
    Ok(())
}

impl BgraImage {
    pub(crate) fn dib_bytes(&self) -> usize {
        self.size.dib_bytes()
    }

    pub(crate) fn write_dib(&self, data: &mut [u8]) -> Result<()> {
        dib_buffer(self.size, data)?.copy_from_slice(&self.pixels);
        Ok(())
    }
}

fn dib_buffer(size: ImageSize, data: &mut [u8]) -> Result<&mut [u8]> {
    if data.len() != size.dib_bytes() {
        return Err(ImageError::InvalidImage);
    }
    let (header, pixels) = data.split_at_mut(DIB_V5_HEADER_BYTES);
    header.fill(0);
    header[..4].copy_from_slice(&(DIB_V5_HEADER_BYTES as u32).to_le_bytes());
    header[4..8].copy_from_slice(&size.width.to_le_bytes());
    header[8..12].copy_from_slice(&(-(size.height as i32)).to_le_bytes());
    header[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes
    header[14..16].copy_from_slice(&32u16.to_le_bytes()); // bits per pixel
    header[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
    header[20..24].copy_from_slice(&(size.pixel_bytes() as u32).to_le_bytes());
    header[40..44].copy_from_slice(&0x00ff_0000u32.to_le_bytes()); // red
    header[44..48].copy_from_slice(&0x0000_ff00u32.to_le_bytes()); // green
    header[48..52].copy_from_slice(&0x0000_00ffu32.to_le_bytes()); // blue
    header[52..56].copy_from_slice(&0xff00_0000u32.to_le_bytes()); // alpha
    header[56..60].copy_from_slice(&LCS_SRGB.to_le_bytes());
    header[108..112].copy_from_slice(&LCS_GM_IMAGES.to_le_bytes());

    Ok(pixels)
}

pub(crate) fn dib_as_bmp(dib: &[u8]) -> Result<Vec<u8>> {
    let (offset, end) = dib_layout(dib)?;
    let file_bytes = BMP_HEADER_BYTES + end;
    let mut bmp = Vec::with_capacity(file_bytes);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(file_bytes as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&((BMP_HEADER_BYTES + offset) as u32).to_le_bytes());
    bmp.extend_from_slice(&dib[..end]);
    Ok(bmp)
}

fn dib_layout(data: &[u8]) -> Result<(usize, usize)> {
    let header_bytes = le_u32(data, 0)? as usize;
    let header = data.get(..header_bytes).ok_or(ImageError::InvalidImage)?;
    let (size, depth, colors, entry_bytes, compression, masks) = match header_bytes {
        12 => {
            let width = u32::from(le_u16(header, 4)?);
            let height = u32::from(le_u16(header, 6)?);
            let depth = le_u16(header, 10)?;
            (ImageSize::checked(width, height)?, depth, 0, 3, BI_RGB, 0)
        }
        40 | 52 | 56 | 108 | DIB_V5_HEADER_BYTES => {
            let width = le_u32(header, 4)? as i32;
            let height = le_u32(header, 8)? as i32;
            let width = u32::try_from(width).map_err(|_| ImageError::InvalidImage)?;
            let compression = le_u32(header, 16)?;
            let masks = match (header_bytes, compression) {
                (40, BI_BITFIELDS) => 12,
                (40, BI_ALPHABITFIELDS) => 16,
                _ => 0,
            };
            (
                ImageSize::checked(width, height.unsigned_abs())?,
                le_u16(header, 14)?,
                le_u32(header, 32)?,
                4,
                compression,
                masks,
            )
        }
        _ => return Err(ImageError::InvalidImage),
    };

    if !matches!(depth, 0 | 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(ImageError::InvalidImage);
    }
    let colors = if colors == 0 && matches!(depth, 1 | 4 | 8) {
        1 << depth
    } else {
        colors
    };
    let offset = header_bytes as u64 + masks + u64::from(colors) * entry_bytes;
    let pixel_bytes = if matches!(compression, BI_RGB | BI_BITFIELDS | BI_ALPHABITFIELDS) {
        if depth == 0 {
            return Err(ImageError::InvalidImage);
        }
        let stride = (u64::from(size.width) * u64::from(depth)).div_ceil(32) * 4;
        stride * u64::from(size.height)
    } else {
        let encoded_bytes = le_u32(header, 20)?;
        if encoded_bytes == 0 {
            return Err(ImageError::InvalidImage);
        }
        check_encoded_size(encoded_bytes as usize)?;
        u64::from(encoded_bytes)
    };

    let mut end = offset + pixel_bytes;
    check_linked_profile(header)?;
    if header_bytes == DIB_V5_HEADER_BYTES && le_u32(header, 56)? == PROFILE_EMBEDDED {
        let profile_offset = u64::from(le_u32(header, 112)?);
        let profile_bytes = le_u32(header, 116)?;
        if profile_offset < end || profile_bytes == 0 {
            return Err(ImageError::InvalidImage);
        }
        check_encoded_size(profile_bytes as usize)?;
        end = profile_offset + u64::from(profile_bytes);
    }
    if end > MAX_IMAGE_PIXELS * 4 + MAX_IMAGE_BYTES as u64 {
        return Err(ImageError::ImageTooLarge);
    }
    if end > data.len() as u64 {
        return Err(ImageError::InvalidImage);
    }
    Ok((offset as usize, end as usize))
}

fn check_linked_profile(dib: &[u8]) -> Result<()> {
    // Only inline image data may be passed to the BMP codec. A linked
    // colour profile names a separate file and can refer to a network path.
    if le_u32(dib, 0)? as usize == DIB_V5_HEADER_BYTES && le_u32(dib, 56)? == PROFILE_LINKED {
        return Err(ImageError::InvalidImage);
    }
    Ok(())
}

fn le_u16(data: &[u8], offset: usize) -> Result<u16> {
    let bytes = data
        .get(offset..offset + 2)
        .ok_or(ImageError::InvalidImage)?;
    Ok(u16::from_le_bytes(bytes.try_into().unwrap()))
}

fn le_u32(data: &[u8], offset: usize) -> Result<u32> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or(ImageError::InvalidImage)?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}
