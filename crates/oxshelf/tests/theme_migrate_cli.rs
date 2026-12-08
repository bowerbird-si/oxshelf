//! Exercises the theme migration CLI without loading a database.

use std::{fs, path::Path, process::Command};

type Result = std::result::Result<(), Box<dyn std::error::Error>>;

fn command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_oxshelf"))
}

#[test]
fn ready_and_skipped_modules_are_informational_and_active_theme_needs_no_db() -> Result {
    let dir = tempfile::tempdir()?;
    let theme = dir.path().join("themes/example");
    fs::create_dir_all(theme.join("modules/skipped"))?;
    fs::write(theme.join("one.blade.html"), "<code>todo()</code>")?;
    fs::write(theme.join("modules/skipped/functions.php"), "<?php not loaded")?;
    fs::write(theme.join("modules/skipped/bad.blade.html"), [0xff])?;
    #[cfg(unix)]
    std::os::unix::fs::symlink("bad.blade.html", theme.join("modules/skipped/linked.blade.html"))?;
    let result = command()
        .current_dir(dir.path())
        .env("APP_THEME", "example")
        .env("APP_ENV", "testing")
        .args(["theme-migrate", "--preflight"])
        .output()?;
    let output = String::from_utf8(result.stdout)?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    for message in [
        "Ready: no migration blockers",
        "skipped_module",
        "ready_blade",
        "info [php_hooks] modules/skipped/functions.php",
        "info [read_error] modules/skipped/bad.blade.html",
        #[cfg(unix)]
        "info [symlink] modules/skipped/linked.blade.html",
    ] {
        assert!(output.contains(message), "{output}");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn json_reports_php_symlinks_and_multiple_invalid_modules_without_writes() -> Result {
    let dir = tempfile::tempdir()?;
    let theme = dir.path();
    for path in ["modules/bad-a", "modules/bad-z", "modules/valid", "lang/en"] {
        fs::create_dir_all(theme.join(path))?;
    }
    for (path, contents) in [
        ("layout.blade.php", "@php echo 1; @endphp"),
        ("new.blade.html", "<?php echo 'not ready'; ?>"),
        ("functions.php", "<?php"),
        ("modules/valid/functions.php", "<?php"),
        ("lang/en/common.php", "<?php return [];"),
        ("modules/bad-a/bookstack-module.json", "{"),
        ("modules/bad-z/bookstack-module.json", "{}"),
        (
            "modules/valid/bookstack-module.json",
            r#"{"name":"Fixture","description":"","version":"1.0.0"}"#,
        ),
    ] {
        fs::write(theme.join(path), contents)?;
    }
    std::os::unix::fs::symlink(Path::new("/"), theme.join("escape"))?;
    let result = command()
        .args(["theme-migrate", "--preflight", "--json"])
        .arg(theme)
        .output()?;
    assert_eq!(result.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(report["blockers"], 9);
    let findings = report["diagnostics"].as_array().ok_or("no diagnostic list")?;
    for (path, code) in [
        ("layout.blade.php", "legacy_blade"),
        ("layout.blade.php", "inline_php"),
        ("new.blade.html", "inline_php"),
        ("escape", "symlink"),
        ("functions.php", "php_hooks"),
        ("modules/valid/functions.php", "php_hooks"),
        ("lang/en/common.php", "php_translation"),
        ("modules/bad-a", "invalid_module"),
        ("modules/bad-z", "invalid_module"),
    ] {
        assert!(
            findings
                .iter()
                .any(|finding| finding["path"] == path && finding["code"] == code),
            "{path}: {code}"
        );
    }
    assert_eq!(
        fs::read_to_string(theme.join("layout.blade.php"))?,
        "@php echo 1; @endphp"
    );
    assert!(fs::symlink_metadata(theme.join("escape"))?.is_symlink());
    Ok(())
}

#[test]
fn invalid_logical_manifest_and_unported_php_expressions_are_blockers() -> Result {
    let dir = tempfile::tempdir()?;
    for (file, contents) in [
        ("oxshelf-theme.json", r#"{"view_blocks":[{"id":"bad"}]}"#),
        ("plain.blade.html", r#"<html lang="{{ $locale->htmlLang() }}">"#),
        ("helper.blade.html", "{{ get_bookstack_instance() }}"),
    ] {
        fs::write(dir.path().join(file), contents)?;
    }
    let output = command()
        .args(["theme-migrate", "--preflight", "--json"])
        .arg(dir.path())
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["blockers"], 3);
    for (path, code) in [
        ("oxshelf-theme.json", "invalid_theme_manifest"),
        ("plain.blade.html", "invalid_blade"),
        ("helper.blade.html", "invalid_blade"),
    ] {
        assert!(
            report["diagnostics"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["path"] == path && row["code"] == code)),
            "{report}"
        );
    }
    Ok(())
}

#[test]
fn merged_registry_rejects_duplicate_ids_and_missing_templates() -> Result {
    let dir = tempfile::tempdir()?;
    let theme = dir.path();
    let module = theme.join("modules/extra");
    fs::create_dir_all(module.join("views"))?;
    fs::write(
        module.join("bookstack-module.json"),
        r#"{"name":"Fixture","description":"","version":"1.0.0"}"#,
    )?;
    fs::write(module.join("views/example.blade.html"), "<code>todo()</code>")?;
    let manifest = |id, template| {
        serde_json::json!({"view_blocks":[{
            "id":id, "location":"home-default", "default_position":"left", "label":"Example", "template":template,
        }]})
    };
    fs::write(
        module.join("oxshelf-theme.json"),
        manifest("example", "example").to_string(),
    )?;
    for (id, template, message) in [
        ("example", "example", "duplicate view block"),
        ("second", "absent", "absent"),
    ] {
        fs::write(
            theme.join("oxshelf-theme.json"),
            manifest(id, template).to_string(),
        )?;
        let output = command()
            .args(["theme-migrate", "--preflight", "--json"])
            .arg(theme)
            .output()?;
        assert_eq!(output.status.code(), Some(1));
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(report["blockers"], 1);
        assert!(
            report["diagnostics"].as_array().is_some_and(|rows| rows
                .iter()
                .any(|row| row["code"] == "invalid_theme_registry"
                    && row["message"].as_str().is_some_and(|text| text.contains(message)))),
            "{report}"
        );
    }
    let deployment = tempfile::tempdir()?;
    let built_in = deployment.path().join("resources/views/common");
    fs::create_dir_all(&built_in)?;
    for dir in ["resources/icons", "lang", "public/dist"] {
        fs::create_dir_all(deployment.path().join(dir))?;
    }
    fs::write(built_in.join("fallback.blade.html"), "Built-in fallback")?;
    fs::write(
        theme.join("oxshelf-theme.json"),
        manifest("second", "common.fallback").to_string(),
    )?;
    let output = command()
        .current_dir(deployment.path())
        .args(["theme-migrate", "--preflight"])
        .arg(theme)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(())
}
