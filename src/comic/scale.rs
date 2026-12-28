use crate::{Error, Result};
use image::{RgbaImage, imageops};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Scaler {
    #[default]
    Triangle,
    Hermite,
    Mitchell,
    CatmullRom,
    Lanczos3,
}

impl Scaler {
    pub const ALL: [Self; 5] = [
        Self::Triangle,
        Self::Hermite,
        Self::Mitchell,
        Self::CatmullRom,
        Self::Lanczos3,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Triangle => "Triangle",
            Self::Hermite => "Hermite",
            Self::Mitchell => "Mitchell",
            Self::CatmullRom => "Catmull–Rom",
            Self::Lanczos3 => "Lanczos3",
        }
    }

    pub(crate) fn from_code(code: u8) -> Option<Self> {
        Self::ALL.get(usize::from(code)).copied()
    }

    fn kernel(self) -> (f32, fn(f32) -> f32) {
        match self {
            Self::Triangle => (1.0, triangle),
            Self::Hermite => (1.0, hermite),
            Self::Mitchell => (2.0, mitchell),
            Self::CatmullRom => (2.0, catmull_rom),
            Self::Lanczos3 => (3.0, lanczos3),
        }
    }

    /// Accumulate the vertical filter as the decoder supplies source rows.
    /// Each destination row receives contributions in the same order as resize_rows.
    pub(crate) fn resize_scanlines(
        self,
        [width, height]: [u32; 2],
        [out_width, out_height]: [u32; 2],
        mut read: impl FnMut(&mut [u8]) -> Result<()>,
    ) -> Result<RgbaImage> {
        if width < out_width || height < out_height || out_width == 0 || out_height == 0 {
            return Err(Error::Image);
        }
        let mut output = RgbaImage::new(out_width, out_height);
        if [width, height] == [out_width, out_height] {
            for row in output.chunks_exact_mut(width as usize * 4) {
                read(row)?;
            }
            return Ok(output);
        }
        let (support, kernel) = self.kernel();
        let columns = axis_weights(width, out_width, support, kernel);
        let rows = axis_weights(height, out_height, support, kernel);
        // At most 2 * support + 1 destination centers overlap a source row.
        // One extra slot allows for rounding an endpoint at the widest kernel.
        const SLOTS: usize = 8;
        let mut buffers: [Vec<[f32; 4]>; SLOTS] = std::array::from_fn(|_| Vec::new());
        let mut source = vec![0; width as usize * 4];
        let mut first = 0;
        let mut end = 0;
        let stride = out_width as usize * 4;
        for y in 0..height as usize {
            read(&mut source)?;
            while end < rows.len() && rows[end].start <= y {
                if end - first >= SLOTS {
                    return Err(Error::Image);
                }
                let slot = &mut buffers[end % SLOTS];
                slot.resize(width as usize, [0.0; 4]);
                slot.fill([0.0; 4]);
                end += 1;
            }
            for i in first..end {
                let row = &rows[i];
                let weight = row.values.get(y - row.start).ok_or(Error::Image)?;
                accumulate(&source, &mut buffers[i % SLOTS], *weight);
            }
            while first < end && rows[first].start + rows[first].values.len() == y + 1 {
                finish_row(
                    &buffers[first % SLOTS],
                    &columns,
                    &mut output.as_mut()[first * stride..(first + 1) * stride],
                );
                first += 1;
            }
        }
        if first != rows.len() {
            return Err(Error::Image);
        }
        Ok(output)
    }

    pub(super) fn resize(
        self,
        image: &RgbaImage,
        width: u32,
        height: u32,
        large: bool,
    ) -> RgbaImage {
        use imageops::FilterType;
        let (support, kernel) = self.kernel();
        let filter = match self {
            Self::Triangle => FilterType::Triangle,
            Self::CatmullRom => FilterType::CatmullRom,
            Self::Lanczos3 => FilterType::Lanczos3,
            Self::Hermite | Self::Mitchell => {
                return resize_rows(image, width, height, support, kernel);
            }
        };
        // imageops expects premultiplied alpha. The row resizer weights color by alpha itself.
        if large
            || exceeds_resize_budget(image.dimensions(), (width, height))
            || image
                .as_raw()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] != 255)
        {
            resize_rows(image, width, height, support, kernel)
        } else {
            imageops::resize(image, width, height, filter)
        }
    }
}

