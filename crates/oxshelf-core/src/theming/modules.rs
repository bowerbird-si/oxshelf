use rustix::{
    fd::OwnedFd,
    fs::{self, AtFlags, Dir, FileType, Mode, OFlags},
    io::Errno,
};
use serde::Deserialize;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

pub(super) const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
pub(super) const FILE_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
const MANIFEST: &str = "bookstack-module.json";

/// Metadata and a confined snapshot of the head fragments of an installed theme module.
///
/// See [`ThemeModuleManager::load`] for discovery.
#[derive(Clone, Debug)]
pub struct ThemeModule {
    /// Display name declared in the manifest.
    pub name: String,
    /// Required manifest description, which may be empty.
    pub description: String,
    /// Manifest version, with the original optional `v` prefix.
    pub version: String,
    folder_name: OsString,
    pub(super) head: Vec<String>,
}

impl ThemeModule {
    /// Returns the single directory component identifying the module under `modules/`.
    pub fn folder_name(&self) -> &OsStr {
        &self.folder_name
    }
}

/// Errors while discovering theme modules.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ThemeModuleError {
    /// An entry could not be opened safely or its contents could not be read.
    #[error("could not read theme entry {path:?}: {source}")]
    Io {
        /// Entry being loaded.
        path: PathBuf,
        /// Filesystem or UTF-8 read error.
        #[source]
        source: io::Error,
    },
    /// A manifest was not valid JSON or did not have the expected field types.
    #[error("invalid theme module manifest {path:?}: {source}")]
    Json {
        /// Manifest being loaded.
        path: PathBuf,
        /// JSON decoding error, including missing required fields.
        #[source]
        source: serde_json::Error,
    },
    /// A manifest object contained an invalid name or version.
    #[error("invalid {field} in theme module manifest {path:?}")]
    InvalidManifest {
        /// Manifest being loaded.
        path: PathBuf,
        /// The invalid field or object shape.
        field: &'static str,
    },
}

#[derive(Deserialize)]
pub(super) struct Manifest {
    pub(super) name: String,
    description: String,
    version: String,
}

/// Discovers enabled modules and reads their web head fragments.
pub struct ThemeModuleManager;

impl ThemeModuleManager {
    /// Loads modules in folder order, skipping folders without a manifest.
    /// All directories and files are opened without following symlinks.
    ///
    /// ```
    /// let root = tempfile::tempdir()?;
    /// let modules = oxshelf_core::theming::ThemeModuleManager::load(root.path())?;
    /// assert!(modules.is_empty());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn load(theme_root: &Path) -> Result<Vec<ThemeModule>, ThemeModuleError> {
        let mut loaded = Vec::new();
        visit_modules(theme_root, |_, result| {
            if let Some(module) = result? {
                loaded.push(module);
            }
            Ok(())
        })?;
        Ok(loaded)
    }
}

pub(super) fn visit_modules(
    theme_root: &Path,
    mut visit: impl FnMut(&Path, Result<Option<ThemeModule>, ThemeModuleError>) -> Result<(), ThemeModuleError>,
) -> Result<(), ThemeModuleError> {
    let modules_path = theme_root.join("modules");
    let Some(modules) = optional(open_dir(&modules_path)).map_err(io_at(&modules_path))? else {
        return Ok(());
    };
    for name in entries(&modules, FileType::Directory).map_err(io_at(&modules_path))? {
        let path = modules_path.join(&name);
        visit(&path, load_module(&modules, &path, name))?;
    }
    Ok(())
}

fn load_module(
    modules: &OwnedFd,
    folder_path: &Path,
    folder_name: OsString,
) -> Result<Option<ThemeModule>, ThemeModuleError> {
    let folder = fs::openat(modules, &folder_name, DIR_FLAGS, Mode::empty())
        .map_err(|error| io_at(folder_path)(error.into()))?;
    let path = folder_path.join(MANIFEST);
    let Some(contents) = optional(read_file(&folder, OsStr::new(MANIFEST))).map_err(io_at(&path))? else {
        return Ok(None);
    };
    let manifest = read_manifest(&path, &contents)?;
    let head_path = folder_path.join("head");
    let mut head = Vec::new();
    if let Some(dir) = optional_head(&folder).map_err(io_at(&head_path))? {
        for name in entries(&dir, FileType::RegularFile).map_err(io_at(&head_path))? {
            if Path::new(&name).extension() == Some(OsStr::new("html")) && !name.as_bytes().starts_with(b".")
            {
                head.push(read_file(&dir, &name).map_err(io_at(&head_path.join(&name)))?);
            }
        }
    }
    Ok(Some(ThemeModule {
        name: manifest.name,
        description: manifest.description,
        version: manifest.version,
        folder_name,
        head,
    }))
}

