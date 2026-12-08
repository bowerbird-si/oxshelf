use super::modules::{open_dir, read_file, read_manifest};
use rand::distr::{Alphanumeric, SampleString};
use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, Dir, FileType, Mode, OFlags},
    io::Errno,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::File,
    io::{self, Cursor, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const MAX_BYTES: u64 = 50 * 1024 * 1024;
const MAX_MANIFEST: usize = 64 * 1024;
const MAX_ENTRIES: usize = 2048;
const MANIFEST: &str = "bookstack-module.json";

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// How to handle another installed module with the same name or directory slug.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModuleCollision {
    /// Report a collision without modifying the existing module.
    Report,
    /// Install to a previously unused folder.
    Alongside,
    /// Atomically replace one existing module with the same name.
    Replace,
}

/// Result of publishing a validated theme module.
pub enum ModuleInstall {
    /// A module name or folder already exists.
    Collision,
    /// The folder name under the active theme's modules directory.
    Installed(String),
}

/// A bounded, validated BookStack theme archive ready to install.
///
/// ```
/// assert!(oxshelf_core::theming::ModulePackage::parse(b"not a zip").is_err());
/// ```
pub struct ModulePackage {
    name: String,
    slug: String,
    files: BTreeMap<String, Vec<u8>>,
    php_files: bool,
}

impl ModulePackage {
    /// Maximum compressed and decompressed archive size.
    pub const MAX_BYTES: u64 = MAX_BYTES;

    /// Reads a local ZIP through a non-symlink regular file descriptor, then validates it.
    ///
    /// ```no_run
    /// let module = oxshelf_core::theming::ModulePackage::from_file(std::path::Path::new("module.zip"))?;
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn from_file(path: &Path) -> io::Result<Self> {
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        {
            return Err(invalid("local module must be a .zip file"));
        }
        let parent = path.parent().ok_or_else(|| invalid("invalid module path"))?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        let dir = open_dir(parent)?;
        let name = path
            .file_name()
            .ok_or_else(|| invalid("invalid module filename"))?;
        let file = File::from(fs::openat(
            &dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        if !file.metadata()?.is_file() {
            return Err(invalid("module ZIP must be a regular file"));
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        Self::parse(&bytes)
    }

    /// Validates entry names, types, uniqueness, manifest and actual streamed payload lengths.
    ///
    /// ```
    /// assert!(oxshelf_core::theming::ModulePackage::parse(&[]).is_err());
    /// ```
    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid("compressed module exceeds 50 MiB"));
        }
        let mut archive =
            zip::unstable::read::ZipIterable::try_new(Cursor::new(bytes), zip::read::Config::default())
                .map_err(io::Error::other)?
                .enforce_header_consistency(true);
        if archive.len() > MAX_ENTRIES {
            return Err(invalid("module contains too many entries"));
        }
        let mut files = BTreeMap::new();
        let mut dirs = BTreeSet::new();
        let mut remaining = MAX_BYTES;
        let mut entries = archive
            .files_with_cloned_reader(zip::ZipReadOptions::default())
            .map_err(io::Error::other)?;
        while let Some(entry) = entries.next() {
            let entry = entry.map_err(io::Error::other)?;
            let raw = std::str::from_utf8(entry.name_raw()).map_err(io::Error::other)?;
            let is_dir = entry.is_dir();
            let name = raw.strip_suffix('/').unwrap_or(raw);
            let mode = entry.unix_mode().unwrap_or_default() & 0o170000;
            if entry.is_symlink()
                || (mode != 0 && mode != if is_dir { 0o040000 } else { 0o100000 })
                || name.len() > 1024
                || name.contains(['\\', ':'])
                || name.chars().any(char::is_control)
                || name.split('/').count() > 24
                || name
                    .split('/')
                    .any(|part| part.is_empty() || part == "." || part == ".." || part.len() > 255)
            {
                return Err(invalid("module ZIP contains an unsafe path or entry type"));
            }
            if is_dir {
                if entry.size() != 0 || !dirs.insert(name.to_owned()) || files.contains_key(name) {
                    return Err(invalid("module ZIP has conflicting directory entries"));
                }
                continue;
            }
            if dirs.contains(name) || files.contains_key(name) {
                return Err(invalid("module ZIP has duplicate paths"));
            }
            let name = name.to_owned();
            let limit = if name.rsplit('/').next() == Some(MANIFEST) {
                remaining.min(MAX_MANIFEST as u64)
            } else {
                remaining
            };
            if entry.size() > limit {
                return Err(invalid("module exceeds decompressed byte budget"));
            }
            let mut data = Vec::new();
            entry.take(limit + 1).read_to_end(&mut data)?;
            if data.len() as u64 > limit {
                return Err(invalid("module exceeds decompressed byte budget"));
            }
            remaining -= data.len() as u64;
            files.insert(name, data);
        }
        for name in files.keys().chain(dirs.iter()) {
            let mut parent = name.as_str();
            while let Some((next, _)) = parent.rsplit_once('/') {
                if files.contains_key(next) {
                    return Err(invalid("module ZIP places entries beneath a file"));
                }
                parent = next;
            }
        }
        let mut manifests = files.keys().filter(|name| {
            name.as_str() == MANIFEST || name.split_once('/').is_some_and(|(_, tail)| tail == MANIFEST)
        });
        let path = manifests
            .next()
            .ok_or_else(|| invalid("no bookstack-module.json in the module archive"))?;
        if manifests.next().is_some() {
            return Err(invalid("multiple bookstack-module.json manifests"));
        }
        let prefix = path
            .rsplit_once('/')
            .map_or(String::new(), |(dir, _)| format!("{dir}/"));
        let manifest = read_manifest(
            Path::new(MANIFEST),
            std::str::from_utf8(&files[path]).map_err(io::Error::other)?,
        )
        .map_err(io::Error::other)?;
        let slug = module_slug(&manifest.name)?;
        let mut php_files = false;
        let mut packaged = BTreeMap::new();
        for (path, data) in files {
            let Some(name) = path.strip_prefix(&prefix) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            php_files |= lower.ends_with(".blade.php") || lower.rsplit('/').next() == Some("functions.php");
            packaged.insert(name.to_owned(), data);
        }
        Ok(Self {
            files: packaged,
            name: manifest.name,
            slug,
            php_files,
        })
    }

