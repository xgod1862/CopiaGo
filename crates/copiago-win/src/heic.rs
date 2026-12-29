//! Offline HEIC fallback. Work in displayed coordinates for both the fitted
//! image and its zoomed region, including container rotation and mirroring.
mod hdr;

use hdr::Hdr;
use heifer::{HeifFile, Image, ImageInfo, Options, PreviewOptions, Region};
use heifer_hevc_dec::{nal::NalUnit, params::ParameterSets};
use heifer_isobmff::boxes::HevcConfig;
use std::collections::HashSet;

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
    /// History may use an embedded thumbnail or show a placeholder.
    Thumbnail(u32, u32),
    /// The viewer must always use the primary image.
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
// Keep history work separate from foreground paste/view requests. Bound
// both the decoded tile (or frame) and the 16-bit intermediate. This cap
// does not account for the application's own memory or codec scratch.
pub(crate) const THUMBNAIL_PIXELS: u64 = 1024 * 1024;
const THUMBNAIL_OPTIONS: Options = OPTIONS
    .with_max_pixels(THUMBNAIL_PIXELS)
    .with_max_memory_bytes(24 * THUMBNAIL_PIXELS);

#[derive(Clone, Copy)]
struct Grid {
    declared_tile_pixels: u64,
    tile_pixels: u64,
    hdr: Option<Hdr>,
}

impl Grid {
    fn options(self) -> Options {
        OPTIONS.with_max_pixels(MAX_FULL_DECODE_PIXELS.max(self.tile_pixels))
    }
}

/// A region can be smaller than one HEVC picture. Allow the decoder to
/// reconstruct that picture (including SPS padding) without raising the
/// output limit or relaxing the separate history budget.
fn grid_plan(file: &HeifFile<'_>, info: ImageInfo) -> Result<Option<Grid>, Failure> {
    let id = file.primary_id;
    if info.item_type.0 != *b"grid" {
        return Ok(None);
    }
    use heifer_isobmff::boxes::Property;
    let grid = file.grid(id).map_err(|_| Failure::Invalid)?;
    check_size(grid.output_width, grid.output_height)?;
    if info.has_alpha {
        return Ok(None);
    }
    let tiles = file.referenced_items(id, b"dimg");
    let &first = tiles.first().ok_or(Failure::Invalid)?;
    let Some((w, h)) = file.image_size(first).map_err(|_| Failure::Invalid)? else {
        return Ok(None);
    };
    check_size(w, h)?;
    // Heifer 1.9 falls back to a whole image if a crop follows a
    // transform or a tile needs independent processing. In these cases
    // the restricted per-tile budget would reject a valid large preview.
    let mut transformed = false;
    for prop in file.item_properties(id).map_err(|_| Failure::Invalid)? {
        match prop {
            Property::Mirror(_) | Property::Rotation(_) => transformed = true,
            Property::CleanAperture { .. } if transformed => return Ok(None),
            _ => {}
        }
    }
    if u64::from(w) * u64::from(grid.columns) < u64::from(grid.output_width)
        || u64::from(h) * u64::from(grid.rows) < u64::from(grid.output_height)
    {
        return Ok(None);
    }
    let declared_tile_pixels = u64::from(w) * u64::from(h);
    let mut pixels = declared_tile_pixels;
    let mut vui = None;
    // Repeated dimg references can share an item, and different items can
    // share the same hvcC property. Scan each item and parse each property
    // only once; hashing NAL contents per reference would defeat the bound.
    let mut items = HashSet::new();
    let mut configs = HashSet::new();
    for &tile in tiles {
        if !items.insert(tile) {
            continue;
        }
        if file.item(tile).map_err(|_| Failure::Invalid)?.item_type.0 != *b"hvc1"
            || !file.referencing_items(tile, b"auxl").is_empty()
            || !file.referenced_items(tile, b"pred").is_empty()
            || file
                .item_properties(tile)
                .map_err(|_| Failure::Invalid)?
                .any(|prop| {
                    matches!(
                        prop,
                        Property::CleanAperture { .. }
                            | Property::Rotation(_)
                            | Property::Mirror(_)
                    )
                })
        {
            return Ok(None);
        }
        let Some(config) = file.hevc_config(tile).map_err(|_| Failure::Invalid)? else {
            return Ok(None);
        };
        if configs.insert(std::ptr::from_ref(config)) {
            let color = inspect_sps(config, &mut pixels)?;
            if tile == first {
                vui = color;
            }
        }
    }
    let Ok(hdr) = Hdr::for_grid(file, first, vui) else {
        return Ok(None);
    };
    Ok(Some(Grid {
        declared_tile_pixels,
        tile_pixels: pixels,
        hdr,
    }))
}