pub(super) fn read_manifest(path: &Path, contents: &str) -> Result<Manifest, ThemeModuleError> {
    let json_error = |source| ThemeModuleError::Json {
        path: path.to_owned(),
        source,
    };
    let invalid = |field| ThemeModuleError::InvalidManifest {
        path: path.to_owned(),
        field,
    };
    let value: serde_json::Value = serde_json::from_str(contents).map_err(json_error)?;
    if !value.is_object() {
        return Err(invalid("object"));
    }
    let manifest: Manifest = serde_json::from_value(value).map_err(json_error)?;
    if manifest.name.trim().is_empty() || manifest.name == "0" {
        return Err(invalid("name"));
    }
    static VERSION: LazyLock<Option<regex::Regex>> =
        LazyLock::new(|| regex::Regex::new(r"\Av?[0-9]+\.[0-9]+\.[0-9]+(?:-.*)?\z").ok());
    if !VERSION
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(&manifest.version))
    {
        return Err(invalid("version"));
    }
    Ok(manifest)
}

fn io_at(path: &Path) -> impl FnOnce(io::Error) -> ThemeModuleError + '_ {
    |source| ThemeModuleError::Io {
        path: path.to_owned(),
        source,
    }
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    let mut fd = fs::openat(
        fs::CWD,
        if path.is_absolute() { "/" } else { "." },
        DIR_FLAGS,
        Mode::empty(),
    )?;
    for component in path.components() {
        let name = match component {
            Component::Normal(name) => name,
            Component::ParentDir => OsStr::new(".."),
            Component::RootDir | Component::CurDir => continue,
            Component::Prefix(_) => return Err(io::ErrorKind::InvalidInput.into()),
        };
        fd = fs::openat(&fd, name, DIR_FLAGS, Mode::empty())?;
    }
    Ok(fd)
}

fn optional_head(folder: &OwnedFd) -> io::Result<Option<OwnedFd>> {
    match fs::openat(folder, "head", DIR_FLAGS, Mode::empty()) {
        Ok(fd) => Ok(Some(fd)),
        // A missing/non-directory optional head (including symlinks) contributes nothing.
        Err(Errno::NOTDIR | Errno::NOENT | Errno::LOOP) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn entries(dir: &OwnedFd, kind: FileType) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let stat = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) == kind {
            names.push(OsStr::from_bytes(name.to_bytes()).to_owned());
        }
    }
    names.sort();
    Ok(names)
}

