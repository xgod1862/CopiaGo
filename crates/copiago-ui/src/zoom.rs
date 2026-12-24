//! Position is relative to the clipped viewport, in DIPs. Scale is DIPs per
//! original pixel, so actual size is independent of the fitted bitmap.

/// Minimum preview card size excluding the toolbar and padding, in DIPs.
pub(crate) const MIN_CANVAS: [f32; 2] = [328., 108.];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Zoom {
    pub origin: [f32; 2],
    pub pixels: [u32; 2],
    pub area: [f32; 2],
    pub scale: f32,
    fit: f32,
    actual: f32,
}

impl Zoom {
    pub fn new(pixels: [u32; 2], area: [f32; 2], fit: f32, dpi_scale: f32) -> Self {
        let mut zoom = Self {
            origin: [0.; 2],
            pixels,
            area,
            scale: fit,
            fit,
            actual: dpi_scale.recip(),
        };
        zoom.pan([0.; 2]);
        zoom
    }

    /// Limit the physical viewport, not the resolution of a 1:1 crop.
    /// Leave room for rounding the card to DIPs and both partial edge pixels.
    pub fn fit_scale(pixels: [u32; 2], area: [f32; 2], dpi: f32) -> f32 {
        const PIXEL_BUDGET: f32 = 5_900_000.;
        let [w, h] = pixels.map(|n| n as f32);
        let side = w.max(h);
        // The minimum canvas can enlarge either axis beyond the fitted image.
        // At 1:1 the crop fills that space only as far as the original allows.
        let min_width = (MIN_CANVAS[0].min(area[0]) * dpi).min(w);
        let min_height = (MIN_CANVAS[1].min(area[1]) * dpi).min(h);
        (area[0] / w)
            .min(area[1] / h)
            .min((480. / side).max(1.))
            .min(4088. / (side * dpi))
            .min((PIXEL_BUDGET / (w * h)).sqrt() / dpi)
            .min(PIXEL_BUDGET / (min_width * h * dpi))
            .min(PIXEL_BUDGET / (min_height * w * dpi))
    }

    pub fn extent(&self, axis: usize) -> f32 {
        self.pixels[axis] as f32 * self.scale
    }

    pub fn pan(&mut self, delta: [f32; 2]) {
        for (i, movement) in delta.into_iter().enumerate() {
            let gap = self.area[i] - self.extent(i);
            self.origin[i] = if gap >= 0. {
                gap / 2.
            } else {
                (self.origin[i] + movement).clamp(gap, 0.)
            };
            if self.scale == self.actual {
                self.origin[i] = (self.origin[i] / self.actual).round() * self.actual;
            }
        }
    }

    /// Double-click toggles fit and 1:1. Wheel deltas can be fractional notches.
    pub fn zoom(&mut self, point: [f32; 2], wheel: Option<i16>) {
        let next = match wheel {
            None if self.scale == self.actual => self.fit,
            None => self.actual,
            Some(delta) => (self.scale * 1.25_f32.powf(delta as f32 / 120.))
                .clamp(self.fit.min(self.actual), self.fit.max(self.actual) * 8.),
        };
        if self.scale == next {
            return;
        }
        for (edge, cursor) in self.origin.iter_mut().zip(point) {
            *edge = cursor - (cursor - *edge) * (next / self.scale);
        }
        self.scale = next;
        self.pan([0.; 2]);
    }

    /// A fitted bitmap can already be smaller than the physical viewport
    /// before any input, including when fit and actual coincide.
    pub fn detail(&self, base: [u32; 2]) -> Option<([u32; 4], u32)> {
        if base == self.pixels
            || (0..2).all(|i| self.extent(i) / self.actual <= base[i] as f32 + 0.5)
        {
            return None;
        }
        let crop = self.crop();
        let side = crop[2].max(crop[3]);
        let limit = if self.scale >= self.actual {
            side
        } else {
            ((side as f32 * self.scale / self.actual).ceil() as u32).min(side)
        };
        Some((crop, limit))
    }

