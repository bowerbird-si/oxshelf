//! End-to-end HTTP integration tests for OxShelf M5a (MFA flows, routes, views,
//! enforcement, replay protection, legacy BookStack upgrade, rate limiting, admin reset,
//! and fail-closed missing `APP_KEY`) against live MariaDB/MySQL.

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use laravel_rust_google2fa_core::Google2Fa;
use oxshelf::{Services, WebApp, startup_mfa_warning, web_router};
use oxshelf_cache::FileSessions;
use oxshelf_core::{
    access::mfa::{AppKeyEncrypter, MfaMethod, MfaRowFormat, MfaValueRepo, OXSHELF_MFA_V1_PREFIX},
    activity::ActivityType,
    config::{AppKey, OxShelfConfig},
    permissions::Permission,
    roles::RoleInput,
    users::UserInput,
};
use sqlx::AssertSqlSafe;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tower::ServiceExt;

const ADMIN_EMAIL: &str = "admin@example.invalid";
const ADMIN_PASS: &str = "testing-password";
const FIXTURE_KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
// Real PHP 8.5 Laravel encrypt('JBSWY3DPEHPK3PXP') under FIXTURE_KEY.
const PHP_TOTP_FIXTURE: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoidGVWN2xrWGxRWHczXC9hS0dZRnRHazcxOEg2Y0dEWk5LdHpBem1aQjlJZUU9IiwibWFjIjoiOGE3NTc5NGRlNWU0YTRlYTY5YjM5ZDliOWY0M2ZlM2IzMmY1OTk3MmY2ODQ3ZjY4MzViYzk4ZWYzOWNmMmM3NiIsInRhZyI6IiJ9";

struct Server {
    router: Router,
    storage: tempfile::TempDir,
}

impl Server {
    async fn start(fixture: &Fixture, mount: &str, app_key: Option<&str>) -> Result<Self> {
        let mut pairs = vec![
            ("APP_URL", format!("https://wiki.example.test{mount}")),
            ("MAIL_DRIVER", "array".into()),
            ("CACHE_DRIVER", "array".into()),
            ("BCRYPT_ROUNDS", "4".into()),
        ];
        if let Some(key) = app_key {
            pairs.push(("APP_KEY", key.to_owned()));
        }
        let config = OxShelfConfig::from_pairs(pairs)?;
        let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        let storage = tempfile::tempdir()?;
        services.sessions = Box::new(FileSessions::new(storage.path(), Duration::from_secs(3600)));

        let users = fixture.table("users");
        let hash = bcrypt::hash(ADMIN_PASS, 4)?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email=?,password=?,email_confirmed=1 WHERE id=1"
        )))
        .bind(ADMIN_EMAIL)
        .bind(hash)
        .execute(&fixture.pool)
        .await?;

        fixture.install_oxshelf().await?;
        Ok(Self {
            router: web_router(WebApp::new(config, fixture.repo.clone(), services, root)?),
            storage,
        })
    }

    fn client(&self) -> Client<'_> {
        Client {
            server: self,
            cookie: None,
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42)), 40000),
        }
    }
}

struct Client<'a> {
    server: &'a Server,
    cookie: Option<String>,
    peer: SocketAddr,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

impl Reply {
    fn status(&self, expected: u16) {
        assert_eq!(
            self.status.as_u16(),
            expected,
            "unexpected status {}; body snippet: {}",
            self.status,
            self.text.chars().take(600).collect::<String>()
        );
    }

    fn location(&self) -> Result<&str> {
        Ok(self
            .headers
            .get(header::LOCATION)
            .ok_or("missing Location header")?
            .to_str()?)
    }

    fn token(&self) -> Result<&str> {
        let token = crate::inertia_test::extract_csrf(&self.text).ok_or("missing CSRF token in HTML")?;
        assert_eq!(token.len(), 40);
        Ok(token)
    }

    fn totp_uri(&self) -> Result<String> {
        if let Some(url) = crate::inertia_test::parse_props(&self.text)
            .and_then(|p| p.get("url").and_then(|v| v.as_str()).map(str::to_owned))
            .filter(|u| u.starts_with("otpauth://totp/"))
        {
            return Ok(url);
        }
        let start = self
            .text
            .find("otpauth://totp/")
            .ok_or("missing otpauth:// URI")?;
        let tail = &self.text[start..];
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '<' || c == '"')
            .unwrap_or(tail.len());
        Ok(tail[..end].replace("&amp;", "&"))
    }
}

impl Client<'_> {
    fn session_id(&self) -> Result<&str> {
        self.cookie
            .as_deref()
            .and_then(|cookie| cookie.split_once('='))
            .map(|(_, id)| id)
            .ok_or("no session cookie".into())
    }

    async fn request(
        &mut self,
        method: Method,
        path: &str,
        body: Option<(&str, String)>,
        csrf_header: Option<&str>,
    ) -> Result<Reply> {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(cookie) = &self.cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        if let Some(csrf) = csrf_header {
            builder = builder.header("X-CSRF-TOKEN", csrf);
        }
        let mut req = match body {
            Some((mime, body)) => builder
                .header(header::CONTENT_TYPE, mime)
                .body(Body::from(body))?,
            None => builder.body(Body::empty())?,
        };
        req.extensions_mut().insert(ConnectInfo(self.peer));
        let response = self.server.router.clone().oneshot(req).await?;
        let (parts, body) = response.into_parts();
        if let Some(cookie) = parts.headers.get(header::SET_COOKIE) {
            self.cookie = cookie.to_str()?.split(';').next().map(str::to_owned);
        }
        let bytes = to_bytes(body, 8 * 1024 * 1024).await?;
        Ok(Reply {
            status: parts.status,
            headers: parts.headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }

    async fn get(&mut self, path: &str) -> Result<Reply> {
        self.request(Method::GET, path, None, None).await
    }

    async fn post_form(
        &mut self,
        path: &str,
        csrf: &str,
        verb: Option<&str>,
        fields: &[(&str, &str)],
    ) -> Result<Reply> {
        let mut pairs = fields.to_vec();
        pairs.push(("_token", csrf));
        if let Some(method) = verb {
            pairs.push(("_method", method));
        }
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        self.request(
            Method::POST,
            path,
            Some(("application/x-www-form-urlencoded", encoded)),
            None,
        )
        .await
    }

    async fn login_step1(&mut self, email: &str, password: &str) -> Result<(Reply, String, String)> {
        let login_page = self.get("/login").await?;
        login_page.status(200);
        let pre_cookie = self.session_id()?.to_owned();
        let pre_csrf = login_page.token()?.to_owned();
        let reply = self
            .post_form(
                "/login",
                &pre_csrf,
                None,
                &[("email", email), ("password", password)],
            )
            .await?;
        Ok((reply, pre_cookie, pre_csrf))
    }
}

fn secret_from_otpauth(uri: &str) -> Result<String> {
    let parsed = url::Url::parse(uri)?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == "secret")
        .map(|(_, v)| v.into_owned())
        .ok_or("missing secret param in otpauth URI".into())
}

fn current_totp_step() -> Result<u64> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    Ok(Google2Fa::new().get_timestamp(now))
}