pub(super) fn read_file(dir: &OwnedFd, name: &OsStr) -> io::Result<String> {
    let mut file = File::from(fs::openat(dir, name, FILE_FLAGS, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theming::CustomHtmlHeadContentProvider;
    use std::{fs, os::unix::fs::symlink};

    type Result = std::result::Result<(), Box<dyn std::error::Error>>;
    const VALID: &str = r#"{"name":"Theme test","description":"","version":"v1.2.3-beta"}"#;

    #[test]
    fn discovery_and_head_merge_use_folder_order_not_manifest_order() -> Result {
        let root = tempfile::tempdir()?;
        let modules = root.path().join("modules");
        for (folder, name) in [("z", "First name"), ("a", "Last name")] {
            let path = modules.join(folder);
            fs::create_dir_all(path.join("head"))?;
            fs::write(
                path.join(MANIFEST),
                format!(r#"{{"name":"{name}","description":"Example","version":"1.0.0"}}"#),
            )?;
            fs::write(
                path.join("head/20.html"),
                format!("<style>/* {folder}-20 */</style>"),
            )?;
            fs::write(
                path.join("head/10.html"),
                format!("<script>/* {folder}-10 */</script>"),
            )?;
            fs::write(path.join("head/ignore.txt"), "not html")?;
            fs::write(path.join("head/.hidden.html"), "hidden html")?;
        }
        fs::create_dir(modules.join("missing-manifest"))?;
        fs::write(modules.join("not-a-folder"), VALID)?;
        let mut loaded = ThemeModuleManager::load(root.path())?;
        assert_eq!(
            loaded
                .iter()
                .map(|module| module.folder_name())
                .collect::<Vec<_>>(),
            ["a", "z"]
        );
        assert_eq!(loaded[0].name, "Last name");
        assert_eq!(loaded[0].description, "Example");
        assert_eq!(loaded[0].version, "1.0.0");
        loaded.reverse();
        let custom = "<style>/* custom */</style>";
        let web = CustomHtmlHeadContentProvider::for_web(custom, &loaded, "web");
        assert_eq!(web.matches(r#"nonce="web""#).count(), 5);
        let markers = ["custom", "a-10", "a-20", "z-10", "z-20"];
        assert!(
            markers
                .windows(2)
                .all(|pair| web.find(pair[0]) < web.find(pair[1]))
        );
        assert!(!web.contains("not html"));
        assert!(!web.contains("hidden html"));
        assert_eq!(CustomHtmlHeadContentProvider::for_export(custom), custom);
        Ok(())
    }

    #[test]
    fn invalid_manifests_fail_with_typed_errors() -> Result {
        let root = tempfile::tempdir()?;
        let folder = root.path().join("modules/bad");
        fs::create_dir_all(&folder)?;
        let manifest = folder.join(MANIFEST);
        for json in [
            "{",
            r#"{"version":"1.0.0"}"#,
            r#"{"name":"Theme"}"#,
            r#"{"name":1,"description":"","version":"1.0.0"}"#,
        ] {
            fs::write(&manifest, json)?;
            assert!(
                matches!(ThemeModuleManager::load(root.path()), Err(ThemeModuleError::Json {path, ..}) if path == manifest)
            );
        }
        for (json, field_name) in [
            (r#"["Test","", "1.0.0"]"#, "object"),
            (r#"{"name":"","description":"","version":"1.0.0"}"#, "name"),
            (
                r#"{"name":"Test","description":"","version":"latest"}"#,
                "version",
            ),
        ] {
            fs::write(&manifest, json)?;
            assert!(
                matches!(ThemeModuleManager::load(root.path()), Err(ThemeModuleError::InvalidManifest { field, .. }) if field == field_name)
            );
        }
        fs::write(&manifest, VALID)?;
        let loaded = ThemeModuleManager::load(root.path())?;
        assert_eq!(loaded[0].version, "v1.2.3-beta");
        Ok(())
    }

    #[test]
    fn manifest_requires_a_description_but_accepts_an_empty_string() -> Result {
        let path = Path::new(MANIFEST);
        assert!(read_manifest(path, VALID)?.description.is_empty());
        for json in [
            r#"{"name":"Theme test","version":"v1.2.3-beta"}"#,
            r#"{"name":"Theme test","description":null,"version":"v1.2.3-beta"}"#,
        ] {
            assert!(matches!(
                read_manifest(path, json),
                Err(ThemeModuleError::Json { .. })
            ));
        }
        Ok(())
    }

    #[test]
    fn module_discovery_never_reads_through_symlinks() -> Result {
        let root = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        fs::write(outside.path().join(MANIFEST), VALID)?;
        fs::write(outside.path().join("secret.html"), "outside file")?;
        let modules = root.path().join("modules");
        symlink(outside.path(), &modules)?;
        assert!(matches!(
            ThemeModuleManager::load(root.path()),
            Err(ThemeModuleError::Io { .. })
        ));
        fs::remove_file(&modules)?;
        fs::create_dir(&modules)?;
        symlink(outside.path(), modules.join("outside-module"))?;
        let local = modules.join("local");
        fs::create_dir(&local)?;
        symlink(outside.path().join(MANIFEST), local.join(MANIFEST))?;
        assert!(matches!(
            ThemeModuleManager::load(root.path()),
            Err(ThemeModuleError::Io { .. })
        ));
        fs::remove_file(local.join(MANIFEST))?;
        fs::write(local.join(MANIFEST), VALID)?;
        symlink(outside.path(), local.join("head"))?;
        assert_eq!(ThemeModuleManager::load(root.path())?.len(), 1);
        assert!(ThemeModuleManager::load(root.path())?[0].head.is_empty());
        fs::remove_file(local.join("head"))?;
        fs::create_dir(local.join("head"))?;
        symlink(outside.path().join("secret.html"), local.join("head/escape.html"))?;
        assert!(ThemeModuleManager::load(root.path())?[0].head.is_empty());
        Ok(())
    }
}
