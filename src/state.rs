use crate::{Error, Result};
use rustix::{
    fd::{AsRawFd, OwnedFd},
    fs::{FlockOperation, Mode, OFlags, fchmod, flock, open, openat, unlinkat},
    io::Errno,
    rand::{GetRandomFlags, getrandom},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{DirBuilder, File},
    io::{Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub const MAX_STATE_BYTES: u64 = 8 * 1024 * 1024;
const STORAGE_DIRECTORY: &str = "lanreading";

/// Exists on disk only after the user explicitly enables remembering the library.
/// Reading activity is intentionally absent from this format.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryIndex {
    pub roots: Vec<PathBuf>,
    pub revision: u64,
}

/// Per-comic positions saved after the user opts in.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadingProgress {
    pub pages: BTreeMap<PathBuf, usize>,
    pub revision: u64,
}

pub fn data_directory() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(path.join(STORAGE_DIRECTORY));
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join(".local/share").join(STORAGE_DIRECTORY))
        .ok_or(Error::State)
}

pub fn config_directory() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(path.join(STORAGE_DIRECTORY));
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join(".config").join(STORAGE_DIRECTORY))
        .ok_or(Error::State)
}

pub fn revision() -> Result<u64> {
    let mut bytes = [0; 8];
    if getrandom(&mut bytes[..], GetRandomFlags::empty()).map_err(std::io::Error::from)?
        != bytes.len()
    {
        return Err(Error::State);
    }
    Ok(u64::from_ne_bytes(bytes))
}

pub fn load<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    Ok(load_optional(path)?.unwrap_or_default())
}

pub fn load_optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let Some(directory) = open_directory(path, false)? else {
        return Ok(None);
    };
    read(&directory, name(path)?)
}

fn read<T: DeserializeOwned>(directory: &File, name: &OsStr) -> Result<Option<T>> {
    let fd = openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    );
    let Some(fd) = existing(fd)? else {
        return Ok(None);
    };
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(Error::State);
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::State)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(Error::State);
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| Error::State)
}

pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let directory = open_directory(path, true)?.ok_or(Error::State)?;
    lock(&directory)?;
    write(&directory, name(path)?, value)
}

/// Read and update saved state under one lock shared by all app windows.
/// Callers create the directory only for explicit saves.
pub fn update<T: Serialize + DeserializeOwned>(
    path: &Path,
    create: bool,
    edit: impl FnOnce(&mut Option<T>) -> bool,
) -> Result<Option<T>> {
    let Some(directory) = open_directory(path, create)? else {
        return Ok(None);
    };
    lock(&directory)?;
    update_locked(&directory, path, |value| Ok(edit(value)))
}

/// Settings changes may also edit data files under their directory lock.
/// Use a separate lock so this also works when the XDG directories coincide.
pub fn update_settings<T: Serialize + DeserializeOwned>(
    path: &Path,
    edit: impl FnOnce(&mut Option<T>) -> Result<bool>,
) -> Result<Option<T>> {
    let settings = lock_settings(path, true)?.ok_or(Error::State)?;
    update_locked(&settings.directory, path, edit)
}

pub struct SettingsLock {
    directory: File,
    filename: OsString,
    _guard: File,
}

impl SettingsLock {
    pub fn load<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        read(&self.directory, &self.filename)
    }

    pub fn save<T: Serialize>(&self, settings: &T) -> Result<()> {
        write(&self.directory, &self.filename, settings)
    }
}

pub fn lock_settings(path: &Path, create: bool) -> Result<Option<SettingsLock>> {
    let Some(directory) = open_directory(path, create)? else {
        return Ok(None);
    };
    let guard = File::from(
        openat(
            &directory,
            ".settings.lock",
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(std::io::Error::from)?,
    );
    if !guard.metadata()?.is_file() {
        return Err(Error::State);
    }
    lock(&guard)?;
    Ok(Some(SettingsLock {
        directory,
        filename: name(path)?.to_owned(),
        _guard: guard,
    }))
}

fn update_locked<T: Serialize + DeserializeOwned>(
    directory: &File,
    path: &Path,
    edit: impl FnOnce(&mut Option<T>) -> Result<bool>,
) -> Result<Option<T>> {
    let name = name(path)?;
    let mut value = read(directory, name)?;
    if edit(&mut value)? {
        match &value {
            Some(value) => write(directory, name, value)?,
            None => delete(directory, name)?,
        }
    }
    Ok(value)
}

fn write<T: Serialize>(directory: &File, name: &OsStr, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::State)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(Error::Limit("saved data exceeds 8 MiB"));
    }
    fchmod(directory, Mode::RWXU).map_err(std::io::Error::from)?;
    // Use the same pinned directory for the temporary file and atomic rename.
    let parent = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    let mut file = tempfile::NamedTempFile::new_in(&parent)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(parent.join(name)).map_err(|_| Error::State)?;
    directory.sync_all()?;
    Ok(())
}

pub fn remove(path: &Path) -> Result<()> {
    if let Some(directory) = open_directory(path, false)? {
        lock(&directory)?;
        delete(&directory, name(path)?)?;
    }
    Ok(())
}

fn delete(directory: &File, name: &OsStr) -> Result<()> {
    match unlinkat(directory, name, rustix::fs::AtFlags::empty()) {
        Ok(()) => Ok(directory.sync_all()?),
        Err(Errno::NOENT) => Ok(()),
        Err(error) => Err(std::io::Error::from(error).into()),
    }
}

fn name(path: &Path) -> Result<&OsStr> {
    path.file_name().ok_or(Error::State)
}

fn open_directory(path: &Path, create: bool) -> Result<Option<File>> {
    let parent = path.parent().ok_or(Error::State)?;
    if create {
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(parent)?;
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(existing(open(parent, flags, Mode::empty()))?.map(File::from))
}

fn existing(fd: rustix::io::Result<OwnedFd>) -> Result<Option<OwnedFd>> {
    match fd {
        Ok(fd) => Ok(Some(fd)),
        Err(Errno::NOENT) => Ok(None),
        Err(_) => Err(Error::State),
    }
}

fn lock(directory: &File) -> Result<()> {
    flock(directory, FlockOperation::LockExclusive)
        .map_err(std::io::Error::from)
        .map_err(Error::from)
}
