use crate::files::confined_file;
use oxblade::{
    error::{Error, ErrorKind, Result},
    loader::{Loader, Source, missing_view},
};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(crate) struct ConfinedLoader {
    // In lookup order, with the theme ahead of the base.
    pub(crate) roots: Vec<PathBuf>,
}

fn segment(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

impl ConfinedLoader {
    pub(crate) fn read(root: &Path, relative: &str) -> io::Result<Source> {
        let mut text = String::new();
        confined_file(root, relative)?.read_to_string(&mut text)?;
        Ok(Source::new(root.join(relative).to_string_lossy(), text))
    }
}

impl Loader for ConfinedLoader {
    fn load(&self, name: &str) -> Result<Source> {
        self.find(name)?.ok_or_else(|| missing_view(name))
    }

    fn find(&self, name: &str) -> Result<Option<Source>> {
        let (namespace, logical) = name
            .split_once("::")
            .map_or((None, name), |(ns, view)| (Some(ns), view));
        if !logical.split('.').all(segment) || namespace.is_some_and(|ns| !segment(ns)) {
            return Err(Error::new(ErrorKind::Load, "invalid view name", None));
        }
        let relative = format!("{}.blade.html", logical.replace('.', "/"));
        let relative = match namespace {
            Some(ns) => format!("vendor/{ns}/{relative}"),
            None => relative,
        };
        for root in &self.roots {
            match Self::read(root, &relative) {
                Ok(source) => return Ok(Some(source)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    // A broken override (including any symlink) must not fall through.
                    return Err(Error::new(
                        ErrorKind::Load,
                        format!("cannot read view source: {}", error.kind()),
                        None,
                    ));
                }
            }
        }
        Ok(None)
    }
}

pub(crate) fn validate_root(root: &Path) -> io::Result<()> {
    #[cfg(unix)]
    crate::files::confined_dir(root)?;
    #[cfg(not(unix))]
    if !std::fs::symlink_metadata(root)?.is_dir() {
        return Err(crate::files::invalid_path());
    }
    Ok(())
}

pub(crate) enum EntryKind {
    Directory,
    File,
    Symlink,
    Other,
}

#[cfg(unix)]
pub(crate) fn entries(dir: &Path) -> io::Result<Vec<(String, EntryKind)>> {
    use rustix::fs::{AtFlags, Dir, FileType, statat};

    let fd = crate::files::confined_dir(dir)?;
    let mut out = Vec::new();
    for entry in Dir::read_from(&fd)? {
        let entry = entry?;
        let name = entry.file_name();
        let Ok(label) = name.to_str() else { continue };
        if matches!(label, "." | "..") {
            continue;
        }
        let kind = match FileType::from_raw_mode(statat(&fd, name, AtFlags::SYMLINK_NOFOLLOW)?.st_mode) {
            FileType::Directory => EntryKind::Directory,
            FileType::RegularFile => EntryKind::File,
            FileType::Symlink => EntryKind::Symlink,
            _ => EntryKind::Other,
        };
        out.push((label.to_owned(), kind));
    }
    Ok(out)
}

#[cfg(not(unix))]
pub(crate) fn entries(dir: &Path) -> io::Result<Vec<(String, EntryKind)>> {
    validate_root(dir)?;
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let kind = entry.file_type()?;
        let kind = if kind.is_symlink() {
            EntryKind::Symlink
        } else if kind.is_dir() {
            EntryKind::Directory
        } else if kind.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        out.push((name, kind));
    }
    Ok(out)
}
