//! Heifer 1.9 infers an untagged HDR peak from the pixels passed to its sRGB
//! converter. Use the transfer's nominal peak instead for independently decoded
//! strips. ICC profiles and explicit peak metadata stay with Heifer.
use heifer::{HeifFile, Image, ItemId, Sample};
use heifer_isobmff::boxes::{ColorInfo, Property};

#[derive(Clone, Copy)]
pub(super) struct Hdr {
    hlg: bool,
    to_srgb: [[f32; 3]; 3],
}

fn nclx(file: &HeifFile<'_>, id: ItemId) -> Option<(u16, u16)> {
    file.item_properties(id).ok()?.find_map(|p| match p {
        Property::Color(ColorInfo::Nclx {
            primaries,
            transfer,
            ..
        }) => Some((*primaries, *transfer)),
        _ => None,
    })
}

impl Hdr {
    /// Match Heifer's primary → first tile → HEVC VUI precedence. For unusual
    /// HDR primaries use one whole-frame Heifer conversion, never a local peak.
    pub(super) fn for_grid(
        file: &HeifFile<'_>,
        tile: ItemId,
        vui: Option<(u16, u16)>,
    ) -> Result<Option<Self>, ()> {
        let id = file.primary_id;
        let Some((primaries, transfer @ (16 | 18))) =
            nclx(file, id).or_else(|| nclx(file, tile)).or(vui)
        else {
            return Ok(None);
        };
        if file.icc_profile(id).ok().flatten().is_some()
            || file
                .content_light_level(id)
                .ok()
                .flatten()
                .is_some_and(|c| c.max_content_light_level > 0)
            || file
                .mastering_display_colour_volume(id)
                .ok()
                .flatten()
                .is_some_and(|m| m.max_display_mastering_luminance > 0)
        {
            return Ok(None);
        }
        // Linear-light D65 RGB → BT.709/sRGB (H.273 primaries).
        let to_srgb = match primaries {
            1 | 2 => [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            9 => [
                [1.660491, -0.587641, -0.072850],
                [-0.12455, 1.1329, -0.008349],
                [-0.018151, -0.100579, 1.11873],
            ],
            12 => [
                [1.22494, -0.22494, 0.],
                [-0.042057, 1.042057, 0.],
                [-0.019638, -0.078636, 1.098274],
            ],
            _ => return Err(()),
        };
        Ok(Some(Self {
            hlg: transfer == 18,
            to_srgb,
        }))
    }

    /// BT.2100 inverse HLG OETF or normalized ST 2084 EOTF.
    fn linear(self, code: f32) -> f32 {
        if self.hlg {
            if code <= 0.5 {
                code * code / 3.
            } else {
                (((code - 0.5599107) / 0.17883277).exp() + 0.28466892) / 12.
            }
        } else {
            let v = code.powf(32. / 2523.);
            ((v - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * v)).powf(16384. / 2610.)
        }
    }

    pub(super) fn convert<S: Sample>(self, image: Image<S>) -> Image<u8> {
        let peak = if self.hlg { 1000. } else { 10000. } / 203.; // BT.2408 SDR white
        let max = image.max_value();
        let linear: Vec<_> = (0..=max)
            .map(|v| self.linear(f32::from(v) / f32::from(max)))
            .collect();
        let mut data = Vec::with_capacity(image.data.len());
        for &[r, g, b, _] in image.data.as_chunks::<4>().0 {
            let rgb = [r, g, b].map(|code| linear[usize::from(code.to_u16().min(max))]);
            let mut scale = peak;
            if self.hlg {
                // Reference 1000 nit display, system gamma 1.2.
                scale *= (0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2]).powf(0.2);
            }
            // Same hue-preserving shoulder as Heifer: unit slope at 0.5,
            // nominal peak maps to white regardless of crop or strip bounds.
            let largest = rgb[0].max(rgb[1]).max(rgb[2]) * scale;
            if largest > 0.5 {
                let x = largest - 0.5;
                scale *= (0.5 + x / (1. + (2. - 1. / (peak - 0.5)) * x)) / largest;
            }
            for [r, g, b] in self.to_srgb {
                let v = (r * rgb[0] + g * rgb[1] + b * rgb[2]) * scale;
                let encoded = if v <= 0.0031308 {
                    12.92 * v
                } else {
                    1.055 * v.powf(1. / 2.4) - 0.055
                };
                data.push((encoded * 255.).round() as u8);
            }
            data.push(255);
        }
        Image::new(image.width, image.height, 8, false, data)
    }
}