#[tokio::test]
async fn totp_enrollment_login_dual_rotation_replay_rejection_and_views() -> Result {
    live(|f| async move {
        let server = Server::start(&f, "", Some(FIXTURE_KEY)).await?;
        let mut admin = server.client();

        // Standard login succeeds before MFA is configured.
        let (login_reply, _, _) = admin.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?;
        login_reply.status(302);
        assert_eq!(login_reply.location()?, "/");

        let auth_page = admin.get("/my-account/auth").await?;
        auth_page.status(200);
        let auth_inertia =
            crate::inertia_test::parse_page(&auth_page.text).ok_or("expected Inertia Account/Auth")?;
        assert_eq!(auth_inertia["component"], "Account/Auth");
        assert_eq!(
            auth_inertia["props"]["mfa_methods"]
                .as_object()
                .map(serde_json::Map::len),
            Some(0)
        );

        // Visit /mfa/setup and start TOTP enrollment.
        let setup_page = admin.get("/mfa/setup").await?;
        setup_page.status(200);
        let setup_inertia =
            crate::inertia_test::parse_page(&setup_page.text).ok_or("expected Inertia Auth/MfaSetup")?;
        assert_eq!(setup_inertia["component"], "Auth/MfaSetup");
        assert_eq!(setup_inertia["props"]["step"], "overview");

        let gen1 = admin.get("/mfa/totp/generate").await?;
        gen1.status(200);
        let uri1 = gen1.totp_uri()?;
        let secret = secret_from_otpauth(&uri1)?;
        assert_eq!(
            secret.len(),
            32,
            "new TOTP secrets must be 32 Base32 chars (160 bits)"
        );
        let expected_uri = Google2Fa::new().get_qr_code_url("OxShelf", ADMIN_EMAIL, &secret)?;
        assert_eq!(uri1, expected_uri);
        let gen1_props = crate::inertia_test::parse_props(&gen1.text).ok_or("expected Inertia props")?;
        let svg = gen1_props["svg"].as_str().ok_or("missing totp svg prop")?;
        assert!(svg.contains("<svg "));
        assert!(svg.contains("width=\"192\" height=\"192\""));
        assert!(svg.contains("fill=\"#ffffff\""));
        assert!(svg.contains("fill=\"#206ea7\""));
        assert_eq!(
            gen1.headers.get(header::CACHE_CONTROL).map(|v| v.as_bytes()),
            Some(&b"private, no-store"[..]),
            "secret-bearing TOTP setup page must not be cached"
        );

        // Reloading /mfa/totp/generate reuses the same session secret until confirmed.
        let gen2 = admin.get("/mfa/totp/generate").await?;
        gen2.status(200);
        assert_eq!(gen2.totp_uri()?, uri1);

        // Validation bounds: too short and wrong codes fail cleanly.
        let csrf = gen2.token()?.to_owned();
        let short = admin
            .post_form("/mfa/totp/confirm", &csrf, None, &[("code", "123")])
            .await?;
        short.status(302);
        assert_eq!(short.location()?, "/mfa/totp/generate");

        let wrong = admin
            .post_form("/mfa/totp/confirm", &csrf, None, &[("code", "000000")])
            .await?;
        wrong.status(302);
        assert_eq!(wrong.location()?, "/mfa/totp/generate");

        // Confirm with valid TOTP code at current step; record last_step so setup code cannot replay.
        let g2fa = Google2Fa::new();
        let step0 = current_totp_step()?;
        let setup_code = g2fa.oath_totp(&secret, step0)?;
        let confirm = admin
            .post_form("/mfa/totp/confirm", &csrf, None, &[("code", &setup_code)])
            .await?;
        confirm.status(302);
        assert_eq!(confirm.location()?, "/mfa/setup");

        // Session stays signed in and /mfa/setup, /my-account/auth, /settings/users/1 show 1 method.
        let setup_after = admin.get("/mfa/setup").await?;
        setup_after.status(200);
        let setup_after_props =
            crate::inertia_test::parse_props(&setup_after.text).ok_or("expected Inertia MfaSetup props")?;
        assert!(setup_after_props["user_methods"].get("totp").is_some());

        let auth_after = admin.get("/my-account/auth").await?;
        auth_after.status(200);
        let auth_after_props = crate::inertia_test::parse_props(&auth_after.text)
            .ok_or("expected Inertia Account/Auth props")?;
        assert_eq!(
            auth_after_props["mfa_methods"]
                .as_object()
                .map(serde_json::Map::len),
            Some(1)
        );

        let edit_user = admin.get("/settings/users/1").await?;
        edit_user.status(200);
        let edit_user_props =
            crate::inertia_test::parse_props(&edit_user.text).ok_or("expected Inertia UserForm props")?;
        assert_eq!(
            edit_user_props["mfa_methods"]
                .as_object()
                .map(serde_json::Map::len),
            Some(1)
        );

        let users_index = admin.get("/settings/users").await?;
        users_index.status(200);
        let users_index_props =
            crate::inertia_test::parse_props(&users_index.text).ok_or("expected Inertia UsersIndex props")?;
        assert!(
            users_index_props["users"]
                .as_array()
                .is_some_and(|list| list.iter().any(|u| u["id"] == 1 && u["mfa_values_count"] == 1))
        );

        // Verify encrypted row uses OxShelf v1 format and stores last_step = Some(step0).
        let table = f.table("mfa_values");
        let raw_row: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {table} WHERE user_id=1 AND method='totp'"
        )))
        .fetch_one(&f.pool)
        .await?;
        assert!(raw_row.starts_with(OXSHELF_MFA_V1_PREFIX));
        let key = AppKey::parse(FIXTURE_KEY)?;
        let (record, fmt) = AppKeyEncrypter::new(&key).decrypt_totp(1, &raw_row)?;
        assert_eq!(fmt, MfaRowFormat::OxShelfV1);
        assert_eq!(record.last_step, Some(step0));

        // Verify audit entry for mfa_setup_method ("totp").
        let activities = f.table("activities");
        let setup_audit: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {activities} WHERE type=? AND user_id=1 AND detail='totp'"
        )))
        .bind(ActivityType::MFA_SETUP_METHOD)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(setup_audit, 1);

        // Fresh browser: hit protected /books (sets intended), log in -> pending -> verify.
        let mut browser = server.client();
        let guarded = browser.get("/books").await?;
        guarded.status(302);
        assert_eq!(guarded.location()?, "/login");

        let (step1, pre_cookie, pre_csrf) = browser.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?;
        step1.status(302);
        assert_eq!(step1.location()?, "/mfa/verify");

        // Session cookie MUST rotate on partial-login entry and old session file MUST be destroyed.
        let pending_cookie = browser.session_id()?.to_owned();
        assert_ne!(pending_cookie, pre_cookie);
        assert!(!server.storage.path().join(&pre_cookie).exists());

        // Pending user with enrolled TOTP cannot access /books or /mfa/setup.
        let blocked_books = browser.get("/books").await?;
        blocked_books.status(302);
        assert_eq!(blocked_books.location()?, "/login");
        let blocked_setup = browser.get("/mfa/setup").await?;
        blocked_setup.status(302);
        assert_eq!(blocked_setup.location()?, "/login");

        // GET /mfa/verify shows TOTP form with a rotated CSRF token.
        let verify_page = browser.get("/mfa/verify").await?;
        verify_page.status(200);
        let verify_inertia =
            crate::inertia_test::parse_page(&verify_page.text).ok_or("expected Inertia Auth/MfaVerify")?;
        assert_eq!(verify_inertia["component"], "Auth/MfaVerify");
        assert_eq!(verify_inertia["props"]["method"], "totp");
        let pending_csrf = verify_page.token()?.to_owned();
        assert_ne!(pending_csrf, pre_csrf);

        // Replaying the setup code (step0) MUST be rejected!
        let replay_setup = browser
            .post_form("/mfa/totp/verify", &pending_csrf, None, &[("code", &setup_code)])
            .await?;
        replay_setup.status(302);
        assert_eq!(replay_setup.location()?, "/mfa/verify?method=totp");

        // Next step (step0 + 1, within ±1 window) succeeds, rotates cookie & CSRF AGAIN, and redirects to intended /books!
        let next_code = g2fa.oath_totp(&secret, step0 + 1)?;
        let verified = browser
            .post_form("/mfa/totp/verify", &pending_csrf, None, &[("code", &next_code)])
            .await?;
        verified.status(302);
        assert_eq!(verified.location()?, "/books");

        let post_cookie = browser.session_id()?.to_owned();
        assert_ne!(post_cookie, pending_cookie);
        assert!(!server.storage.path().join(&pending_cookie).exists());

        browser.get("/books").await?.status(200);
        let post_auth_page = browser.get("/my-account/auth").await?;
        post_auth_page.status(200);
        let post_csrf = post_auth_page.token()?.to_owned();
        assert_ne!(post_csrf, pending_csrf);

        // Verify auth_login audit carries the original method ("standard").
        let login_audits: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT detail FROM {activities} WHERE type=? AND user_id=1 ORDER BY id DESC LIMIT 1"
        )))
        .bind(ActivityType::AUTH_LOGIN)
        .fetch_all(&f.pool)
        .await?;
        assert!(
            login_audits
                .first()
                .is_some_and(|detail| detail.starts_with("standard; (1) ")),
            "unexpected auth_login detail: {login_audits:?}"
        );

        // Replaying `next_code` (step0 + 1) in another browser is rejected.
        let mut replayer = server.client();
        let (r1, _, _) = replayer.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?;
        r1.status(302);
        assert_eq!(r1.location()?, "/mfa/verify");
        let r_page = replayer.get("/mfa/verify").await?;
        let r_csrf = r_page.token()?.to_owned();
        let r_verify = replayer
            .post_form("/mfa/totp/verify", &r_csrf, None, &[("code", &next_code)])
            .await?;
        r_verify.status(302);
        assert_eq!(r_verify.location()?, "/mfa/verify?method=totp");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn legacy_bookstack_totp_verifies_and_upgrades_one_way_to_v1() -> Result {
    live(|f| async move {
        let server = Server::start(&f, "", Some(FIXTURE_KEY)).await?;
        let table = f.table("mfa_values");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (user_id, method, value, created_at, updated_at) VALUES (1, 'totp', ?, NOW(), NOW())"
        )))
        .bind(PHP_TOTP_FIXTURE)
        .execute(&f.pool)
        .await?;

        let mut client = server.client();
        let (step1, _, _) = client.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?;
        step1.status(302);
        assert_eq!(step1.location()?, "/mfa/verify");

        let verify_page = client.get("/mfa/verify").await?;
        verify_page.status(200);
        let csrf = verify_page.token()?.to_owned();

        // Legacy 16-char secret JBSWY3DPEHPK3PXP verifies cleanly.
        let step = current_totp_step()?;
        let code = Google2Fa::new().oath_totp("JBSWY3DPEHPK3PXP", step)?;
        let done = client
            .post_form("/mfa/totp/verify", &csrf, None, &[("code", &code)])
            .await?;
        done.status(302);
        assert_eq!(done.location()?, "/");
        client.get("/books").await?.status(200);

        // Row MUST now be upgraded one-way to oxshelf-mfa:v1: with last_step set.
        let upgraded: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {table} WHERE user_id=1 AND method='totp'"
        )))
        .fetch_one(&f.pool)
        .await?;
        assert!(upgraded.starts_with(OXSHELF_MFA_V1_PREFIX));
        assert_ne!(upgraded, PHP_TOTP_FIXTURE);
        let key = AppKey::parse(FIXTURE_KEY)?;
        let (rec, fmt) = AppKeyEncrypter::new(&key).decrypt_totp(1, &upgraded)?;
        assert_eq!(fmt, MfaRowFormat::OxShelfV1);
        assert_eq!(rec.secret(), "JBSWY3DPEHPK3PXP");
        assert_eq!(rec.last_step, Some(step));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn backup_codes_generate_confirm_500_verify_low_warning_and_method_switching() -> Result {
    live(|f| async move {
        let server = Server::start(&f, "", Some(FIXTURE_KEY)).await?;
        let mut admin = server.client();
        let (step1, _, _) = admin.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?;
        step1.status(302);

        // POST /mfa/backup_codes/confirm without generating first returns 500 exact text.
        let csrf = admin.get("/my-account/auth").await?.token()?.to_owned();
        let no_codes = admin
            .post_form("/mfa/backup_codes/confirm", &csrf, None, &[])
            .await?;
        no_codes.status(500);
        assert_eq!(no_codes.text, "No generated codes found in the session");

        // GET /mfa/backup_codes/generate displays 16 codes and data: download link.
        let generated = admin.get("/mfa/backup_codes/generate").await?;
        generated.status(200);
        assert_eq!(
            generated.headers.get(header::CACHE_CONTROL).map(|v| v.as_bytes()),
            Some(&b"private, no-store"[..]),
            "secret-bearing backup-code page must not be cached"
        );
        let gen_props =
            crate::inertia_test::parse_props(&generated.text).ok_or("expected Inertia backup_codes props")?;
        let dl_url = gen_props["download_url"]
            .as_str()
            .ok_or("missing backup codes download link")?;
        let dl_b64 = dl_url
            .strip_prefix("data:application/octet-stream;base64,")
            .ok_or("unexpected backup codes download link prefix")?;
        let decoded = String::from_utf8(STANDARD.decode(dl_b64)?)?;
        let codes: Vec<&str> = decoded.split("\n\n").collect();
        assert_eq!(codes.len(), 16);
        for code in &codes {
            assert!(
                generated.text.contains(code),
                "generated HTML missing code {code}"
            );
        }

        // Confirm saves codes and audits mfa_setup_method ("backup-codes").
        let gen_csrf = generated.token()?.to_owned();
        let confirmed = admin
            .post_form("/mfa/backup_codes/confirm", &gen_csrf, None, &[])
            .await?;
        confirmed.status(302);
        assert_eq!(confirmed.location()?, "/mfa/setup");

        let activities = f.table("activities");
        let setup_audit: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {activities} WHERE type=? AND user_id=1 AND detail='backup-codes'"
        )))
        .bind(ActivityType::MFA_SETUP_METHOD)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(setup_audit, 1);

        // Fresh browser logs in -> /mfa/verify shows backup_codes.
        let mut browser = server.client();
        let (r1, _, _) = browser.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?;
        r1.status(302);
        assert_eq!(r1.location()?, "/mfa/verify");
        let verify_page = browser.get("/mfa/verify").await?;
        verify_page.status(200);
        let verify_props =
            crate::inertia_test::parse_props(&verify_page.text).ok_or("expected Inertia MfaVerify props")?;
        assert_eq!(verify_props["method"], "backup_codes");
        let v_csrf = verify_page.token()?.to_owned();

        // Submitting to /mfa/totp/verify when user has NO TOTP row returns clean validation failure (NOT 500!).
        let missing_totp = browser
            .post_form("/mfa/totp/verify", &v_csrf, None, &[("code", "123456")])
            .await?;
        missing_totp.status(302);
        assert_eq!(missing_totp.location()?, "/mfa/verify?method=totp");

        // Invalid length on backup code returns clean validation failure.
        let too_short = browser
            .post_form("/mfa/backup_codes/verify", &v_csrf, None, &[("code", "short")])
            .await?;
        too_short.status(302);
        assert_eq!(too_short.location()?, "/mfa/verify?method=backup_codes");

        // Valid code (uppercase with space) succeeds and spends the code.
        let spaced = codes[0].replace('-', " ").to_ascii_uppercase();
        let ok = browser
            .post_form("/mfa/backup_codes/verify", &v_csrf, None, &[("code", &spaced)])
            .await?;
        ok.status(302);
        assert_eq!(ok.location()?, "/");
        browser.get("/books").await?.status(200);

        // Replaying the spent backup code fails!
        let mut replay = server.client();
        replay.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?.0.status(302);
        let r_page = replay.get("/mfa/verify").await?;
        let r_csrf = r_page.token()?.to_owned();
        let r_post = replay
            .post_form("/mfa/backup_codes/verify", &r_csrf, None, &[("code", codes[0])])
            .await?;
        r_post.status(302);
        assert_eq!(r_post.location()?, "/mfa/verify?method=backup_codes");

        // Also seed TOTP to verify default precedence (totp before backup_codes) and ?method=backup_codes.
        let key = AppKey::parse(FIXTURE_KEY)?;
        let mfa_repo = MfaValueRepo::new(&f.repo);
        mfa_repo
            .upsert_totp(Some(&key), 1, "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", None)
            .await?;
        let default_verify = replay.get("/mfa/verify").await?;
        default_verify.status(200);
        let dv_props = crate::inertia_test::parse_props(&default_verify.text)
            .ok_or("expected Inertia MfaVerify props")?;
        assert_eq!(dv_props["method"], "totp");
        assert!(
            dv_props["other_methods"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "backup_codes"))
        );

        let switched = replay.get("/mfa/verify?method=backup_codes").await?;
        switched.status(200);
        let sw_props =
            crate::inertia_test::parse_props(&switched.text).ok_or("expected Inertia MfaVerify props")?;
        assert_eq!(sw_props["method"], "backup_codes");
        assert!(
            sw_props["other_methods"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "totp"))
        );

        // Low-code warning flash when < 5 codes remain: seed 5 codes, spend 1 -> 4 remain.
        let five_codes: Vec<String> = codes[1..6].iter().map(|s| (*s).to_owned()).collect();
        mfa_repo.upsert_backup_codes(Some(&key), 1, &five_codes).await?;
        let s_csrf = switched.token()?.to_owned();
        let spend = replay
            .post_form(
                "/mfa/backup_codes/verify",
                &s_csrf,
                None,
                &[("code", &five_codes[0])],
            )
            .await?;
        spend.status(302);
        let after_low = replay.get("/books").await?;
        after_low.status(200);
        assert!(
            after_low
                .text
                .contains("You have less than 5 backup codes remaining"),
            "expected low backup codes warning flash"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn mfa_verification_limiter_locks_out_on_6th_attempt_and_clears_partial_login() -> Result {
    live(|f| async move {
        let server = Server::start(&f, "", Some(FIXTURE_KEY)).await?;
        let key = AppKey::parse(FIXTURE_KEY)?;
        MfaValueRepo::new(&f.repo)
            .upsert_totp(Some(&key), 1, "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", None)
            .await?;

        let mut client = server.client();
        let (step1, _, _) = client.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?;
        step1.status(302);
        assert_eq!(step1.location()?, "/mfa/verify");

        let verify_page = client.get("/mfa/verify").await?;
        let csrf = verify_page.token()?.to_owned();

        // First 5 wrong attempts return 302 validation redirect.
        for _ in 0..5 {
            let resp = client
                .post_form("/mfa/totp/verify", &csrf, None, &[("code", "000000")])
                .await?;
            resp.status(302);
            assert_eq!(resp.location()?, "/mfa/verify?method=totp");
        }

        // 6th attempt returns 429 with Location: /login and auth.mfa_throttle notification.
        let locked = client
            .post_form("/mfa/totp/verify", &csrf, None, &[("code", "000000")])
            .await?;
        locked.status(429);
        assert_eq!(locked.location()?, "/login");
        assert!(
            locked
                .text
                .contains("Too many multi-factor verification attempts")
        );

        // Following to /login shows the flashed error notification.
        let login_after = client.get("/login").await?;
        login_after.status(200);
        assert!(
            login_after
                .text
                .contains("Too many multi-factor verification attempts")
        );

        // Partial login was cleared: /mfa/verify now redirects to /login.
        let cleared = client.get("/mfa/verify").await?;
        cleared.status(302);
        assert_eq!(cleared.location()?, "/login");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn mfa_enforced_role_pending_setup_and_live_session_enforcement() -> Result {
    live(|f| async move {
        let server = Server::start(&f, "", Some(FIXTURE_KEY)).await?;
        let cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&cfg);
        let admin = repo.user_context(1).await?;

        let enforced_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Enforced MFA",
                    mfa_enforced: true,
                    permissions: &[Permission::BookViewAll],
                    ..Default::default()
                },
            )
            .await?;
        let optional_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Optional MFA",
                    mfa_enforced: false,
                    permissions: &[Permission::BookViewAll],
                    ..Default::default()
                },
            )
            .await?;

        let _enforced_user = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Enforced Alice",
                    email: "enforced@example.invalid",
                    password: Some("enforced-pass"),
                    role_ids: &[enforced_role.id],
                },
            )
            .await?;
        let _live_user = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Live Bob",
                    email: "livebob@example.invalid",
                    password: Some("livebob-pass"),
                    role_ids: &[optional_role.id],
                },
            )
            .await?;

        // 1. Pending setup flow for enforced_user (0 mfa_values).
        let mut alice = server.client();
        let (login_res, pre_cookie, pre_csrf) = alice
            .login_step1("enforced@example.invalid", "enforced-pass")
            .await?;
        login_res.status(302);
        assert_eq!(login_res.location()?, "/mfa/setup");
        assert_ne!(alice.session_id()?, pre_cookie);

        // /mfa/verify with 0 methods while mfa_enforced redirects to /mfa/setup.
        let verify_redir = alice.get("/mfa/verify").await?;
        verify_redir.status(302);
        assert_eq!(verify_redir.location()?, "/mfa/setup");

        // /mfa/setup admits pending setup user; generate + confirm TOTP.
        let setup_page = alice.get("/mfa/setup").await?;
        setup_page.status(200);
        let generated = alice.get("/mfa/totp/generate").await?;
        generated.status(200);
        let pending_csrf = generated.token()?.to_owned();
        assert_ne!(pending_csrf, pre_csrf);

        // Pending user cannot call DELETE /mfa/totp/remove (requires auth, not mfa-setup).
        let del = alice
            .post_form("/mfa/totp/remove", &pending_csrf, Some("DELETE"), &[])
            .await?;
        del.status(302);
        assert_eq!(del.location()?, "/login");

        let secret = secret_from_otpauth(&generated.totp_uri()?)?;
        let step0 = current_totp_step()?;
        let code0 = Google2Fa::new().oath_totp(&secret, step0)?;
        let confirm = alice
            .post_form("/mfa/totp/confirm", &pending_csrf, None, &[("code", &code0)])
            .await?;
        confirm.status(302);
        assert_eq!(confirm.location()?, "/login");

        // Flash notification asks user to log in again; pending login was cleared.
        let login_again = alice.get("/login").await?;
        login_again.status(200);
        assert!(
            login_again
                .text
                .contains("Multi-factor method configured, Please now login again")
        );
        let setup_blocked = alice.get("/mfa/setup").await?;
        setup_blocked.status(302);
        assert_eq!(setup_blocked.location()?, "/login");

        // Sign in again -> /mfa/verify -> complete with step0 + 1 -> signed in!
        let (login2, _, _) = alice
            .login_step1("enforced@example.invalid", "enforced-pass")
            .await?;
        login2.status(302);
        assert_eq!(login2.location()?, "/mfa/verify");
        let vpage = alice.get("/mfa/verify").await?;
        let vcsrf = vpage.token()?.to_owned();
        let code1 = Google2Fa::new().oath_totp(&secret, step0 + 1)?;
        let done = alice
            .post_form("/mfa/totp/verify", &vcsrf, None, &[("code", &code1)])
            .await?;
        done.status(302);
        assert_eq!(done.location()?, "/");
        alice.get("/books").await?.status(200);

        // 2. Live session enforcement: flip optional_role.mfa_enforced = 1 on an active session!
        let mut bob = server.client();
        bob.login_step1("livebob@example.invalid", "livebob-pass")
            .await?
            .0
            .status(302);
        bob.get("/books").await?.status(200);

        repo.update_role(
            &admin,
            optional_role.id,
            &RoleInput {
                name: "Optional MFA",
                mfa_enforced: true,
                permissions: &[Permission::BookViewAll],
                ..Default::default()
            },
        )
        .await?;

        // Bob's existing live session is immediately forced out on the very next request!
        let forced = bob.get("/books").await?;
        forced.status(302);
        assert_eq!(forced.location()?, "/login");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn self_removal_and_admin_reset_with_admin_guard_and_session_invalidation() -> Result {
    live(|f| async move {
        let server = Server::start(&f, "", Some(FIXTURE_KEY)).await?;
        let cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&cfg);
        let admin_ctx = repo.user_context(1).await?;

        let manager_role = repo
            .create_role(
                &admin_ctx,
                &RoleInput {
                    name: "User Manager",
                    permissions: &[Permission::UsersManage, Permission::BookViewAll],
                    ..Default::default()
                },
            )
            .await?;
        let member_role = repo
            .create_role(
                &admin_ctx,
                &RoleInput {
                    name: "Member",
                    permissions: &[Permission::BookViewAll],
                    ..Default::default()
                },
            )
            .await?;

        let manager_user = repo
            .create_user(
                &admin_ctx,
                &UserInput {
                    name: "Manager Jane",
                    email: "manager@example.invalid",
                    password: Some("manager-pass"),
                    role_ids: &[manager_role.id],
                },
            )
            .await?;
        let member_user = repo
            .create_user(
                &admin_ctx,
                &UserInput {
                    name: "Member Sam",
                    email: "member@example.invalid",
                    password: Some("member-pass"),
                    role_ids: &[member_role.id],
                },
            )
            .await?;

        let key = AppKey::parse(FIXTURE_KEY)?;
        let mfa_repo = MfaValueRepo::new(&f.repo);

        // Give system Admin (id=1) TOTP so we can test the non-admin guard.
        mfa_repo
            .upsert_totp(Some(&key), 1, "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", None)
            .await?;

        // Member signs in, enrolls both TOTP and backup codes, then tests self-removal.
        let mut member_live = server.client();
        member_live
            .login_step1("member@example.invalid", "member-pass")
            .await?
            .0
            .status(302);
        let gen_codes = member_live.get("/mfa/backup_codes/generate").await?;
        let codes_csrf = gen_codes.token()?.to_owned();
        member_live
            .post_form("/mfa/backup_codes/confirm", &codes_csrf, None, &[])
            .await?
            .status(302);
        let gen_totp = member_live.get("/mfa/totp/generate").await?;
        let totp_secret = secret_from_otpauth(&gen_totp.totp_uri()?)?;
        let totp_csrf = gen_totp.token()?.to_owned();
        let totp_code = Google2Fa::new().oath_totp(&totp_secret, current_totp_step()?)?;
        member_live
            .post_form("/mfa/totp/confirm", &totp_csrf, None, &[("code", &totp_code)])
            .await?
            .status(302);
        assert_eq!(
            mfa_repo.list_methods_for_user(member_user.id).await?,
            vec![MfaMethod::Totp, MfaMethod::BackupCodes]
        );

        // Unknown method on DELETE /mfa/{method}/remove is ignored cleanly.
        let setup_page = member_live.get("/mfa/setup").await?;
        let setup_csrf = setup_page.token()?.to_owned();
        let unknown = member_live
            .post_form("/mfa/bogus/remove", &setup_csrf, Some("DELETE"), &[])
            .await?;
        unknown.status(302);
        assert_eq!(unknown.location()?, "/mfa/setup");
        assert_eq!(mfa_repo.list_methods_for_user(member_user.id).await?.len(), 2);

        // Removing backup_codes deletes only backup_codes and audits mfa_remove_method.
        let removed = member_live
            .post_form("/mfa/backup_codes/remove", &setup_csrf, Some("DELETE"), &[])
            .await?;
        removed.status(302);
        assert_eq!(removed.location()?, "/mfa/setup");
        assert_eq!(
            mfa_repo.list_methods_for_user(member_user.id).await?,
            vec![MfaMethod::Totp]
        );

        let activities = f.table("activities");
        let remove_audit: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {activities} WHERE type=? AND user_id=? AND detail='backup_codes'"
        )))
        .bind(ActivityType::MFA_REMOVE_METHOD)
        .bind(member_user.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(remove_audit, 1);

        // Member also opens a second pending-login browser session.
        let mut member_pending = server.client();
        let (p_login, _, _) = member_pending
            .login_step1("member@example.invalid", "member-pass")
            .await?;
        p_login.status(302);
        assert_eq!(p_login.location()?, "/mfa/verify");
        member_live.get("/books").await?.status(200);

        // Non-admin user manager signs in.
        let mut manager = server.client();
        manager
            .login_step1("manager@example.invalid", "manager-pass")
            .await?
            .0
            .status(302);
        let mgr_csrf = manager
            .get(&format!("/settings/users/{}", member_user.id))
            .await?
            .token()?
            .to_owned();

        // Non-admin user manager CANNOT reset system Admin's MFA (M1 admin guard -> 403).
        let denied = manager
            .post_form("/settings/users/1/mfa", &mgr_csrf, Some("DELETE"), &[])
            .await?;
        denied.status(403);
        assert!(mfa_repo.has_any_for_user(1).await?);

        // Non-admin user manager CAN reset regular member's MFA -> deletes rows, invalidates sessions, audits.
        let reset = manager
            .post_form(
                &format!("/settings/users/{}/mfa", member_user.id),
                &mgr_csrf,
                Some("DELETE"),
                &[],
            )
            .await?;
        reset.status(302);
        assert_eq!(reset.location()?, format!("/settings/users/{}", member_user.id));
        assert!(!mfa_repo.has_any_for_user(member_user.id).await?);

        let reset_audit: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {activities} WHERE type=? AND user_id=? AND detail=?"
        )))
        .bind(ActivityType::USER_MFA_RESET)
        .bind(manager_user.id)
        .bind(format!("({}) {}", member_user.id, member_user.name))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(reset_audit, 1);

        // Both target member's active session AND pending session were invalidated!
        let invalidated_live = member_live.get("/books").await?;
        invalidated_live.status(302);
        assert_eq!(invalidated_live.location()?, "/login");

        let invalidated_pending = member_pending.get("/mfa/verify").await?;
        invalidated_pending.status(302);
        assert_eq!(invalidated_pending.location()?, "/login");

        // Manager's own session remains active.
        manager.get("/books").await?.status(200);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn missing_app_key_fails_closed_on_mfa_routes_and_triggers_startup_warning() -> Result {
    live(|f| async move {
        let server = Server::start(&f, "", None).await?;
        let mut admin = server.client();
        admin.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?.0.status(302);
        let csrf = admin.get("/my-account/auth").await?.token()?.to_owned();

        // All MFA enrollment endpoints fail closed with 503 EncryptionUnavailable when APP_KEY is absent.
        for path in ["/mfa/setup", "/mfa/totp/generate", "/mfa/backup_codes/generate"] {
            let reply = admin.get(path).await?;
            reply.status(503);
            assert!(
                reply
                    .text
                    .contains("application encryption key is not configured"),
                "unexpected body for {path}: {}",
                reply.text
            );
        }
        for path in ["/mfa/totp/confirm", "/mfa/backup_codes/confirm"] {
            let reply = admin.post_form(path, &csrf, None, &[("code", "123456")]).await?;
            reply.status(503);
            assert!(
                reply
                    .text
                    .contains("application encryption key is not configured")
            );
        }

        // Startup warning is None with 0 rows, Some(...) when rows exist without APP_KEY, None when APP_KEY set.
        let cfg_no_key = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
        let cfg_with_key = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_KEY", FIXTURE_KEY)])?;
        assert!(startup_mfa_warning(&cfg_no_key, &f.repo).await.is_none());

        let key = AppKey::parse(FIXTURE_KEY)?;
        MfaValueRepo::new(&f.repo)
            .upsert_totp(Some(&key), 1, "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP", None)
            .await?;
        let warning = startup_mfa_warning(&cfg_no_key, &f.repo)
            .await
            .ok_or("expected startup warning when mfa_values rows exist without APP_KEY")?;
        assert!(warning.contains("mfa_values"));
        assert!(warning.contains("APP_KEY"));
        assert!(startup_mfa_warning(&cfg_with_key, &f.repo).await.is_none());
        Ok(())
    })
    .await
}

