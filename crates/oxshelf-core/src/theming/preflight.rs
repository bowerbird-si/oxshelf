use super::modules::{DIR_FLAGS, FILE_FLAGS, open_dir, visit_modules};
use rustix::fs::{self, AtFlags, Dir, FileType, Mode};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// Read-only report for a BookStack theme directory.
///
/// ```
/// use oxshelf_core::theming::ThemePreflight;
/// let dir = tempfile::tempdir()?;
/// assert!(ThemePreflight::scan(dir.path()).is_ready());
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Serialize)]
pub struct ThemePreflight {
    /// Directory checked by the migration tool.
    pub theme: PathBuf,
    /// Number of migration blockers and inspection errors.
    pub blockers: usize,
    /// File-level diagnostics in deterministic path order.
    pub diagnostics: Vec<ThemeDiagnostic>,
}

/// One ready file, skipped module, migration action, or confinement error.
#[derive(Serialize)]
pub struct ThemeDiagnostic {
    /// Path within the report's theme directory, rendered lossily for non-UTF-8 names.
    pub path: String,
    /// Severity: `info` for notices, `action` for files to migrate, or `error` for invalid input.
    pub severity: &'static str,
    /// Stable machine-readable diagnostic identifier.
    pub code: &'static str,
    /// Human-readable finding and migration suggestion, where appropriate.
    pub message: String,
}

type Inspect<'a> = dyn Fn(&Path, &str) -> Result<(), String> + 'a;

impl ThemePreflight {
    /// Scans a directory without executing PHP, following symlinks, or writing to disk.
    pub fn scan(root: &Path) -> Self {
        Self::scan_with(root, &|_, _| Ok(()))
    }

    /// Scans with the application's validation of registered manifests and migrated templates.
    pub fn scan_with(root: &Path, inspect: &Inspect<'_>) -> Self {
        Self::scan_with_registry(root, inspect, |_| Ok(()))
    }

    /// Scans files and validates the merged registry with the runtime's active modules in folder order.
    pub fn scan_with_registry(
        root: &Path,
        inspect: &Inspect<'_>,
        registry: impl FnOnce(&[PathBuf]) -> Result<(), String>,
    ) -> Self {
        let mut report = Self {
            theme: root.to_owned(),
            blockers: 0,
            diagnostics: Vec::new(),
        };
        match open_dir(root) {
            Ok(dir) => {
                let mut active = BTreeSet::new();
                let discovery = visit_modules(root, |folder, result| {
                    let relative = folder.strip_prefix(root).unwrap_or(folder);
                    match result {
                        Ok(None) => report.add(
                            relative,
                            "info",
                            "skipped_module",
                            "No bookstack-module.json; runtime skips this folder.",
                        ),
                        Ok(Some(module)) => {
                            active.insert(module.folder_name().to_owned());
                        }
                        Err(error) => report.add(relative, "error", "invalid_module", error.to_string()),
                    }
                    Ok(())
                });
                if let Err(error) = discovery {
                    report.add(
                        Path::new("modules"),
                        "error",
                        "module_discovery_error",
                        error.to_string(),
                    );
                }
                if let Err(error) = report.walk(&dir, Path::new(""), 0, &active, inspect) {
                    report.add(Path::new("."), "error", "read_error", error.to_string());
                }
                if !report
                    .diagnostics
                    .iter()
                    .any(|entry| entry.code == "invalid_theme_manifest" && entry.severity != "info")
                {
                    let modules: Vec<_> = active
                        .iter()
                        .map(|name| root.join("modules").join(name))
                        .collect();
                    if let Err(message) = registry(&modules) {
                        report.add(
                            Path::new("oxshelf-theme.json"),
                            "error",
                            "invalid_theme_registry",
                            message,
                        );
                    }
                }
            }
            Err(error) => report.add(
                Path::new("."),
                "error",
                "invalid_theme_directory",
                error.to_string(),
            ),
        }
        report
            .diagnostics
            .sort_by(|a, b| (&a.path, a.code).cmp(&(&b.path, b.code)));
        report
    }

    /// Returns true if there are no actions or errors.
    pub fn is_ready(&self) -> bool {
        self.blockers == 0
    }

    fn add(&mut self, path: &Path, severity: &'static str, code: &'static str, message: impl Into<String>) {
        self.blockers += usize::from(severity != "info");
        self.diagnostics.push(ThemeDiagnostic {
            path: path.to_string_lossy().into_owned(),
            severity,
            code,
            message: message.into(),
        });
    }

    fn enabled(path: &Path, active: &BTreeSet<OsString>) -> bool {
        let mut parts = path.iter();
        parts.next() != Some(OsStr::new("modules"))
            || parts.next().is_none_or(|folder| active.contains(folder))
    }

