//! Offline HEIC fallback. Work in displayed coordinates for both the fitted
//! image and its zoomed region, including container rotation and mirroring.
use heifer::{Image, Options, PreviewOptions, Region};

/// Maximum encoded image size in bytes.
pub const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum original pixel count, including for scaled decoding.
pub const MAX_IMAGE_PIXELS: u64 = 50_000_000;

pub(crate) fn is_heic(encoded: &[u8]) -> bool {
    let Some(header) = encoded.get(..8).filter(|header| &header[4..] == b"ftyp") else {
        return false;
    };
    let (offset, size) = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
        1 => {
            let Some(larger_size) = encoded.get(8..16) else {
                return false;
            };
            (16, u64::from_be_bytes(larger_size.try_into().unwrap()))
        }
        size => (8, u64::from(size)),
    };
    let Some(brand_bytes) = usize::try_from(size)
        .ok()
        .and_then(|end| encoded.get(offset..end))
    else {
        return false;
    };
    let (brands, remainder) = brand_bytes.as_chunks::<4>();
    let [major, _, compatible @ ..] = brands else {
        return false;
    };
    // A generic ISO BMFF or HEIF brand alone does not identify HEVC images.
    let hevc_brand = |brand: &[u8; 4]| {
        matches!(
            brand,
            b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"hevm" | b"hevs"
        )
    };
    remainder.is_empty() && (hevc_brand(major) || compatible.iter().any(hevc_brand))
}

#[derive(Clone, Copy)]
pub(crate) enum Request {
    Full,
    Fit(u32, u32),
    Crop([u32; 4], [u32; 2]),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Failure {
    Invalid,
    TooLarge,
}

// PQ and HLG without an ICC profile use three RGBA16 buffers internally
// even for RGBA8 output. Heifer derives its effective pixel cap from both
// limits. This is a decoder budget, not a process RSS estimate.
const OPTIONS: Options = Options::new()
    .with_max_pixels(MAX_IMAGE_PIXELS)
    .with_max_memory_bytes(MAX_IMAGE_PIXELS * 24)
    .with_max_threads(1);

pub(crate) const MAX_FULL_DECODE_PIXELS: u64 = 6_000_000;
const REGION_OPTIONS: Options = OPTIONS.with_max_pixels(MAX_FULL_DECODE_PIXELS);

fn check_size(width: u32, height: u32) -> Result<(), Failure> {
    if width == 0 || height == 0 {
        Err(Failure::Invalid)
    } else if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        Err(Failure::TooLarge)
    } else {
        Ok(())
    }
}

pub(crate) fn decode(bytes: &[u8], request: Request) -> Result<(Image<u8>, [u32; 2]), Failure> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(Failure::TooLarge);
    }
    if !is_heic(bytes) {
        return Err(Failure::Invalid);
    }
    let info = heifer::read_info(bytes).map_err(|_| Failure::Invalid)?;
    if !info.has_primary_image {
        return Err(Failure::Invalid);
    }
    let original = [info.width, info.height];
    check_size(info.width, info.height)?;
    // Heifer can decode a grid tile at a time only without an auxiliary
    // alpha plane. Single coded frames and alpha grids require a whole frame.
    let tiled = info.item_type.0 == *b"grid" && !info.has_alpha;
    let image = match request {
        // Convert wide, opaque photo grids in strips so the 16-bit
        // intermediate never has to coexist with an entire 48 MP RGBA8 copy.
        Request::Full
            if tiled
                && info.bit_depth > 8
                && u64::from(info.width) * u64::from(info.height) > MAX_FULL_DECODE_PIXELS =>
        {
            region(bytes, [0, 0, info.width, info.height], original, tiled)?
        }
        Request::Full => {
            heifer::decode_srgb_rgba8(bytes, &OPTIONS).map_err(|_| Failure::Invalid)?
        }
        Request::Fit(w, h) => {
            if w == 0 || h == 0 {
                return Err(Failure::Invalid);
            }
            let preview = PreviewOptions::new(w, h)
                .with_decode_options(if tiled { REGION_OPTIONS } else { OPTIONS })
                .with_max_canvas_pixels(MAX_IMAGE_PIXELS);
            heifer::decode_preview_rgba8(bytes, &preview).map_err(|_| Failure::Invalid)?
        }
        Request::Crop(rect @ [x, y, w, h], target @ [tw, th]) => {
            check_size(w, h)?;
            check_size(tw, th)?;
            if x.saturating_add(w) > info.width
                || y.saturating_add(h) > info.height
                || tw > w
                || th > h
            {
                return Err(Failure::Invalid);
            }
            if u64::from(tw) * u64::from(th) > MAX_FULL_DECODE_PIXELS {
                return Err(Failure::TooLarge);
            }
            region(bytes, rect, target, tiled)?
        }
    };
    check_size(image.width, image.height)?;
    let valid = match request {
        Request::Full => [image.width, image.height] == original,
        Request::Fit(w, h) => image.width <= w && image.height <= h,
        Request::Crop(_, target) => [image.width, image.height] == target,
    };
    if !valid {
        return Err(Failure::Invalid);
    }
    Ok((image, original))
}