// imageops first resizes vertically into a full RGBA32F intermediate. Reserve
// half the regular worker limit for the archive, allocator and other live data.
fn exceeds_resize_budget(source: (u32, u32), output: (u32, u32)) -> bool {
    let bytes = |w, h, stride| (u64::from(w) * u64::from(h)).saturating_mul(stride);
    bytes(source.0, source.1, 4)
        .saturating_add(bytes(source.0, output.1, 16))
        .saturating_add(bytes(output.0, output.1, 4))
        > crate::decoder::WORKER_DATA_LIMIT / 2
}

fn triangle(x: f32) -> f32 {
    (1.0 - x).max(0.0)
}

fn catmull_rom(x: f32) -> f32 {
    if x < 1.0 {
        ((1.5 * x - 2.5) * x) * x + 1.0
    } else if x < 2.0 {
        ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0
    } else {
        0.0
    }
}

fn lanczos3(x: f32) -> f32 {
    fn sinc(x: f32) -> f32 {
        let x = x * std::f32::consts::PI;
        if x == 0.0 { 1.0 } else { x.sin() / x }
    }
    if x < 3.0 {
        sinc(x) * sinc(x / 3.0)
    } else {
        0.0
    }
}

fn hermite(x: f32) -> f32 {
    if x < 1.0 {
        (1.0 - x).powi(2) * (1.0 + 2.0 * x)
    } else {
        0.0
    }
}

fn mitchell(x: f32) -> f32 {
    if x < 1.0 {
        ((21.0 * x - 36.0) * x * x + 16.0) / 18.0
    } else if x < 2.0 {
        (((-7.0 * x + 36.0) * x - 60.0) * x + 32.0) / 18.0
    } else {
        0.0
    }
}

struct Weights {
    start: usize,
    values: Vec<f32>,
}

fn axis_weights(source: u32, dest: u32, support: f32, kernel: fn(f32) -> f32) -> Vec<Weights> {
    let ratio = source as f32 / dest as f32;
    (0..dest)
        .map(|index| {
            if source == dest {
                return Weights {
                    start: index as usize,
                    values: vec![1.0],
                };
            }
            let center = (index as f32 + 0.5) * ratio - 0.5;
            let radius = support * ratio;
            let start = ((center - radius).ceil() as usize).min(source as usize - 1);
            let end = ((center + radius).floor() as usize).min(source as usize - 1);
            let mut values: Vec<_> = (start..=end)
                .map(|sample| kernel((sample as f32 - center).abs() / ratio))
                .collect();
            let sum: f32 = values.iter().sum();
            for value in &mut values {
                *value /= sum;
            }
            Weights { start, values }
        })
        .collect()
}

fn resize_rows(
    image: &RgbaImage,
    width: u32,
    height: u32,
    support: f32,
    kernel: fn(f32) -> f32,
) -> RgbaImage {
    let columns = axis_weights(image.width(), width, support, kernel);
    let rows = axis_weights(image.height(), height, support, kernel);
    let mut output = RgbaImage::new(width, height);
    let mut scratch = vec![[0.0; 4]; image.width() as usize];
    let source_stride = scratch.len() * 4;
    for (row, dest) in rows.iter().zip(output.chunks_exact_mut(width as usize * 4)) {
        scratch.fill([0.0; 4]);
        for (index, weight) in row.values.iter().copied().enumerate() {
            let offset = (row.start + index) * source_stride;
            let source = &image.as_raw()[offset..offset + source_stride];
            accumulate(source, &mut scratch, weight);
        }
        finish_row(&scratch, &columns, dest);
    }
    output
}

