use oxshelf_core::{
    config::OxShelfConfig,
    theming::{ThemePreflight, active_theme_path},
};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: oxshelf theme-migrate --preflight [path] [--json]";

pub fn run(
    args: &[String],
    config: Option<&OxShelfConfig>,
    root: &Path,
    mut out: impl Write,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let mut preflight = false;
    let mut json = false;
    let mut path = None;
    for arg in args {
        match arg.as_str() {
            "--preflight" if !preflight => preflight = true,
            "--json" if !json => json = true,
            path_arg if !path_arg.starts_with('-') && path.is_none() => path = Some(PathBuf::from(path_arg)),
            _ => return Err(io::Error::other(USAGE).into()),
        }
    }
    if !preflight {
        return Err(io::Error::other(USAGE).into());
    }
    let path = match path {
        Some(path) => root.join(path),
        None => {
            let loaded;
            let config = match config {
                Some(config) => config,
                None => {
                    loaded = OxShelfConfig::load(root.join(".env"))?;
                    &loaded
                }
            };
            active_theme_path(root, config.get("APP_THEME"))?
                .ok_or_else(|| io::Error::other("Set APP_THEME or pass a theme directory to --preflight."))?
        }
    };
    let report = scan(root, &path);
    if json {
        serde_json::to_writer_pretty(&mut out, &report)?;
        writeln!(out)?;
    } else {
        writeln!(out, "Theme preflight for {}", path.display())?;
        for entry in &report.diagnostics {
            writeln!(
                out,
                "{} [{}] {} — {}",
                entry.severity, entry.code, entry.path, entry.message
            )?;
        }
        if report.is_ready() {
            writeln!(out, "Ready: no migration blockers found.")?;
        } else {
            writeln!(out, "Not ready: {} migration blocker(s).", report.blockers)?;
        }
    }
    Ok(report.is_ready())
}

pub fn scan(root: &Path, path: &Path) -> ThemePreflight {
    ThemePreflight::scan_with_registry(
        path,
        &|file, source| {
            if file.file_name().is_some_and(|name| name == "oxshelf-theme.json") {
                oxshelf_views::ThemeViews::parse_manifest(source.as_bytes())
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            } else {
                oxshelf_views::check_theme_template(source).map_err(|error| error.to_string())
            }
        },
        |modules| {
            let assets = crate::RuntimeAssets::resolve(root).map_err(|error| error.to_string())?;
            oxshelf_views::validate_theme_registry(assets.root(), path, modules)
                .map_err(|error| error.to_string())
        },
    )
}