/// HEVC reconstructs the coded picture before applying its conformance
/// window or the container's clean aperture. Keep the largest SPS size.
fn inspect_sps(config: &HevcConfig, pixels: &mut u64) -> Result<Option<(u16, u16)>, Failure> {
    let mut sets = ParameterSets::default();
    for unit in &config.nal_units {
        let nal = NalUnit::parse(unit).map_err(|_| Failure::Invalid)?;
        sets.add(&nal).map_err(|_| Failure::Invalid)?;
    }
    let mut vui = None;
    for sps in sets.sps.iter().flatten() {
        let (w, h) = (
            sps.pic_width_in_luma_samples,
            sps.pic_height_in_luma_samples,
        );
        check_size(w, h)?;
        *pixels = (*pixels).max(u64::from(w) * u64::from(h));
        if let Some(v) = &sps.vui
            && v.colour_primaries != 2
            && v.transfer_characteristics != 2
        {
            vui.get_or_insert((
                u16::from(v.colour_primaries),
                u16::from(v.transfer_characteristics),
            ));
        }
    }
    Ok(vui)
}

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
    let file = HeifFile::parse(bytes).map_err(|_| Failure::Invalid)?;
    let info = heifer::item_info(&file, file.primary_id).map_err(|_| Failure::Invalid)?;
    let original = [info.width, info.height];
    check_size(info.width, info.height)?;
    // Display dimensions alone can hide a much larger coded picture.
    let mut pixels = u64::from(info.width) * u64::from(info.height);
    if let Some((w, h)) = file
        .image_size(file.primary_id)
        .map_err(|_| Failure::Invalid)?
    {
        check_size(w, h)?;
        pixels = pixels.max(u64::from(w) * u64::from(h));
    }
    if let Some(config) = file
        .hevc_config(file.primary_id)
        .map_err(|_| Failure::Invalid)?
    {
        inspect_sps(config, &mut pixels)?;
    }
    let grid = grid_plan(&file, info)?;
    drop(file);
    let image = match request {
        // Convert wide, opaque photo grids in strips so the 16-bit
        // intermediate never has to coexist with an entire 48 MP RGBA8 copy.
        Request::Full
            if grid.is_some_and(|g| {
                g.hdr.is_some() || (info.bit_depth > 8 && pixels > MAX_FULL_DECODE_PIXELS)
            }) =>
        {
            region(bytes, [0, 0, info.width, info.height], original, grid)?
        }
        Request::Full => {
            heifer::decode_srgb_rgba8(bytes, &OPTIONS).map_err(|_| Failure::Invalid)?
        }
        Request::Thumbnail(w, h) | Request::Fit(w, h) => {
            if w == 0 || h == 0 {
                return Err(Failure::Invalid);
            }
            let thumbnail = matches!(request, Request::Thumbnail(..));
            let options = if thumbnail {
                THUMBNAIL_OPTIONS
            } else {
                grid.map_or(OPTIONS, Grid::options)
            };
            let [tw, th] = fit_size(original, w, h);
            if u64::from(tw) * u64::from(th) > MAX_FULL_DECODE_PIXELS {
                return Err(Failure::TooLarge);
            }
            // Heifer checks the grid's declared tile size up front, but only
            // reconstructs tiles intersecting the clean aperture.
            if thumbnail && grid.map_or(pixels, |g| g.declared_tile_pixels) > THUMBNAIL_PIXELS {
                embedded(bytes, w, h)?
            } else {
                let decoded = if info.has_alpha {
                    heifer::decode_srgb_rgba8(bytes, &options).map(|frame| fit_frame(frame, w, h))
                } else {
                    let hdr = grid.and_then(|g| g.hdr);
                    let preview = PreviewOptions::new(w, h)
                        .with_decode_options(options)
                        .with_to_srgb(hdr.is_none())
                        .with_max_canvas_pixels(MAX_IMAGE_PIXELS);
                    heifer::decode_preview_rgba8(bytes, &preview).map(|image| match hdr {
                        Some(hdr) => hdr.convert(image),
                        None => image,
                    })
                };
                match decoded {
                    Ok(image) => image,
                    // Heifer 1.9 caps each picture at min(hvcC SPS size, request
                    // budget). An inconsistent in-band SPS hits the same error;
                    // require evidence of an oversized tile or alpha plane.
                    Err(heifer::Error::Hevc(heifer_hevc_dec::Error::Unimplemented(
                        "picture larger than the configured size limit",
                    ))) if thumbnail && exceeds_thumbnail_budget(bytes)? => embedded(bytes, w, h)?,
                    Err(_) => return Err(Failure::Invalid),
                }
            }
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
            region(bytes, rect, target, grid)?
        }
    };
    check_size(image.width, image.height)?;
    let valid = match request {
        Request::Full => [image.width, image.height] == original,
        Request::Thumbnail(w, h) | Request::Fit(w, h) => image.width <= w && image.height <= h,
        Request::Crop(_, target) => [image.width, image.height] == target,
    };
    if !valid {
        return Err(Failure::Invalid);
    }
    Ok((image, original))
}

