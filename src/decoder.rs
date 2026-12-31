use crate::{
    Error, Result,
    comic::{
        MAX_IMAGE_PIXELS, MAX_IMAGE_SIDE, MAX_PAGE_BYTES, MAX_PAGES, MAX_RASTER_SIDE, PageRaster,
        RasterTarget, STANDARD_IMAGE_PIXELS, Scaler, fitted_dimensions,
    },
};
use image::{
    RgbaImage,
    error::{LimitError, LimitErrorKind},
};
use rustix::{
    fd::{AsFd, OwnedFd},
    net::{
        RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
    },
};
use std::{
    fs::File,
    io::{self, IoSlice, IoSliceMut, Read, Write},
    mem::MaybeUninit,
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

mod archive;
mod sandbox;

pub use archive::{MAX_METADATA_BYTES, safe_name};

/// Archive implementations run only inside the restricted decoder process.
pub trait ArchiveDecoder: Sized {
    fn open(file: File, size: u64) -> Result<Self>;
    fn media(&self) -> Vec<u8>;
    fn read_page(&mut self, index: usize, target: RasterTarget, large: bool) -> Result<PageRaster>;
}

/// Use the same bounded read, size check and image decoder for both archive formats.
pub fn decode_member(
    reader: impl Read,
    size: u64,
    target: RasterTarget,
    large: bool,
) -> Result<PageRaster> {
    let bytes = archive::read_page_bytes(reader, size).map_err(|error| match error {
        Error::Io(_) => Error::Archive,
        other => other,
    })?;
    archive::decode(bytes, target, large)
}

pub const MAX_RAR_BYTES: u64 = 8 * 1024 * MIB;

/// The converter receives only the read-only archive and an unnamed output file.
pub fn restrict_converter() -> Result<u64> {
    rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))
        .map_err(|_| Error::Sandbox)?;
    let input = std::io::stdin();
    let size = archive::regular_size(&input)?;
    crate::flatpak::require_read_only(&input)?;
    sandbox::limit(rustix::process::Resource::Fsize, MAX_RAR_BYTES)?;
    sandbox::limit(rustix::process::Resource::Cpu, 300)?;
    sandbox::restrict(WORKER_DATA_LIMIT)?;
    Ok(size)
}

const OPEN_ARCHIVE: u8 = 1;
const READ_PAGE: u8 = 2;
const DECODE_IMAGE: u8 = 3;
const READY: u8 = 0;
const SANDBOX_REJECTED: u8 = 1;
const LARGE_IMAGE_REQUIRED: u8 = 17;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);
const LARGE_RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);
const MIB: u64 = 1024 * 1024;
const MAX_COMPRESSED_PAGE_BYTES: u64 = 64 * MIB;
pub(crate) const WORKER_DATA_LIMIT: u64 = 512 * MIB;
const LARGE_WORKER_DATA_LIMIT: u64 = 2 * 1024 * MIB;
static LARGE_DECODE: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecoderLimit {
    #[error("The archive contains more than 20,000 entries.")]
    ArchiveEntries,
    #[error("The archive index is larger than 32 MiB.")]
    ArchiveIndex,
    #[error("The RAR archive declares more than 8 GiB of contents.")]
    RarContents,
    #[error("The archive contains more than 10,000 image pages.")]
    PageCount,
    #[error("Image page file is {} > {} MiB limit.", mib(*.bytes), MAX_PAGE_BYTES / MIB)]
    PageBytes { bytes: u64 },
    #[error("Compressed archive page is {} > {} MiB limit.", mib(*.bytes), MAX_COMPRESSED_PAGE_BYTES / MIB)]
    CompressedPageBytes { bytes: u64 },
    #[error("{}", image_dimensions_message(*.width, *.height))]
    ImageDimensions { width: u32, height: u32 },
    #[error(
        "The image library rejected the dimensions and reported “{}”.",
        LimitError::from_kind(LimitErrorKind::DimensionError)
    )]
    ImageDimensionsUnknown,
    #[error("Decoding an image exceeds the 256 MiB allocation limit.")]
    ImageMemory,
    #[error("Decoding this page exceeds the 1 GiB image-library allocation limit.")]
    LargeImageMemory,
    #[error("The image page stream exceeds the {} MiB limit.", MAX_PAGE_BYTES / MIB)]
    PageStreamBytes,
}

