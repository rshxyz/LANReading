use crate::{Error, Result};
use rustix::fs::{StatVfsMountFlags, fstatvfs};
use std::{
    fs, io,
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
    fs::read_to_string("/.flatpak-info").map_or_else(
        |_| Vec::new(),
        |metadata| parse_read_only_folder_grants(&metadata, home),
    )
}

fn parse_read_only_folder_grants(metadata: &str, home: &Path) -> Vec<PathBuf> {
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
                if let Some(grant) = item.strip_suffix(":ro") {
                    let path = Path::new(grant);
                    if path.is_absolute() {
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
            parse_read_only_folder_grants(info, Path::new("/example/home")),
            ["/comics", "/example/home/manga", "/read;only"].map(PathBuf::from),
        );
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