/// For opaque grids, hold only the output and one strip. For other images,
/// decode once under the original pixel limit and sample directly from that
/// frame. In neither case allocate a second full-resolution crop for scaling.
fn region(
    bytes: &[u8],
    [x, y, w, h]: [u32; 4],
    [tw, th]: [u32; 2],
    tiled: bool,
) -> Result<Image<u8>, Failure> {
    let unscaled = [tw, th] == [w, h];
    let mut output = Image::new(tw, th, 8, false, Vec::new());
    let source_y = |row: u32| (u64::from(row) * u64::from(h) / u64::from(th)) as u32;
    let rows = if !tiled || u64::from(w) * u64::from(h) <= MAX_FULL_DECODE_PIXELS {
        th
    } else {
        // Split on output boundaries, with about 18 MiB of HDR scratch.
        ((1_500_000 / w) / h.div_ceil(th)).max(1)
    };
    for start in (0..th).step_by(rows as usize) {
        let end = (start + rows).min(th);
        let top = source_y(start);
        let height = source_y(end) - top;
        let (strip, left, first_row) = if tiled {
            let rect = Region::new(x, y + top, w, height);
            let strip = heifer::decode_region_srgb_rgba8(bytes, rect, &REGION_OPTIONS)
                .map_err(|_| Failure::Invalid)?;
            if strip.width != w || strip.height != height {
                return Err(Failure::Invalid);
            }
            if unscaled && rows == th {
                return Ok(strip);
            }
            (strip, 0, 0)
        } else {
            let frame = heifer::decode_srgb_rgba8(bytes, &OPTIONS).map_err(|_| Failure::Invalid)?;
            if x + w > frame.width || y + h > frame.height {
                return Err(Failure::Invalid);
            }
            (frame, x, y)
        };
        if start == 0 {
            output.data.reserve_exact((tw * th * 4) as usize);
        }
        output.has_alpha |= strip.has_alpha;
        let stride = strip.width as usize * 4;
        for row in start..end {
            let first = (first_row + source_y(row) - top) as usize * stride;
            if unscaled {
                let offset = first + left as usize * 4;
                output
                    .data
                    .extend_from_slice(&strip.data[offset..offset + w as usize * 4]);
            } else {
                let last = (first_row + source_y(row + 1) - top) as usize * stride;
                shrink_row(
                    &strip.data[first..last],
                    stride,
                    left,
                    w,
                    tw,
                    &mut output.data,
                );
            }
        }
    }
    Ok(output)
}

