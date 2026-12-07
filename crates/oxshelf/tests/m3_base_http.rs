//! BookStack authorization precedence and API responses through the mounted router.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use common::{Fixture, Result, live};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    api_tokens::{ApiAuthError, ApiTokenRepo, CreatedApiToken},
    config::OxShelfConfig,
    repository::Repository,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::{path::Path, time::Duration};
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ADMIN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "cccccccccccccccccccccccccccccccccccccccc";

fn config(url: &str, limit: &str) -> Result<OxShelfConfig> {
    Ok(OxShelfConfig::from_pairs([
        ("APP_URL", url),
        ("MAIL_DRIVER", "array"),
        ("CACHE_DRIVER", "array"),
        ("BCRYPT_ROUNDS", "4"),
        ("API_REQUESTS_PER_MIN", limit),
        ("FILE_UPLOAD_SIZE_LIMIT", "1"),
    ])?)
}

fn router(repo: Repository, sessions: &Path, config: OxShelfConfig) -> Result<Router> {
    let root = Path::new(ROOT);
    let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
    services.sessions = Box::new(FileSessions::new(sessions, Duration::from_secs(3600)));
    Ok(web_router(WebApp::new(config, repo, services, root)?))
}

async fn session(repo: &Repository, dir: &Path, session: &str, id: u32) -> Result {
    let account = repo.session_user(id).await?.ok_or("missing session user")?;
    let store = FileSessions::new(dir, Duration::from_secs(3600));
    store.write(
        session,
        &serde_json::to_vec(&json!({
            "csrf": CSRF, "user_id": id, "fingerprint": account.session_fingerprint(CSRF.as_bytes()),
            "flash": {}, "old": {}, "errors": {},
        }))?,
    )?;
    Ok(())
}

async fn add_user(repo: &Repository, name: &str, role: u32) -> Result<u32> {
    let admin = repo.user_context(1).await?;
    Ok(repo
        .create_user(
            &admin,
            &UserInput {
                name,
                email: &format!("{name}@example.test"),
                password: Some("fixture-only password"),
                role_ids: &[role],
            },
        )
        .await?
        .id)
}

async fn grant_api(f: &Fixture, role: u32) -> Result {
    let table = f.table("permission_role");
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO {table} (permission_id,role_id) VALUES (75,?)"
    )))
    .bind(role)
    .execute(&f.pool)
    .await?;
    Ok(())
}

fn authorization(created: &CreatedApiToken) -> String {
    format!("Token {}:{}", created.token.token_id, created.secret)
}

async fn request(
    router: &Router,
    method: Method,
    path: &str,
    auth: Option<&str>,
    cookie: Option<&str>,
) -> Result<Response<Body>> {
    send(router, method, path, auth, cookie, None).await
}

async fn send(
    router: &Router,
    method: Method,
    path: &str,
    auth: Option<&str>,
    cookie: Option<&str>,
    payload: Option<(&str, Body)>,
) -> Result<Response<Body>> {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(auth) = auth {
        request = request.header(header::AUTHORIZATION, auth);
    }
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let body = if let Some((mime, body)) = payload {
        request = request.header(header::CONTENT_TYPE, mime);
        body
    } else {
        Body::empty()
    };
    Ok(router.clone().oneshot(request.body(body)?).await?)
}