/// Only on a decoder size error: check both color and alpha pictures, including
/// tiles of transparent grids (which don't use the opaque preview fast path).
/// An oversized sibling must not mask a conflicting in-band SPS in another item.
fn exceeds_thumbnail_budget(bytes: &[u8]) -> Result<bool, Failure> {
    use heifer_isobmff::boxes::Property;
    let file = HeifFile::parse(bytes).map_err(|_| Failure::Invalid)?;
    let mut items = std::collections::BTreeSet::from([file.primary_id]);
    items.extend(file.referenced_items(file.primary_id, b"dimg"));
    for reference in &file.references {
        if reference.ref_type.0 != *b"auxl" || !reference.to.iter().any(|id| items.contains(id)) {
            continue;
        }
        let mut properties = file
            .item_properties(reference.from)
            .map_err(|_| Failure::Invalid)?;
        if properties.any(|prop| matches!(prop, Property::AuxiliaryType(urn) if matches!(
            urn.as_str(), "urn:mpeg:hevc:2015:auxid:1" | "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"
        ))) {
            items.insert(reference.from);
            items.extend(file.referenced_items(reference.from, b"dimg"));
        }
    }
    let mut remaining = MAX_IMAGE_BYTES as u64;
    let mut seen = HashSet::new();
    let mut configs = Vec::new();
    for id in items {
        let Some(config) = file.hevc_config(id).map_err(|_| Failure::Invalid)? else {
            continue;
        };
        if seen.insert(std::ptr::from_ref(config)) {
            if config
                .nal_units
                .iter()
                .any(|unit| contains_start_code(unit))
            {
                return Err(Failure::Invalid);
            }
            configs.push(config);
        }
        // Bound shared extents and repeated item references independently of
        // the decoder. Inspect NAL headers only, never reconstruct a picture.
        let size = file.stored_size(id).map_err(|_| Failure::Invalid)?;
        remaining = remaining.checked_sub(size).ok_or(Failure::TooLarge)?;
        let data = file.item_data(id).map_err(|_| Failure::Invalid)?;
        validate_picture_headers(&data, config)?;
    }
    // Validate every picture's framing before an oversized auxiliary SPS
    // can short-circuit the size check, regardless of item ID or file order.
    let mut pixels = 0;
    for config in configs {
        inspect_sps(config, &mut pixels)?;
    }
    Ok(pixels > THUMBNAIL_PIXELS)
}