/// Regression test for Finding #3: if an admin MFA reset invalidates a target user's pending
/// session while a concurrent `/mfa/totp/verify` request is rotating that session, the rotated
/// successor MUST NOT be persisted to disk and NO authenticated session cookie may be issued.
#[tokio::test]
async fn admin_mfa_reset_blocks_concurrent_rotating_session_persistence() -> Result {
    use oxshelf_cache::SessionStore;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    struct InterceptingSessions {
        inner: Arc<FileSessions>,
        invalidate_on_rotate: Arc<Mutex<Option<String>>>,
        did_invalidate: Arc<AtomicBool>,
    }

    impl SessionStore for InterceptingSessions {
        fn read(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.inner.read(id)
        }
        fn write(&self, id: &str, payload: &[u8]) -> std::io::Result<()> {
            self.inner.write(id, payload)
        }
        fn refresh(&self, id: &str) -> std::io::Result<bool> {
            self.inner.refresh(id)
        }
        fn rotate(&self, old_id: &str, new_id: &str, payload: &[u8]) -> std::io::Result<bool> {
            let should_invalidate = self
                .invalidate_on_rotate
                .lock()
                .ok()
                .and_then(|mut slot| {
                    if slot.as_deref() == Some(old_id) {
                        slot.take()
                    } else {
                        None
                    }
                })
                .is_some();
            if should_invalidate {
                // Simulate admin `DELETE /settings/users/{id}/mfa` invalidating the target's
                // predecessor session immediately before this rotating request commits.
                let removed = self.inner.destroy_where(&|id, _| id == old_id)?;
                assert_eq!(removed, 1);
                self.did_invalidate.store(true, Ordering::SeqCst);
            }
            self.inner.rotate(old_id, new_id, payload)
        }
        fn destroy(&self, id: &str) -> std::io::Result<()> {
            self.inner.destroy(id)
        }
        fn destroy_where(&self, predicate: &(dyn Fn(&str, &[u8]) -> bool + Sync)) -> std::io::Result<usize> {
            self.inner.destroy_where(predicate)
        }
        fn gc(&self) -> std::io::Result<usize> {
            self.inner.gc()
        }
    }

    live(|f| async move {
        let storage = tempfile::tempdir()?;
        let inner_sessions = Arc::new(FileSessions::new(storage.path(), Duration::from_secs(3600)));
        let invalidate_on_rotate: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let did_invalidate = Arc::new(AtomicBool::new(false));

        let config = OxShelfConfig::from_pairs([
            ("APP_URL", "https://wiki.example.test"),
            ("APP_KEY", FIXTURE_KEY),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
        ])?;
        let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        services.sessions = Box::new(InterceptingSessions {
            inner: Arc::clone(&inner_sessions),
            invalidate_on_rotate: Arc::clone(&invalidate_on_rotate),
            did_invalidate: Arc::clone(&did_invalidate),
        });

        let users = f.table("users");
        let hash = bcrypt::hash(ADMIN_PASS, 4)?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email=?,password=?,email_confirmed=1 WHERE id=1"
        )))
        .bind(ADMIN_EMAIL)
        .bind(hash)
        .execute(&f.pool)
        .await?;

        f.install_oxshelf().await?;
        let server = Server {
            router: web_router(WebApp::new(config, f.repo.clone(), services, root)?),
            storage,
        };

        let cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&cfg);
        let admin_ctx = repo.user_context(1).await?;
        let role = repo
            .create_role(
                &admin_ctx,
                &RoleInput {
                    name: "Readers",
                    permissions: &[Permission::BookViewAll],
                    ..Default::default()
                },
            )
            .await?;
        let victim = repo
            .create_user(
                &admin_ctx,
                &UserInput {
                    name: "Victim User",
                    email: "victim@example.invalid",
                    password: Some("victim-password"),
                    role_ids: &[role.id],
                },
            )
            .await?;

        let key = AppKey::parse(FIXTURE_KEY)?;
        let secret = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
        MfaValueRepo::new(&f.repo)
            .upsert_totp(Some(&key), victim.id, secret, None)
            .await?;

        // 1. Deterministic test: victim reaches `/mfa/verify` with pending session `pending_sid`.
        let mut victim_client = server.client();
        let (step1, _, _) = victim_client
            .login_step1("victim@example.invalid", "victim-password")
            .await?;
        step1.status(302);
        assert_eq!(step1.location()?, "/mfa/verify");
        let pending_sid = victim_client.session_id()?.to_owned();
        let v_page = victim_client.get("/mfa/verify").await?;
        let v_csrf = v_page.token()?.to_owned();

        // Arm invalidation so `pending_sid` is deleted just before `rotate()` commits the successor.
        if let Ok(mut slot) = invalidate_on_rotate.lock() {
            *slot = Some(pending_sid.clone());
        }
        let step_now = current_totp_step()?;
        let valid_code = Google2Fa::new().oath_totp(secret, step_now)?;
        let raced = victim_client
            .post_form("/mfa/totp/verify", &v_csrf, None, &[("code", &valid_code)])
            .await?;
        assert!(did_invalidate.load(Ordering::SeqCst));
        raced.status(302);
        assert_eq!(
            raced.location()?,
            "/login",
            "aborted rotation must redirect to /login, never /"
        );

        let set_cookie = raced
            .headers
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .ok_or("expected cookie-clearing Set-Cookie header")?;
        assert!(
            set_cookie.starts_with("oxshelf_session=;") && set_cookie.contains("Max-Age=0"),
            "aborted rotation must clear cookie instead of issuing an authenticated ID: {set_cookie}"
        );

        // Zero session files remain on disk (neither `pending_sid` nor any rotated successor).
        let session_files: Vec<_> = std::fs::read_dir(server.storage.path())?
            .filter_map(std::result::Result::ok)
            .filter(|e| {
                let name = e.file_name();
                name.to_str()
                    .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
            })
            .collect();
        assert!(
            session_files.is_empty(),
            "rotated successor session must NOT be persisted after predecessor invalidation"
        );

        let blocked = victim_client.get("/books").await?;
        blocked.status(302);
        assert_eq!(blocked.location()?, "/login");

        // 2. Real concurrent HTTP race: `DELETE /settings/users/{id}/mfa` vs `POST /mfa/totp/verify`.
        let mut admin_client = server.client();
        admin_client
            .login_step1(ADMIN_EMAIL, ADMIN_PASS)
            .await?
            .0
            .status(302);
        let admin_csrf = admin_client
            .get(&format!("/settings/users/{}", victim.id))
            .await?
            .token()?
            .to_owned();

        let mut victim2 = server.client();
        let (s1, _, _) = victim2
            .login_step1("victim@example.invalid", "victim-password")
            .await?;
        s1.status(302);
        let v2_csrf = victim2.get("/mfa/verify").await?.token()?.to_owned();
        let next_code = Google2Fa::new().oath_totp(secret, step_now + 1)?;
        let mfa_path = format!("/settings/users/{}/mfa", victim.id);

        let verify_fields = [("code", next_code.as_str())];
        let (verify_res, reset_res) = tokio::join!(
            victim2.post_form("/mfa/totp/verify", &v2_csrf, None, &verify_fields),
            admin_client.post_form(&mfa_path, &admin_csrf, Some("DELETE"), &[])
        );
        verify_res?.status(302);
        reset_res?.status(302);

        // Regardless of interleaving, victim2 MUST NOT have an authenticated session after reset.
        let after = victim2.get("/books").await?;
        after.status(302);
        assert_eq!(after.location()?, "/login");
        Ok(())
    })
    .await
}