    /// Reports whether the archive carries PHP theme code that OxShelf does not execute.
    ///
    /// ```no_run
    /// # fn notice(module: &oxshelf_core::theming::ModulePackage) {
    /// let needs_porting = module.has_php_files();
    /// # }
    /// ```
    pub const fn has_php_files(&self) -> bool {
        self.php_files
    }

    /// Publishes an archive beneath `root/themes/<theme>/modules` using descriptor-relative writes.
    ///
    /// ```no_run
    /// # fn install(module: &oxshelf_core::theming::ModulePackage) -> std::io::Result<()> {
    /// use oxshelf_core::theming::ModuleCollision;
    /// module.install(std::path::Path::new("."), "custom", ModuleCollision::Report)?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn install(&self, root: &Path, theme: &str, collision: ModuleCollision) -> io::Result<ModuleInstall> {
        if super::active_theme_path(root, Some(theme))?.is_none() {
            return Err(invalid("configure APP_THEME before installing a module"));
        }
        let root = open_dir(root)?;
        let themes = child_dir(&root, "themes")?;
        let theme = child_dir(&themes, theme)?;
        let modules = child_dir(&theme, "modules")?;
        let mut same_name = BTreeSet::new();
        for entry in Dir::read_from(&modules)? {
            let entry = entry?;
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let folder = match fs::openat(&modules, name, DIR_FLAGS, Mode::empty()) {
                Ok(folder) => folder,
                Err(Errno::NOTDIR | Errno::LOOP | Errno::NOENT) => continue,
                Err(error) => return Err(error.into()),
            };
            let metadata = match read_file(&folder, OsStr::new(MANIFEST)) {
                Ok(data) => data,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let record = read_manifest(Path::new(MANIFEST), &metadata).map_err(io::Error::other)?;
            if record.name == self.name {
                same_name.insert(String::from_utf8(name.to_bytes().to_vec()).map_err(io::Error::other)?);
            }
        }
        let mut slug = self.slug.clone();
        let exists = present(&modules, &slug)?;
        let mut replace = false;
        if exists || !same_name.is_empty() {
            match collision {
                ModuleCollision::Report => return Ok(ModuleInstall::Collision),
                ModuleCollision::Alongside => {
                    let suffix = Alphanumeric
                        .sample_string(&mut rand::rng(), 10)
                        .to_ascii_lowercase();
                    slug = format!("{slug}-{suffix}");
                }
                ModuleCollision::Replace => {
                    if same_name.len() != 1 {
                        return Err(invalid(
                            "replacement requires exactly one installed module of the same name",
                        ));
                    }
                    slug = same_name
                        .into_iter()
                        .next()
                        .ok_or_else(|| invalid("no module to replace"))?;
                    replace = true;
                }
            }
        }
        let stage = format!(
            ".oxshelf-stage-{}",
            Alphanumeric.sample_string(&mut rand::rng(), 20)
        );
        fs::mkdirat(&theme, &stage, Mode::from_bits_truncate(0o700))?;
        let result = (|| {
            let stage_dir = fs::openat(&theme, &stage, DIR_FLAGS, Mode::empty())?;
            for (relative, bytes) in &self.files {
                let (parent, name) = relative.rsplit_once('/').unwrap_or(("", relative));
                let mut dir = stage_dir.try_clone()?;
                for part in parent.split('/').filter(|part| !part.is_empty()) {
                    dir = child_dir(&dir, part)?;
                }
                let mut file = File::from(fs::openat(
                    &dir,
                    name,
                    OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::from_bits_truncate(0o644),
                )?);
                file.write_all(bytes)?;
            }
            fs::fchmod(&stage_dir, Mode::from_bits_truncate(0o755))?;
            publish(&theme, &stage, &modules, &slug, replace)
        })();
        if result.is_err() || replace {
            remove_tree(&theme, OsStr::new(&stage))?;
        }
        result?;
        Ok(ModuleInstall::Installed(slug))
    }
}