// A length-delimited HEVC NAL must escape start codes in its payload.
// Otherwise conversion to Annex B exposes extra units to the decoder.
fn contains_start_code(unit: &[u8]) -> bool {
    unit.windows(3).any(|prefix| prefix == [0, 0, 1])
}

/// In hvc1 the configuration supplies the sequence parameter sets. A different
/// SPS before the first slice can defeat the configured size check even for a
/// tiny picture. Tolerate encoders repeating the same parameter set verbatim.
fn validate_picture_headers(mut data: &[u8], config: &HevcConfig) -> Result<(), Failure> {
    use heifer_hevc_dec::nal::{NalHeader, NalUnitType};
    let width = usize::from(config.nal_length_size);
    if !(1..=4).contains(&width) {
        return Err(Failure::Invalid);
    }
    while !data.is_empty() {
        let (prefix, rest) = data.split_at_checked(width).ok_or(Failure::Invalid)?;
        let len = prefix
            .iter()
            .fold(0usize, |n, &byte| (n << 8) | usize::from(byte));
        let (nal, rest) = rest.split_at_checked(len).ok_or(Failure::Invalid)?;
        data = rest;
        if nal.is_empty() {
            continue;
        }
        if contains_start_code(nal) {
            return Err(Failure::Invalid);
        }
        let kind = NalHeader::parse(nal)
            .map_err(|_| Failure::Invalid)?
            .unit_type;
        if kind.is_slice() {
            break;
        }
        if kind == NalUnitType::Sps && !config.nal_units.iter().any(|set| set == nal) {
            return Err(Failure::Invalid);
        }
    }
    Ok(())
}

/// No bounded decode is possible without an embedded thumbnail. TooLarge
/// keeps the history payload usable with the generic image icon.
fn embedded(bytes: &[u8], w: u32, h: u32) -> Result<Image<u8>, Failure> {
    let frame = heifer::decode_thumbnail_srgb_rgba8(bytes, &THUMBNAIL_OPTIONS)
        .ok()
        .flatten()
        .ok_or(Failure::TooLarge)?;
    Ok(fit_frame(frame, w, h))
}

fn fit_size([w, h]: [u32; 2], max_width: u32, max_height: u32) -> [u32; 2] {
    let scale =
        (f64::from(max_width.min(w)) / f64::from(w)).min(f64::from(max_height) / f64::from(h));
    [w, h].map(|n| (f64::from(n) * scale).round().max(1.) as u32)
}

/// Scale straight RGBA only after weighting colours by their opacity.
fn fit_frame(frame: Image<u8>, max_width: u32, max_height: u32) -> Image<u8> {
    let (w, h) = (frame.width, frame.height);
    let [tw, th] = fit_size([w, h], max_width, max_height);
    if [w, h] == [tw, th] {
        return frame;
    }
    let mut data = Vec::with_capacity((tw * th * 4) as usize);
    let stride = w as usize * 4;
    let mut start = 0;
    for row in 1..=th {
        let end = (u64::from(row) * u64::from(h) / u64::from(th)) as usize * stride;
        shrink_row(&frame.data[start..end], stride, 0, w, tw, &mut data);
        start = end;
    }
    Image::new(tw, th, 8, frame.has_alpha, data)
}

