use crate::{Error, Result};
use rustix::fs::{Mode, OFlags, StatVfsMountFlags, fstatvfs, open};
use std::{
    fs, io,
    io::Read,
    os::fd::AsFd,
    path::{Path, PathBuf},
    sync::OnceLock,
};

fn application_sandbox() -> &'static io::Result<bool> {
    static IN_APP_SANDBOX: OnceLock<io::Result<bool>> = OnceLock::new();
    IN_APP_SANDBOX.get_or_init(|| {
        match fs::read_to_string("/.flatpak-info") {
            // SDK shells use [Runtime]. An application sandbox uses [Application].
            Ok(info) => Ok(info.lines().any(|line| line == "[Application]")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    })
}

pub fn in_application_sandbox() -> bool {
    matches!(application_sandbox(), Ok(true))
}

/// Explicit directory candidates from Flatpak's effective sandbox metadata.
/// Callers must still validate each directory and its mount.
pub fn read_only_folder_grants(home: &Path) -> Vec<PathBuf> {
    if !in_application_sandbox() {
        return Vec::new();
    }
    let Ok(metadata) = fs::read_to_string("/.flatpak-info") else {
        return Vec::new();
    };
    let documents = read_documents_directory(home);
    parse_read_only_folder_grants(&metadata, home, documents.as_deref())
}

fn read_documents_directory(home: &Path) -> Option<PathBuf> {
    let config = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME")?);
    if !config.is_absolute() {
        return None;
    }
    let fd = open(
        config.join("user-dirs.dirs"),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let file = fs::File::from(fd);
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    const MAX_BYTES: u64 = 16 * 1024;
    let mut contents = String::new();
    file.take(MAX_BYTES + 1)
        .read_to_string(&mut contents)
        .ok()?;
    if contents.len() as u64 > MAX_BYTES {
        return None;
    }
    parse_documents_directory(&contents, home)
}

fn parse_documents_directory(config: &str, home: &Path) -> Option<PathBuf> {
    // Flatpak exposes user-dirs.dirs inside the sandbox. Interpret the path as data.
    let value = config.lines().find_map(|line| {
        line.trim()
            .strip_prefix("XDG_DOCUMENTS_DIR=\"")?
            .strip_suffix('"')
    })?;
    let path = if let Some(relative) = value.strip_prefix("$HOME/") {
        home.join(relative.trim_start_matches('/'))
    } else {
        PathBuf::from(value)
    };
    (path.is_absolute() && path != home).then_some(path)
}

fn parse_read_only_folder_grants(
    metadata: &str,
    home: &Path,
    documents: Option<&Path>,
) -> Vec<PathBuf> {
    parse_folder_grants(metadata, home, documents, true)
}

pub(crate) fn output_grants() -> Vec<PathBuf> {
    if !in_application_sandbox() {
        return Vec::new();
    }
    let (Some(home), Ok(info)) = (std::env::home_dir(), fs::read_to_string("/.flatpak-info"))
    else {
        return Vec::new();
    };
    parse_folder_grants(&info, &home, None, false)
}

fn parse_folder_grants(
    metadata: &str,
    home: &Path,
    documents: Option<&Path>,
    read_only: bool,
) -> Vec<PathBuf> {
    let Some(filesystems) = metadata
        .lines()
        .skip_while(|line| *line != "[Context]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .find_map(|line| line.strip_prefix("filesystems="))
    else {
        return Vec::new();
    };
    let mut grants = Vec::new();
    let mut item = String::new();
    let mut chars = filesystems.chars().chain(std::iter::once(';'));
    while let Some(ch) = chars.next() {
        match ch {
            ';' => {
                // Flatpak normally omits the suffix for read/write grants.
                let grant = if read_only {
                    item.strip_suffix(":ro")
                } else {
                    let value = item
                        .strip_suffix(":rw")
                        .or_else(|| item.strip_suffix(":create"))
                        .unwrap_or(&item);
                    (!value.contains(':')).then_some(value)
                };
                if let Some(grant) = grant {
                    let path = Path::new(grant);
                    if grant == "xdg-documents" {
                        grants.extend(documents.map(Path::to_path_buf));
                    } else if path.is_absolute() {
                        grants.push(path.to_path_buf());
                    } else if let Some(relative) = grant.strip_prefix("~/")
                        && home.is_absolute()
                    {
                        grants.push(home.join(relative.trim_start_matches('/')));
                    }
                }
                item.clear();
            }
            '\\' => item.push(match chars.next() {
                Some('s') => ' ',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some(escaped @ ('\\' | ';')) => escaped,
                _ => return Vec::new(),
            }),
            value => item.push(value),
        }
    }
    if !read_only {
        grants.retain(|path| {
            path.parent().is_some()
                && path != home
                && !path
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
        });
    }
    grants.sort_unstable();
    grants.dedup();
    grants
}

pub(crate) fn require_read_only(file: impl AsFd) -> Result<()> {
    if (cfg!(feature = "flatpak") || !matches!(application_sandbox(), Ok(false)))
        && !fstatvfs(file)
            .map_err(io::Error::from)?
            .f_flag
            .contains(StatVfsMountFlags::RDONLY)
    {
        return Err(Error::ReadOnlyMount);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_explicit_read_only_folder_grants_from_context() {
        let info = "[Context]\nfilesystems=!home;/comics:ro;~/manga:ro;/read\\;only:ro;/write:rw;/comics:ro;\n[Other]\nfilesystems=/other:ro;\n";
        assert_eq!(
            parse_read_only_folder_grants(info, Path::new("/example/home"), None),
            ["/comics", "/example/home/manga", "/read;only"].map(PathBuf::from),
        );
    }

    #[test]
    fn output_requires_an_explicit_folder_and_ignores_read_only_and_broad_grants() {
        let info = "[Context]\nfilesystems=host;home;~/;!~/old;xdg-documents;/;/example/home;/source:ro;~/Converted;/data/output:rw;/other:create;~/../bad;/data/output;\n";
        assert_eq!(
            parse_folder_grants(info, Path::new("/example/home"), None, false),
            ["/data/output", "/example/home/Converted", "/other"].map(PathBuf::from)
        );
    }

    #[test]
    fn resolves_configured_documents_only_when_the_alias_is_read_only() {
        let home = Path::new("/example/home");
        let config =
            "XDG_DOWNLOAD_DIR=\"/outside/downloads\"\nXDG_DOCUMENTS_DIR=\"/other/Comic shelf\"\n";
        let expected = PathBuf::from("/other/Comic shelf");
        let documents = parse_documents_directory(config, home);
        assert_eq!(documents.as_ref(), Some(&expected));
        for (grant, wanted) in [
            ("xdg-documents:ro", vec![expected]),
            ("xdg-documents", vec![]),
            ("xdg-documents:rw", vec![]),
            ("!xdg-documents", vec![]),
        ] {
            let metadata = format!("[Context]\nfilesystems={grant};\n");
            assert_eq!(
                parse_read_only_folder_grants(&metadata, home, documents.as_deref()),
                wanted
            );
        }
        assert_eq!(
            parse_documents_directory("XDG_DOCUMENTS_DIR=\"$HOME/My Documents\"", home),
            Some(home.join("My Documents"))
        );
        for config in [
            "XDG_DOCUMENTS_DIR=\"$HOME/\"",
            "XDG_DOCUMENTS_DIR=\"/example/home\"",
            "XDG_DOCUMENTS_DIR=\"relative\"",
            "XDG_DOWNLOAD_DIR=\"/outside/downloads\"",
        ] {
            assert_eq!(parse_documents_directory(config, home), None);
        }
    }

    #[cfg(feature = "flatpak")]
    #[test]
    fn flatpak_build_rejects_a_writable_mount_without_app_id_matching() {
        let file = tempfile::tempfile().expect("create writable fixture");
        assert!(matches!(
            require_read_only(&file),
            Err(Error::ReadOnlyMount)
        ));
    }
}