fn mib(bytes: u64) -> String {
    let whole = bytes / MIB;
    let remainder = bytes % MIB;
    let hundredths = remainder * 100 / MIB;
    match (remainder, hundredths) {
        (0, _) => format!("{whole} MiB"),
        (1, 0) => format!("{whole} MiB + 1 byte"),
        (extra, 0) => format!("{whole} MiB + {extra} bytes"),
        _ => format!("{whole}.{hundredths:02} MiB"),
    }
}

fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            result.push(',');
        }
        result.push(digit);
    }
    result
}

fn image_dimensions_message(width: u32, height: u32) -> String {
    let [width, height] = [width, height].map(u64::from);
    let image = format!("Image ({} × {} px)", grouped(width), grouped(height));
    let pixels = width * height;
    if pixels > MAX_IMAGE_PIXELS {
        format!(
            "{image} contains {} pixels > {} pixel limit.",
            grouped(pixels),
            grouped(MAX_IMAGE_PIXELS)
        )
    } else {
        format!(
            "{image} exceeds the {} px limit per side.",
            grouped(u64::from(MAX_IMAGE_SIDE))
        )
    }
}

impl DecoderLimit {
    fn for_dimensions(width: u32, height: u32) -> Option<Self> {
        (width != 0
            && height != 0
            && (width > MAX_IMAGE_SIDE
                || height > MAX_IMAGE_SIDE
                || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS))
            .then_some(Self::ImageDimensions { width, height })
    }

    fn wire(self) -> (u8, Option<u64>) {
        match self {
            Self::ArchiveEntries => (7, None),
            Self::ArchiveIndex => (8, None),
            Self::PageCount => (9, None),
            Self::PageBytes { bytes } => (10, Some(bytes)),
            Self::CompressedPageBytes { bytes } => (11, Some(bytes)),
            Self::ImageDimensions { width, height } => {
                (12, Some(u64::from(width) | (u64::from(height) << 32)))
            }
            Self::ImageDimensionsUnknown => (13, None),
            Self::ImageMemory => (14, None),
            Self::PageStreamBytes => (15, None),
            Self::LargeImageMemory => (18, None),
            Self::RarContents => (20, None),
        }
    }

    fn read(status: u8, reply: &mut Reply<'_>) -> Result<Self> {
        Ok(match status {
            7 => Self::ArchiveEntries,
            8 => Self::ArchiveIndex,
            9 => Self::PageCount,
            10 => Self::PageBytes {
                bytes: reply.over_limit(MAX_PAGE_BYTES)?,
            },
            11 => Self::CompressedPageBytes {
                bytes: reply.over_limit(MAX_COMPRESSED_PAGE_BYTES)?,
            },
            12 => {
                Self::for_dimensions(reply.number()?, reply.number()?).ok_or(Error::DecoderReply)?
            }
            13 => Self::ImageDimensionsUnknown,
            14 => Self::ImageMemory,
            15 => Self::PageStreamBytes,
            18 => Self::LargeImageMemory,
            20 => Self::RarContents,
            _ => return Err(Error::DecoderReply),
        })
    }
}

/// A single Reader request may interrupt a background read on the shared
/// worker, or a temporary large worker. A completed preload must detach its
/// socket before the shared worker can service the next request.
#[derive(Default)]
pub struct PageCancel(Mutex<CancelState>);

#[derive(Default)]
enum CancelState {
    #[default]
    Pending,
    Attached(UnixStream),
    Cancelled,
}

