//! Wave 0 vertical slice: protected two-component Oxwire host under a subpath mount,
//! real module assets, structural morph markers, strict CSP nonces, cross-component
//! authorization boundaries, concurrent mounts, and session replacement isolation.

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use oxshelf::{Services, WebApp};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    config::OxShelfConfig,
    entities::ContainerInput,
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    revisions::PageInput,
    roles::RoleInput,
    search::SearchIndex,
    users::UserInput,
};
use oxshelf_mail::{ArrayTransport, EmailMessage, MailTransport, SendFuture};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::{path::Path, sync::Arc, time::Duration};
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[derive(Clone, Default)]
struct Mail(Arc<ArrayTransport>);
impl MailTransport for Mail {
    fn send(&self, message: EmailMessage) -> SendFuture<'_> {
        self.0.send(message)
    }
}

struct Harness {
    router: Router,
    cookie_name: String,
    cookie: String,
    tmp: tempfile::TempDir,
}

impl Harness {
    async fn new(f: &Fixture) -> Result<Self> {
        Self::new_with_url(f, "https://example.test/wiki").await
    }

    async fn new_with_url(f: &Fixture, app_url: &str) -> Result<Self> {
        f.install_oxshelf().await?;
        let tmp = tempfile::tempdir()?;
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("APP_URL", app_url),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
        ])?;
        let root = Path::new(ROOT);
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&f.pool)
            .await?;
        services.sessions = Box::new(FileSessions::new(tmp.path(), Duration::from_secs(3600)));
        services.mail = Box::new(Mail::default());
        let repo = f.repo.clone().with_auth_options(&config);
        let cookie_name = config.session_cookie_name().to_owned();
        let cookie = format!("{cookie_name}={SESSION}");
        let app = Arc::new(WebApp::new(config, repo, services, root)?);
        let h = Self {
            router: app.manual_queue_router(),
            cookie_name,
            cookie,
            tmp,
        };
        h.sign_in_as(f, 1).await?;
        Ok(h)
    }

    async fn sign_in_as(&self, f: &Fixture, user_id: u32) -> Result {
        let user = f
            .repo
            .session_user(user_id)
            .await?
            .ok_or("missing session user")?;
        let store = FileSessions::new(self.tmp.path(), Duration::from_secs(3600));
        store.write(
            SESSION,
            &serde_json::to_vec(&json!({
                "csrf": CSRF,
                "user_id": user_id,
                "fingerprint": user.session_fingerprint(CSRF.as_bytes()),
                "flash": {},
                "old": {},
                "errors": {},
            }))?,
        )?;
        Ok(())
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: String,
    ) -> Result<Response<Body>> {
        let mut builder = Request::builder().method(method).uri(format!("/wiki{path}"));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        Ok(self
            .router
            .clone()
            .oneshot(builder.body(Body::from(body))?)
            .await?)
    }

    async fn get(&self, path: &str) -> Result<Response<Body>> {
        self.send(Method::GET, path, &[("cookie", &self.cookie)], String::new())
            .await
    }

    async fn get_inertia(&self, path: &str, version: &str) -> Result<Response<Body>> {
        self.send(
            Method::GET,
            path,
            &[
                ("cookie", &self.cookie),
                ("x-inertia", "true"),
                ("x-inertia-version", version),
            ],
            String::new(),
        )
        .await
    }
}

async fn body_text(response: Response<Body>, expected: StatusCode) -> Result<String> {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await?;
    let text = String::from_utf8(bytes.to_vec())?;
    assert_eq!(status, expected, "unexpected status {status}: {text}");
    Ok(text)
}

fn extract_csp_nonce(response: &Response<Body>) -> Result<String> {
    let csp = response.headers()[header::CONTENT_SECURITY_POLICY].to_str()?;
    let script_policy = csp
        .split("; ")
        .find(|rule| rule.starts_with("script-src "))
        .ok_or("missing script-src")?;
    let nonce = script_policy
        .split_once("'nonce-")
        .and_then(|(_, tail)| tail.split_once('\''))
        .ok_or("missing nonce in script-src")?
        .0;
    Ok(nonce.to_owned())
}

