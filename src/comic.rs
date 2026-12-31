use crate::{
    Error, Result,
    decoder::{PageCancel, Worker},
};
use image::RgbaImage;
use rustix::{
    fd::AsFd,
    fs::{CWD, Dir, FileType, Mode, OFlags, ResolveFlags, openat, openat2},
    io::Errno,
};
use std::{
    borrow::Cow,
    cmp::Ordering,
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Component, Path, PathBuf},
    sync::Mutex,
};

pub const MAX_PAGE_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const STANDARD_IMAGE_PIXELS: u64 = 32 * 1024 * 1024;
pub const MAX_IMAGE_PIXELS: u64 = 9_000 * 13_500;
pub const MAX_IMAGE_SIDE: u32 = 32_768;
pub const MAX_RASTER_SIDE: u32 = 8192;
pub const COVER_SIDE: u32 = 192;
pub const MAX_ARCHIVE_ENTRIES: usize = 20_000;
pub const MAX_PAGES: usize = 10_000;

mod scale;
pub use scale::Scaler;

pub struct PageRaster {
    pub pixels: RgbaImage,
    pub original: [u32; 2],
    pub downsampler: Option<Scaler>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RasterTarget {
    Fit([u32; 2]),
    Viewport {
        bounds: [u32; 2],
        max_side: u32,
        scaler: Scaler,
    },
}

impl RasterTarget {
    pub(crate) fn valid(self) -> bool {
        let side_valid = |value| (1..=MAX_RASTER_SIDE).contains(&value);
        match self {
            Self::Fit(bounds) => bounds.into_iter().all(side_valid),
            Self::Viewport {
                bounds, max_side, ..
            } => {
                side_valid(max_side)
                    && bounds
                        .into_iter()
                        .all(|value| (1..=max_side).contains(&value))
            }
        }
    }

    pub fn bounds_for(self, [width, height]: [u32; 2]) -> [u32; 2] {
        let tall_strip = height / width.max(1) >= 3;
        match self {
            Self::Viewport { max_side, .. } if tall_strip => [max_side; 2],
            Self::Fit(bounds) | Self::Viewport { bounds, .. } => bounds,
        }
    }