impl PageCancel {
    pub fn cancel(&self) {
        let mut state = self.0.lock().unwrap_or_else(|err| err.into_inner());
        if let CancelState::Attached(socket) =
            std::mem::replace(&mut *state, CancelState::Cancelled)
        {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    fn attach(&self, socket: &UnixStream) -> Result<()> {
        let mut state = self.0.lock().map_err(|_| Error::Worker)?;
        match *state {
            CancelState::Pending => {
                *state = CancelState::Attached(socket.try_clone()?);
                Ok(())
            }
            CancelState::Cancelled => Err(Error::PreloadCancelled),
            CancelState::Attached(_) => Err(Error::Worker),
        }
    }

    pub(crate) fn preload(
        &self,
        slot: &mut Option<Worker>,
        read: impl FnOnce(&mut Worker) -> Result<PageRaster>,
    ) -> Result<PageRaster> {
        let worker = slot.as_mut().ok_or(Error::Worker)?;
        self.attach(&worker.socket)?;
        let result = read(worker);
        let mut state = self.0.lock().map_err(|_| Error::Worker)?;
        if matches!(*state, CancelState::Cancelled) {
            drop(state);
            // shutdown affects all copies of the socket, even when the last
            // reply bytes raced cancellation. Never reuse it for another page.
            *slot = None;
            if matches!(result, Err(Error::DecoderReply)) {
                return Err(Error::PreloadCancelled);
            }
        } else {
            *state = CancelState::Pending;
        }
        result
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(
            *self.0.lock().unwrap_or_else(|err| err.into_inner()),
            CancelState::Cancelled
        )
    }
}

#[derive(Debug)]
pub(crate) struct Worker {
    socket: UnixStream,
    child: Option<Child>,
    timeout: Duration,
    large: bool,
}

impl Worker {
    pub(crate) fn start(executable: &Path) -> Result<Self> {
        Self::start_worker(executable, false, None)
    }

    fn start_worker(executable: &Path, large: bool, cancel: Option<&PageCancel>) -> Result<Self> {
        let (socket, peer) = UnixStream::pair().map_err(|_| Error::DecoderLaunch)?;
        if let Some(cancel) = cancel {
            cancel.attach(&socket)?;
        }
        socket
            .set_write_timeout(Some(RESPONSE_TIMEOUT))
            .map_err(|_| Error::DecoderLaunch)?;
        let stdin = OwnedFd::from(peer.try_clone().map_err(|_| Error::DecoderLaunch)?);
        let stdout = OwnedFd::from(peer);
        let mut command = Command::new(executable);
        if large {
            command.arg("--large-image");
        }
        command
            .env_clear()
            .stdin(Stdio::from(stdin))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::null());
        if let Some(allocator) = std::env::var_os("LD_PRELOAD").filter(|value| !value.is_empty()) {
            command.env("LD_PRELOAD", allocator);
        }
        let child = command.spawn().map_err(|_| Error::DecoderLaunch)?;
        // Command retains its configured standard I/O for subsequent spawns.
        // Drop the parent-side copies so a child exit immediately signals EOF.
        drop(command);
        let mut worker = Self {
            socket,
            child: Some(child),
            timeout: if large {
                LARGE_RESPONSE_TIMEOUT
            } else {
                RESPONSE_TIMEOUT
            },
            large,
        };
        match worker.reply().byte() {
            Ok(READY) => Ok(worker),
            Ok(SANDBOX_REJECTED) => Err(Error::Sandbox),
            _ => Err(Error::DecoderStartup),
        }
    }

    pub(crate) fn retry_large(
        result: Result<PageRaster>,
        executable: &Path,
        cancel: Option<&PageCancel>,
        read: impl FnOnce(&mut Self) -> Result<PageRaster>,
    ) -> Result<PageRaster> {
        if !matches!(result, Err(Error::LargeImage)) {
            return result;
        }
        // Keep the higher memory budget in a separate worker for one page.
        let _permit = LARGE_DECODE.lock().map_err(|_| Error::Worker)?;
        let response =
            Self::start_worker(executable, true, cancel).and_then(|mut worker| read(&mut worker));
        // A cancelled request remains eligible for a later read. Real sandbox,
        // source and format failures must keep their original meaning.
        if matches!(
            response,
            Err(Error::DecoderReply | Error::DecoderStartup | Error::PreloadCancelled)
        ) && cancel.is_some_and(PageCancel::is_cancelled)
        {
            return Err(Error::LargeImage);
        }
        response
    }

    pub(crate) fn open_archive(&mut self, file: &File) -> Result<Vec<bool>> {
        self.exchange(|worker| {
            worker.send_file(OPEN_ARCHIVE, file)?;
            let mut reply = worker.reply();
            reply.status(false)?;
            let pages = reply.number()? as usize;
            if !(1..=MAX_PAGES).contains(&pages) {
                return Err(Error::DecoderReply);
            }
            let mut media = vec![0; pages];
            reply
                .read_exact(&mut media)
                .map_err(|_| Error::DecoderReply)?;
            if !media.contains(&1) || media.iter().any(|&supported| supported > 1) {
                return Err(Error::DecoderReply);
            }
            Ok(media.into_iter().map(|supported| supported == 1).collect())
        })
    }

    pub(crate) fn archive_page(
        &mut self,
        index: usize,
        target: RasterTarget,
    ) -> Result<PageRaster> {
        self.exchange(|worker| {
            let mut request = [READ_PAGE; 5];
            request[1..].copy_from_slice(&(index as u32).to_le_bytes());
            worker.send(&request)?;
            worker.request_raster(target)
        })
    }

    pub(crate) fn image_file(&mut self, file: &File, target: RasterTarget) -> Result<PageRaster> {
        self.exchange(|worker| {
            worker.send_file(DECODE_IMAGE, file)?;
            worker.request_raster(target)
        })
    }

    fn exchange<T>(&mut self, request: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.child.is_none() {
            return Err(Error::DecoderReply);
        }
        let result = request(self);
        if matches!(result, Err(Error::DecoderReply)) {
            self.stop();
        }
        result
    }

    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.socket
            .write_all(bytes)
            .map_err(|_| Error::DecoderReply)
    }