fn module_slug(value: &str) -> io::Result<String> {
    let slug = value
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    let slug = &slug[..slug.len().min(100)];
    if slug.is_empty() {
        Ok(format!(
            "module-{}",
            Alphanumeric
                .sample_string(&mut rand::rng(), 12)
                .to_ascii_lowercase()
        ))
    } else {
        Ok(slug.trim_end_matches('-').into())
    }
}

fn child_dir(parent: &OwnedFd, name: &str) -> io::Result<OwnedFd> {
    match fs::mkdirat(parent, name, Mode::from_bits_truncate(0o755)) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(fs::openat(parent, name, DIR_FLAGS, Mode::empty())?)
}

fn present(dir: &OwnedFd, name: &str) -> io::Result<bool> {
    match fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish(src: &OwnedFd, stage: &str, dest: &OwnedFd, slug: &str, replace: bool) -> io::Result<()> {
    let flag = if replace {
        fs::RenameFlags::EXCHANGE
    } else {
        fs::RenameFlags::NOREPLACE
    };
    Ok(fs::renameat_with(src, stage, dest, slug, flag)?)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn publish(_src: &OwnedFd, _stage: &str, _dest: &OwnedFd, _slug: &str, _replace: bool) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic module publishing is not supported on this platform",
    ))
}

fn remove_tree(parent: &OwnedFd, name: &OsStr) -> io::Result<()> {
    let stat = fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        return Ok(fs::unlinkat(parent, name, AtFlags::empty())?);
    }
    let dir = fs::openat(parent, name, DIR_FLAGS, Mode::empty())?;
    for entry in Dir::read_from(&dir)? {
        let entry = entry?;
        let child = entry.file_name().to_bytes();
        if !matches!(child, b"." | b"..") {
            remove_tree(&dir, OsStr::from_bytes(child))?;
        }
    }
    Ok(fs::unlinkat(parent, name, AtFlags::REMOVEDIR)?)
}
