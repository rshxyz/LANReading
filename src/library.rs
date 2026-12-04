use crate::{
    Error, Result,
    comic::{
        Comic, DIRECTORY_FLAGS, archive_path, canonical_identity, image_path, natural_cmp, open_at,
        reopen_library_root,
    },
};
use rustix::fs::{CWD, Dir, FileType, OFlags};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::File,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub const MAX_SCAN_ENTRIES: usize = 100_000;
pub const MAX_LIBRARY_ROOTS: usize = 64;
pub const MAX_LIBRARY_COMICS: usize = 20_000;
const MAX_BROWSE_ENTRIES: usize = 4_096;

pub fn check_root_count(roots: &[PathBuf]) -> Result<()> {
    if roots.len() > MAX_LIBRARY_ROOTS {
        return Err(Error::Limit("more than 64 library folders"));
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub folder: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
    root: PathBuf,
}

impl Entry {
    pub fn library_name(&self) -> Cow<'_, str> {
        self.root
            .file_name()
            .unwrap_or(self.root.as_os_str())
            .to_string_lossy()
    }

    pub fn open(&self) -> Result<Comic> {
        self.open_with_decoder(&crate::comic::default_decoder()?)
    }

    pub fn open_with_decoder(&self, executable: &Path) -> Result<Comic> {
        Comic::open_in_library(&self.root, &self.path, executable)
    }
}

#[derive(Debug)]
pub struct Folder {
    pub path: PathBuf,
    pub label: String,
    pub comic_count: usize,
}

#[derive(Default)]
pub struct Scan {
    pub entries: Vec<Entry>,
    pub folders: Vec<Folder>,
    pub unavailable_roots: usize,
    pub skipped: usize,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Name,
    NameDescending,
    Library,
    LibraryDescending,
    Smallest,
    Largest,
    ModifiedNewest,
    ModifiedOldest,
}

pub fn scan(roots: &[PathBuf]) -> Result<Scan> {
    check_root_count(roots)?;
    let mut result = Scan::default();
    let mut visited = 0;
    let mut seen = std::collections::HashSet::new();
    for root in roots {
        let Ok(directory) = reopen_library_root(root) else {
            result.unavailable_roots += 1;
            continue;
        };
        walk(&directory, root, root, 0, &mut visited, &mut result)?;
    }
    result
        .entries
        .retain(|entry| seen.insert(entry.path.clone()));
    seen.clear();
    result
        .folders
        .retain(|folder| seen.insert(folder.path.clone()));
    result
        .folders
        .sort_by(|a, b| natural_cmp(&a.label, &b.label).then_with(|| a.path.cmp(&b.path)));
    let mut counts = BTreeMap::new();
    for entry in &result.entries {
        for folder in entry.path.ancestors() {
            *counts.entry(folder).or_insert(0) += 1;
        }
    }
    for folder in &mut result.folders {
        folder.comic_count = counts.get(folder.path.as_path()).copied().unwrap_or(0);
    }
    Ok(result)
}

pub fn canonical_root(path: &Path) -> Result<PathBuf> {
    open_root(path).map(|(path, _)| path)
}

pub struct BrowseEntry {
    pub name: OsString,
    pub is_directory: bool,
}

pub struct DirectoryListing {
    pub path: PathBuf,
    pub entries: Vec<BrowseEntry>,
    pub truncated: bool,
}

