use super::LARGE_IMAGE_ALLOCATION;
use crate::{
    Error, Result,
    comic::{PageRaster, RasterTarget, fitted_dimensions},
    decoder::DecoderLimit,
};
use png::{BitDepth, ColorType, DecodingError};
use std::io::Cursor;

fn error(err: DecodingError) -> Error {
    match err {
        DecodingError::LimitsExceeded => DecoderLimit::LargeImageMemory.into(),
        _ => Error::Image,
    }
}

// The caller already checked the source limits and the large worker class.
// Interlaced and animated images still use the full-frame decoder.
pub(super) fn decode(
    bytes: &[u8],
    original: [u32; 2],
    target: RasterTarget,
) -> Result<Option<PageRaster>> {
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits {
            bytes: LARGE_IMAGE_ALLOCATION as usize,
        },
    );
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(error)?;
    let info = reader.info();
    if [info.width, info.height] != original {
        return Err(Error::Image);
    }
    if info.interlaced || info.animation_control.is_some() {
        return Ok(None);
    }
    let (color, depth) = reader.output_color_type();
    let channels = color.samples();
    if color == ColorType::Indexed || !matches!(depth, BitDepth::Eight | BitDepth::Sixteen) {
        return Err(Error::Image);
    }
    let width = original[0] as usize;
    let mut reduced = if depth == BitDepth::Sixteen {
        vec![0; width * channels]
    } else {
        Vec::new()
    };
    let output = fitted_dimensions(original, target.bounds_for(original));
    let scaler = target.scaler_for(original);
    let pixels = scaler.resize_scanlines(original, output, |dest| {
        let row = reader.next_row().map_err(error)?.ok_or(Error::Image)?;
        let mut samples = row.data();
        if depth == BitDepth::Sixteen {
            if samples.len() != 2 * reduced.len() {
                return Err(Error::Image);
            }
            // Match image's rounded 16-bit to 8-bit conversion.
            for (sample, out) in samples.as_chunks::<2>().0.iter().zip(&mut reduced) {
                *out = ((u32::from(u16::from_be_bytes(*sample)) + 128) / 257) as u8;
            }
            samples = &reduced;
        }
        if samples.len() != width * channels {
            return Err(Error::Image);
        }
        if color == ColorType::Rgba {
            dest.copy_from_slice(samples);
        } else {
            for (input, pixel) in samples
                .chunks_exact(channels)
                .zip(dest.as_chunks_mut::<4>().0)
            {
                *pixel = match input {
                    [l] => [*l, *l, *l, 255],
                    [l, a] => [*l, *l, *l, *a],
                    [r, g, b] => [*r, *g, *b, 255],
                    _ => return Err(Error::Image),
                };
            }
        }
        Ok(())
    })?;
    if reader.next_row().map_err(error)?.is_some() {
        return Err(Error::Image);
    }
    reader.finish().map_err(error)?;
    Ok(Some(PageRaster {
        pixels,
        original,
        downsampler: (output != original).then_some(scaler),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comic::{Scaler, scale_to_fit};
    use image::ImageFormat;

    fn fixture(
        color: ColorType,
        depth: BitDepth,
        width: u32,
        height: u32,
        animated: bool,
    ) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(color);
        encoder.set_depth(depth);
        if color == ColorType::Indexed {
            encoder.set_palette([250, 5, 147, 0, 255, 10, 8, 2, 210, 90, 40, 8].as_slice());
            encoder.set_trns([255, 20, 0, 127].as_slice());
        }
        if animated {
            encoder.set_animated(1, 0).expect("APNG header");
        }
        let mut writer = encoder.write_header().expect("PNG header");
        let stride = (width as usize * color.samples() * depth as usize).div_ceil(8);
        let pixel_data: Vec<u8> = (0..stride * height as usize)
            .map(|n| ((n * 17 + n / 9) % 256) as u8)
            .collect();
        writer.write_image_data(&pixel_data).expect("PNG rows");
        writer.finish().expect("finish PNG");
        bytes
    }

    #[test]
    fn streamed_pixels_match_large_worker_for_every_filter() {
        for (color, depth) in [
            (ColorType::Indexed, BitDepth::Two),
            (ColorType::Grayscale, BitDepth::One),
            (ColorType::Grayscale, BitDepth::Eight),
            (ColorType::Grayscale, BitDepth::Sixteen),
            (ColorType::GrayscaleAlpha, BitDepth::Eight),
            (ColorType::GrayscaleAlpha, BitDepth::Sixteen),
            (ColorType::Rgb, BitDepth::Eight),
            (ColorType::Rgb, BitDepth::Sixteen),
            (ColorType::Rgba, BitDepth::Eight),
            (ColorType::Rgba, BitDepth::Sixteen),
        ] {
            let bytes = fixture(color, depth, 73, 49, false);
            let original = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
                .expect("reference PNG")
                .into_rgba8();
            for scaler in Scaler::ALL {
                for bounds in [[73, 49], [72, 48], [31, 16], [3, 4], [1, 1]] {
                    let target = RasterTarget::Viewport {
                        bounds,
                        max_side: 8192,
                        scaler,
                    };
                    let got = decode(&bytes, [73, 49], target)
                        .expect("decode rows")
                        .expect("eligible PNG");
                    let (expected, filter) = scale_to_fit(original.clone(), bounds, scaler, true);
                    assert_eq!(got.downsampler, filter);
                    assert_eq!(
                        got.pixels, expected,
                        "{color:?} {depth:?} {scaler:?} {bounds:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn interlaced_png_and_apng_preserve_full_frame_path() {
        let mut interlaced = fixture(ColorType::Rgba, BitDepth::Eight, 1, 1, false);
        // A 1x1 Adam7 image has one row in the first pass.
        interlaced[28] = 1;
        let mut crc = flate2::Crc::new();
        crc.update(&interlaced[12..29]);
        interlaced[29..33].copy_from_slice(&crc.sum().to_be_bytes());
        let animated = fixture(ColorType::Rgba, BitDepth::Eight, 1, 1, true);
        for bytes in [interlaced, animated] {
            image::load_from_memory_with_format(&bytes, ImageFormat::Png)
                .expect("reference accepts fixture");
            assert!(
                decode(&bytes, [1, 1], RasterTarget::Fit([1, 1]))
                    .expect("valid PNG")
                    .is_none()
            );
        }
    }

    #[test]
    fn incomplete_rows_or_bad_crc_never_return_a_partial_page() {
        let bytes = fixture(ColorType::Rgb, BitDepth::Eight, 19, 35, false);
        let target = RasterTarget::Fit([1, 1]);
        for slice in [&bytes[..bytes.len() / 2], &bytes[..bytes.len() - 12]] {
            assert!(decode(slice, [19, 35], target).is_err());
        }
        for pos in [bytes.len() - 13, bytes.len() - 1] {
            let mut damaged = bytes.clone();
            damaged[pos] ^= 1;
            assert!(decode(&damaged, [19, 35], target).is_err());
        }
    }
}
