//! Serves the package's built-in assets from an otherwise empty data directory.

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_core::{config::OxShelfConfig, repository::Repository};
use oxshelf_lang::Translator;
use oxshelf_views::ViewEngine;
use sqlx::mysql::MySqlPoolOptions;
use tower::ServiceExt;

#[tokio::test]
async fn empty_data_dir_serves_bundled_assets() -> Result<(), Box<dyn std::error::Error>> {
    let data = tempfile::tempdir()?;
    let config = OxShelfConfig::from_pairs([
        ("APP_URL", "https://localhost/wiki"),
        ("CACHE_DRIVER", "array"),
        ("MAIL_DRIVER", "array"),
    ])?;
    let services = Services::load(&config, data.path())?;
    let staging = services.assets.root().to_path_buf();
    assert_ne!(staging, data.path());
    assert_ne!(
        services.translations.translate("auth.log_in", &[], None),
        "auth.log_in"
    );
    assert!(ViewEngine::new(&staging, None)?.has_view("auth.login")?);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(staging.metadata()?.permissions().mode() & 0o777, 0o700);
        assert_eq!(
            staging
                .join("public/dist/mermaid.js")
                .metadata()?
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // The static and license routes must work without connecting to a DB.
    let pool = MySqlPoolOptions::new().connect_lazy("mysql://unused@127.0.0.1:1/unused")?;
    let repo = Repository::new(pool, config.table_prefix().clone());
    let router = web_router(WebApp::new(config, repo, services, data.path())?);
    for (url, source) in [
        ("/wiki/licenses", None),
        (
            "/wiki/dist/mermaid.js",
            Some(include_bytes!("../public/dist/mermaid.js").as_slice()),
        ),
        (
            "/wiki/dist/scalar.css",
            Some(include_bytes!("../public/dist/scalar.css").as_slice()),
        ),
    ] {
        let reply = router
            .clone()
            .oneshot(Request::builder().uri(url).body(Body::empty())?)
            .await?;
        assert_eq!(reply.status(), StatusCode::OK, "{url}");
        let bytes = to_bytes(reply.into_body(), 2 * 1024 * 1024).await?;
        if let Some(source) = source {
            assert!(bytes.as_ref() == source, "{url} bytes differ from package source");
        } else {
            let licenses = std::str::from_utf8(&bytes)?;
            for text in [
                "OxShelf MIT License",
                "BookStack MIT License",
                "Google Material Icons",
                "OxShelf Editor JavaScript",
                "Livewire CSS",
                "Lucide and Feather Icons",
                "ISC",
            ] {
                assert!(licenses.contains(text), "{text} is absent from {url}");
            }
        }
    }
    for asset in [
        "dist/app.js",
        "dist/editor.js",
        "dist/shell.js",
        "dist/v2.css",
        "dist/styles.css",
        "dist/wysiwyg.js",
        "dist/markdown.js",
        "dist/code.js",
        "dist/legacy-modes.js",
        "libs/tinymce",
    ] {
        assert!(!staging.join("public").join(asset).exists());
    }
    assert!(staging.join("public/dist/app/manifest.json").is_file());
    assert!(staging.is_dir());
    assert!(!data.path().join("resources").exists());
    assert!(!staging.join("public/uploads").exists());
    Ok(())
}

#[tokio::test]
async fn partial_disk_tree_falls_back_to_embedded_and_complete_override_wins()
-> Result<(), Box<dyn std::error::Error>> {
    // Disk tree missing only one bundled view (`auth/login.blade.html`) must fall back.
    let partial = tempfile::tempdir()?;
    let crate_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for dir in ["lang", "resources", "public"] {
        copy_dir_all(crate_root.join(dir), partial.path().join(dir))?;
    }
    std::fs::remove_file(partial.path().join("resources/views/auth/login.blade.html"))?;
    let pairs = [
        ("APP_URL", "https://localhost/wiki"),
        ("CACHE_DRIVER", "array"),
        ("MAIL_DRIVER", "array"),
    ];
    let config = OxShelfConfig::from_pairs(pairs)?;
    let services = Services::load(&config, partial.path())?;
    assert_ne!(services.assets.root(), partial.path());
    assert!(
        ViewEngine::new(services.assets.root(), None)?.has_view("auth.login")?,
        "fallback assets must supply missing auth.login template"
    );
    let pool = MySqlPoolOptions::new().connect_lazy("mysql://unused@127.0.0.1:1/unused")?;
    let repo = Repository::new(pool, config.table_prefix().clone());
    let app = WebApp::new(config, repo, services, partial.path())?;
    let reply = web_router(app)
        .oneshot(
            Request::builder()
                .uri("/wiki/dist/mermaid.js")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(reply.status(), StatusCode::OK);

    // Complete disk tree is used directly without extraction and serves overridden assets.
    let complete = tempfile::tempdir()?;
    for dir in ["lang", "resources", "public"] {
        copy_dir_all(crate_root.join(dir), complete.path().join(dir))?;
    }
    let custom_js = b"/* disk-override-marker */";
    std::fs::write(complete.path().join("public/dist/mermaid.js"), custom_js)?;
    let config = OxShelfConfig::from_pairs(pairs)?;
    let services = Services::load(&config, complete.path())?;
    assert_eq!(services.assets.root(), complete.path());
    let pool = MySqlPoolOptions::new().connect_lazy("mysql://unused@127.0.0.1:1/unused")?;
    let repo = Repository::new(pool, config.table_prefix().clone());
    let app = WebApp::new(config, repo, services, complete.path())?;
    let reply = web_router(app)
        .oneshot(
            Request::builder()
                .uri("/wiki/dist/mermaid.js")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(reply.status(), StatusCode::OK);
    let body = to_bytes(reply.into_body(), 1024).await?;
    assert_eq!(body.as_ref(), custom_js);
    Ok(())
}

fn copy_dir_all(src: std::path::PathBuf, dst: std::path::PathBuf) -> std::io::Result<()> {
    std::fs::create_dir_all(&dst)?;
    for entry in std::fs::read_dir(&src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(entry.path(), target)?;
        } else if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