    /// Round outward to include both partially visible edge pixels.
    pub fn crop(&self) -> [u32; 4] {
        let axis = |i: usize| {
            let start = ((-self.origin[i] / self.scale).floor() as u32).min(self.pixels[i] - 1);
            let end = (((self.area[i] - self.origin[i]) / self.scale).ceil() as u32)
                .clamp(start + 1, self.pixels[i]);
            (start, end - start)
        };
        let (x, w) = axis(0);
        let (y, h) = axis(1);
        [x, y, w, h]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_and_wide_reach_both_edges_and_reset_at_any_dpi() {
        for dpi in [1., 1.5, 2.] {
            for pixels in [[800, 24000], [24000, 800]] {
                let initial = Zoom::new(pixels, [600., 600.], 600. / 24000., dpi);
                let mut z = initial;
                z.zoom([300., 300.], None);
                assert_eq!(z.scale * dpi, 1.);
                z.pan([1e6; 2]);
                let [x, y, _, _] = z.crop();
                assert_eq!([x, y], [0, 0]);
                z.pan([-1e6; 2]);
                let [x, y, w, h] = z.crop();
                assert_eq!([x + w, y + h], pixels);
                z.zoom([450., 500.], None);
                assert_eq!(z, initial);
            }
        }
    }

    #[test]
    fn wheel_preserves_anchor_and_never_loses_an_edge() {
        let mut z = Zoom::new([4000, 3000], [800., 600.], 0.2, 1.);
        z.zoom([200., 400.], Some(120));
        assert_eq!(z.crop(), [200, 400, 3200, 2400]);
        z.zoom([200., 400.], Some(i16::MAX));
        z.pan([-1e6, 1e6]);
        assert_eq!(z.crop(), [3900, 0, 100, 75]);
        z.zoom([0., 0.], Some(i16::MIN));
        assert_eq!(z.crop(), [0, 0, 4000, 3000]);
    }

    #[test]
    fn high_dpi_fit_equal_to_actual_needs_detail_before_any_gesture() {
        let size = [2880, 1200];
        let scale = Zoom::fit_scale(size, [1440., 1080.], 2.);
        let mut z = Zoom::new(size, [1440., 600.], scale, 2.);
        assert_eq!(z.scale, z.actual);
        let expected = Some(([0, 0, 2880, 1200], 2880));
        assert_eq!(z.detail([1600, 667]), expected);
        z.zoom([720., 300.], None);
        assert_eq!(z.detail([1600, 667]), expected);
        assert_eq!(z.detail(size), None);
    }

    fn fitted(pixels: [u32; 2], available: [f32; 2], dpi: f32) -> Zoom {
        let fit = Zoom::fit_scale(pixels, available, dpi);
        let [w, h] = pixels.map(|n| (n as f32 * fit).ceil());
        let area = [
            w.max(MIN_CANVAS[0]).min(available[0]),
            h.max(MIN_CANVAS[1]).min(available[1]),
        ];
        Zoom::new(pixels, area, fit, dpi)
    }

    #[test]
    fn tall_image_on_a_500_percent_portrait_display_keeps_full_detail() {
        let dpi = 5.;
        let mut z = fitted([2000, 20000], [520., 880.], dpi);
        assert_eq!(z.area[0], 328.);
        z.zoom([164., z.area[1] / 2.], None);
        assert_eq!(z.scale * dpi, 1.);
        let ([_, _, width, height], limit) = z.detail([160, 1600]).unwrap();
        assert_eq!([width, height], [1640, 3600]);
        assert_eq!(limit, height);
    }

    #[test]
    fn narrow_source_or_screen_keeps_the_original_fitted_height() {
        for (width, available) in [(1200, 520.), (2000, 280.)] {
            let z = fitted([width, 20000], [available, 880.], 5.);
            assert_eq!(z.area[1], 818.);
        }
    }

    #[test]
    fn actual_size_never_downsamples_a_large_viewport() {
        for dpi in [1.25, 2., 2.5, 3., 4., 4.5, 4.75, 5.] {
            for pixels in [
                [8064, 6048],
                [20000, 1200],
                [1200, 20000],
                [2000, 20000],
                [7000, 7000],
            ] {
                let mut z = fitted(pixels, [1440., 1080.], dpi);
                z.zoom([231.5, 147.3], None);
                let ([_, _, width, height], limit) = z.detail([1600, 1600]).unwrap();
                assert_eq!(limit, width.max(height));
                assert!(limit <= 4096 && width * height <= 6_000_000);
            }
        }
    }

    #[test]
    fn tiny_images_stay_centered_at_actual_size() {
        let mut z = Zoom::new([32, 16], [480., 240.], 15., 2.);
        z.zoom([120., 80.], None);
        z.pan([50., 60.]);
        assert_eq!(z.origin, [232., 116.]);
        assert_eq!(z.crop(), [0, 0, 32, 16]);
    }
}