fn accumulate(source: &[u8], scratch: &mut [[f32; 4]], weight: f32) {
    for (pixel, sum) in source.as_chunks::<4>().0.iter().zip(scratch) {
        // Convert the four channels together. The last lane accumulates
        // alpha itself, so its multiplier is 1 rather than alpha again.
        let [r, g, b, a] = pixel.map(f32::from);
        let alpha_weight = a * weight;
        for (total, value) in sum.iter_mut().zip([r, g, b, 1.0]) {
            *total += value * alpha_weight;
        }
    }
}

fn finish_row(scratch: &[[f32; 4]], columns: &[Weights], dest: &mut [u8]) {
    for (column, pixel) in columns.iter().zip(dest.as_chunks_mut::<4>().0) {
        let mut sum = [0.0; 4];
        for (index, weight) in column.values.iter().copied().enumerate() {
            for (sum, sample) in sum.iter_mut().zip(scratch[column.start + index]) {
                *sum += sample * weight;
            }
        }
        let alpha = sum[3];
        pixel[3] = alpha.round() as u8;
        if pixel[3] != 0 {
            for channel in 0..3 {
                pixel[channel] = (sum[channel] / alpha).round() as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn row_accumulation_matches_the_scalar_filter() {
        for width in [1_usize, 2, 3, 4, 5, 31, 32, 33, 255, 256, 257, 4961] {
            let source: Vec<u8> = (0..width * 4)
                .map(|i| (i * 97 + i / 4 * 37) as u8)
                .collect();
            let mut actual = vec![[0.0_f32; 4]; width];
            let mut expected = actual.clone();
            for weight in [0.0, 0.03125, -0.13, 0.73, 1.0] {
                accumulate(&source, &mut actual, weight);
                for (pixel, sum) in source.as_chunks::<4>().0.iter().zip(&mut expected) {
                    let alpha_weight = f32::from(pixel[3]) * weight;
                    for channel in 0..3 {
                        sum[channel] += f32::from(pixel[channel]) * alpha_weight;
                    }
                    sum[3] += alpha_weight;
                }
                assert_eq!(actual, expected, "width {width}, weight {weight}");
            }
        }
    }

    #[test]
    fn large_intermediate_uses_rows_even_in_the_regular_worker() {
        assert!(!exceeds_resize_budget((8192, 4096), (1920, 960)));
        assert!(exceeds_resize_budget((8192, 4096), (7200, 3600)));
        assert!(exceeds_resize_budget((4096, 8192), (3600, 7200)));
        assert!(exceeds_resize_budget((u32::MAX, u32::MAX), (1, 1)));
    }

    #[test]
    fn transparent_pixels_do_not_tint_visible_edges() {
        let mut page = RgbaImage::from_pixel(2, 1, Rgba([0, 255, 0, 0]));
        page.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        for scaler in Scaler::ALL {
            for large in [false, true] {
                let pixel = scaler.resize(&page, 1, 1, large);
                assert_eq!(pixel.get_pixel(0, 0).0, [255, 0, 0, 128], "{scaler:?}");
            }
        }
    }

    #[test]
    fn cubic_filters_preserve_a_flat_color_and_alpha_at_the_edges() {
        assert_flat_color(&[Scaler::Hermite, Scaler::Mitchell], false);
    }

    #[test]
    fn large_page_filters_preserve_a_flat_color_and_alpha_at_the_edges() {
        assert_flat_color(&Scaler::ALL, true);
    }

    fn assert_flat_color(scalers: &[Scaler], large: bool) {
        let color = Rgba([213, 56, 139, 111]);
        let image = RgbaImage::from_pixel(37, 103, color);
        for scaler in scalers {
            for (width, height) in [(37, 17), (9, 103), (1, 1)] {
                let resized = scaler.resize(&image, width, height, large);
                assert_eq!(resized, RgbaImage::from_pixel(width, height, color));
            }
        }
    }
}
