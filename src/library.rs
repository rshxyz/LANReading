use crate::{
    Error, Result,
    comic::{
        Comic, DIRECTORY_FLAGS, FileStamp, METADATA_FLAGS, archive_path, canonical_identity,
        image_path, natural_cmp, open_at, reopen_library_root,
    },
};
use rustix::fs::{CWD, Dir, FileType};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashSet},
    ffi::{OsStr, OsString},
    fs::File,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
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
    cover: CoverStamp,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum CoverStamp {
    Archive(FileStamp),
    Image(OsString, FileStamp),
}

impl Entry {
    fn comic_title(&self) -> &str {
        match self.cover {
            CoverStamp::Archive(_) => Path::new(&self.name)
                .file_stem()
                .and_then(OsStr::to_str)
                .unwrap_or(&self.name),
            CoverStamp::Image(..) => &self.name,
        }
    }

    pub fn same_cover(&self, other: &Self) -> bool {
        self.cover == other.cover
    }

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

#[derive(Clone, Debug)]
pub struct Folder {
    pub path: PathBuf,
    pub label: String,
    pub comic_count: usize,
    is_library_root: bool,
}

#[derive(Clone, Default)]
pub struct Scan {
    pub entries: Vec<Entry>,
    pub folders: Vec<Folder>,
    pub unavailable_roots: usize,
    pub skipped: usize,
    unreadable: BTreeSet<PathBuf>,
}

#[derive(Debug)]
pub struct ScanScope {
    pub root: PathBuf,
    pub path: PathBuf,
}

impl Scan {
    pub fn incomplete(&self) -> bool {
        !self.unreadable.is_empty()
    }

    /// On an incomplete walk, keep records for paths we could not inspect.
    pub fn merge(&mut self, path: &Path, fresh: Self) {
        if fresh.unavailable_roots > 0 {
            *self = fresh;
            return;
        }
        retain_unscanned(
            &mut self.entries,
            fresh.entries,
            path,
            &fresh.unreadable,
            |entry| &entry.path,
        );
        retain_unscanned(
            &mut self.folders,
            fresh.folders,
            path,
            &fresh.unreadable,
            |folder| &folder.path,
        );
        self.unavailable_roots = 0;
    }