    fn send_file(&self, request: u8, file: &File) -> Result<()> {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let fds = [file.as_fd()];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !ancillary.push(SendAncillaryMessage::ScmRights(&fds))
            || sendmsg(
                &self.socket,
                &[IoSlice::new(&[request])],
                &mut ancillary,
                SendFlags::NOSIGNAL,
            ) != Ok(1)
        {
            return Err(Error::DecoderReply);
        }
        Ok(())
    }

    fn request_raster(&mut self, target: RasterTarget) -> Result<PageRaster> {
        let ([width, height], tall_limit) = match target {
            RasterTarget::Fit(bounds) => (bounds, 0),
            RasterTarget::Viewport {
                bounds, max_side, ..
            } => (bounds, max_side),
        };
        for value in [width, height, tall_limit] {
            self.send(&value.to_le_bytes())?;
        }
        if let RasterTarget::Viewport { scaler, .. } = target {
            self.send(&[scaler as u8])?;
        }
        let large = self.large;
        let mut reply = self.reply();
        reply.status(!large)?;
        let original = [reply.number()?, reply.number()?];
        let area = u64::from(original[0]) * u64::from(original[1]);
        if original.contains(&0)
            || DecoderLimit::for_dimensions(original[0], original[1]).is_some()
            || (area > STANDARD_IMAGE_PIXELS) != large
        {
            return Err(Error::DecoderReply);
        }
        let bounds = target.bounds_for(original);
        let width = reply.number()?;
        let height = reply.number()?;
        if [width, height] != fitted_dimensions(original, bounds) {
            return Err(Error::DecoderReply);
        }
        let downsampler = if [width, height] == original {
            None
        } else {
            let scaler = Scaler::from_code(reply.byte()?).ok_or(Error::DecoderReply)?;
            if scaler != target.scaler_for(original) && scaler != Scaler::Triangle {
                return Err(Error::DecoderReply);
            }
            Some(scaler)
        };
        let size = pixel_bytes(width, height).ok_or(Error::DecoderReply)?;
        let mut pixels = vec![0; size];
        reply
            .read_exact(&mut pixels)
            .map_err(|_| Error::DecoderReply)?;
        let pixels = RgbaImage::from_raw(width, height, pixels).ok_or(Error::DecoderReply)?;
        Ok(PageRaster {
            pixels,
            original,
            downsampler,
        })
    }

