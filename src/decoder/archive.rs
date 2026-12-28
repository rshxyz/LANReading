use crate::{
    Error, Result,
    comic::{
        MAX_ARCHIVE_ENTRIES, MAX_IMAGE_SIDE, MAX_PAGE_BYTES, MAX_PAGES, PageRaster, RasterTarget,
        STANDARD_IMAGE_PIXELS, fitted_dimensions, natural_cmp, scale_to_fit, visible_media,
    },
    decoder::{DecoderLimit, MAX_COMPRESSED_PAGE_BYTES},
};
use flate2::read::DeflateDecoder;
use image::{ColorType, DynamicImage, ImageError, ImageFormat, ImageReader, error::LimitErrorKind};
use rawzip::{
    CompressionMethod, EntryFlags, FileReader, ZipArchive, ZipArchiveEntryWayfinder, ZipLocator,
};
use rustix::fs::{FileType, OFlags, fcntl_getfl, fstat};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Cursor, Read, Seek},
    rc::Rc,
};

mod png_rows;

const MAX_METADATA_BYTES: u64 = 32 * 1024 * 1024;
const STANDARD_IMAGE_ALLOCATION: u64 = 256 * 1024 * 1024;
const LARGE_IMAGE_ALLOCATION: u64 = 1024 * 1024 * 1024;

pub(super) struct Archive {
    archive: ZipArchive<FileReader>,
    pages: Vec<ArchivePage>,
}

struct ArchivePage {
    name: Rc<[u8]>,
    member: Option<Member>,
}

struct Member {
    wayfinder: ZipArchiveEntryWayfinder,
    method: CompressionMethod,
    flags: EntryFlags,
    crc: u32,
}

impl Archive {
    pub(super) fn open(file: File) -> Result<Self> {
        let size = regular_size(&file)?;
        // All ZIP record lengths are at most three u16-sized fields plus the fixed header.
        let mut buffer = vec![0; 3 * usize::from(u16::MAX) + 46];
        let archive = ZipLocator::new()
            .locate_in_reader(FileReader::from(file), &mut buffer, size)
            .map_err(|_| Error::Archive)?;
        let declared_count = archive.entries_hint();
        let metadata_bytes = archive
            .eocd_offset()
            .checked_sub(archive.directory_offset())
            .ok_or(Error::Archive)?;
        if declared_count > MAX_ARCHIVE_ENTRIES as u64 {
            return Err(DecoderLimit::ArchiveEntries.into());
        }
        if metadata_bytes > MAX_METADATA_BYTES {
            return Err(DecoderLimit::ArchiveIndex.into());
        }

        // rawzip walks headers with the same fixed buffer. Both the declared and
        // actual count are checked before storing an entry.
        let mut names = BTreeSet::new();
        let mut pages = Vec::new();
        let mut entries = archive.entries(&mut buffer);
        let mut count = 0;
        while let Some(entry) = entries.next_entry().map_err(|_| Error::Archive)? {
            count += 1;
            if count > declared_count {
                return Err(Error::Archive);
            }
            let path = entry.file_path();
            let name = path.as_ref();
            if !safe_name(name) || entry.mode().is_symlink() {
                return Err(Error::UnsafePath);
            }
            // Keep one copy after rawzip reuses its buffer. The index and the
            // temporary duplicate check share the same immutable filename.
            let name: Rc<[u8]> = Rc::from(name);
            if !names.insert(Rc::clone(&name)) {
                return Err(Error::Archive);
            }
            if entry.is_dir() {
                continue;
            }
            let Some(supported) = visible_media(&String::from_utf8_lossy(&name)) else {
                continue;
            };
            if pages.len() == MAX_PAGES {
                return Err(DecoderLimit::PageCount.into());
            }
            if !supported {
                pages.push(ArchivePage { name, member: None });
                continue;
            }
            let method = entry.compression_method();
            let flags = entry.flags();
            if flags.is_encrypted()
                || !matches!(
                    method,
                    CompressionMethod::STORE | CompressionMethod::DEFLATE
                )
                || entry.local_header_offset() >= archive.directory_offset()
            {
                return Err(Error::Archive);
            }
            pages.push(ArchivePage {
                name,
                member: Some(Member {
                    wayfinder: entry.wayfinder(),
                    method,
                    flags,
                    crc: entry.crc32(),
                }),
            });
        }
        if count != declared_count {
            return Err(Error::Archive);
        }
        if !pages.iter().any(|page| page.member.is_some()) {
            return Err(Error::Empty);
        }
        pages.sort_by(|a, b| {
            natural_cmp(
                &String::from_utf8_lossy(&a.name),
                &String::from_utf8_lossy(&b.name),
            )
            .then_with(|| a.name.cmp(&b.name))
        });
        Ok(Self { archive, pages })
    }