    pub fn finish(&mut self) {
        let mut seen = HashSet::new();
        self.entries.retain(|entry| seen.insert(entry.path.clone()));
        seen.clear();
        // Sort before deduplication so a separately added subfolder keeps
        // its own library label even when its parent was scanned first.
        self.folders.sort_by(|a, b| {
            b.is_library_root
                .cmp(&a.is_library_root)
                .then_with(|| natural_cmp(&a.label, &b.label))
                .then_with(|| a.path.cmp(&b.path))
        });
        self.folders
            .retain(|folder| seen.insert(folder.path.clone()));
        let mut counts = BTreeMap::new();
        for entry in &self.entries {
            for folder in entry.path.ancestors() {
                *counts.entry(folder).or_insert(0) += 1;
            }
        }
        for folder in &mut self.folders {
            folder.comic_count = counts.get(folder.path.as_path()).copied().unwrap_or(0);
        }
    }
}

fn retain_unscanned<T>(
    previous: &mut Vec<T>,
    fresh: Vec<T>,
    path: &Path,
    unreadable: &BTreeSet<PathBuf>,
    key: impl Fn(&T) -> &Path,
) {
    if unreadable.is_empty() {
        previous.retain(|item| !key(item).starts_with(path));
    } else {
        let replaced: HashSet<_> = fresh.iter().map(&key).collect();
        previous.retain(|item| {
            let item = key(item);
            !item.starts_with(path)
                || (!replaced.contains(item)
                    && item
                        .ancestors()
                        .any(|ancestor| unreadable.contains(ancestor)))
        });
    }
    previous.extend(fresh);
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    #[default]
    Name,
    NameDescending,
    ComicTitle,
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
    let scopes = roots
        .iter()
        .map(|root| ScanScope {
            root: root.clone(),
            path: root.clone(),
        })
        .collect();
    for (_, scan) in scan_scopes(scopes) {
        let scan = scan?;
        result.entries.extend(scan.entries);
        result.folders.extend(scan.folders);
        result.unavailable_roots += scan.unavailable_roots;
        result.skipped += scan.skipped;
        result.unreadable.extend(scan.unreadable);
    }
    result.finish();
    Ok(result)
}

pub fn scan_scopes(scopes: Vec<ScanScope>) -> Vec<(ScanScope, Result<Scan>)> {
    let mut visited = 0;
    let mut indexed = 0;
    scopes
        .into_iter()
        .map(|scope| {
            let scan = scan_scope(&scope, &mut visited, &mut indexed);
            (scope, scan)
        })
        .collect()
}

fn scan_scope(scope: &ScanScope, visited: &mut usize, indexed: &mut usize) -> Result<Scan> {
    let mut result = Scan::default();
    let relative = scope
        .path
        .strip_prefix(&scope.root)
        .map_err(|_| Error::UnsafePath)?;
    let Ok(mut directory) = reopen_library_root(&scope.root) else {
        result.unavailable_roots = 1;
        return Ok(result);
    };
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(Error::UnsafePath);
        };
        match open_at(&directory, Path::new(name), DIRECTORY_FLAGS) {
            Ok(subdirectory) => directory = subdirectory,
            Err(error) => {
                if !excluded(&error) {
                    result.unreadable.insert(scope.path.clone());
                    result.skipped = 1;
                }
                return Ok(result);
            }
        }
    }
    let mut budget = ScanBudget { visited, indexed };
    walk(
        &directory,
        &scope.path,
        &scope.root,
        relative.components().count(),
        &mut budget,
        &mut result,
    )?;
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
    browse_matching(path, |p| include_archives && archive_path(p))
}

pub fn browse_matching(path: &Path, accepts: impl Fn(&Path) -> bool) -> Result<DirectoryListing> {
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
        let archive = accepts(relative);
        if !archive && !matches!(entry.file_type(), FileType::Directory | FileType::Unknown) {
            continue;
        }
        let Ok(file) = open_at(&directory, relative, METADATA_FLAGS) else {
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

struct ScanBudget<'a> {
    visited: &'a mut usize,
    indexed: &'a mut usize,
}

fn excluded(error: &Error) -> bool {
    matches!(error, Error::ReadOnlyMount | Error::UnsafePath)
        || matches!(error, Error::Io(error) if matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory))
}