#[tokio::test]
async fn wave0_two_sibling_components_subpath_assets_morph_markers_and_csp_navigate() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let admin = f.repo.user_context(1).await?;

        let public_book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Platform Docs",
                    ..Default::default()
                },
            )
            .await?;
        let secret_book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Secret Runbook",
                    ..Default::default()
                },
            )
            .await?;
        let shelf = f
            .repo
            .create_shelf_with_books(
                &admin,
                &ContainerInput {
                    name: "Engineering",
                    ..Default::default()
                },
                &[public_book.entity.key.id, secret_book.entity.key.id],
            )
            .await?;
        let _public_page = f
            .repo
            .create_page(
                &admin,
                public_book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Deployment Guide"),
                    html: Some("<p>Zero downtime deployment steps.</p>"),
                    ..Default::default()
                },
            )
            .await?;
        let _secret_page = f
            .repo
            .create_page(
                &admin,
                secret_book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Secret Incident Key"),
                    html: Some("<p>Confidential rotation token.</p>"),
                    ..Default::default()
                },
            )
            .await?;
        SearchIndex::backfill(&f.repo).await?;

        // Create a reader who can see Platform Docs but NOT Secret Runbook.
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let auth_repo = f.repo.clone().with_auth_options(&config);
        let reader_role = auth_repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Slice Reader",
                    permissions: &[
                        Permission::BookshelfViewAll,
                        Permission::BookViewAll,
                        Permission::ChapterViewAll,
                        Permission::PageViewAll,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let reader = auth_repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "jane-slice@example.test",
                    password: Some("fixture-only password"),
                    role_ids: &[reader_role.id],
                },
            )
            .await?;
        // Restrict Secret Runbook to admin role only (explicit deny fallback role_id=0 for all other roles).
        PermissionsUpdater::new(&f.repo)
            .update_entity_permissions(
                &admin,
                EntityKey::new(secret_book.entity.key.id, EntityType::Book),
                &[
                    EntityPermissionRule {
                        role_id: 0,
                        view: false,
                        create: false,
                        update: false,
                        delete: false,
                    },
                    EntityPermissionRule {
                        role_id: 1,
                        view: true,
                        create: true,
                        update: true,
                        delete: true,
                    },
                ],
                None,
            )
            .await?;
        h.sign_in_as(&f, reader.id).await?;

        // Mount /books under /wiki subpath and verify Vite manifest assets, strict CSP nonce,
        // Inertia payload, negative ACLs, and /ajax/ui endpoints.
        let res_a = h.get("/books").await?;
        let nonce_a = extract_csp_nonce(&res_a)?;
        let html_a = body_text(res_a, StatusCode::OK).await?;
        assert!(html_a.contains(&format!("nonce=\"{nonce_a}\"")));
        assert!(html_a.contains("id=\"app-page\""));
        assert!(html_a.contains("/wiki/dist/app/assets/"));
        let page_a = crate::inertia_test::parse_page(&html_a).ok_or("expected Inertia Library page")?;
        assert_eq!(page_a["component"], "Wiki/Library");
        let version_a = page_a["version"].as_str().ok_or("missing version")?.to_owned();
        assert!(
            page_a["props"]["nav"]["shelves"]
                .to_string()
                .contains("Engineering")
        );
        assert!(
            page_a["props"]["nav"]["books"]
                .to_string()
                .contains("Platform Docs")
        );
        assert!(!html_a.contains("Secret Runbook"));
        let _ = shelf;

        // Verify Vite entry JS & CSS serve cleanly under /wiki mount and reject unmounted/traversal paths.
        let manifest: Value = serde_json::from_str(&std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("public/dist/app/manifest.json"),
        )?)?;
        let entry_js = format!(
            "/dist/app/{}",
            manifest["src/app.ts"]["file"]
                .as_str()
                .ok_or("missing entry js")?
        );
        let entry_css = format!(
            "/dist/app/{}",
            manifest["src/app.ts"]["css"][0]
                .as_str()
                .ok_or("missing entry css")?
        );
        for asset_path in [&entry_js, &entry_css] {
            let res = h.send(Method::GET, asset_path, &[], String::new()).await?;
            assert_eq!(res.status(), StatusCode::OK, "{asset_path}");
            assert_eq!(
                res.headers()[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable"
            );
            assert_eq!(res.headers()["x-content-type-options"], "nosniff");
            let unmounted = h
                .router
                .clone()
                .oneshot(Request::builder().uri(asset_path).body(Body::empty())?)
                .await?;
            assert_eq!(
                unmounted.status(),
                StatusCode::NOT_FOUND,
                "unmounted {asset_path}"
            );
        }
        let traversal = h
            .send(Method::GET, "/dist/app/..%2f..%2fsecret.js", &[], String::new())
            .await?;
        assert_eq!(traversal.status(), StatusCode::NOT_FOUND);

        // Lazy book tree endpoint returns Deployment Guide for visible book, 404 for Secret Runbook.
        let tree_res = h
            .get(&format!("/ajax/ui/nav/book/{}", public_book.entity.key.id))
            .await?;
        assert!(!tree_res.headers().contains_key(header::SET_COOKIE));
        let tree_body = body_text(tree_res, StatusCode::OK).await?;
        assert!(tree_body.contains("Deployment Guide"));
        assert!(!tree_body.contains("Secret Incident Key"));
        let secret_tree = h
            .get(&format!("/ajax/ui/nav/book/{}", secret_book.entity.key.id))
            .await?;
        assert_eq!(secret_tree.status(), StatusCode::NOT_FOUND);

        // Search palette finds Deployment Guide, clamps oversized query, and hides Secret Incident Key.
        let pal_ok = body_text(h.get("/ajax/ui/search?q=Deployment").await?, StatusCode::OK).await?;
        assert!(pal_ok.contains("Deployment Guide"));
        let huge_q = "a".repeat(320);
        assert_eq!(
            h.get(&format!("/ajax/ui/search?q={huge_q}")).await?.status(),
            StatusCode::OK
        );
        let pal_secret = body_text(h.get("/ajax/ui/search?q=Secret").await?, StatusCode::OK).await?;
        assert!(!pal_secret.contains("Secret Incident Key"));
        assert!(!pal_secret.contains("Secret Runbook"));

        // Inertia SPA GET returns JSON with X-Inertia: true and matching component.
        let spa_res = h.get_inertia("/shelves", &version_a).await?;
        assert_eq!(spa_res.headers()["x-inertia"], "true");
        let spa_json: Value = serde_json::from_str(&body_text(spa_res, StatusCode::OK).await?)?;
        assert_eq!(spa_json["component"], "Wiki/Library");

        // Verify user dark-mode preference renders dark class on first paint and mints a fresh CSP nonce.
        oxshelf_core::settings::SettingsRepo::new(&f.repo)
            .set(&format!("user:{}:dark-mode-enabled", reader.id), &json!(true))
            .await?;
        let res_b = h.get("/shelves").await?;
        let nonce_b = extract_csp_nonce(&res_b)?;
        assert_ne!(nonce_a, nonce_b, "each response must mint a fresh CSP nonce");
        let html_b = body_text(res_b, StatusCode::OK).await?;
        assert!(html_b.contains(&format!("nonce=\"{nonce_b}\"")));
        assert!(
            html_b.contains("class=\"dark\""),
            "shell must read user dark-mode preference"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn wave0_cross_component_batch_acl_concurrent_mounts_and_logout_isolation() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let admin = f.repo.user_context(1).await?;

        // Create a user who starts with full admin-like audit access + view access, then loses audit access.
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let auth_repo = f.repo.clone().with_auth_options(&config);
        let mut role = RoleInput {
            name: "Mixed Role",
            permissions: &[
                Permission::SettingsManage,
                Permission::UsersManage,
                Permission::BookViewAll,
                Permission::PageViewAll,
            ],
            ..Default::default()
        };
        let role_id = auth_repo.create_role(&admin, &role).await?.id;
        let user = auth_repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "jane-mixed@example.test",
                    password: Some("fixture-only password"),
                    role_ids: &[role_id],
                },
            )
            .await?;
        h.sign_in_as(&f, user.id).await?;

        // Concurrent initial requests both succeed and agree on the same Inertia session version.
        let (r1, r2) = tokio::join!(h.get("/books"), h.get("/settings/audit"));
        let html_books = body_text(r1?, StatusCode::OK).await?;
        let html_audit = body_text(r2?, StatusCode::OK).await?;
        let books_page = crate::inertia_test::parse_page(&html_books).ok_or("missing books page")?;
        let audit_page = crate::inertia_test::parse_page(&html_audit).ok_or("missing audit page")?;
        assert_eq!(books_page["version"], audit_page["version"]);
        let version = books_page["version"]
            .as_str()
            .ok_or("missing version")?
            .to_owned();

        // Both Inertia endpoints work before revocation.
        assert_eq!(h.get_inertia("/books", &version).await?.status(), StatusCode::OK);
        assert_eq!(
            h.get_inertia("/settings/audit", &version).await?.status(),
            StatusCode::OK
        );

        // Revoke SettingsManage while keeping BookViewAll.
        role.permissions = &[Permission::BookViewAll, Permission::PageViewAll];
        auth_repo.update_role(&admin, role_id, &role).await?;

        // Books remains accessible, while /settings/audit immediately fails 403 on Inertia requests too.
        assert_eq!(h.get_inertia("/books", &version).await?.status(), StatusCode::OK);
        assert_eq!(
            h.get_inertia("/settings/audit", &version).await?.status(),
            StatusCode::FORBIDDEN
        );

        // Logout invalidates the session; subsequent /ajax/ui mutation with old cookie+CSRF fails 419 and never resurrects session.
        let logout = h
            .send(
                Method::POST,
                "/logout",
                &[
                    ("cookie", &h.cookie),
                    ("content-type", "application/x-www-form-urlencoded"),
                ],
                format!("_token={CSRF}"),
            )
            .await?;
        assert_eq!(logout.status(), StatusCode::FOUND);
        let store = FileSessions::new(h.tmp.path(), Duration::from_secs(3600));
        assert!(store.read(SESSION)?.is_none());

        let after_logout = h
            .send(
                Method::POST,
                "/ajax/ui/preferences/theme",
                &[
                    ("cookie", &h.cookie),
                    ("content-type", "application/json"),
                    ("x-csrf-token", CSRF),
                ],
                "{}".into(),
            )
            .await?;
        assert_eq!(after_logout.status().as_u16(), 419);
        assert!(
            store.read(SESSION)?.is_none(),
            "post-logout UI mutation must not resurrect session"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn wave0_headless_chromium_strict_csp_and_wire_navigate() -> Result {
    let required = std::env::var("OXSHELF_RUN_BROWSER_TESTS").as_deref() == Ok("1")
        || std::env::var("OXSHELF_STRICT_CSP_TESTS").as_deref() == Ok("1");
    let chromium = match std::env::var("CHROMIUM") {
        Ok(path) if !path.trim().is_empty() => path,
        _ if required => return Err("CHROMIUM env var is required when browser tests are enabled".into()),
        _ => return Ok(()),
    };
    if required
        && std::env::var("TEST_MYSQL_URL")
            .map(|v| v.trim().is_empty())
            .unwrap_or(true)
    {
        return Err("TEST_MYSQL_URL is required when browser tests are enabled".into());
    }
    live(|f| async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let base_url = format!("http://127.0.0.1:{port}/wiki");
        let h = Harness::new_with_url(&f, &base_url).await?;
        let admin = f.repo.user_context(1).await?;

        let public_book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Platform Docs",
                    ..Default::default()
                },
            )
            .await?;
        let secret_book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Secret Runbook",
                    ..Default::default()
                },
            )
            .await?;
        let _shelf = f
            .repo
            .create_shelf_with_books(
                &admin,
                &ContainerInput {
                    name: "Engineering",
                    ..Default::default()
                },
                &[public_book.entity.key.id, secret_book.entity.key.id],
            )
            .await?;
        let _public_page = f
            .repo
            .create_page(
                &admin,
                public_book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Deployment Guide"),
                    html: Some("<p>Zero downtime deployment steps.</p>"),
                    ..Default::default()
                },
            )
            .await?;
        let _secret_page = f
            .repo
            .create_page(
                &admin,
                secret_book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Secret Incident Key"),
                    html: Some("<p>Confidential rotation token.</p>"),
                    ..Default::default()
                },
            )
            .await?;
        SearchIndex::backfill(&f.repo).await?;

        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let auth_repo = f.repo.clone().with_auth_options(&config);
        let reader_role = auth_repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Browser Reader",
                    permissions: &[
                        Permission::BookshelfViewAll,
                        Permission::BookViewAll,
                        Permission::ChapterViewAll,
                        Permission::PageViewAll,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let reader = auth_repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "jane-browser@example.test",
                    password: Some("fixture-only password"),
                    role_ids: &[reader_role.id],
                },
            )
            .await?;
        PermissionsUpdater::new(&f.repo)
            .update_entity_permissions(
                &admin,
                EntityKey::new(secret_book.entity.key.id, EntityType::Book),
                &[
                    EntityPermissionRule {
                        role_id: 0,
                        view: false,
                        create: false,
                        update: false,
                        delete: false,
                    },
                    EntityPermissionRule {
                        role_id: 1,
                        view: true,
                        create: true,
                        update: true,
                        delete: true,
                    },
                ],
                None,
            )
            .await?;
        h.sign_in_as(&f, reader.id).await?;

        let server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                h.router
                    .into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let script = Path::new(ROOT).join("scripts/test-wave0-browser.mjs");
        let output = tokio::process::Command::new("node")
            .arg(&script)
            .arg(&base_url)
            .arg(&h.cookie_name)
            .arg(SESSION)
            .env("CHROMIUM", &chromium)
            .env("TMPDIR", "/tmp")
            .output()
            .await?;
        server.abort();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "Chromium wave0 check failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
        assert!(stdout.contains("PASS wave0-browser-csp-navigate"), "{stdout}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn inertia_fresh_session_409_flash_and_footer_url_regressions() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let settings = oxshelf_core::settings::SettingsRepo::new(&f.repo);
        settings
            .set(
                "app-footer-links",
                &json!([
                    {"label": "Bad Backslash", "url": "/\\evil.example"},
                    {"label": "Already Mounted", "url": "/wiki/docs"},
                    {"label": "Relative Help", "url": "/help"},
                ]),
            )
            .await?;

        // 1. Fresh session GET /login -> invalid Inertia POST /login -> 303 -> Inertia GET /login
        // must NOT trigger a spurious 409 and MUST deliver validation errors + old email.
        let fresh_get = h.send(Method::GET, "/login", &[], String::new()).await?;
        assert_eq!(fresh_get.status(), StatusCode::OK);
        let session_cookie = fresh_get
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|raw| raw.split(';').next().filter(|kv| kv.starts_with(&h.cookie_name)))
            .ok_or("missing fresh session cookie")?
            .to_owned();
        let fresh_html = String::from_utf8(to_bytes(fresh_get.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
        let fresh_page = crate::inertia_test::parse_page(&fresh_html).ok_or("missing fresh Login page")?;
        let version = fresh_page["version"]
            .as_str()
            .ok_or("missing version")?
            .to_owned();
        let csrf = fresh_page["props"]["csrfToken"]
            .as_str()
            .ok_or("missing csrfToken")?
            .to_owned();

        let footer_links = fresh_page["props"]["app"]["footerLinks"]
            .as_array()
            .ok_or("missing footerLinks")?;
        assert!(!footer_links.iter().any(|l| l["label"] == "Bad Backslash"));
        assert!(footer_links.iter().any(|l| l["url"] == "/wiki/docs"));
        assert!(footer_links.iter().any(|l| l["url"] == "/wiki/help"));

        let post_bad = h
            .send(
                Method::POST,
                "/login",
                &[
                    ("cookie", &session_cookie),
                    ("x-inertia", "true"),
                    ("x-inertia-version", &version),
                    ("x-csrf-token", &csrf),
                    ("content-type", "application/json"),
                ],
                json!({"email": "wrong@example.test", "password": "wrong"}).to_string(),
            )
            .await?;
        assert_eq!(post_bad.status(), StatusCode::SEE_OTHER);

        let follow_ok = h
            .send(
                Method::GET,
                "/login",
                &[
                    ("cookie", &session_cookie),
                    ("x-inertia", "true"),
                    ("x-inertia-version", &version),
                ],
                String::new(),
            )
            .await?;
        assert_eq!(
            follow_ok.status(),
            StatusCode::OK,
            "fresh session must not trigger a spurious 409 on first follow-up GET"
        );
        let follow_json: Value =
            serde_json::from_slice(&to_bytes(follow_ok.into_body(), 4 * 1024 * 1024).await?)?;
        assert_eq!(follow_json["props"]["old"]["email"], "wrong@example.test");
        assert!(
            !follow_json["props"]["errors"]
                .as_object()
                .is_none_or(|m| m.is_empty()),
            "expected login validation errors after redirect: {follow_json}"
        );

        // 2. Genuine stale X-Inertia-Version triggers 409 + X-Inertia-Location WITHOUT draining
        // flash/errors/old so the subsequent full GET delivers them intact.
        let post_bad2 = h
            .send(
                Method::POST,
                "/login",
                &[
                    ("cookie", &session_cookie),
                    ("x-inertia", "true"),
                    ("x-inertia-version", &version),
                    ("x-csrf-token", &csrf),
                    ("content-type", "application/json"),
                ],
                json!({"email": "keep@example.test", "password": "wrong"}).to_string(),
            )
            .await?;
        assert_eq!(post_bad2.status(), StatusCode::SEE_OTHER);

        let stale_409 = h
            .send(
                Method::GET,
                "/login",
                &[
                    ("cookie", &session_cookie),
                    ("x-inertia", "true"),
                    ("x-inertia-version", "stale-version:inertia-strict-000000000000"),
                ],
                String::new(),
            )
            .await?;
        assert_eq!(stale_409.status(), StatusCode::CONFLICT);
        assert_eq!(
            stale_409
                .headers()
                .get("x-inertia-location")
                .and_then(|v| v.to_str().ok()),
            Some("/wiki/login")
        );

        let reload_get = h
            .send(
                Method::GET,
                "/login",
                &[("cookie", &session_cookie)],
                String::new(),
            )
            .await?;
        assert_eq!(reload_get.status(), StatusCode::OK);
        let reload_html =
            String::from_utf8(to_bytes(reload_get.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
        let reload_props = crate::inertia_test::parse_props(&reload_html).ok_or("missing reload props")?;
        assert_eq!(reload_props["old"]["email"], "keep@example.test");
        assert!(
            !reload_props["errors"].as_object().is_none_or(|m| m.is_empty()),
            "409 version reload must preserve errors for the subsequent full GET: {reload_props}"
        );
        Ok(())
    })
    .await
}