    fn reply(&mut self) -> Reply<'_> {
        Reply {
            socket: &mut self.socket,
            deadline: Instant::now() + self.timeout,
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Reply<'a> {
    socket: &'a mut UnixStream,
    deadline: Instant,
}

impl Read for Reply<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.socket.set_read_timeout(Some(remaining))?;
        self.socket.read(buffer)
    }
}

impl Reply<'_> {
    fn byte(&mut self) -> Result<u8> {
        let mut byte = [0];
        self.read_exact(&mut byte)
            .map_err(|_| Error::DecoderReply)?;
        Ok(byte[0])
    }

    fn status(&mut self, allow_large_retry: bool) -> Result<()> {
        match self.byte()? {
            0 => Ok(()),
            1 => Err(Error::Archive),
            2 => Err(Error::Empty),
            3 => Err(Error::Image),
            5 => Err(Error::UnsafePath),
            16 => Err(Error::UnsupportedPage),
            19 => Err(Error::SolidRar),
            LARGE_IMAGE_REQUIRED if allow_large_retry => Err(Error::LargeImage),
            status => Err(DecoderLimit::read(status, self)?.into()),
        }
    }

    fn number(&mut self) -> Result<u32> {
        let mut bytes = [0; 4];
        self.read_exact(&mut bytes)
            .map_err(|_| Error::DecoderReply)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn over_limit(&mut self, limit: u64) -> Result<u64> {
        let mut bytes = [0; 8];
        self.read_exact(&mut bytes)
            .map_err(|_| Error::DecoderReply)?;
        let value = u64::from_le_bytes(bytes);
        if value <= limit {
            return Err(Error::DecoderReply);
        }
        Ok(value)
    }
}

fn pixel_bytes(width: u32, height: u32) -> Option<usize> {
    let valid_side = |side| (1..=MAX_RASTER_SIDE).contains(&side);
    (valid_side(width) && valid_side(height)).then(|| width as usize * height as usize * 4)
}

fn write_response<T>(
    output: &mut impl Write,
    result: Result<T>,
    success: impl FnOnce(&mut dyn Write, T) -> io::Result<()>,
) -> io::Result<()> {
    match result {
        Ok(value) => {
            output.write_all(&[0])?;
            success(output, value)?;
        }
        Err(Error::DecoderLimit(limit)) => {
            let (status, measure) = limit.wire();
            output.write_all(&[status])?;
            if let Some(value) = measure {
                output.write_all(&value.to_le_bytes())?;
            }
        }
        Err(error) => {
            let status = match error {
                Error::Archive => 1,
                Error::Empty => 2,
                Error::Image => 3,
                Error::UnsafePath => 5,
                Error::UnsupportedPage => 16,
                Error::SolidRar => 19,
                Error::LargeImage => LARGE_IMAGE_REQUIRED,
                _ => 6,
            };
            output.write_all(&[status])?;
        }
    }
    output.flush()
}

fn write_image(output: &mut dyn Write, raster: PageRaster) -> io::Result<()> {
    output.write_all(&raster.original[0].to_le_bytes())?;
    output.write_all(&raster.original[1].to_le_bytes())?;
    output.write_all(&raster.pixels.width().to_le_bytes())?;
    output.write_all(&raster.pixels.height().to_le_bytes())?;
    if let Some(scaler) = raster.downsampler {
        output.write_all(&[scaler as u8])?;
    }
    output.write_all(raster.pixels.as_raw())
}

fn read_target(input: &mut impl Read) -> Result<RasterTarget> {
    let mut words = [0; 3];
    for word in &mut words {
        let mut bytes = [0; 4];
        input.read_exact(&mut bytes)?;
        *word = u32::from_le_bytes(bytes);
    }
    let [width, height, tall_limit] = words;
    let bounds = [width, height];
    let target = match tall_limit {
        0 => RasterTarget::Fit(bounds),
        max_side @ 1..=MAX_RASTER_SIDE => {
            let mut code = [0];
            input.read_exact(&mut code)?;
            let scaler = Scaler::from_code(code[0]).ok_or(Error::Worker)?;
            RasterTarget::Viewport {
                bounds,
                max_side,
                scaler,
            }
        }
        _ => return Err(Error::Worker),
    };
    target.valid().then_some(target).ok_or(Error::Worker)
}