fn walk(
    directory: &File,
    path: &Path,
    root: &Path,
    depth: usize,
    budget: &mut ScanBudget<'_>,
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
                result.unreadable.insert(path.to_path_buf());
            }
            return Ok(());
        }
    };
    result.folders.push(Folder {
        path: path.to_path_buf(),
        label: folder_label(path, root),
        comic_count: 0,
        is_library_root: path == root,
    });
    let mut image_bytes = 0u64;
    let mut image_modified = None;
    let mut cover: Option<(OsString, FileStamp)> = None;
    let mut incomplete_directory = false;
    for (offset, item) in entries.enumerate() {
        *budget.visited += 1;
        if *budget.visited > MAX_SCAN_ENTRIES {
            return Err(Error::Limit("more than 100,000 scanned entries"));
        }
        let item = match item {
            Ok(item) => item,
            Err(_) if offset == 0 && depth == 0 => {
                *result = Scan {
                    unavailable_roots: 1,
                    ..Scan::default()
                };
                return Ok(());
            }
            Err(_) => {
                result.skipped += 1;
                incomplete_directory = true;
                continue;
            }
        };
        let name = OsStr::from_bytes(item.file_name().to_bytes());
        if name.as_bytes().starts_with(b".") {
            continue;
        }
        let entry_path = path.join(name);
        let entry = match open_at(directory, Path::new(name), METADATA_FLAGS) {
            Ok(entry) => entry,
            Err(error) => {
                result.skipped += 1;
                if !excluded(&error) {
                    incomplete_directory |= image_path(&entry_path);
                    result.unreadable.insert(entry_path);
                }
                continue;
            }
        };
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => {
                result.skipped += 1;
                incomplete_directory |= image_path(&entry_path);
                result.unreadable.insert(entry_path);
                continue;
            }
        };
        let kind = metadata.file_type();
        if kind.is_symlink() {
            result.skipped += 1;
            continue;
        }
        if kind.is_dir() {
            match open_at(&entry, Path::new("."), DIRECTORY_FLAGS) {
                Ok(directory) => walk(&directory, &entry_path, root, depth + 1, budget, result)?,
                Err(error) => {
                    result.skipped += 1;
                    if !excluded(&error) {
                        result.unreadable.insert(entry_path);
                    }
                }
            }
        } else if kind.is_file() {
            if archive_path(&entry_path) {
                push(
                    entry_path,
                    root,
                    metadata.len(),
                    metadata.modified().ok(),
                    CoverStamp::Archive(FileStamp::new(&metadata)),
                    budget.indexed,
                    result,
                )?;
            } else if image_path(&entry_path) {
                image_bytes = image_bytes.saturating_add(metadata.len());
                image_modified = image_modified.max(metadata.modified().ok());
                if cover.as_ref().is_none_or(|(first, _)| {
                    natural_cmp(&name.to_string_lossy(), &first.to_string_lossy())
                        .then_with(|| name.cmp(first))
                        .is_lt()
                }) {
                    cover = Some((name.to_owned(), FileStamp::new(&metadata)));
                }
            }
        }
    }
    if incomplete_directory {
        result.unreadable.insert(path.to_path_buf());
    }
    if let Some((name, stamp)) = cover.filter(|_| !incomplete_directory) {
        push(
            path.to_path_buf(),
            root,
            image_bytes,
            image_modified,
            CoverStamp::Image(name, stamp),
            budget.indexed,
            result,
        )?;
    }
    Ok(())
}

fn push(
    path: PathBuf,
    root: &Path,
    size: u64,
    modified: Option<SystemTime>,
    cover: CoverStamp,
    indexed: &mut usize,
    result: &mut Scan,
) -> Result<()> {
    if *indexed >= MAX_LIBRARY_COMICS {
        return Err(Error::Limit("more than 20,000 comics"));
    }
    *indexed += 1;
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
        cover,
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
            Sort::ComicTitle => natural_cmp(a.comic_title(), b.comic_title()).then_with(name),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_refresh_keeps_unreadable_entries_and_removes_confirmed_deletions() {
        let temporary = tempfile::tempdir().expect("create test library");
        let root = temporary.path();
        let unreadable = root.join("Unreadable shelf");
        let retained = unreadable.join("Retained.cbz");
        let removed = root.join("Removed.cbz");
        let added = root.join("Added.cbz");
        std::fs::create_dir(&unreadable).expect("create a subfolder");
        for path in [&retained, &removed] {
            std::fs::write(path, []).expect("write indexable fixture");
        }
        let mut cached = scan(&[root.to_path_buf()]).expect("index the library");
        std::fs::remove_file(&removed).expect("remove the comic in the accessible folder");
        std::fs::write(&added, []).expect("add a comic in the accessible folder");
        let mut fresh = scan(&[root.to_path_buf()]).expect("refresh the library");
        // Model a directory read failure during the refresh.
        fresh
            .entries
            .retain(|entry| !entry.path.starts_with(&unreadable));
        fresh
            .folders
            .retain(|folder| !folder.path.starts_with(&unreadable));
        fresh.unreadable.insert(unreadable.clone());
        cached.merge(root, fresh);
        assert_eq!(cached.entries.len(), 2);
        assert!(cached.entries.iter().any(|entry| entry.path == retained));
        assert!(cached.entries.iter().any(|entry| entry.path == added));
        assert!(
            cached
                .folders
                .iter()
                .any(|folder| folder.path == unreadable)
        );
    }
}
