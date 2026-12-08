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
                .join("public/dist/app.js")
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
            "/wiki/dist/app.js",
            Some(include_bytes!("../public/dist/app.js").as_slice()),
        ),
        (
            "/wiki/libs/tinymce/tinymce.min.js",
            Some(include_bytes!("../public/libs/tinymce/tinymce.min.js").as_slice()),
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
                "TinyMCE",
                "BSD-2-Clause",
                "ISC",
            ] {
                assert!(licenses.contains(text), "{text} is absent from {url}");
            }
        }
    }
    assert!(staging.is_dir());
    assert!(!data.path().join("resources").exists());
    Ok(())
}