/// Average each source box in premultiplied alpha to avoid transparent halos.
fn shrink_row(
    pixels: &[u8],
    stride: usize,
    left: u32,
    width: u32,
    target: u32,
    output: &mut Vec<u8>,
) {
    let mut start = left as usize * 4;
    for col in 1..=target {
        let end = left as usize * 4
            + (u64::from(col) * u64::from(width) / u64::from(target)) as usize * 4;
        let mut rgb = [0_u64; 3];
        let mut alpha = 0_u64;
        let mut count = 0;
        for row in pixels.chunks_exact(stride) {
            for pixel in row[start..end].as_chunks::<4>().0 {
                let a = u64::from(pixel[3]);
                for i in 0..3 {
                    rgb[i] += u64::from(pixel[i]) * a;
                }
                alpha += a;
                count += 1;
            }
        }
        output.extend(rgb.map(|v| ((v + alpha / 2) / alpha.max(1)) as u8));
        output.push(((alpha + count / 2) / count) as u8);
        start = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &[u8] = include_bytes!("image/fixtures/two-colors.heic");

    #[test]
    fn primary_preview_and_zoom_agree_on_color_and_dimensions() {
        let (image, original) = decode(SAMPLE, Request::Full).unwrap();
        assert_eq!(original, [160, 96]);
        let pixels = image.into_bgra8();
        assert!(pixels[40 * 4 + 2] > 180 && pixels[40 * 4 + 1] < 80);
        assert!(pixels[120 * 4 + 1] > 160 && pixels[120 * 4 + 2] < 80);
        assert_eq!(pixels[3], 255);
        let (thumb, full) = decode(SAMPLE, Request::Fit(96, 96)).unwrap();
        assert_eq!(original, full);
        assert_eq!((thumb.width, thumb.height), (96, 58));
        let (region, _) = decode(SAMPLE, Request::Crop([112, 0, 16, 12], [16, 12])).unwrap();
        assert_eq!(&region.into_bgra8()[..16 * 4], &pixels[112 * 4..128 * 4]);
    }

    #[test]
    fn rotated_mirrored_primary_and_crop_use_display_coordinates() {
        // ImageIO orientation 5 transposes a blue/red left half and green right half.
        let bytes = include_bytes!("image/fixtures/transpose.heic");
        let (image, size) = decode(bytes, Request::Full).unwrap();
        assert_eq!(size, [64, 96]);
        let pixel = |x: usize, y: usize| &image.data[(y * 64 + x) * 4..][..4];
        assert!(pixel(8, 8)[2] > 180);
        assert!(pixel(55, 8)[0] > 180);
        assert!(pixel(8, 80)[1] > 180);
        let (region, _) = decode(bytes, Request::Crop([48, 0, 16, 16], [16, 16])).unwrap();
        assert!(region.data[(8 * 16 + 7) * 4] > 180);
        let (thumb, _) = decode(bytes, Request::Fit(48, 48)).unwrap();
        assert_eq!((thumb.width, thumb.height), (32, 48));
        assert!(thumb.data[(4 * 32 + 4) * 4 + 2] > 180);
    }

    #[test]
    fn ten_bit_srgb_and_alpha_reach_eight_bit_bgra() {
        // Synthetic 64x32 Main 10 bars, lower half at 50% opacity.
        let bytes = include_bytes!("image/fixtures/alpha10.heic");
        let info = heifer::read_info(bytes).unwrap();
        assert!(info.has_alpha && info.bit_depth == 10);
        let (image, _) = decode(bytes, Request::Full).unwrap();
        let pixels = image.into_bgra8();
        assert!(pixels[8 * 4 + 2] > 180 && pixels[8 * 4 + 3] > 250);
        let lower = (24 * 64 + 48) * 4;
        assert!(pixels[lower + 1] > 180 && pixels[lower + 3].abs_diff(128) < 5);
    }

    #[test]
    fn reject_invalid_brand_truncation_and_out_of_bounds_crop() {
        let mut broken = SAMPLE.to_owned();
        broken[8..28].fill(0);
        for bytes in [
            &broken[..],
            &SAMPLE[..320],
            include_bytes!("image/fixtures/two-colors.jpg"),
        ] {
            assert!(matches!(
                decode(bytes, Request::Full),
                Err(Failure::Invalid)
            ));
        }
        for rect in [[0, 0, 0, 1], [1, 0, 160, 96], [u32::MAX, 0, 1, 1]] {
            assert!(matches!(
                decode(SAMPLE, Request::Crop(rect, [1, 1])),
                Err(Failure::Invalid)
            ));
        }
        assert_eq!(check_size(10000, 5000), Ok(()));
        assert_eq!(check_size(10000, 5001), Err(Failure::TooLarge));
    }
    #[test]
    #[ignore = "decodes a full 48 MP Main 10 HLG grid, run in release mode"]
    fn large_hdr_grid_full_resolution() {
        // Synthetic BT.2020 red, 512x512 Main 10 tiles with HLG transfer.
        let bytes = include_bytes!("image/fixtures/hlg-grid-48mp.heic");
        let info = heifer::read_info(bytes).unwrap();
        assert_eq!(info.bit_depth, 10);
        let (frame, original) = decode(bytes, Request::Full).unwrap();
        assert_eq!(original, [8064, 6048]);
        assert_eq!(frame.data.len(), 8064 * 6048 * 4);
        assert!(
            frame
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[0] > pixel[1] && pixel[3] == 255)
        );
    }

    #[test]
    fn scaled_crop_preserves_orientation_edges_and_alpha() {
        let bytes = include_bytes!("image/fixtures/transpose.heic");
        let (crop, _) = decode(bytes, Request::Crop([8, 4, 48, 87], [11, 19])).unwrap();
        assert_eq!((crop.width, crop.height), (11, 19));
        assert!(crop.data[2] > 180);
        assert!(crop.data[10 * 4] > 180);
        assert!(crop.data[(18 * 11 + 5) * 4 + 1] > 180);
        let mut row = Vec::new();
        shrink_row(&[0, 0, 255, 0, 255, 0, 0, 255], 8, 0, 2, 1, &mut row);
        assert_eq!(row, [255, 0, 0, 128]);
        for target in [[0, 1], [2, 0], [49, 8], [30, 88]] {
            assert_eq!(
                decode(bytes, Request::Crop([8, 4, 48, 87], target)),
                Err(Failure::Invalid)
            );
        }
    }

    #[test]
    #[ignore = "scales a 31 MP region of a 48 MP HLG grid, run in release mode"]
    fn large_hdr_grid_scaled_crop() {
        let bytes = include_bytes!("image/fixtures/hlg-grid-48mp.heic");
        let rect = [806, 604, 6452, 4840];
        assert_eq!(
            decode(bytes, Request::Crop(rect, [3200, 2400])),
            Err(Failure::TooLarge)
        );
        let (frame, original) = decode(bytes, Request::Crop(rect, [1600, 1200])).unwrap();
        assert_eq!(original, [8064, 6048]);
        assert_eq!(frame.data.len(), 1600 * 1200 * 4);
        assert!(
            frame
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[0] > pixel[1] && pixel[3] == 255)
        );
    }

    #[test]
    #[ignore = "decodes 6 and 12 MP images without independent tiles, run in release mode"]
    fn large_alpha_and_single_frame_previews() {
        // Solid, synthetic 50% transparent blue and opaque gray photos.
        for (bytes, size, alpha) in [
            (
                include_bytes!("image/fixtures/alpha-grid.heic").as_slice(),
                [3072, 2048],
                128,
            ),
            (
                include_bytes!("image/fixtures/single-12mp.heic").as_slice(),
                [4032, 3024],
                255,
            ),
        ] {
            for request in [
                Request::Fit(96, 96),
                Request::Fit(1440, 1080),
                Request::Crop([512, 512, 1440, 960], [1440, 960]),
                Request::Crop([1, 1, 3000, 2000], [600, 400]),
            ] {
                let (image, original) = decode(bytes, request).unwrap();
                assert_eq!(original, size);
                assert!(image.data[3].abs_diff(alpha) <= 2);
                assert!(image.data.last().unwrap().abs_diff(alpha) <= 2);
                assert_eq!(image.data.len(), (image.width * image.height * 4) as usize);
            }
        }
    }
}