/// Regression test for M5 Astra gate #3: an ordinary non-rotating web-session save MUST use a
/// single atomic conditional store operation (`write_if_live` -> `rotate(id, id, ...)`) so a
/// concurrent invalidation in another worker cannot be resurrected on disk.
#[tokio::test]
async fn ordinary_web_session_save_does_not_resurrect_invalidated_session() -> Result {
    use oxshelf_cache::SessionStore;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    struct CrossWorkerInvalidatingSessions {
        inner: Arc<FileSessions>,
        other_worker: Arc<FileSessions>,
        invalidate_on_same_id_save: Arc<Mutex<Option<String>>>,
        did_invalidate: Arc<AtomicBool>,
    }

    impl SessionStore for CrossWorkerInvalidatingSessions {
        fn read(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.inner.read(id)
        }
        fn write(&self, id: &str, payload: &[u8]) -> std::io::Result<()> {
            self.inner.write(id, payload)
        }
        fn refresh(&self, id: &str) -> std::io::Result<bool> {
            self.inner.refresh(id)
        }
        fn rotate(&self, old_id: &str, new_id: &str, payload: &[u8]) -> std::io::Result<bool> {
            if old_id == new_id
                && self
                    .invalidate_on_same_id_save
                    .lock()
                    .ok()
                    .and_then(|mut slot| (slot.as_deref() == Some(old_id)).then(|| slot.take()).flatten())
                    .is_some()
            {
                // Simulate another worker process destroying the session immediately before this
                // ordinary non-rotating request persists its updated session state.
                let removed = self.other_worker.destroy_where(&|sid, _| sid == old_id)?;
                assert_eq!(removed, 1);
                self.did_invalidate.store(true, Ordering::SeqCst);
            }
            self.inner.rotate(old_id, new_id, payload)
        }
        fn destroy(&self, id: &str) -> std::io::Result<()> {
            self.inner.destroy(id)
        }
        fn destroy_where(&self, predicate: &(dyn Fn(&str, &[u8]) -> bool + Sync)) -> std::io::Result<usize> {
            self.inner.destroy_where(predicate)
        }
        fn gc(&self) -> std::io::Result<usize> {
            self.inner.gc()
        }
    }

    live(|f| async move {
        let storage = tempfile::tempdir()?;
        let inner = Arc::new(FileSessions::new(storage.path(), Duration::from_secs(3600)));
        let other_worker = Arc::new(FileSessions::new(storage.path(), Duration::from_secs(3600)));
        let invalidate_on_same_id_save = Arc::new(Mutex::new(None));
        let did_invalidate = Arc::new(AtomicBool::new(false));

        let config = OxShelfConfig::from_pairs([
            ("APP_URL", "https://wiki.example.test"),
            ("APP_KEY", FIXTURE_KEY),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
        ])?;
        let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        services.sessions = Box::new(CrossWorkerInvalidatingSessions {
            inner: Arc::clone(&inner),
            other_worker: Arc::clone(&other_worker),
            invalidate_on_same_id_save: Arc::clone(&invalidate_on_same_id_save),
            did_invalidate: Arc::clone(&did_invalidate),
        });

        let users = f.table("users");
        let hash = bcrypt::hash(ADMIN_PASS, 4)?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email=?,password=?,email_confirmed=1 WHERE id=1"
        )))
        .bind(ADMIN_EMAIL)
        .bind(hash)
        .execute(&f.pool)
        .await?;

        f.install_oxshelf().await?;
        let server = Server {
            router: web_router(WebApp::new(config, f.repo.clone(), services, root)?),
            storage,
        };

        let mut client = server.client();
        let (login_res, _, _) = client.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?;
        login_res.status(302);
        let sid = client.session_id()?.to_owned();
        assert!(server.storage.path().join(&sid).exists());

        // Arm another worker to invalidate `sid` right before an ordinary non-rotating GET saves it.
        if let Ok(mut slot) = invalidate_on_same_id_save.lock() {
            *slot = Some(sid.clone());
        }
        let raced = client.get("/books").await?;
        raced.status(200);
        assert!(
            did_invalidate.load(Ordering::SeqCst),
            "ordinary web-session save must go through atomic write_if_live / rotate(id, id, ...)"
        );
        assert!(
            !server.storage.path().join(&sid).exists(),
            "ordinary web-session save must NOT recreate a session invalidated by another worker"
        );
        assert!(
            raced.headers.get(header::SET_COOKIE).is_none(),
            "ordinary failed-save response must not emit Set-Cookie (avoids clobbering a concurrent rotation)"
        );

        // Next request with the invalidated cookie is unauthenticated.
        let next = client.get("/books").await?;
        next.status(302);
        assert_eq!(next.location()?, "/login");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn mfa_confirmations_cannot_restore_factors_after_reset() -> Result {
    use oxshelf_core::access::mfa::{BackupCodeService, MfaError};
    use sqlx::Connection;

    live(|f| async move {
        let server = Server::start(&f, "", Some(FIXTURE_KEY)).await?;
        let roles = f.table("roles");
        let account = f.table("users");
        let settings = f.table("settings");
        let mfa = MfaValueRepo::new(&f.repo);
        let admin = f.repo.user_context(1).await?;
        let key = AppKey::parse(FIXTURE_KEY)?;
        let mut observer = sqlx::MySqlConnection::connect(&std::env::var("TEST_MYSQL_URL")?).await?;

        for pending in [false, true] {
            sqlx::query(AssertSqlSafe(format!("UPDATE {roles} SET mfa_enforced=? WHERE system_name='admin'")))
                .bind(pending).execute(&f.pool).await?;
            for method in MfaMethod::ALL {
                let mut browser = server.client();
                let generate = format!("/mfa/{}/generate", method.as_str());
                let confirm = format!("/mfa/{}/confirm", method.as_str());
                let login_location = if pending { "/mfa/setup" } else { "/" };
                let epoch = f.repo.session_candidate(1).await?.ok_or("missing account")?.security_epoch();

                // Confirmation wins: real admin reset clears the new enrollment and advances the epoch.
                assert_eq!(browser.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?.0.location()?, login_location);
                let generated = browser.get(&generate).await?;
                let code = setup_code(&generated, method)?;
                let fields: Vec<_> = code.as_deref().map(|code| ("code", code)).into_iter().collect();
                let reply = browser.post_form(&confirm, generated.token()?, None, &fields).await?;
                assert_eq!(reply.location()?, if pending { "/login" } else { "/mfa/setup" });
                assert_eq!(mfa.list_methods_for_user(1).await?, [method]);
                f.repo.reset_user_mfa(&admin, 1).await?;
                assert!(mfa.list_methods_for_user(1).await?.is_empty());
                let current = f.repo.session_candidate(1).await?.ok_or("missing reset account")?.security_epoch();
                assert_eq!(current, epoch + 1);
                let stale = match method {
                    MfaMethod::Totp => mfa.upsert_totp_for_epoch(
                        Some(&key), 1, "JBSWY3DPEHPK3PXP", None, Some(epoch)
                    ).await,
                    MfaMethod::BackupCodes => mfa.upsert_backup_codes_for_epoch(
                        Some(&key), 1, &BackupCodeService::generate_new_set(), Some(epoch)
                    ).await,
                };
                assert!(matches!(stale, Err(MfaError::StaleSession)));
                assert!(mfa.list_methods_for_user(1).await?.is_empty());

                // Leave the pending browser's file intact so confirmation sees
                // the new epoch during actor resolution, before any writer lock.
                if pending {
                    let mut browser = server.client();
                    // This independent browser has its own login rate-limit bucket.
                    browser.peer.set_ip(Ipv4Addr::new(198, 51, 100, 43).into());
                    let (login, _, _) = browser.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?;
                    login.status(302);
                    assert_eq!(login.location()?, login_location);
                    let generated = browser.get(&generate).await?;
                    let code = setup_code(&generated, method)?;
                    let fields: Vec<_> = code.as_deref().map(|code| ("code", code)).into_iter().collect();
                    let before = browser.session_id()?.to_owned();
                    let csrf = generated.token()?;
                    f.repo.reset_user_mfa(&admin, 1).await?;
                    let reply = browser.post_form(&confirm, csrf, None, &fields).await?;
                    reply.status(302);
                    assert_eq!(reply.location()?, "/login");
                    assert_ne!(browser.session_id()?, before);
                    assert!(!server.storage.path().join(before).exists());
                    assert!(mfa.list_methods_for_user(1).await?.is_empty());
                    assert_ne!(browser.get("/login").await?.token()?, csrf);
                    browser.post_form(&confirm, csrf, None, &fields).await?.status(419);
                }

                // Reset wins after the HTTP request has authenticated. Hold the
                // domain row, observe confirmation queue on it, then commit the
                // reset's epoch change while holding the same account lock.
                let mut browser = server.client();
                assert_eq!(browser.login_step1(ADMIN_EMAIL, ADMIN_PASS).await?.0.location()?, login_location);
                let generated = browser.get(&generate).await?;
                let code = setup_code(&generated, method)?;
                let fields: Vec<_> = code.as_deref().map(|code| ("code", code)).into_iter().collect();
                let before = browser.session_id()?.to_owned();
                let current = f.repo.session_candidate(1).await?.ok_or("missing account")?.security_epoch();
                let mut reset = f.pool.begin().await?;
                let _: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
                    "SELECT id FROM {roles} WHERE system_name='admin' FOR UPDATE"
                ))).fetch_one(&mut *reset).await?;
                let reset_first = async {
                    let lock_query = format!("SELECT id FROM {roles} WHERE system_name=%FOR UPDATE");
                    tokio::time::timeout(Duration::from_secs(5), async {
                        loop {
                            if sqlx::query_scalar::<_, bool>(
                                "SELECT EXISTS(SELECT 1 FROM information_schema.PROCESSLIST WHERE ID<>CONNECTION_ID() AND INFO LIKE ?)"
                            ).bind(&lock_query).fetch_one(&mut observer).await? {
                                return Ok::<_, sqlx::Error>(());
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    }).await??;
                    let _: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
                        "SELECT id FROM {account} WHERE id=1 FOR UPDATE"
                    ))).fetch_one(&mut *reset).await?;
                    let advanced = sqlx::query(AssertSqlSafe(format!(
                        "UPDATE {settings} SET value=? WHERE setting_key='user:1:security_epoch'"
                    )))
                    .bind((current + 1).to_string()).execute(&mut *reset).await?;
                    assert_eq!(advanced.rows_affected(), 1);
                    reset.commit().await?;
                    Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
                };
                let (reply, reset_result) = tokio::join!(
                    browser.post_form(&confirm, generated.token()?, None, &fields),
                    reset_first
                );
                reset_result?;
                assert_eq!(reply?.location()?, "/login");
                assert_ne!(browser.session_id()?, before);
                assert!(mfa.list_methods_for_user(1).await?.is_empty());
                assert_eq!(browser.get(&generate).await?.location()?, "/login");
            }
        }
        Ok(())
    }).await
}

fn setup_code(generated: &Reply, method: MfaMethod) -> Result<Option<String>> {
    generated.status(200);
    if method == MfaMethod::Totp {
        let secret = secret_from_otpauth(&generated.totp_uri()?)?;
        Ok(Some(Google2Fa::new().oath_totp(&secret, current_totp_step()?)?))
    } else {
        Ok(None)
    }
}