fn read_request(input: impl AsFd) -> Result<Option<(u8, Option<File>)>> {
    let mut tag = [0];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let result = recvmsg(
        input,
        &mut [IoSliceMut::new(&mut tag)],
        &mut ancillary,
        RecvFlags::CMSG_CLOEXEC,
    )
    .map_err(io::Error::from)?;
    if result.bytes == 0 {
        return Ok(None);
    }
    if result.bytes != 1 || result.flags.contains(ReturnFlags::CTRUNC) {
        return Err(Error::Worker);
    }
    let mut messages = ancillary.drain();
    let file = match messages.next() {
        Some(RecvAncillaryMessage::ScmRights(mut fds)) => {
            let fd = fds.next().ok_or(Error::Worker)?;
            if fds.next().is_some() {
                return Err(Error::Worker);
            }
            Some(File::from(fd))
        }
        Some(_) => return Err(Error::Worker),
        None => None,
    };
    if messages.next().is_some() {
        return Err(Error::Worker);
    }
    Ok(Some((tag[0], file)))
}

/// Worker entry point. No comic data is received before the sandbox is enforced.
pub fn serve(large: bool) -> Result<()> {
    serve_archive::<archive::Archive>(large)
}

pub fn serve_archive<A: ArchiveDecoder>(large: bool) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let data_limit = if large {
        LARGE_WORKER_DATA_LIMIT
    } else {
        WORKER_DATA_LIMIT
    };
    if let Err(error) = sandbox::restrict(data_limit) {
        // Report only the phase. The parent has not sent any comic data.
        let _ = output
            .write_all(&[SANDBOX_REJECTED])
            .and_then(|()| output.flush());
        return Err(error);
    }
    output.write_all(&[READY])?;
    output.flush()?;
    let mut archive = None;
    while let Some((tag, file)) = read_request(&input)? {
        match (tag, file) {
            (OPEN_ARCHIVE, Some(file)) if archive.is_none() => {
                let result = archive::regular_size(&file)
                    .and_then(|size| A::open(file, size))
                    .map(|opened| {
                        let media = opened.media();
                        archive = Some(opened);
                        media
                    });
                write_response(&mut output, result, |out, media| {
                    out.write_all(&(media.len() as u32).to_le_bytes())?;
                    out.write_all(&media)
                })?;
            }
            (READ_PAGE, None) => {
                let mut index = [0; 4];
                input.read_exact(&mut index)?;
                let target = read_target(&mut input)?;
                let result = archive.as_mut().ok_or(Error::Worker)?.read_page(
                    u32::from_le_bytes(index) as usize,
                    target,
                    large,
                );
                write_response(&mut output, result, write_image)?;
                if large {
                    break;
                }
            }
            (DECODE_IMAGE, Some(file)) if archive.is_none() => {
                let target = read_target(&mut input)?;
                let result = archive::read_image(file, target, large);
                write_response(&mut output, result, write_image)?;
                if large {
                    break;
                }
            }
            _ => return Err(Error::Worker),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    fn worker_script(script: &str) -> tempfile::TempPath {
        let mut file = tempfile::NamedTempFile::new().expect("create decoder fixture");
        writeln!(file, "#!/bin/sh\nset -eu\n{script}").expect("write decoder fixture");
        fs::set_permissions(file.path(), Permissions::from_mode(0o700))
            .expect("make decoder fixture executable");
        file.into_temp_path()
    }

    fn reply_script(bytes: impl IntoIterator<Item = u8>) -> String {
        let bytes: String = bytes
            .into_iter()
            .map(|byte| format!("\\{byte:03o}"))
            .collect();
        format!("printf '{bytes}'")
    }

    #[test]
    fn rejects_raster_limits_above_the_supported_range() {
        let request = [16, 16, u32::MAX].map(u32::to_le_bytes).concat();
        assert!(matches!(
            read_target(&mut request.as_slice()),
            Err(Error::Worker)
        ));
    }

    #[test]
    fn decoder_startup_errors_distinguish_launch_policy_and_unexpected_exit() {
        let directory = tempfile::tempdir().expect("create fixture directory");
        assert!(matches!(
            Worker::start(&directory.path().join("missing")),
            Err(Error::DecoderLaunch)
        ));

        let failed_policy = worker_script("printf '\\001'");
        assert!(matches!(Worker::start(&failed_policy), Err(Error::Sandbox)));
        let early_exit = worker_script("exit 1");
        assert!(matches!(
            Worker::start(&early_exit),
            Err(Error::DecoderStartup)
        ));
    }

    #[test]
    fn cancelling_an_active_large_read_reaps_its_worker_and_releases_the_permit() {
        let script = worker_script("printf '\\000'\nexec sleep 30");
        let cancel = PageCancel::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let pid = thread::scope(|scope| {
            let child = scope.spawn(|| {
                Worker::retry_large(Err(Error::LargeImage), &script, Some(&cancel), |decoder| {
                    tx.send(decoder.child.as_ref().expect("worker").id())
                        .expect("PID");
                    decoder.archive_page(0, RasterTarget::Fit([1, 1]))
                })
            });
            let pid = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("worker ready");
            let start = Instant::now();
            cancel.cancel();
            cancel.cancel();
            assert!(matches!(
                child.join().expect("worker thread"),
                Err(Error::LargeImage)
            ));
            assert!(start.elapsed() < Duration::from_secs(3));
            pid
        });
        let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
        let deadline = Instant::now() + Duration::from_secs(3);
        while proc.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!proc.exists(), "cancelled worker must be reaped");
        let denied = worker_script("printf '\\001'");
        assert!(matches!(
            Worker::retry_large(
                Err(Error::LargeImage),
                &denied,
                Some(&PageCancel::default()),
                |_| unreachable!()
            ),
            Err(Error::Sandbox)
        ));
    }

    #[test]
    fn failed_decoder_replies_stop_and_reap_the_worker() {
        let with_dimensions = |dimensions: [u32; 4]| {
            [0].into_iter()
                .chain(dimensions.into_iter().flat_map(u32::to_le_bytes))
        };
        for (scenario, response) in [
            ("time limit", "exec sleep 30".to_owned()),
            ("early exit", "exit 0".to_owned()),
            ("unknown status", reply_script([255])),
            ("truncated header", reply_script([0, 1])),
            ("truncated limit measurement", reply_script([10, 1])),
            (
                "measurement within the limit",
                reply_script(
                    [12].into_iter()
                        .chain([1u32, 1].into_iter().flat_map(u32::to_le_bytes)),
                ),
            ),
            (
                "mismatched dimensions",
                reply_script(with_dimensions([1, 1, 2, 1])),
            ),
            (
                "truncated raster",
                reply_script(with_dimensions([1; 4]).chain([0])),
            ),
        ] {
            let script = worker_script(&format!(
                "printf '\\000'\ndd bs=1 count=17 of=/dev/null status=none\n{response}"
            ));
            let mut worker = Worker::start(&script).expect("start decoder fixture");
            if scenario == "time limit" {
                worker.timeout = Duration::from_millis(100);
            }
            let pid = worker.child.as_ref().expect("running decoder fixture").id();
            assert!(
                matches!(
                    worker.archive_page(0, RasterTarget::Fit([1, 1])),
                    Err(Error::DecoderReply)
                ),
                "{scenario}"
            );
            assert!(worker.child.is_none(), "{scenario}");
            assert!(
                matches!(
                    worker.archive_page(0, RasterTarget::Fit([1, 1])),
                    Err(Error::DecoderReply)
                ),
                "{scenario}"
            );
            let child = std::path::PathBuf::from(format!("/proc/{pid}"));
            let deadline = Instant::now() + Duration::from_secs(3);
            while child.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(!child.exists(), "decoder was not reaped after {scenario}");
        }
    }
}