    fn severity(path: &Path, active: &BTreeSet<OsString>) -> &'static str {
        if Self::enabled(path, active) {
            "error"
        } else {
            "info"
        }
    }

    fn walk(
        &mut self,
        dir: &rustix::fd::OwnedFd,
        prefix: &Path,
        depth: usize,
        active: &BTreeSet<OsString>,
        inspect: &Inspect<'_>,
    ) -> io::Result<()> {
        if depth >= 128 {
            self.add(
                prefix,
                Self::severity(prefix, active),
                "too_deep",
                "Theme paths nested more than 128 levels cannot be inspected.",
            );
            return Ok(());
        }
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let name = OsString::from(OsStr::from_bytes(entry.file_name().to_bytes()));
            if matches!(name.as_bytes(), b"." | b"..") {
                continue;
            }
            let path = prefix.join(&name);
            let result = (|| -> io::Result<()> {
                let stat = fs::statat(dir, &name, AtFlags::SYMLINK_NOFOLLOW)?;
                match FileType::from_raw_mode(stat.st_mode) {
                    FileType::Directory => self.walk(
                        &fs::openat(dir, &name, DIR_FLAGS, Mode::empty())?,
                        &path,
                        depth + 1,
                        active,
                        inspect,
                    )?,
                    FileType::Symlink => self.add(
                        &path,
                        Self::severity(&path, active),
                        "symlink",
                        "Symlinks are not allowed in active themes.",
                    ),
                    FileType::RegularFile => self.check_file(dir, &name, &path, active, inspect)?,
                    _ => {}
                }
                Ok(())
            })();
            if let Err(error) = result {
                self.add(
                    &path,
                    Self::severity(&path, active),
                    "read_error",
                    error.to_string(),
                );
            }
        }
        Ok(())
    }

    fn check_file(
        &mut self,
        dir: &rustix::fd::OwnedFd,
        name: &OsStr,
        path: &Path,
        active: &BTreeSet<OsString>,
        inspect: &Inspect<'_>,
    ) -> io::Result<()> {
        let name_text = name.to_string_lossy();
        let parts: Vec<_> = path.iter().collect();
        let module = (parts.first() == Some(&OsStr::new("modules")))
            .then(|| parts.get(1))
            .flatten();
        let enabled = Self::enabled(path, active);
        let action = if enabled { "action" } else { "info" };
        let report_error = if enabled { "error" } else { "info" };
        let root_file = parts.len() == 1 || (parts.len() == 3 && module.is_some());
        if name == "functions.php" && root_file {
            self.add(
                path,
                action,
                "php_hooks",
                "Replace functions.php with oxshelf-theme.json adjacent includes, ViewBlocks, or Rust hooks.",
            );
        }
        if name_text.ends_with(".php")
            && (parts[0] == "lang" || (parts.len() > 3 && module.is_some() && parts[2] == "lang"))
        {
            self.add(
                path,
                action,
                "php_translation",
                "Convert the PHP translation array to a JSON catalog.",
            );
        }
        let legacy = name_text.ends_with(".blade.php");
        let migrated = name_text.ends_with(".blade.html");
        let manifest = root_file && name == "oxshelf-theme.json";
        if !legacy && !migrated && !manifest {
            return Ok(());
        }
        if legacy {
            self.add(
                path,
                action,
                "legacy_blade",
                "Migrate this Blade PHP template to .blade.html with OxBlade.",
            );
        }
        let mut file = File::from(fs::openat(dir, name, FILE_FLAGS, Mode::empty())?);
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut source = String::new();
        file.read_to_string(&mut source)?;
        if manifest {
            if let Err(message) = inspect(path, &source) {
                self.add(path, report_error, "invalid_theme_manifest", message);
            }
            return Ok(());
        }
        // Literal PHP tags and Blade PHP directives cannot execute in OxBlade.
        let lower = source.to_ascii_lowercase();
        let php_directive = lower.match_indices("@php").any(|(index, _)| {
            !lower[..index].ends_with('@')
                && lower
                    .as_bytes()
                    .get(index + 4)
                    .is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
        });
        if php_directive || lower.contains("<?php") || lower.contains("<?=") {
            self.add(
                path,
                action,
                "inline_php",
                "Port inline PHP to OxBlade expressions or Rust-projected view data.",
            );
        } else if migrated {
            match inspect(path, &source) {
                Ok(()) => self.add(path, "info", "ready_blade", "OxBlade template accepted."),
                Err(message) => self.add(path, action, "invalid_blade", message),
            }
        }
        Ok(())
    }
}
