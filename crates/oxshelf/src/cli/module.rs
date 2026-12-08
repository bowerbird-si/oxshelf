use super::{Args, Console, Result, invalid};
use oxshelf_core::{
    config::OxShelfConfig,
    ssr::SsrUrlValidator,
    theming::{ModuleCollision, ModuleInstall, ModulePackage},
};
use std::{path::Path, time::Duration};

pub(super) async fn install(
    config: &OxShelfConfig,
    root: &Path,
    args: &Args<'_>,
    console: &mut Console<'_>,
) -> Result<u8> {
    let [location] = args.pos.as_slice() else {
        return Err(invalid("provide a module ZIP location"));
    };
    let theme = config
        .get("APP_THEME")
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("configure APP_THEME before installing a module"))?;
    oxshelf_core::theming::active_theme_path(root, Some(theme))?;
    let mode = match (args.has("replace"), args.has("alongside")) {
        (true, true) => return Err(invalid("--replace and --alongside are mutually exclusive")),
        (true, false) => ModuleCollision::Replace,
        (false, true) => ModuleCollision::Alongside,
        _ => ModuleCollision::Report,
    };
    let remote = location.contains("://");
    if remote && !location.to_ascii_lowercase().starts_with("https://") {
        return Err(invalid("remote module locations must use HTTPS"));
    }
    if !console.confirm(
        args,
        "Install this module? Only install modules from trusted sources. [y/N]",
    )? {
        return Ok(1);
    }
    let package = if remote {
        let bytes = SsrUrlValidator::from_config(config)
            .get_bytes_https_only(location, ModulePackage::MAX_BYTES, Duration::from_secs(30), 3)
            .await?;
        ModulePackage::parse(&bytes)?
    } else {
        ModulePackage::from_file(&root.join(location))?
    };
    let mut result = package.install(root, theme, mode)?;
    if matches!(result, ModuleInstall::Collision) {
        if args.has("no-interaction") {
            return Err(invalid("module already exists; choose --replace or --alongside"));
        }
        let choice =
            console.prompt("Module already exists. Type replace or alongside, or leave empty to cancel:")?;
        let mode = match choice.trim() {
            "replace" => ModuleCollision::Replace,
            "alongside" => ModuleCollision::Alongside,
            _ => return Ok(1),
        };
        result = package.install(root, theme, mode)?;
    }
    let ModuleInstall::Installed(slug) = result else {
        return Ok(1);
    };
    if package.has_php_files() {
        writeln!(
            console.err,
            "Warning: module contains PHP-only functions.php or .blade.php files. OxShelf does not execute them."
        )?;
    }
    writeln!(
        console.out,
        "Module installed under themes/{theme}/modules/{slug}."
    )?;
    Ok(0)
}