/// For opaque grids, hold only the output and one strip. For other images,
/// decode once under the original pixel limit and sample directly from that
/// frame. In neither case allocate a second full-resolution crop for scaling.
fn region(
    bytes: &[u8],
    [x, y, w, h]: [u32; 4],
    [tw, th]: [u32; 2],
    grid: Option<Grid>,
) -> Result<Image<u8>, Failure> {
    let unscaled = [tw, th] == [w, h];
    let mut output = Image::new(tw, th, 8, false, Vec::new());
    let source_y = |row: u32| (u64::from(row) * u64::from(h) / u64::from(th)) as u32;
    let rows = if grid.is_none() || u64::from(w) * u64::from(h) <= MAX_FULL_DECODE_PIXELS {
        th
    } else {
        // Split on output boundaries, with about 18 MiB of HDR scratch.
        ((1_500_000 / w) / h.div_ceil(th)).max(1)
    };
    for start in (0..th).step_by(rows as usize) {
        let end = (start + rows).min(th);
        let top = source_y(start);
        let height = source_y(end) - top;
        let (strip, left, first_row) = if let Some(grid) = grid {
            let rect = Region::new(x, y + top, w, height);
            let strip = match grid.hdr {
                Some(hdr) => heifer::decode_region_with_options(bytes, rect, &grid.options())
                    .map(|strip| hdr.convert(strip)),
                None => heifer::decode_region_srgb_rgba8(bytes, rect, &grid.options()),
            }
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
    use heifer_isobmff::{
        boxes::ColorInfo,
        writer::{HeifWriter, ImageSpec},
    };

    const SAMPLE: &[u8] = include_bytes!("image/fixtures/two-colors.heic");

    // 10-bit x265, two flat bands (limited-range Y = 940 and 715), HLG in the SPS.
    fn gray_tile(writer: &mut HeifWriter, alpha: bool) -> u32 {
        let stream = include_bytes!("image/fixtures/hlg-gray.hevc");
        let mut units: Vec<_> = heifer_hevc_dec::split_annex_b(stream)
            .map(<[u8]>::to_vec)
            .collect();
        let slices = units.split_off(3);
        let config = HevcConfig::new(4, 30, 1, 10, units);
        let mut spec = ImageSpec::new(64, 64, config, &slices);
        spec.hidden = !alpha;
        let id = writer.add_image(&spec);
        if alpha {
            writer.add_alpha(id, &spec);
        }
        id
    }

    #[test]
    fn hdr_zoom_keeps_the_same_gray_when_the_highlight_leaves_the_view() {
        for transfer in [18, 16] {
            let mut writer = HeifWriter::new();
            let tile = gray_tile(&mut writer, false);
            // HLG via the tile's VUI, PQ via the primary item's nclx.
            let color = (transfer == 16).then_some(ColorInfo::Nclx {
                primaries: 9,
                transfer,
                matrix: 9,
                full_range: false,
            });
            writer.add_grid(1, 1, 64, 64, &[tile], color.as_ref(), None);
            let bytes = writer.finish();
            let (full, _) = decode(&bytes, Request::Full).unwrap();
            let (fit, _) = decode(&bytes, Request::Fit(32, 32)).unwrap();
            let (dim, _) = decode(&bytes, Request::Crop([0, 32, 64, 32], [64, 32])).unwrap();
            let gray = full.data[48 * 64 * 4];
            // A white band reaches the nominal peak, so Heifer's whole-frame
            // conversion serves as a reference for both transfer curves.
            let reference = heifer::decode_srgb_rgba8(&bytes, &OPTIONS).unwrap();
            assert!(gray < 255 && reference.data[48 * 64 * 4].abs_diff(gray) <= 1);
            assert!(fit.data[24 * 32 * 4].abs_diff(gray) <= 1);
            assert_eq!(dim.data[16 * 64 * 4], gray);
        }
    }

    #[test]
    fn explicit_hdr_peak_is_preserved_instead_of_using_the_nominal_peak() {
        let mut writer = HeifWriter::new();
        let tile = gray_tile(&mut writer, false);
        let grid = writer.add_grid(1, 1, 64, 64, &[tile], None, None);
        writer.add_content_light_level(grid, &heifer::ContentLightLevel::new(300, 100));
        let bytes = writer.finish();
        let reference = heifer::decode_srgb_rgba8(&bytes, &OPTIONS).unwrap();
        let (dim, _) = decode(&bytes, Request::Crop([0, 32, 64, 32], [64, 32])).unwrap();
        assert_eq!(dim.data[16 * 64 * 4], reference.data[48 * 64 * 4]);
    }

    #[test]
    fn alpha_fit_matches_premultiplied_crop() {
        let mut writer = HeifWriter::new();
        gray_tile(&mut writer, true);
        let bytes = writer.finish();
        let (fit, _) = decode(&bytes, Request::Fit(1, 1)).unwrap();
        let (crop, _) = decode(&bytes, Request::Crop([0, 0, 64, 64], [1, 1])).unwrap();
        assert!(crop.has_alpha && crop.data[3] < 255);
        assert_eq!(fit, crop);
        assert_eq!(decode(&bytes, Request::Thumbnail(1, 1)).unwrap().0, crop);
    }

    fn large_tile(writer: &mut HeifWriter) -> u32 {
        large_picture(writer, None)
    }

    fn large_picture(writer: &mut HeifWriter, crop: Option<(u32, u32)>) -> u32 {
        let bytes = include_bytes!("image/fixtures/single-12mp.heic");
        let file = heifer::HeifFile::parse(bytes).unwrap();
        let id = file.primary_id;
        let config = file.hevc_config(id).unwrap().unwrap().clone();
        let data = file.item_data(id).unwrap();
        assert_eq!(config.nal_length_size, 4);
        let slices = [data[4..].to_vec()];
        assert_eq!(data[..4], (slices[0].len() as u32).to_be_bytes());
        let mut spec = ImageSpec::new(4032, 3024, config, &slices);
        spec.crop = crop;
        writer.add_image(&spec)
    }

    #[test]
    #[ignore = "large image decode, run in release mode"]
    fn transformed_tiles_need_a_whole_grid_decode_budget() {
        let mut writer = HeifWriter::new();
        let a = large_picture(&mut writer, Some((4032, 3024)));
        let b = large_picture(&mut writer, Some((4032, 3024)));
        writer.add_grid(1, 2, 8064, 3024, &[a, b], None, None);
        let bytes = writer.finish();
        let (fit, original) = decode(&bytes, Request::Fit(64, 64)).unwrap();
        assert_eq!(original, [8064, 3024]);
        assert_eq!((fit.width, fit.height), (64, 24));
        let (crop, _) = decode(&bytes, Request::Crop([4000, 0, 64, 64], [64, 64])).unwrap();
        assert_eq!((crop.width, crop.height), (64, 64));
        assert_eq!(
            decode(&bytes, Request::Thumbnail(64, 64)),
            Err(Failure::TooLarge)
        );
    }

    #[test]
    fn thumbnail_budgets_the_picture_before_clean_aperture() {
        let request = Request::Thumbnail(88, 88);
        for embedded in [false, true] {
            let mut writer = HeifWriter::new();
            let id = large_picture(&mut writer, Some((800, 600)));
            if embedded {
                let thumb = gray_tile(&mut writer, false);
                writer.add_reference(*b"thmb", thumb, &[id]);
            }
            let result = decode(&writer.finish(), request);
            if embedded {
                let (image, original) = result.unwrap();
                assert_eq!(original, [800, 600]);
                assert_eq!((image.width, image.height), (64, 64));
            } else {
                assert_eq!(result, Err(Failure::TooLarge));
            }
        }
    }

    #[test]
    fn thumbnail_budgets_only_visible_grid_tiles() {
        // Both x265 tiles display at 1024×1024. Only the right tile has
        // eight extra coded rows, and clap initially selects the left tile.
        let mut bytes = *include_bytes!("image/fixtures/cropped-grid.heic");
        let request = Request::Thumbnail(96, 96);
        let (image, original) = decode(&bytes, request).unwrap();
        assert_eq!(original, [1024, 1024]);
        assert_eq!((image.width, image.height), (96, 96));

        // Only moving the aperture to the padded tile requires the embedded thumbnail.
        let offset = bytes.windows(4).position(|b| b == b"clap").unwrap() + 20;
        bytes[offset..offset + 4].copy_from_slice(&512i32.to_be_bytes());
        let (thumb, _) = decode(&bytes, request).unwrap();
        assert_eq!((thumb.width, thumb.height), (64, 64));
    }

    #[test]
    fn inconsistent_in_band_sps_is_not_a_thumbnail_budget_failure() {
        let bytes = include_bytes!("image/fixtures/cropped-grid.heic");
        let file = HeifFile::parse(bytes).unwrap();
        let config = file.hevc_config(4).unwrap().unwrap().clone();
        let mut units = file.hevc_config(1).unwrap().unwrap().nal_units.clone();
        let data = file.item_data(1).unwrap();
        assert_eq!(data[..4], ((data.len() - 4) as u32).to_be_bytes());
        units.push(data[4..].to_vec());
        // Heifer reconstructs Annex B, so coalescing the units under one
        // length prefix must not hide the second unit (the conflicting SPS).
        let coalesced = [units.join(&[0u8, 0, 0, 1][..])];
        for (payload, with_alpha) in [
            (units.as_slice(), false),
            (&units[..], true),
            (&coalesced[..], true),
        ] {
            let mut writer = HeifWriter::new();
            let primary = writer.add_image(&ImageSpec::new(64, 64, config.clone(), payload));
            if with_alpha {
                // A later, oversized auxiliary picture must not hide a corrupt primary.
                let alpha = [file.item_data(2).unwrap()[4..].to_vec()];
                writer.add_alpha(
                    primary,
                    &ImageSpec::new(
                        1024,
                        1024,
                        file.hevc_config(2).unwrap().unwrap().clone(),
                        &alpha,
                    ),
                );
                let thumbnail = [file.item_data(4).unwrap()[4..].to_vec()];
                let thumb = writer.add_image(&ImageSpec::new(64, 64, config.clone(), &thumbnail));
                writer.add_reference(*b"thmb", thumb, &[primary]);
            }
            let broken = writer.finish();
            for request in [Request::Full, Request::Thumbnail(48, 48)] {
                assert_eq!(decode(&broken, request).err(), Some(Failure::Invalid));
            }
        }
    }

    #[test]
    fn transparent_grid_can_exceed_the_thumbnail_budget_on_its_color_tile() {
        let file = HeifFile::parse(include_bytes!("image/fixtures/cropped-grid.heic")).unwrap();
        let config = |id| file.hevc_config(id).unwrap().unwrap().clone();
        let slices = |id| [file.item_data(id).unwrap()[4..].to_vec()];
        for embedded in [false, true] {
            let mut writer = HeifWriter::new();
            let tile = writer.add_image(&ImageSpec::new(1024, 1024, config(2), &slices(2)));
            let primary = writer.add_grid(1, 1, 1024, 1024, &[tile], None, None);
            writer.set_primary(primary);
            writer.add_alpha(primary, &ImageSpec::new(1024, 1024, config(1), &slices(1)));
            if embedded {
                let thumb = writer.add_image(&ImageSpec::new(64, 64, config(4), &slices(4)));
                writer.add_reference(*b"thmb", thumb, &[primary]);
            }
            let bytes = writer.finish();
            assert!(decode(&bytes, Request::Full).unwrap().0.has_alpha);
            let result = decode(&bytes, Request::Thumbnail(96, 96));
            if embedded {
                assert_eq!(result.unwrap().0.width, 64);
            } else {
                assert_eq!(result.err(), Some(Failure::TooLarge));
            }
        }
    }

    #[test]
    fn thumbnail_budgets_the_coded_alpha_plane() {
        // Same x265 pictures as the grid, with the padded one used as alpha.
        let mut bytes = *include_bytes!("image/fixtures/padded-alpha.heic");
        let request = Request::Thumbnail(96, 96);
        assert!(decode(&bytes, Request::Fit(96, 96)).unwrap().0.has_alpha);
        assert_eq!(decode(&bytes, request), Err(Failure::TooLarge));

        // A broken primary slice must not be mistaken for a budget failure.
        let nal = bytes.windows(4).position(|b| b == b"mdat").unwrap() + 8;
        bytes[nal] |= 0x80; // forbidden_zero_bit
        assert_eq!(decode(&bytes, request), Err(Failure::Invalid));
    }

    #[test]
    #[ignore = "decodes a 12 MP grid with different SPS padding, run in release mode"]
    fn grid_budgets_the_largest_coded_tile() {
        // Both x265 tiles display at 3072×2048. Only the second SPS crops
        // eight bottom rows off its 3072×2056 coded picture.
        let bytes = include_bytes!("image/fixtures/padded-grid.heic");
        for request in [
            Request::Fit(960, 320),
            Request::Crop([3072, 0, 64, 64], [64, 64]),
        ] {
            let (image, original) = decode(bytes, request).unwrap();
            assert_eq!(original, [6144, 2048]);
            assert_eq!(image.data[3], 255);
        }
    }

    #[test]
    fn history_uses_a_bounded_embedded_thumbnail_or_keeps_the_generic_icon() {
        let request = Request::Thumbnail(96, 96);
        for bytes in [
            include_bytes!("image/fixtures/single-12mp.heic").as_slice(),
            include_bytes!("image/fixtures/alpha-grid.heic").as_slice(),
        ] {
            assert_eq!(decode(bytes, request), Err(Failure::TooLarge));
        }
        let mut writer = HeifWriter::new();
        let primary = large_tile(&mut writer);
        let thumb = gray_tile(&mut writer, false);
        writer.add_reference(*b"thmb", thumb, &[primary]);
        let bytes = writer.finish();
        let (image, original) = decode(&bytes, request).unwrap();
        assert_eq!(original, [4032, 3024]);
        assert_eq!((image.width, image.height), (64, 64));

        let mut writer = HeifWriter::new();
        let tile = large_tile(&mut writer);
        let grid = writer.add_grid(1, 1, 10000, 5001, &[tile], None, None);
        let thumb = gray_tile(&mut writer, false);
        writer.add_reference(*b"thmb", thumb, &[grid]);
        assert_eq!(decode(&writer.finish(), request), Err(Failure::TooLarge));
    }

    #[test]
    #[ignore = "decodes a single 12 MP HEVC tile, run in release mode"]
    fn grid_with_a_large_tile_still_fits_and_zooms() {
        let bytes = include_bytes!("image/fixtures/single-12mp.heic");
        let mut writer = HeifWriter::new();
        let tile = large_tile(&mut writer);
        writer.add_grid(1, 1, 4032, 3024, &[tile], None, None);
        let grid = writer.finish();
        assert_eq!(
            decode(&grid, Request::Fit(4032, 3024)),
            Err(Failure::TooLarge)
        );
        assert_eq!(
            decode(&grid, Request::Thumbnail(96, 96)),
            Err(Failure::TooLarge)
        );
        for request in [
            Request::Fit(1280, 960),
            Request::Crop([32, 48, 8, 8], [8, 8]),
        ] {
            assert_eq!(
                decode(&grid, request).unwrap(),
                decode(bytes, request).unwrap()
            );
        }
    }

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
    #[ignore = "streams 48 MP into a small history thumbnail, run in release mode"]
    fn large_grid_history_thumbnail() {
        let bytes = include_bytes!("image/fixtures/hlg-grid-48mp.heic");
        let (image, original) = decode(bytes, Request::Thumbnail(96, 96)).unwrap();
        assert_eq!(original, [8064, 6048]);
        assert_eq!((image.width, image.height), (96, 72));
        assert!(image.data[0] > image.data[1]);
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