    pub(super) fn media(&self) -> Vec<u8> {
        self.pages
            .iter()
            .map(|page| u8::from(page.member.is_some()))
            .collect()
    }

    pub(super) fn read_page(
        &self,
        index: usize,
        target: RasterTarget,
        large: bool,
    ) -> Result<PageRaster> {
        let page = self.pages.get(index).ok_or(Error::Empty)?;
        let member = page.member.as_ref().ok_or(Error::UnsupportedPage)?;
        let size = member.wayfinder.uncompressed_size_hint();
        check_page_bytes(size)?;
        let compressed_size = member.wayfinder.compressed_size_hint();
        if compressed_size > MAX_COMPRESSED_PAGE_BYTES {
            return Err(DecoderLimit::CompressedPageBytes {
                bytes: compressed_size,
            }
            .into());
        }
        let entry = self
            .archive
            .get_entry(member.wayfinder)
            .map_err(|_| Error::Archive)?;
        if entry.compressed_data_range().1 > self.archive.directory_offset() {
            return Err(Error::Archive);
        }
        let mut buffer = vec![0; 2 * usize::from(u16::MAX)];
        let local = entry
            .local_header(&mut buffer)
            .map_err(|_| Error::Archive)?;
        if local.file_path().as_ref() != page.name.as_ref()
            || local.flags() != member.flags
            || local.compression_method() != member.method
            || (!member.flags.has_data_descriptor()
                && (local.crc32() != member.crc
                    || local.compressed_size_hint() != member.wayfinder.compressed_size_hint()
                    || local.uncompressed_size_hint() != member.wayfinder.uncompressed_size_hint()))
        {
            return Err(Error::Archive);
        }
        let bytes = match member.method {
            CompressionMethod::STORE => {
                read_page_bytes(entry.verifying_reader(entry.reader()), size)
            }
            CompressionMethod::DEFLATE => read_page_bytes(
                entry.verifying_reader(DeflateDecoder::new(entry.reader())),
                size,
            ),
            _ => return Err(Error::Archive),
        }
        .map_err(|error| match error {
            Error::Io(_) => Error::Archive,
            other => other,
        })?;
        decode(bytes, target, large)
    }
}

fn safe_name(name: &[u8]) -> bool {
    let trimmed = name.strip_suffix(b"/").unwrap_or(name);
    !trimmed.is_empty()
        && !trimmed.iter().any(|&b| matches!(b, 0 | b'\\' | b':'))
        && trimmed
            .split(|&b| b == b'/')
            .all(|part| !matches!(part, b"" | b"." | b".."))
}

fn regular_size(file: &File) -> Result<u64> {
    let flags = fcntl_getfl(file).map_err(io::Error::from)?;
    let stat = fstat(file).map_err(io::Error::from)?;
    if flags.intersection(OFlags::RWMODE | OFlags::PATH) != OFlags::RDONLY
        || FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
    {
        return Err(Error::UnsafePath);
    }
    u64::try_from(stat.st_size).map_err(|_| Error::UnsafePath)
}

pub(super) fn read_image(mut file: File, target: RasterTarget, large: bool) -> Result<PageRaster> {
    let size = regular_size(&file)?;
    // The large worker can receive the descriptor after the first worker read it.
    file.rewind()?;
    decode(read_page_bytes(file, size)?, target, large)
}

fn check_page_bytes(bytes: u64) -> Result<()> {
    if bytes > MAX_PAGE_BYTES {
        return Err(DecoderLimit::PageBytes { bytes }.into());
    }
    Ok(())
}