pub fn browse_directory(path: &Path, include_archives: bool) -> Result<DirectoryListing> {
    if !path.is_absolute() {
        return Err(Error::UnsafePath);
    }
    let (path, directory) = open_root(path)?;
    let mut listing = DirectoryListing {
        path,
        entries: Vec::new(),
        truncated: false,
    };
    for (index, entry) in Dir::read_from(&directory)
        .map_err(std::io::Error::from)?
        .enumerate()
    {
        if index == MAX_BROWSE_ENTRIES {
            listing.truncated = true;
            break;
        }
        let entry = entry.map_err(std::io::Error::from)?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes());
        if name.as_bytes().starts_with(b".") {
            continue;
        }
        let relative = Path::new(name);
        let archive = include_archives && archive_path(relative);
        if !archive && !matches!(entry.file_type(), FileType::Directory | FileType::Unknown) {
            continue;
        }
        let Ok(file) = open_at(
            &directory,
            relative,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        ) else {
            continue;
        };
        let Ok(metadata) = file.metadata() else {
            continue;
        };
        if metadata.is_dir() || (archive && metadata.is_file()) {
            listing.entries.push(BrowseEntry {
                name: name.to_owned(),
                is_directory: metadata.is_dir(),
            });
        }
    }
    listing.entries.sort_by(|a, b| {
        b.is_directory
            .cmp(&a.is_directory)
            .then_with(|| natural_cmp(&a.name.to_string_lossy(), &b.name.to_string_lossy()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(listing)
}

fn open_root(path: &Path) -> Result<(PathBuf, File)> {
    let directory = open_at(CWD, path, DIRECTORY_FLAGS)?;
    Ok((canonical_identity(path, &directory)?, directory))
}

fn walk(
    directory: &File,
    path: &Path,
    root: &Path,
    depth: usize,
    visited: &mut usize,
    result: &mut Scan,
) -> Result<()> {
    if depth > 32 {
        result.skipped += 1;
        return Ok(());
    }
    let entries = match Dir::read_from(directory) {
        Ok(entries) => entries,
        Err(_) => {
            if depth == 0 {
                result.unavailable_roots += 1;
            } else {
                result.skipped += 1;
            }
            return Ok(());
        }
    };
    result.folders.push(Folder {
        path: path.to_path_buf(),
        label: folder_label(path, root),
        comic_count: 0,
    });
    let mut image_bytes: Option<u64> = None;
    let mut image_modified = None;
    for item in entries {
        *visited += 1;
        if *visited > MAX_SCAN_ENTRIES {
            return Err(Error::Limit("more than 100,000 scanned entries"));
        }
        let item = match item {
            Ok(item) => item,
            Err(_) => {
                result.skipped += 1;
                continue;
            }
        };
        let name = OsStr::from_bytes(item.file_name().to_bytes());
        if name.as_bytes().starts_with(b".") {
            continue;
        }
        let entry = match open_at(
            directory,
            Path::new(name),
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        ) {
            Ok(entry) => entry,
            Err(_) => {
                result.skipped += 1;
                continue;
            }
        };
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => {
                result.skipped += 1;
                continue;
            }
        };
        let kind = metadata.file_type();
        if kind.is_symlink() {
            result.skipped += 1;
            continue;
        }
        if kind.is_dir() {
            if let Ok(directory) = open_at(&entry, Path::new("."), DIRECTORY_FLAGS) {
                walk(
                    &directory,
                    &path.join(name),
                    root,
                    depth + 1,
                    visited,
                    result,
                )?;
            } else {
                result.skipped += 1;
            }
        } else if kind.is_file() {
            let entry_path = path.join(name);
            if archive_path(&entry_path) {
                push(
                    entry_path,
                    root,
                    metadata.len(),
                    metadata.modified().ok(),
                    result,
                )?;
            } else if image_path(&entry_path) {
                image_bytes = Some(image_bytes.unwrap_or(0).saturating_add(metadata.len()));
                image_modified = image_modified.max(metadata.modified().ok());
            }
        }
    }
    if let Some(size) = image_bytes {
        push(path.to_path_buf(), root, size, image_modified, result)?;
    }
    Ok(())
}

fn push(
    path: PathBuf,
    root: &Path,
    size: u64,
    modified: Option<SystemTime>,
    result: &mut Scan,
) -> Result<()> {
    if result.entries.len() >= MAX_LIBRARY_COMICS {
        return Err(Error::Limit("more than 20,000 comics"));
    }
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let folder = folder_label(path.parent().unwrap_or(root), root);
    result.entries.push(Entry {
        path,
        name,
        folder,
        size,
        modified,
        root: root.to_path_buf(),
    });
    Ok(())
}

fn folder_label(path: &Path, root: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(Path::new(""));
    let library = Path::new(root.file_name().unwrap_or(root.as_os_str()));
    if relative.as_os_str().is_empty() {
        library.to_string_lossy().into_owned()
    } else {
        library.join(relative).to_string_lossy().into_owned()
    }
}

pub fn sort(entries: &mut [Entry], mode: Sort) {
    entries.sort_by(|a, b| {
        let name = || natural_cmp(&a.name, &b.name).then_with(|| a.path.cmp(&b.path));
        let library = || natural_cmp(&a.library_name(), &b.library_name());
        match mode {
            Sort::Name => name(),
            Sort::NameDescending => name().reverse(),
            Sort::Library => library().then_with(name),
            Sort::LibraryDescending => library().reverse().then_with(name),
            Sort::Smallest => a.size.cmp(&b.size).then_with(name),
            Sort::Largest => b.size.cmp(&a.size).then_with(name),
            Sort::ModifiedNewest => b.modified.cmp(&a.modified).then_with(name),
            Sort::ModifiedOldest => a
                .modified
                .is_none()
                .cmp(&b.modified.is_none())
                .then_with(|| a.modified.cmp(&b.modified))
                .then_with(name),
        }
    });
}

pub fn size_label(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}