    pub fn scaler_for(self, original: [u32; 2]) -> Scaler {
        match self {
            Self::Viewport {
                max_side, scaler, ..
            } if self.bounds_for(original) != [max_side; 2] => scaler,
            _ => Scaler::Triangle,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageRead {
    Read,
    Retry,
    Background,
    VisibleCover,
}

#[derive(Debug)]
enum Source {
    Folder {
        directory: File,
        pages: Vec<(OsString, FileStamp)>,
    },
    Archive {
        file: File,
        stamp: FileStamp,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FileStamp {
    device: u64,
    inode: u64,
    bytes: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileStamp {
    pub(crate) fn new(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            bytes: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    pub(crate) fn verify(self, file: &File) -> Result<()> {
        if self != Self::new(&file.metadata()?) {
            return Err(Error::SourceChanged);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Comic {
    pub path: PathBuf,
    media: Vec<bool>,
    supported_pages: Vec<usize>,
    skip_unsupported_media: bool,
    source: Source,
    executable: PathBuf,
    worker: Mutex<Option<Worker>>,
}

pub(crate) fn default_decoder() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("lanreading-decoder"))
}

pub fn image_path(path: &Path) -> bool {
    media_support(path) == Some(true)
}

fn media_support(path: &Path) -> Option<bool> {
    match extension(path).as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "bmp" => Some(true),
        "gif" | "apng" | "avif" | "heic" | "heif" | "jxl" | "tif" | "tiff" | "svg" | "mp4"
        | "m4v" | "webm" | "mov" | "mkv" | "avi" => Some(false),
        _ => None,
    }
}

pub fn archive_path(path: &Path) -> bool {
    matches!(extension(path).as_str(), "cbz" | "zip" | "cbr" | "rar")
}

pub fn rar_path(path: &Path) -> bool {
    matches!(extension(path).as_str(), "cbr" | "rar")
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub fn visible_media(name: &str) -> Option<bool> {
    if name
        .split('/')
        .any(|p| p.starts_with('.') || p == "__MACOSX")
    {
        return None;
    }
    media_support(Path::new(name))
}

impl Comic {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_decoder(path, &default_decoder()?)
    }

    pub fn open_with_decoder(path: &Path, executable: &Path) -> Result<Self> {
        let file = open_at(rustix::fs::CWD, path, FILE_FLAGS)?;
        Self::from_file(canonical_identity(path, &file)?, file, executable)
    }

    pub(crate) fn open_in_library(root: &Path, path: &Path, executable: &Path) -> Result<Self> {
        let relative = path.strip_prefix(root).map_err(|_| Error::UnsafePath)?;
        let mut directory = reopen_library_root(root)?;
        let mut components = relative.components().peekable();
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                return Err(Error::UnsafePath);
            };
            if components.peek().is_none() {
                let file = open_at(&directory, Path::new(name), FILE_FLAGS)?;
                return Self::from_file(path.to_path_buf(), file, executable);
            }
            directory = open_at(&directory, Path::new(name), DIRECTORY_FLAGS)?;
        }
        Self::from_file(path.to_path_buf(), directory, executable)
    }

    pub(crate) fn from_file(path: PathBuf, file: File, executable: &Path) -> Result<Self> {
        let metadata = file.metadata()?;
        // All retries, covers and large pages must use the same archive format.
        // A directory named something.cbr is still a folder of images.
        let executable = if metadata.is_file() && rar_path(&path) {
            executable.with_file_name("lanreading-rar")
        } else {
            executable.to_path_buf()
        };
        let (source, media, worker) = if metadata.is_dir() {
            let mut pages = Vec::new();
            let entries = Dir::read_from(&file).map_err(io::Error::from)?;
            for (count, entry) in entries.enumerate() {
                if count >= MAX_ARCHIVE_ENTRIES {
                    return Err(Error::Limit("too many folder entries"));
                }
                let entry = entry.map_err(io::Error::from)?;
                let name = OsStr::from_bytes(entry.file_name().to_bytes());
                if matches!(entry.file_type(), FileType::RegularFile | FileType::Unknown)
                    && visible_media(&name.to_string_lossy()).is_some()
                {
                    if pages.len() == MAX_PAGES {
                        return Err(Error::Limit("more than 10,000 pages"));
                    }
                    let page = open_at(&file, Path::new(name), METADATA_FLAGS)?;
                    let metadata = page.metadata()?;
                    if metadata.is_file() {
                        pages.push((name.to_owned(), FileStamp::new(&metadata)));
                    }
                }
            }
            pages.sort_by(|(a, _), (b, _)| {
                natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()).then_with(|| a.cmp(b))
            });
            let media = pages
                .iter()
                .map(|(name, _)| image_path(Path::new(name)))
                .collect();
            (
                Source::Folder {
                    directory: file,
                    pages,
                },
                media,
                None,
            )
        } else if metadata.is_file() && archive_path(&path) {
            let stamp = FileStamp::new(&metadata);
            let mut worker = Worker::start(&executable)?;
            let media = worker.open_archive(&file);
            stamp.verify(&file)?;
            (Source::Archive { file, stamp }, media?, Some(worker))
        } else {
            return Err(Error::Unsupported);
        };
        let supported_pages: Vec<_> = media
            .iter()
            .enumerate()
            .filter_map(|(index, &supported)| supported.then_some(index))
            .collect();
        if supported_pages.is_empty() {
            return Err(Error::Empty);
        }
        Ok(Self {
            path,
            media,
            supported_pages,
            skip_unsupported_media: true,
            source,
            executable,
            worker: Mutex::new(worker),
        })
    }

    pub fn set_skip_unsupported_media(&mut self, skip: bool) {
        self.skip_unsupported_media = skip;
    }

    pub fn changes_page_list(&self, skip: bool) -> bool {
        self.skip_unsupported_media != skip && self.supported_pages.len() != self.media.len()
    }

    pub fn page_count(&self) -> usize {
        if self.skip_unsupported_media {
            self.supported_pages.len()
        } else {
            self.source_page_count()
        }
    }

    pub fn source_page_count(&self) -> usize {
        self.media.len()
    }

    pub fn source_page(&self, index: usize) -> usize {
        if self.skip_unsupported_media {
            self.supported_pages[index]
        } else {
            index
        }
    }

    pub fn index_for_source_page(&self, page: usize) -> usize {
        if self.skip_unsupported_media {
            self.supported_index_at(page)
        } else {
            page.min(self.source_page_count() - 1)
        }
    }

    // Reading progress is indexed by supported pages, including in older profiles.
    pub fn saved_page(&self, index: usize) -> usize {
        self.supported_index_at(self.source_page(index))
    }

    fn supported_index_at(&self, source_page: usize) -> usize {
        self.supported_pages
            .partition_point(|&page| page < source_page)
            .min(self.supported_pages.len() - 1)
    }

    pub fn index_for_saved_page(&self, index: usize) -> usize {
        let index = index.min(self.supported_pages.len() - 1);
        if self.skip_unsupported_media {
            index
        } else {
            self.supported_pages[index]
        }
    }

    pub fn page_file_path(&self, index: usize) -> Cow<'_, Path> {
        match &self.source {
            Source::Folder { pages, .. } if index < self.page_count() => {
                Cow::Owned(self.path.join(&pages[self.source_page(index)].0))
            }
            _ => Cow::Borrowed(&self.path),
        }
    }

    pub fn read_cover(&self) -> Result<PageRaster> {
        self.preload_page_raster(
            self.index_for_saved_page(0),
            RasterTarget::Fit([COVER_SIDE; 2]),
        )
    }

    /// Retry a visible cover with the same size checks as Reader. Both the
    /// regular probe and the temporary large decoder can be interrupted.
    pub fn read_visible_cover(&self, cancel: &PageCancel) -> Result<PageRaster> {
        self.render_page(
            self.index_for_saved_page(0),
            RasterTarget::Fit([COVER_SIDE; 2]),
            PageRead::VisibleCover,
            Some(cancel),
        )
    }

    /// Background requests stop at the regular worker's size check. Reader
    /// can retry a deferred page with read_page_raster when it becomes visible.
    pub fn preload_page_raster(&self, index: usize, target: RasterTarget) -> Result<PageRaster> {
        self.render_page(index, target, PageRead::Background, None)
    }

    /// Let Reader interrupt this background request without affecting the
    /// next page. A cancelled preload is neither a page error nor a size probe.
    pub fn interruptible_preload(
        &self,
        index: usize,
        target: RasterTarget,
        cancel: &PageCancel,
    ) -> Result<PageRaster> {
        self.render_page(index, target, PageRead::Background, Some(cancel))
    }

    pub fn read_page(&self, index: usize) -> Result<RgbaImage> {
        self.read_page_fitted(index, [MAX_RASTER_SIDE; 2])
            .map(|page| page.pixels)
    }

    pub fn read_page_fitted(&self, index: usize, bounds: [u32; 2]) -> Result<PageRaster> {
        self.read_page_raster(index, RasterTarget::Fit(bounds))
    }

    pub fn read_page_raster(&self, index: usize, target: RasterTarget) -> Result<PageRaster> {
        self.render_page(index, target, PageRead::Read, None)
    }

    pub fn retry_page_raster(&self, index: usize, target: RasterTarget) -> Result<PageRaster> {
        self.render_page(index, target, PageRead::Retry, None)
    }

    /// A cancelled large decode returns LargeImage so Reader can defer it.
    /// Foreground reads on the shared worker are never interrupted.
    pub fn read_interruptible_page(
        &self,
        index: usize,
        target: RasterTarget,
        cancel: &PageCancel,
    ) -> Result<PageRaster> {
        self.render_page(index, target, PageRead::Read, Some(cancel))
    }

    fn render_page(
        &self,
        index: usize,
        target: RasterTarget,
        mode: PageRead,
        cancel: Option<&PageCancel>,
    ) -> Result<PageRaster> {
        if index >= self.page_count() {
            return Err(Error::Empty);
        }
        if !target.valid() {
            return Err(Error::Limit("invalid page raster bounds"));
        }
        let index = self.source_page(index);
        if !self.media[index] {
            return Err(Error::UnsupportedPage);
        }
        let folder_page;
        let (file, stamp) = match &self.source {
            Source::Folder { directory, pages } => {
                let (name, stamp) = &pages[index];
                folder_page = match open_at(directory, Path::new(name), FILE_FLAGS) {
                    Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                        return Err(Error::SourceChanged);
                    }
                    result => result?,
                };
                if !folder_page.metadata()?.is_file() {
                    return Err(Error::UnsafePath);
                }
                (&folder_page, *stamp)
            }
            Source::Archive { file, stamp } => (file, *stamp),
        };
        let archive = matches!(self.source, Source::Archive { .. });
        let mut worker = self.worker.lock().map_err(|_| Error::Worker)?;
        stamp.verify(file)?;
        // A cancelled preload discards its worker. Rebuild the archive index
        // from the original descriptor and check it before using page indices.
        if worker.is_none() || mode == PageRead::Retry {
            let mut replacement = Worker::start(&self.executable)?;
            if archive {
                self.load_archive(&mut replacement, file, stamp)?;
            }
            *worker = Some(replacement);
        }
        let read = |decoder: &mut Worker| {
            if archive {
                decoder.archive_page(index, target)
            } else {
                decoder.image_file(file, target)
            }
        };
        let result = match (mode, cancel) {
            (PageRead::Background | PageRead::VisibleCover, Some(cancel)) => {
                cancel.preload(&mut worker, read)
            }
            _ => read(worker.as_mut().ok_or(Error::Worker)?),
        };
        if !archive && matches!(result, Err(Error::DecoderReply)) {
            *worker = None;
        }
        let result = if mode == PageRead::Background {
            result
        } else {
            Worker::retry_large(result, &self.executable, cancel, |decoder| {
                stamp.verify(file)?;
                if archive {
                    self.load_archive(decoder, file, stamp)?;
                }
                read(decoder)
            })
        };
        stamp.verify(file)?;
        result
    }

    fn load_archive(&self, worker: &mut Worker, file: &File, stamp: FileStamp) -> Result<()> {
        let pages = worker.open_archive(file);
        stamp.verify(file)?;
        if pages? != self.media {
            return Err(Error::DecoderReply);
        }
        Ok(())
    }
}

pub(crate) const FILE_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

pub(crate) const DIRECTORY_FLAGS: OFlags = FILE_FLAGS.union(OFlags::DIRECTORY);
pub(crate) const METADATA_FLAGS: OFlags =
    OFlags::PATH.union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

pub(crate) fn reopen_library_root(path: &Path) -> Result<File> {
    if !path.is_absolute() {
        return Err(Error::UnsafePath);
    }
    let fd = openat2(
        CWD,
        path,
        DIRECTORY_FLAGS,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|error| match error {
        Errno::LOOP => Error::UnsafePath,
        other => io::Error::from(other).into(),
    })?;
    crate::flatpak::require_read_only(&fd)?;
    Ok(fd.into())
}

pub(crate) fn open_at(directory: impl AsFd, path: &Path, flags: OFlags) -> Result<File> {
    match openat(directory, path, flags, Mode::empty()) {
        Ok(fd) => {
            crate::flatpak::require_read_only(&fd)?;
            Ok(fd.into())
        }
        Err(Errno::LOOP) => Err(Error::UnsafePath),
        Err(error) => Err(io::Error::from(error).into()),
    }
}

pub(crate) fn canonical_identity(path: &Path, file: &File) -> Result<PathBuf> {
    let path = path.canonicalize()?;
    let named = fs::symlink_metadata(&path)?;
    let opened = file.metadata()?;
    if (named.dev(), named.ino()) != (opened.dev(), opened.ino()) {
        return Err(Error::UnsafePath);
    }
    Ok(path)
}

/// Numeric ordering without parsing digit sequences into bounded integers.
pub fn natural_cmp(left: &str, right: &str) -> Ordering {
    let a = left.to_lowercase();
    let b = right.to_lowercase();
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    while !a.is_empty() && !b.is_empty() {
        let order = if a[0].is_ascii_digit() && b[0].is_ascii_digit() {
            let ac = a.iter().take_while(|v| v.is_ascii_digit()).count();
            let bc = b.iter().take_while(|v| v.is_ascii_digit()).count();
            let az = a[..ac].iter().take_while(|&&v| v == b'0').count();
            let bz = b[..bc].iter().take_while(|&&v| v == b'0').count();
            let an = &a[az..ac];
            let bn = &b[bz..bc];
            let order = an.len().cmp(&bn.len()).then_with(|| an.cmp(bn));
            a = &a[ac..];
            b = &b[bc..];
            order
        } else {
            let order = a[0].cmp(&b[0]);
            a = &a[1..];
            b = &b[1..];
            order
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len()).then_with(|| left.cmp(right))
}

/// Preserve the aspect ratio when reducing an image for the renderer.
pub fn scale_to_max_side(image: RgbaImage, max_side: u32) -> RgbaImage {
    scale_to_fit(image, [max_side.max(1); 2], Scaler::Triangle, false).0
}

pub fn fitted_dimensions([width, height]: [u32; 2], [max_width, max_height]: [u32; 2]) -> [u32; 2] {
    let scale = (f64::from(max_width) / f64::from(width))
        .min(f64::from(max_height) / f64::from(height))
        .min(1.0);
    [
        (f64::from(width) * scale).max(1.0) as u32,
        (f64::from(height) * scale).max(1.0) as u32,
    ]
}

pub(crate) fn scale_to_fit(
    image: RgbaImage,
    bounds: [u32; 2],
    scaler: Scaler,
    large: bool,
) -> (RgbaImage, Option<Scaler>) {
    let original = [image.width(), image.height()];
    let [width, height] = fitted_dimensions(original, bounds);
    if [width, height] == original {
        (image, None)
    } else {
        (scaler.resize(&image, width, height, large), Some(scaler))
    }
}
