use super::modules::{DIR_FLAGS, FILE_FLAGS, open_dir, visit_modules};
use rustix::fs::{self, AtFlags, Dir, FileType, Mode};
use serde::Serialize;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, BufReader},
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

impl ThemePreflight {
    /// Scans a directory without executing PHP, following symlinks, or writing to disk.
    pub fn scan(root: &Path) -> Self {
        let mut report = Self {
            theme: root.to_owned(),
            blockers: 0,
            diagnostics: Vec::new(),
        };
        match open_dir(root) {
            Ok(dir) => {
                if let Err(error) = report.walk(&dir, Path::new(""), 0) {
                    report.add(Path::new("."), "error", "read_error", error.to_string());
                }
                let discovery = visit_modules(root, |folder, result| {
                    let relative = folder.strip_prefix(root).unwrap_or(folder);
                    match result {
                        Ok(None) => report.add(
                            relative,
                            "info",
                            "skipped_module",
                            "No bookstack-module.json; runtime skips this folder.",
                        ),
                        Ok(Some(_)) => {}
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

    fn walk(&mut self, dir: &rustix::fd::OwnedFd, prefix: &Path, depth: usize) -> io::Result<()> {
        if depth >= 128 {
            self.add(
                prefix,
                "error",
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
                    )?,
                    FileType::Symlink => {
                        self.add(&path, "error", "symlink", "Symlinks are not allowed in themes.")
                    }
                    FileType::RegularFile => self.check_file(dir, &name, &path)?,
                    _ => {}
                }
                Ok(())
            })();
            if let Err(error) = result {
                self.add(&path, "error", "read_error", error.to_string());
            }
        }
        Ok(())
    }

    fn check_file(&mut self, dir: &rustix::fd::OwnedFd, name: &OsStr, path: &Path) -> io::Result<()> {
        let name_text = name.to_string_lossy();
        let parts: Vec<_> = path.iter().collect();
        if name == "functions.php" && (parts.len() == 1 || (parts.len() == 3 && parts[0] == "modules")) {
            self.add(
                path,
                "action",
                "php_hooks",
                "Replace functions.php with oxshelf-theme.json adjacent includes, ViewBlocks, or Rust hooks.",
            );
        }
        if name_text.ends_with(".php")
            && (parts[0] == "lang" || (parts.len() > 3 && parts[0] == "modules" && parts[2] == "lang"))
        {
            self.add(
                path,
                "action",
                "php_translation",
                "Convert the PHP translation array to a JSON catalog.",
            );
        }
        let legacy = name_text.ends_with(".blade.php");
        if !legacy && !name_text.ends_with(".blade.html") {
            return Ok(());
        }
        if legacy {
            self.add(
                path,
                "action",
                "legacy_blade",
                "Migrate this Blade PHP template to .blade.html with OxBlade.",
            );
        }
        let file = File::from(fs::openat(dir, name, FILE_FLAGS, Mode::empty())?);
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut has_php = false;
        for line in BufReader::new(file).lines() {
            let line = line?.to_ascii_lowercase();
            if line.contains("@php") || line.contains("<?php") || line.contains("<?=") {
                has_php = true;
                break;
            }
        }
        if has_php {
            self.add(
                path,
                "action",
                "inline_php",
                "Port inline PHP to OxBlade expressions or Rust-projected view data.",
            );
        } else if !legacy {
            self.add(
                path,
                "info",
                "ready_blade",
                "OxBlade template; no inline PHP found.",
            );
        }
        Ok(())
    }
}