async fn response_json(response: Response<Body>, status: StatusCode) -> Result<Value> {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(response.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    Ok(serde_json::from_slice(
        &to_bytes(response.into_body(), 32 * 1024).await?,
    )?)
}

async fn auth_failure(response: Response<Body>, error: ApiAuthError) -> Result {
    let status = StatusCode::from_u16(error.status_code())?;
    assert_eq!(
        response_json(response, status).await?,
        json!({
            "error": {"code":error.status_code(),"message":error.message()}
        })
    );
    Ok(())
}

#[tokio::test]
async fn session_precedence_and_exact_token_failures() -> Result {
    live(|f| async move {
        let url = "https://example.test/wiki";
        let cfg = config(url, "180")?;
        let repo = f.repo.clone().with_auth_options(&cfg);
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&f.pool)
            .await?;
        grant_api(&f, 2).await?;
        grant_api(&f, 4).await?;
        let unconfirmed = add_user(&repo, "unconfirmed", 2).await?;
        let no_permission = add_user(&repo, "viewer", 3).await?;
        let dir = tempfile::tempdir()?;
        session(&repo, dir.path(), ADMIN, 1).await?;
        session(&repo, dir.path(), OTHER, no_permission).await?;
        let app = router(repo.clone(), dir.path(), cfg)?;

        let admin = repo.user_context(1).await?;
        let tokens = ApiTokenRepo::new(&repo);
        let valid = tokens.create(&admin, 1, "Valid", None).await?;
        let expired = tokens.create(&admin, 1, "Expired", Some("2000-01-01")).await?;
        let forbidden = tokens.create(&admin, no_permission, "Forbidden", None).await?;
        let unconfirmed_token = tokens.create(&admin, unconfirmed, "Pending", None).await?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email_confirmed=0 WHERE id=?"
        )))
        .bind(unconfirmed)
        .execute(&f.pool)
        .await?;
        let settings = SettingsRepo::new(&repo);
        settings.set("registration-enabled", &json!(true)).await?;
        settings.set("registration-confirmation", &json!(true)).await?;

        let path = "/wiki/api/system";
        let get = |auth, cookie| request(&app, Method::GET, path, auth, cookie);
        let good = authorization(&valid);
        let expired = authorization(&expired);
        let forbidden = authorization(&forbidden);
        let pending = authorization(&unconfirmed_token);
        let wrong_secret = format!("Token {}:wrong", valid.token.token_id);
        for (auth, error) in [
            (None, ApiAuthError::MissingHeader),
            (Some("Bearer abc:123"), ApiAuthError::BadFormat),
            (Some("Token abc123"), ApiAuthError::BadFormat),
            (Some("Token abc:123:456"), ApiAuthError::BadFormat),
            (Some("Token abc:123"), ApiAuthError::UnknownToken),
            (Some(&wrong_secret), ApiAuthError::IncorrectSecret),
            (Some(&expired), ApiAuthError::Expired),
            (Some(&forbidden), ApiAuthError::NoPermission),
            (Some(&pending), ApiAuthError::AwaitingConfirmation),
        ] {
            auth_failure(get(auth, None).await?, error).await?;
        }
        let admin_cookie = format!("oxshelf_session={ADMIN}");
        let other_cookie = format!("oxshelf_session={OTHER}");
        auth_failure(
            get(Some(&good), Some(&other_cookie)).await?,
            ApiAuthError::NoPermission,
        )
        .await?;
        for invalid_cookie in ["oxshelf_session=", "oxshelf_session=invalid"] {
            auth_failure(
                get(Some(&good), Some(invalid_cookie)).await?,
                ApiAuthError::NoPermission,
            )
            .await?;
        }
        for auth in [None, Some("nonsense"), Some(forbidden.as_str())] {
            assert_eq!(get(auth, Some(&admin_cookie)).await?.status(), StatusCode::OK);
        }
        for method in [
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ] {
            auth_failure(
                request(&app, method, path, Some(&good), Some(&admin_cookie)).await?,
                ApiAuthError::CookieGetOnly,
            )
            .await?;
        }
        for override_method in ["GET", "PUT"] {
            auth_failure(
                send(
                    &app,
                    Method::POST,
                    path,
                    Some(&good),
                    Some(&admin_cookie),
                    Some((
                        "application/x-www-form-urlencoded",
                        Body::from(format!("_method={override_method}")),
                    )),
                )
                .await?,
                ApiAuthError::CookieGetOnly,
            )
            .await?;
        }
        // An invalid multipart body would be rejected by parsing if the
        // cookie guard let a POST through.
        auth_failure(
            send(
                &app,
                Method::POST,
                path,
                Some(&good),
                Some(&admin_cookie),
                Some(("multipart/form-data", Body::empty())),
            )
            .await?,
            ApiAuthError::CookieGetOnly,
        )
        .await?;

        let head = request(&app, Method::HEAD, path, Some(&good), Some(&admin_cookie)).await?;
        assert_eq!(head.status(), StatusCode::FORBIDDEN);
        assert!(to_bytes(head.into_body(), 64).await?.is_empty());
        settings.set("app-public", &json!(true)).await?;
        assert_eq!(
            get(None, Some("oxshelf_session=invalid")).await?.status(),
            StatusCode::OK
        );
        auth_failure(
            get(None, Some("other_session=anything")).await?,
            ApiAuthError::MissingHeader,
        )
        .await?;

        let response = response_json(get(Some(&good), None).await?, StatusCode::OK).await?;
        assert_eq!(
            response,
            json!({
                "version":format!("v{}", oxshelf::version()),
                "instance_id":settings.get("instance-id").await?,
                "app_name":"BookStack", "app_logo":format!("{url}/logo.png"), "base_url":url,
            })
        );
        let missing = request(&app, Method::GET, "/wiki/api/unknown", Some(&good), None).await?;
        assert_eq!(
            response_json(missing, StatusCode::NOT_FOUND).await?,
            json!({"error":{"code":404,"message":"An error occurred"}})
        );

        for suffix in ["/api/docs", "/api/docs/download"] {
            let docs = request(&app, Method::GET, &format!("/wiki{suffix}"), None, None).await?;
            assert_ne!(docs.status(), StatusCode::UNAUTHORIZED);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn rooted_system_body_limits_and_rate_limits() -> Result {
    live(|f| async move {
        let url = "https://example.test";
        let cfg = config(url, "2")?;
        let repo = f.repo.clone().with_auth_options(&cfg);
        grant_api(&f, 2).await?;
        let second = add_user(&repo, "second", 2).await?;
        let admin = repo.user_context(1).await?;
        let tokens = ApiTokenRepo::new(&repo);
        let admin_token = authorization(&tokens.create(&admin, 1, "Admin", None).await?);
        let alternate = authorization(&tokens.create(&admin, 1, "Same user", None).await?);
        let second_token = authorization(&tokens.create(&admin, second, "Second", None).await?);
        let dir = tempfile::tempdir()?;
        session(&repo, dir.path(), OTHER, second).await?;
        SettingsRepo::new(&repo).set("app-logo", &json!("none")).await?;
        let app = router(repo.clone(), dir.path(), cfg)?;
        let path = "/api/system";

        for (credential, remaining) in [(&admin_token, "1"), (&alternate, "0")] {
            let response = request(&app, Method::GET, path, Some(credential), None).await?;
            assert_eq!(response.headers()["x-ratelimit-limit"], "2");
            assert_eq!(response.headers()["x-ratelimit-remaining"], remaining);
            let result = response_json(response, StatusCode::OK).await?;
            assert_eq!(result["base_url"], url);
            assert!(result["app_logo"].is_null());
        }
        let limited = request(&app, Method::GET, path, Some(&admin_token), None).await?;
        assert_eq!(limited.headers()["x-ratelimit-limit"], "2");
        assert_eq!(limited.headers()["x-ratelimit-remaining"], "0");
        assert!((1..=60).contains(&limited.headers()[header::RETRY_AFTER].to_str()?.parse::<u64>()?));
        assert_eq!(response_json(limited, StatusCode::TOO_MANY_REQUESTS).await?["error"]["code"], 429);
        let cookie = format!("oxshelf_session={OTHER}");
        assert_eq!(request(&app, Method::GET, path, None, Some(&cookie)).await?.headers()["x-ratelimit-remaining"], "1");
        assert_eq!(request(&app, Method::GET, path, Some(&second_token), None).await?.headers()["x-ratelimit-remaining"], "0");
        assert_eq!(request(&app, Method::GET, path, None, Some(&cookie)).await?.status(), StatusCode::TOO_MANY_REQUESTS);

        let app = router(repo, dir.path(), config(url, "180")?)?;
        let multipart = "multipart/form-data; boundary=example";
        for (mime, body) in [
            ("application/json", Body::from(r#"{"name":"example"}"#)),
            ("application/x-www-form-urlencoded", Body::from("name=example&_method=GET")),
            (multipart, Body::from("--example\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nexample\r\n--example--\r\n")),
        ] {
            let response = send(&app, Method::POST, path, Some(&admin_token), None, Some((mime,body))).await?;
            assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
            assert_eq!(response_json(response, StatusCode::METHOD_NOT_ALLOWED).await?["error"]["code"], 405);
        }
        for method in ["pUt", "DELETE"] {
            let form = format!("_method={method}");
            let multipart_form = format!("--example\r\nContent-Disposition: form-data; name=\"_method\"\r\n\r\n{method}\r\n--example--\r\n");
            for (mime, body) in [("application/x-www-form-urlencoded", form), (multipart, multipart_form)] {
                let response = send(&app, Method::POST, path, Some(&admin_token), None, Some((mime, Body::from(body)))).await?;
                assert_eq!(response.headers()[header::ALLOW], "GET, HEAD");
                response_json(response, StatusCode::METHOD_NOT_ALLOWED).await?;
            }
        }
        let oversized = format!("--example\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.txt\"\r\n\r\n{}\r\n--example--\r\n", "a".repeat(1024 * 1024 + 1));
        let response = send(&app, Method::POST, path, Some(&admin_token), None, Some((multipart, Body::from(oversized)))).await?;
        assert_eq!(response_json(response, StatusCode::PAYLOAD_TOO_LARGE).await?["error"]["code"], 413);
        let table = f.table("api_tokens");
        sqlx::raw_sql(AssertSqlSafe(format!("ALTER TABLE {table} DROP COLUMN secret")))
            .execute(&f.pool).await?;
        let response = request(&app, Method::GET, path, Some(&admin_token), None).await?;
        assert_eq!(response_json(response, StatusCode::INTERNAL_SERVER_ERROR).await?, json!({
            "error": {"code": 500, "message": "An error occurred"}
        }));
        Ok(())
    }).await
}

#[tokio::test]
async fn configured_cookie_refreshes_live_session_but_never_restores_logout() -> Result {
    live(|f| async move {
        let cfg = OxShelfConfig::from_pairs([
            ("APP_URL", "https://example.test/wiki"),
            ("SESSION_COOKIE_NAME", "wiki_session"),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
        ])?;
        let repo = f.repo.clone().with_auth_options(&cfg);
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&f.pool)
            .await?;
        let dir = tempfile::tempdir()?;
        session(&repo, dir.path(), ADMIN, 1).await?;
        let app = router(repo.clone(), dir.path(), cfg)?;
        let system = "/wiki/api/system";
        let custom = format!("wiki_session={ADMIN}");
        let legacy = format!("oxshelf_session={ADMIN}");
        let admin = repo.user_context(1).await?;
        let token = authorization(&ApiTokenRepo::new(&repo).create(&admin, 1, "Admin", None).await?);

        // Only the configured name selects the cookie guard. Ambiguous
        // matches may not select either cookie or fall back to token auth.
        auth_failure(
            request(&app, Method::GET, system, None, Some(&legacy)).await?,
            ApiAuthError::MissingHeader,
        )
        .await?;
        for duplicate in [
            format!("wiki_session=malformed; {custom}"),
            format!("{custom}; wiki_session=malformed"),
            format!("{custom}; wiki_session =malformed"),
            format!("wiki_session \t=malformed; {custom}"),
        ] {
            auth_failure(
                request(&app, Method::GET, system, Some(&token), Some(&duplicate)).await?,
                ApiAuthError::NoPermission,
            )
            .await?;
        }
        let split_headers = Request::builder()
            .uri(system)
            .header(header::COOKIE, &custom)
            .header(header::COOKIE, "wiki_session=malformed")
            .header(header::AUTHORIZATION, &token)
            .body(Body::empty())?;
        auth_failure(
            app.clone().oneshot(split_headers).await?,
            ApiAuthError::NoPermission,
        )
        .await?;

        let file = dir.path().join(ADMIN);
        let aged = std::time::SystemTime::now() - Duration::from_secs(30);
        let contents = std::fs::read(&file)?;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file)?
            .set_modified(aged)?;
        let before = std::fs::metadata(&file)?.modified()?;
        let authenticated = request(&app, Method::GET, system, None, Some(&custom)).await?;
        assert_eq!(authenticated.status(), StatusCode::OK);
        assert!(!authenticated.headers().contains_key(header::SET_COOKIE));
        assert!(std::fs::metadata(&file)?.modified()? > before);
        assert_eq!(std::fs::read(&file)?, contents);

        let form = format!("_token={CSRF}");
        let (logged_out, racing) = tokio::join!(
            send(
                &app,
                Method::POST,
                "/wiki/logout",
                None,
                Some(&custom),
                Some(("application/x-www-form-urlencoded", Body::from(form)))
            ),
            request(&app, Method::GET, system, None, Some(&custom)),
        );
        let logged_out = logged_out?;
        assert!(logged_out.status().is_redirection());
        let replacement = logged_out.headers()[header::SET_COOKIE].to_str()?;
        assert!(replacement.starts_with("wiki_session="));
        assert!(replacement.contains("; Path=/wiki; HttpOnly; SameSite=Lax; Secure"));
        assert!([StatusCode::OK, StatusCode::FORBIDDEN].contains(&racing?.status()));
        assert!(!file.exists());

        // Even when a stale ID is permitted to fall back to a public actor,
        // a successful GET must not recreate its deleted session.
        grant_api(&f, 4).await?;
        SettingsRepo::new(&repo).set("app-public", &json!(true)).await?;
        assert_eq!(
            request(&app, Method::GET, system, None, Some(&custom))
                .await?
                .status(),
            StatusCode::OK
        );
        assert!(!file.exists());
        Ok(())
    })
    .await
}
