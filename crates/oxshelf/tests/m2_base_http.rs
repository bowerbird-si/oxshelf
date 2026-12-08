//! M2 request handling through the mounted web router.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use common::{Result, live};
use futures_util::stream;
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    config::OxShelfConfig, repository::Repository, schema::TablePrefix, settings::SettingsRepo,
};
use serde_json::json;
use sqlx::{AssertSqlSafe, mysql::MySqlPoolOptions};
use std::{convert::Infallible, path::Path, time::Duration};
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PREF: &str = "/wiki/preferences/change-view/books";
const MULTIPART: &str = "multipart/form-data; boundary=oxshelf-boundary";
const MIB: usize = 1024 * 1024;

fn router(repo: Repository, root: &Path, sessions: FileSessions) -> Result<Router> {
    let config = OxShelfConfig::from_pairs([
        ("APP_URL", "https://example.test/wiki"),
        ("MAIL_DRIVER", "array"),
        ("CACHE_DRIVER", "array"),
        ("FILE_UPLOAD_SIZE_LIMIT", "5"),
    ])?;
    let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
    services.sessions = Box::new(sessions);
    Ok(web_router(WebApp::new(config, repo, services, root)?))
}

fn multipart(file_bytes: usize, token: Option<&str>) -> Body {
    fn part(name: &str, value: &str) -> Bytes {
        Bytes::from(format!(
            "--oxshelf-boundary\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ))
    }
    let preamble = Bytes::from_static(
        b"--oxshelf-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n",
    );
    let chunk = Bytes::from(vec![0xa5; 16 * 1024]);
    let file = (0..file_bytes)
        .step_by(chunk.len())
        .map(move |sent| chunk.slice(..chunk.len().min(file_bytes - sent)));
    // Form metadata follows the file, as it can in browser uploads.
    let fields = [part("view", "grid"), part("_method", "PATCH")];
    let last = Bytes::from_static(b"--oxshelf-boundary--\r\n");
    Body::from_stream(stream::iter(
        std::iter::once(preamble)
            .chain(file)
            .chain([Bytes::from_static(b"\r\n")])
            .chain(fields)
            .chain(token.map(|token| part("_token", token)))
            .chain([last])
            .map(Ok::<_, Infallible>),
    ))
}

async fn send_form(
    router: &Router,
    method: Method,
    content_type: &str,
    body: Body,
    csrf: Option<&str>,
) -> Result<Response<Body>> {
    let mut request = Request::builder()
        .method(method)
        .uri(PREF)
        .header(header::COOKIE, format!("oxshelf_session={SESSION}"))
        .header(header::CONTENT_TYPE, content_type);
    if let Some(csrf) = csrf {
        request = request.header("X-CSRF-TOKEN", csrf);
    }
    Ok(router.clone().oneshot(request.body(body)?).await?)
}

#[tokio::test]
async fn mounted_multipart_and_typed_json_keep_csrf_and_method_rules() -> Result {
    live(|f| async move {
        let session_dir = tempfile::tempdir()?;
        let sessions = FileSessions::new(session_dir.path(), Duration::from_secs(3600));
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&f.pool)
            .await?;
        let admin = f.repo.session_user(1).await?.ok_or("missing seeded admin")?;
        sessions.write(
            SESSION,
            &serde_json::to_vec(&json!({
                "csrf": TOKEN, "user_id": 1, "fingerprint": admin.session_fingerprint(TOKEN.as_bytes()),
                "flash": {}, "old": {}, "errors": {},
            }))?,
        )?;
        let router = router(f.repo.clone(), Path::new(ROOT), sessions)?;
        let settings = SettingsRepo::new(&f.repo);

        let upload = |size, token| send_form(&router, Method::POST, MULTIPART, multipart(size, token), None);
        let response = upload(5 * MIB + 1, Some(TOKEN)).await?;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let response = upload(3, None).await?;
        assert_eq!(response.status().as_u16(), 419);
        let response = upload(5 * MIB, Some(TOKEN)).await?;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(settings.get_user(1, "books_view_type").await?, "grid");

        let json = r#"{"view":"list","order":[3,1,2],"options":{"filters":["page"]},"_method":"PATCH"}"#;
        let send_json = |method, csrf| send_form(&router, method, "application/json", Body::from(json), csrf);
        assert_eq!(send_json(Method::PATCH, None).await?.status().as_u16(), 419);
        assert_eq!(
            send_json(Method::POST, Some(TOKEN)).await?.status(),
            StatusCode::METHOD_NOT_ALLOWED,
        );
        assert_eq!(settings.get_user(1, "books_view_type").await?, "grid");
        assert_eq!(
            send_json(Method::PATCH, Some(TOKEN)).await?.status(),
            StatusCode::FOUND,
        );
        assert_eq!(settings.get_user(1, "books_view_type").await?, "list");
        assert_eq!(
            send_form(
                &router,
                Method::POST,
                "application/x-www-form-urlencoded",
                Body::from("_method=PATCH&view=grid"),
                Some(TOKEN),
            )
            .await?
            .status(),
            StatusCode::FOUND,
        );
        assert_eq!(settings.get_user(1, "books_view_type").await?, "grid");

        // Oversized JSON node count returns 413 before CSRF/handler logic, and oversized query returns 414.
        let wide_json = format!("[{}]", vec!["0"; 16_385].join(","));
        assert_eq!(
            send_form(
                &router,
                Method::PATCH,
                "application/json",
                Body::from(wide_json),
                Some(TOKEN)
            )
            .await?
            .status(),
            StatusCode::PAYLOAD_TOO_LARGE,
        );
        let long_query = format!("/wiki/login?{}", "a=1&".repeat(300));
        let query_response = router
            .clone()
            .oneshot(Request::builder().uri(long_query).body(Body::empty())?)
            .await?;
        assert_eq!(query_response.status(), StatusCode::URI_TOO_LONG);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn mounted_tinymce_assets_match_the_vendored_bundle() -> Result {
    // Static assets and path rejection must work without dialing a database.
    let pool = MySqlPoolOptions::new().connect_lazy("mysql://unused@127.0.0.1/unused")?;
    let session_dir = tempfile::tempdir()?;
    let router = router(
        Repository::new(pool, TablePrefix::default()),
        Path::new(ROOT),
        FileSessions::new(session_dir.path(), Duration::from_secs(3600)),
    )?;
    for (name, mime) in [
        ("tinymce.min.js", "text/javascript; charset=utf-8"),
        ("themes/silver/theme.min.js", "text/javascript; charset=utf-8"),
        ("models/dom/model.min.js", "text/javascript; charset=utf-8"),
        // BookStack v26.09.3 ships tinymce-5 instead of oxide.
        ("skins/ui/tinymce-5/skin.min.css", "text/css; charset=utf-8"),
        ("plugins/table/plugin.min.js", "text/javascript; charset=utf-8"),
        ("license.txt", "text/plain; charset=utf-8"),
    ] {
        let uri = format!(
            "/wiki/libs/tinymce/{name}?types[]=page&types[]=book&exact[]=hello&filters[created_by]=me&version=&version=pinned"
        );
        let response = router
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            to_bytes(response.into_body(), 2 * MIB).await?.as_ref(),
            std::fs::read(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("public/libs/tinymce")
                    .join(name)
            )?,
        );
    }
    for path in [
        "/libs/tinymce/tinymce.min.js",
        "/wiki/libs/tinymce/themes/../tinymce.min.js",
        "/wiki/libs/tinymce/themes/%2e%2e/tinymce.min.js",
        "/wiki/libs/tinymce/themes%2f../tinymce.min.js",
        "/wiki/libs/tinymce/themes/%252e%252e/tinymce.min.js",
    ] {
        let response = router
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty())?)
            .await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    Ok(())
}
