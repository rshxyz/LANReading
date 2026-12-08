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

    pub(super) fn resize(
        self,
        image: &RgbaImage,
        width: u32,
        height: u32,
        large: bool,
    ) -> RgbaImage {
        if large {
            let (support, kernel): (f32, fn(f32) -> f32) = match self {
                Self::Triangle => (1.0, triangle),
                Self::Hermite => (1.0, hermite),
                Self::Mitchell => (2.0, mitchell),
                Self::CatmullRom => (2.0, catmull_rom),
                Self::Lanczos3 => (3.0, lanczos3),
            };
            return resize_cubic(image, width, height, support, kernel);
        }
        use imageops::FilterType;
        let filter = match self {
            Self::Triangle => FilterType::Triangle,
            Self::CatmullRom => FilterType::CatmullRom,
            Self::Lanczos3 => FilterType::Lanczos3,
            Self::Hermite => return resize_cubic(image, width, height, 1.0, hermite),
            Self::Mitchell => return resize_cubic(image, width, height, 2.0, mitchell),
        };
        imageops::resize(image, width, height, filter)
    }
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

fn resize_cubic(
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
            for (pixel, sum) in source.as_chunks::<4>().0.iter().zip(&mut scratch) {
                let alpha_weight = f32::from(pixel[3]) * weight;
                for channel in 0..3 {
                    sum[channel] += f32::from(pixel[channel]) * alpha_weight;
                }
                sum[3] += alpha_weight;
            }
        }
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
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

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
