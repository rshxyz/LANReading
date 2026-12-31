//! Explicit, one-at-a-time RAR imports. No library writes or staging paths.
use crate::{
    Error,
    comic::{
        Comic, DIRECTORY_FLAGS, FILE_FLAGS, FileStamp, RasterTarget, default_decoder, open_at,
        reopen_library_root,
    },
    decoder::PageCancel,
    flatpak,
};
use rustix::{
    fs::{
        AtFlags, CWD, Mode, OFlags, ResolveFlags, StatVfsMountFlags, fstatvfs, linkat, openat,
        openat2, statat,
    },
    io::Errno,
};
use std::{
    fs::File,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

/// Worker exit codes. Archive data and paths are never sent in diagnostics.
#[derive(Debug)]
#[repr(u8)]
pub enum WorkerFailure {
    Sandbox = 1,
    Archive,
    Unsafe,
    Limit,
    Empty,
    Write,
}

impl WorkerFailure {
    fn from_exit(code: Option<i32>) -> Failure {
        match code {
            Some(c) if c == Self::Sandbox as i32 => Failure::Sandbox,
            Some(c) if c == Self::Unsafe as i32 => Failure::Unsafe,
            Some(c) if c == Self::Limit as i32 => Failure::Limit,
            Some(c) if c == Self::Empty as i32 => Failure::Empty,
            Some(c) if c == Self::Write as i32 => Failure::Write,
            _ => Failure::Archive,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConversionError {
    #[error("Choose a CBR or RAR file in a read-only folder.")]
    Source,
    #[error("Choose a separate writable output folder in Flatseal and restart the app.")]
    Destination,
    #[error(
        "A file with that name already exists. Choose another folder or move the existing file."
    )]
    Exists,
    #[error("This folder cannot create a private temporary file. Use a writable local folder.")]
    Temporary,
    #[error("Could not save the CBZ. Check the output folder and free space.")]
    Write,
    #[error("Could not start the sandboxed converter.")]
    Sandbox,
    #[error("The archive is damaged, encrypted, split across volumes or unsupported.")]
    Archive,
    #[error("The archive contains a link, duplicate or unsafe name.")]
    Unsafe,
    #[error("The archive exceeds the conversion limits.")]
    Limit,
    #[error("No JPEG, PNG, WebP or BMP pages were found.")]
    Empty,
    #[error("Conversion cancelled.")]
    Cancelled,
    #[error("Conversion timed out.")]
    Timeout,
    #[error("Page {0} failed verification. {1}")]
    Page(usize, Error),
    #[error(transparent)]
    Reader(#[from] Error),
}
use ConversionError as Failure;
type Result<T> = std::result::Result<T, Failure>;

pub fn output_name(source: &Path) -> Option<PathBuf> {
    if !crate::comic::rar_path(source) {
        return None;
    }
    Some(Path::new(source.file_name()?).with_extension("cbz"))
}

fn directory(path: &Path) -> Result<File> {
    let fd = openat2(
        CWD,
        path,
        DIRECTORY_FLAGS,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|_| Failure::Destination)?;
    if fstatvfs(&fd)
        .map_err(|_| Failure::Destination)?
        .f_flag
        .contains(StatVfsMountFlags::RDONLY)
    {
        return Err(Failure::Destination);
    }
    Ok(fd.into())
}

/// Only offer individual directory grants. Do not discover writable locations
/// by browsing home, host, app data or an arbitrary user-entered path.
pub fn output_folders() -> Vec<PathBuf> {
    let home = std::env::home_dir().and_then(|p| p.canonicalize().ok());
    let mut paths: Vec<_> = flatpak::output_grants()
        .into_iter()
        .filter_map(|path| path.canonicalize().ok())
        .filter(|path| {
            path.parent().is_some() && Some(path) != home.as_ref() && directory(path).is_ok()
        })
        .collect();
    paths.sort_unstable();
    paths.dedup();
    paths
}

#[derive(Default)]
pub struct Progress {
    cancel_page: PageCancel,
    total: AtomicUsize,
    verified: AtomicUsize,
}

impl Progress {
    pub fn cancel(&self) {
        self.cancel_page.cancel();
    }

    pub fn pages(&self) -> (usize, usize) {
        (
            self.verified.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }

    fn check(&self) -> Result<()> {
        if self.cancel_page.is_cancelled() {
            Err(Failure::Cancelled)
        } else {
            Ok(())
        }
    }
}

pub fn convert(source: &Path, destination: &Path, progress: &Progress) -> Result<usize> {
    if !output_folders().iter().any(|folder| folder == destination) {
        return Err(Failure::Destination);
    }
    let decoder = default_decoder()?;
    run(source, destination, progress, &decoder)
}

fn run(source: &Path, destination: &Path, progress: &Progress, decoder: &Path) -> Result<usize> {
    progress.check()?;
    let name = output_name(source).ok_or(Failure::Source)?;
    let parent = source
        .parent()
        .filter(|p| p.is_absolute())
        .and_then(|p| p.canonicalize().ok())
        .ok_or(Failure::Source)?;
    let root = reopen_library_root(&parent)?;
    let input = open_at(
        &root,
        Path::new(source.file_name().ok_or(Failure::Source)?),
        FILE_FLAGS,
    )?;
    let metadata = input.metadata().map_err(|_| Failure::Source)?;
    if !metadata.is_file() {
        return Err(Failure::Source);
    }
    let stamp = FileStamp::new(&metadata);
    let folder = directory(destination)?;
    match statat(&folder, &name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => (),
        Ok(_) => return Err(Failure::Exists),
        Err(_) => return Err(Failure::Write),
    }
    // An unnamed file vanishes on failure, cancellation, or process death.
    // Only link the exact inode we checked, and never replace an existing name.
    let output = File::from(
        openat(
            &folder,
            ".",
            OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|_| Failure::Temporary)?,
    );
    let handle = PathBuf::from(format!("/proc/self/fd/{}", output.as_raw_fd()));
    repack(
        &decoder.with_file_name("lanreading-rar"),
        &input,
        &output,
        progress,
    )?;
    stamp.verify(&input)?;
    progress.check()?;
    let read_only = File::open(&handle).map_err(|_| Failure::Write)?;
    let comic = Comic::from_file(name.clone(), read_only, decoder)?;
    let count = comic.page_count();
    progress.total.store(count, Ordering::Relaxed);
    for index in 0..count {
        progress.check()?;
        let result =
            comic.read_interruptible_page(index, RasterTarget::Fit([1, 1]), &progress.cancel_page);
        progress.check()?;
        result.map_err(|e| Failure::Page(index + 1, e))?;
        progress.verified.store(index + 1, Ordering::Relaxed);
    }
    output.sync_all().map_err(|_| Failure::Write)?;
    progress.check()?;
    linkat(CWD, &handle, &folder, &name, AtFlags::SYMLINK_FOLLOW).map_err(|error| {
        if error == Errno::EXIST {
            Failure::Exists
        } else {
            Failure::Write
        }
    })?;
    Ok(count)
}

fn repack(executable: &Path, input: &File, output: &File, progress: &Progress) -> Result<()> {
    let mut command = Command::new(executable);
    command
        .arg("--convert")
        .env_clear()
        .stdin(input.try_clone().map_err(|_| Failure::Source)?)
        .stdout(output.try_clone().map_err(|_| Failure::Write)?)
        .stderr(Stdio::null());
    if let Some(allocator) = std::env::var_os("LD_PRELOAD").filter(|v| !v.is_empty()) {
        command.env("LD_PRELOAD", allocator);
    }
    let mut child = command.spawn().map_err(|_| Failure::Sandbox)?;
    let start = Instant::now();
    loop {
        let result = match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => return Err(WorkerFailure::from_exit(status.code())),
            Ok(None) if start.elapsed() > Duration::from_secs(300) => Failure::Timeout,
            Ok(None) if progress.check().is_err() => Failure::Cancelled,
            Ok(None) => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(_) => Failure::Sandbox,
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn output_name_is_a_single_component_and_requires_rar_or_cbr() {
        for (source, expected) in [
            ("Series/Vol. 2.CBR", "Vol. 2.cbz"),
            ("Title.rAr", "Title.cbz"),
        ] {
            assert_eq!(
                output_name(Path::new(source)),
                Some(PathBuf::from(expected))
            );
        }
        for source in ["comic.cbz", "comic.zip", "cover.png", "missing"] {
            assert_eq!(output_name(Path::new(source)), None);
        }
    }

    #[test]
    fn cancelled_or_ungranted_conversions_create_nothing() {
        let root = tempfile::tempdir().expect("temp directory");
        let archive = root.path().join("comic.cbr");
        let progress = Progress::default();
        assert!(matches!(
            convert(&archive, root.path(), &progress),
            Err(Failure::Destination)
        ));
        progress.cancel();
        assert!(matches!(
            run(&archive, root.path(), &progress, Path::new("")),
            Err(Failure::Cancelled)
        ));
        assert_eq!(fs::read_dir(root.path()).expect("contents").count(), 0);
    }

    #[test]
    fn existing_output_and_symlinks_are_never_followed_or_overwritten() {
        let root = tempfile::tempdir().expect("temp directory");
        let archive = root.path().join("comic.cbr");
        let name = root.path().join("comic.cbz");
        fs::write(&archive, b"input").expect("sample");
        fs::write(&name, b"old").expect("existing file");
        let convert = || run(&archive, root.path(), &Progress::default(), Path::new(""));
        assert!(matches!(convert(), Err(Failure::Exists)));
        assert_eq!(fs::read(&name).expect("old output"), b"old");
        fs::remove_file(&name).expect("remove test file");
        std::os::unix::fs::symlink(&archive, &name).expect("symlink");
        assert!(matches!(convert(), Err(Failure::Exists)));
        assert_eq!(fs::read(&archive).expect("source"), b"input");
    }
}