fn read_page_bytes(mut reader: impl Read, size: u64) -> Result<Vec<u8>> {
    check_page_bytes(size)?;
    // Read only the advertised size plus a probe to detect surplus and finish ZIP verification.
    let mut bytes = vec![0; size as usize];
    reader.read_exact(&mut bytes)?;
    match reader.read(&mut [0])? {
        0 => Ok(bytes),
        _ if size == MAX_PAGE_BYTES => Err(DecoderLimit::PageStreamBytes.into()),
        _ => Err(io::Error::from(io::ErrorKind::InvalidData).into()),
    }
}

fn image_format(bytes: &[u8]) -> Result<ImageFormat> {
    ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| Error::Image)?
        .format()
        .filter(|format| {
            matches!(
                format,
                ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP | ImageFormat::Bmp
            )
        })
        .ok_or(Error::Image)
}

fn png_dimension_limit(bytes: &[u8]) -> Option<DecoderLimit> {
    // The PNG decoder validates the IHDR before returning its dimension error.
    // Read the measurements from that fixed header without processing further chunks.
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    DecoderLimit::for_dimensions(width, height)
}

fn decode(bytes: Vec<u8>, target: RasterTarget, large: bool) -> Result<PageRaster> {
    let format = image_format(&bytes)?;
    let mut probe = ImageReader::with_format(Cursor::new(bytes.as_slice()), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(STANDARD_IMAGE_ALLOCATION);
    if format == ImageFormat::Png {
        // PNG applies side limits before reading the remaining metadata.
        limits.max_image_width = Some(MAX_IMAGE_SIDE);
        limits.max_image_height = Some(MAX_IMAGE_SIDE);
    }
    probe.limits(limits.clone());
    let (width, height) = match probe.into_dimensions() {
        Ok(size) => size,
        Err(ImageError::Limits(limit))
            if format == ImageFormat::Png && limit.kind() == LimitErrorKind::DimensionError =>
        {
            return Err(png_dimension_limit(&bytes)
                .unwrap_or(DecoderLimit::ImageDimensionsUnknown)
                .into());
        }
        Err(error) => return Err(image_error(error)),
    };
    if width == 0 || height == 0 {
        return Err(Error::Image);
    }
    if let Some(limit) = DecoderLimit::for_dimensions(width, height) {
        return Err(limit.into());
    }
    let large_page = u64::from(width) * u64::from(height) > STANDARD_IMAGE_PIXELS;
    if large_page && !large {
        return Err(Error::LargeImage);
    }
    if large && !large_page {
        return Err(Error::Worker);
    }
    if large {
        limits.max_alloc = Some(LARGE_IMAGE_ALLOCATION);
    }
    let original = [width, height];
    if large
        && format == ImageFormat::Png
        && let Some(raster) = png_rows::decode(&bytes, original, target)?
    {
        return Ok(raster);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes.as_slice()), format);
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    reader.limits(limits);
    let image = reader.decode().map_err(|error| match image_error(error) {
        Error::DecoderLimit(DecoderLimit::ImageMemory) if large => {
            DecoderLimit::LargeImageMemory.into()
        }
        error => error,
    })?;
    drop(bytes);
    if [image.width(), image.height()] != original {
        return Err(Error::Image);
    }
    rasterize(image, format, target, large)
}

fn rasterize(
    image: DynamicImage,
    format: ImageFormat,
    target: RasterTarget,
    large: bool,
) -> Result<PageRaster> {
    let original = [image.width(), image.height()];
    let bounds = target.bounds_for(original);
    let scaler = target.scaler_for(original);
    // These codecs still decode a full frame. Feed it directly to the row
    // resizer so a second source-sized RGBA buffer never overlaps it.
    let (pixels, downsampler) = if large
        && matches!(format, ImageFormat::Jpeg | ImageFormat::WebP)
        && matches!(image.color(), ColorType::Rgb8 | ColorType::L8)
        && (original[0] > bounds[0] || original[1] > bounds[1])
    {
        let channels = usize::from(image.color().channel_count());
        let mut rows = image
            .as_bytes()
            .chunks_exact(original[0] as usize * channels);
        let output = fitted_dimensions(original, bounds);
        let pixels = scaler.resize_scanlines(original, output, |dest| {
            expand_row(rows.next().ok_or(Error::Image)?, channels, dest)
        })?;
        (pixels, Some(scaler))
    } else {
        scale_to_fit(image.into_rgba8(), bounds, scaler, large)
    };
    Ok(PageRaster {
        pixels,
        original,
        downsampler,
    })
}

fn expand_row(samples: &[u8], channels: usize, dest: &mut [u8]) -> Result<()> {
    let (pixels, remainder) = dest.as_chunks_mut::<4>();
    if !remainder.is_empty()
        || !(1..=4).contains(&channels)
        || samples.len() != pixels.len() * channels
    {
        return Err(Error::Image);
    }
    if channels == 4 {
        dest.copy_from_slice(samples);
        return Ok(());
    }
    for (input, pixel) in samples.chunks_exact(channels).zip(pixels) {
        *pixel = match input {
            [l] => [*l, *l, *l, 255],
            [l, a] => [*l, *l, *l, *a],
            [r, g, b] => [*r, *g, *b, 255],
            _ => return Err(Error::Image),
        };
    }
    Ok(())
}

fn image_error(error: ImageError) -> Error {
    match error {
        ImageError::Limits(limit) if limit.kind() == LimitErrorKind::InsufficientMemory => {
            DecoderLimit::ImageMemory.into()
        }
        ImageError::Limits(limit) if limit.kind() == LimitErrorKind::DimensionError => {
            DecoderLimit::ImageDimensionsUnknown.into()
        }
        _ => Error::Image,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comic::Scaler;

    #[test]
    fn large_jpeg_and_webp_rows_preserve_pixels_and_filter_labels() {
        let sample = image::RgbaImage::from_fn(59, 83, |x, y| {
            image::Rgba([x as u8 * 3, y as u8 * 2, (x ^ y) as u8, (x * y) as u8])
        });
        let source = DynamicImage::ImageRgba8(sample);
        for (format, image) in [
            (ImageFormat::Jpeg, DynamicImage::ImageRgb8(source.to_rgb8())),
            (
                ImageFormat::Jpeg,
                DynamicImage::ImageLuma8(source.to_luma8()),
            ),
            (ImageFormat::WebP, DynamicImage::ImageRgb8(source.to_rgb8())),
            (ImageFormat::WebP, source),
        ] {
            for scaler in Scaler::ALL {
                for bounds in [[59, 83], [58, 82], [19, 25], [1, 1]] {
                    let target = RasterTarget::Viewport {
                        bounds,
                        max_side: 8192,
                        scaler,
                    };
                    let page = rasterize(image.clone(), format, target, true).expect("rasterize");
                    let (reference, filter) = scale_to_fit(image.to_rgba8(), bounds, scaler, true);
                    assert_eq!(page.original, [59, 83]);
                    assert_eq!(page.downsampler, filter);
                    assert_eq!(page.pixels, reference, "{format:?} {scaler:?} {bounds:?}");
                }
            }
        }
    }

    #[test]
    fn reject_incomplete_or_extra_row_samples() {
        for channels in 1..=4 {
            for len in [2 * channels - 1, 2 * channels + 1] {
                assert!(matches!(
                    expand_row(&[0; 9][..len], channels, &mut [0; 8]),
                    Err(Error::Image)
                ));
            }
        }
    }

    #[test]
    fn accepts_only_read_only_regular_file_descriptors() {
        let directory = tempfile::tempdir().expect("create fixture directory");
        let path = directory.path().join("page");
        std::fs::write(&path, b"page").expect("write fixture");
        let read_only = File::open(&path).expect("open read-only fixture");
        assert_eq!(regular_size(&read_only).expect("regular file size"), 4);

        for mode in [OFlags::RDWR, OFlags::WRONLY, OFlags::PATH] {
            let descriptor = rustix::fs::open(&path, mode, rustix::fs::Mode::empty())
                .expect("open fixture with unsuitable flags");
            assert!(matches!(
                regular_size(&File::from(descriptor)),
                Err(Error::UnsafePath)
            ));
        }
        let directory = File::open(directory.path()).expect("open directory");
        assert!(matches!(regular_size(&directory), Err(Error::UnsafePath)));
    }
}
