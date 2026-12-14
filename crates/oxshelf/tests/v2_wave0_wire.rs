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

    async fn wire_post(&self, cookie: &str, csrf: &str, components: Value) -> Result<Response<Body>> {
        let payload = json!({"_token": csrf, "components": components}).to_string();
        self.send(
            Method::POST,
            "/wire/update",
            &[
                ("cookie", cookie),
                ("content-type", "application/json"),
                ("x-livewire", "1"),
            ],
            payload,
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

fn unescape_attr(raw: &str) -> String {
    raw.replace("&#039;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn wire_snapshots(html: &str) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some((_, tail)) = rest.split_once(" wire:snapshot=\"") {
        let (encoded, after) = tail.split_once('"').ok_or("unterminated wire:snapshot")?;
        let snapshot = unescape_attr(encoded);
        let parsed: Value = serde_json::from_str(&snapshot)?;
        let name = parsed["memo"]["name"]
            .as_str()
            .ok_or("missing memo.name")?
            .to_owned();
        out.push((name, snapshot));
        rest = after;
    }
    Ok(out)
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

        // Mount page A and verify 2 sibling components, 1 CSP client script, matching nonces,
        // modulepreload, and structural morph markers.
        let res_a = h.get("/_v2/shell").await?;
        let nonce_a = extract_csp_nonce(&res_a)?;
        let html_a = body_text(res_a, StatusCode::OK).await?;
        assert!(html_a.contains(&format!("nonce=\"{nonce_a}\"")));
        assert!(html_a.contains("data-livewire-style"));
        assert!(html_a.contains("/wiki/wire/livewire.csp.min.js"));
        assert!(html_a.contains("data-update-uri=\"https://example.test/wiki/wire/update\""));
        assert!(html_a.contains("data-module-url=\"https://example.test/wiki/wire\""));
        assert!(
            html_a.contains("<!--[if BLOCK]>"),
            "structural morph markers must be active"
        );
        assert!(html_a.contains("/wiki/wire/js/ox-cmd-palette.js?v="));
        assert!(
            html_a.contains("data-filter=\"manual\""),
            "oxblade-basecoat command-dialog must emit data-filter=\"manual\""
        );
        assert!(html_a.contains("/wiki/vendor/basecoat/js/all.min.js"));
        assert!(html_a.contains("/wiki/vendor/basecoat/js/oxblade-basecoat.min.js"));
        assert!(html_a.contains("data-navigate-once"));
        assert_eq!(html_a.matches("/wiki/wire/livewire.csp.min.js").count(), 1);
        assert!(html_a.contains("Engineering"));
        assert!(!html_a.contains("Secret Runbook"));

        // Verify Basecoat JS assets serve under /wiki mount and reject unmounted/traversal paths.
        for bc_path in [
            "/vendor/basecoat/js/all.min.js",
            "/vendor/basecoat/js/oxblade-basecoat.min.js",
        ] {
            let bc_res = h.send(Method::GET, bc_path, &[], String::new()).await?;
            assert_eq!(bc_res.status(), StatusCode::OK, "{bc_path}");
            let unmounted_bc = h
                .router
                .clone()
                .oneshot(Request::builder().uri(bc_path).body(Body::empty())?)
                .await?;
            assert_eq!(
                unmounted_bc.status(),
                StatusCode::NOT_FOUND,
                "unmounted {bc_path}"
            );
        }

        // Verify real module GET under /wiki subpath and rejection of unmounted/traversal paths.
        let (_, mod_tail) = html_a
            .split_once("href=\"https://example.test/wiki")
            .ok_or("missing modulepreload link")?;
        let (mod_path, _) = mod_tail.split_once('"').ok_or("unterminated modulepreload")?;
        let mod_res = h.send(Method::GET, mod_path, &[], String::new()).await?;
        assert_eq!(
            mod_res.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(mod_res.headers()["x-content-type-options"], "nosniff");
        let mod_js = body_text(mod_res, StatusCode::OK).await?;
        assert!(mod_js.contains("export function run($wire, $js)"));
        assert!(mod_js.contains("oxshelf.palette.bound"));

        // Unmounted module and traversal must 404.
        let unmounted = h
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/wire/js/ox-cmd-palette.js")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(unmounted.status(), StatusCode::NOT_FOUND);
        let traversal = h
            .send(Method::GET, "/wire/js/..%2fsecret.js", &[], String::new())
            .await?;
        assert_eq!(traversal.status(), StatusCode::NOT_FOUND);

        // Verify self-hosted v2 CSS + Geist variable WOFF2 fonts serve cleanly under mount.
        let css_res = h.send(Method::GET, "/dist/v2.css", &[], String::new()).await?;
        assert!(
            css_res.headers()[header::CONTENT_TYPE]
                .to_str()?
                .starts_with("text/css")
        );
        let css_body = body_text(css_res, StatusCode::OK).await?;
        assert!(css_body.contains("Geist-Variable.woff2"));
        for font in [
            "/dist/fonts/Geist-Variable.woff2",
            "/dist/fonts/GeistMono-Variable.woff2",
        ] {
            let res = h.send(Method::GET, font, &[], String::new()).await?;
            assert_eq!(res.status(), StatusCode::OK, "{font}");
            assert_eq!(res.headers()[header::CONTENT_TYPE], "font/woff2");
        }

        // Extract BOTH sibling snapshots and update each independently.
        let snaps = wire_snapshots(&html_a)?;
        assert_eq!(snaps.len(), 2, "expected 2 sibling components on page A");
        let tree_snap = snaps
            .iter()
            .find(|(name, _)| name == "ox-nav-tree")
            .map(|(_, s)| s.clone())
            .ok_or("missing ox-nav-tree snapshot")?;
        let palette_snap = snaps
            .iter()
            .find(|(name, _)| name == "ox-cmd-palette")
            .map(|(_, s)| s.clone())
            .ok_or("missing ox-cmd-palette snapshot")?;

        // Update 1: expand shelf -> sees Platform Docs, NEVER Secret Runbook.
        let res = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{
                    "snapshot": tree_snap,
                    "updates": {},
                    "calls": [{"method": "toggle_shelf", "params": [shelf.entity.key.id]}],
                }]),
            )
            .await?;
        assert!(!res.headers().contains_key(header::SET_COOKIE));
        let payload: Value = serde_json::from_str(&body_text(res, StatusCode::OK).await?)?;
        let tree_html = payload["components"][0]["effects"]["html"]
            .as_str()
            .ok_or("tree html")?;
        assert!(tree_html.contains("Platform Docs"));
        assert!(!tree_html.contains("Secret Runbook"));
        let tree_snap_2 = payload["components"][0]["snapshot"]
            .as_str()
            .ok_or("tree snap 2")?
            .to_owned();

        // Update 2: expand Platform Docs -> sees Deployment Guide; attempting to expand Secret Runbook leaks nothing.
        let res = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{
                    "snapshot": tree_snap_2,
                    "updates": {},
                    "calls": [
                        {"method": "toggle_book", "params": [public_book.entity.key.id]},
                        {"method": "toggle_book", "params": [secret_book.entity.key.id]}
                    ],
                }]),
            )
            .await?;
        let payload: Value = serde_json::from_str(&body_text(res, StatusCode::OK).await?)?;
        let tree_html_2 = payload["components"][0]["effects"]["html"]
            .as_str()
            .ok_or("tree html 2")?;
        assert!(tree_html_2.contains("Deployment Guide"));
        assert!(!tree_html_2.contains("Secret Incident Key"));
        assert!(
            !tree_html_2.contains("wire:navigate"),
            "legacy book/chapter/page destinations must use full document loads across layout/CSP boundary"
        );

        // Locked tree expansion arrays must reject direct property updates.
        let locked_write = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{
                    "snapshot": tree_snap_2,
                    "updates": {"expanded_shelves": [1, 2, 3]},
                    "calls": [],
                }]),
            )
            .await?;
        assert!(
            !locked_write.status().is_success(),
            "direct property write to locked expanded_shelves must fail, got {}",
            locked_write.status()
        );

        // Update 3: update sibling ox-cmd-palette independently -> finds Deployment Guide, hides Secret Incident Key.
        let res = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{
                    "snapshot": palette_snap,
                    "updates": {"query": "Deployment"},
                    "calls": [],
                }]),
            )
            .await?;
        let payload: Value = serde_json::from_str(&body_text(res, StatusCode::OK).await?)?;
        let pal_html = payload["components"][0]["effects"]["html"]
            .as_str()
            .ok_or("palette html")?;
        assert!(pal_html.contains("Deployment Guide"));
        assert!(
            !pal_html.contains("wire:navigate"),
            "palette legacy destinations must not cross layout/CSP boundary with wire:navigate"
        );
        let pal_snap_2 = payload["components"][0]["snapshot"]
            .as_str()
            .ok_or("pal snap 2")?
            .to_owned();

        // Direct oversized query property writes must still enforce the 200-char cap.
        let huge_query = "a".repeat(320);
        let clamped_res = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{
                    "snapshot": pal_snap_2,
                    "updates": {"query": huge_query},
                    "calls": [],
                }]),
            )
            .await?;
        let clamped_payload: Value = serde_json::from_str(&body_text(clamped_res, StatusCode::OK).await?)?;
        let clamped_snap: Value = serde_json::from_str(
            clamped_payload["components"][0]["snapshot"]
                .as_str()
                .ok_or("clamped snap")?,
        )?;
        assert_eq!(
            clamped_snap["data"]["query"].as_str().map(str::len),
            Some(200),
            "direct query update must clamp to 200 chars"
        );
        let pal_snap_3 = clamped_payload["components"][0]["snapshot"]
            .as_str()
            .ok_or("pal snap 3")?
            .to_owned();

        let res = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{
                    "snapshot": pal_snap_3,
                    "updates": {"query": "Secret"},
                    "calls": [],
                }]),
            )
            .await?;
        let payload: Value = serde_json::from_str(&body_text(res, StatusCode::OK).await?)?;
        let pal_html_2 = payload["components"][0]["effects"]["html"]
            .as_str()
            .ok_or("palette html 2")?;
        assert!(!pal_html_2.contains("Secret Incident Key"));
        assert!(!pal_html_2.contains("Secret Runbook"));

        // Verify user dark-mode preference renders dark class on first paint.
        oxshelf_core::settings::SettingsRepo::new(&f.repo)
            .set(&format!("user:{}:dark-mode-enabled", reader.id), &json!(true))
            .await?;
        let res_b = h
            .send(
                Method::GET,
                "/_v2/shell/other",
                &[("cookie", &h.cookie), ("x-livewire-navigate", "1")],
                String::new(),
            )
            .await?;
        let nonce_b = extract_csp_nonce(&res_b)?;
        assert_ne!(nonce_a, nonce_b, "each response must mint a fresh CSP nonce");
        let html_b = body_text(res_b, StatusCode::OK).await?;
        assert!(html_b.contains(&format!("nonce=\"{nonce_b}\"")));
        assert!(
            html_b.contains("class=\"dark\""),
            "shell must read user dark-mode preference"
        );
        assert!(html_b.contains("Secondary Shell"));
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

        // Concurrent first mounts on an unseeded legacy v1 session must both
        // agree on one binding and both snapshots must succeed before revocation.
        let (r1, r2) = tokio::join!(h.get("/_v2/shell"), h.get("/settings/audit"));
        let html_shell = body_text(r1?, StatusCode::OK).await?;
        let html_audit = body_text(r2?, StatusCode::OK).await?;
        let tree_snap = wire_snapshots(&html_shell)?
            .into_iter()
            .find(|(n, _)| n == "ox-nav-tree")
            .map(|(_, s)| s)
            .ok_or("missing tree snap")?;
        let audit_snap = wire_snapshots(&html_audit)?
            .into_iter()
            .find(|(n, _)| n == "audit-log")
            .map(|(_, s)| s)
            .ok_or("missing audit snap")?;

        // Prove BOTH snapshots from the concurrent legacy mounts work.
        let both_tree = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{"snapshot": tree_snap, "updates": {}, "calls": []}]),
            )
            .await?;
        assert_eq!(both_tree.status(), StatusCode::OK);
        let both_audit = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{"snapshot": audit_snap, "updates": {}, "calls": [{"method": "apply_filters", "params": []}]}]),
            )
            .await?;
        assert_eq!(both_audit.status(), StatusCode::OK);

        // Revoke SettingsManage while keeping BookViewAll.
        role.permissions = &[Permission::BookViewAll, Permission::PageViewAll];
        auth_repo.update_role(&admin, role_id, &role).await?;

        // Tree update still succeeds for this user...
        let ok_res = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{"snapshot": tree_snap, "updates": {}, "calls": []}]),
            )
            .await?;
        assert_eq!(ok_res.status(), StatusCode::OK);

        // ...but a mixed batch combining the allowed tree + now-forbidden audit-log MUST fail 403!
        let denied = h
            .wire_post(
                &h.cookie,
                CSRF,
                json!([
                    {"snapshot": tree_snap, "updates": {}, "calls": []},
                    {"snapshot": audit_snap, "updates": {}, "calls": [{"method": "apply_filters", "params": []}]}
                ]),
            )
            .await?;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        // Logout invalidates the session; subsequent wire update with old cookie+CSRF fails 419 and never resurrects session.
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
            .wire_post(
                &h.cookie,
                CSRF,
                json!([{"snapshot": tree_snap, "updates": {}, "calls": []}]),
            )
            .await?;
        assert_eq!(after_logout.status().as_u16(), 419);
        assert!(
            store.read(SESSION)?.is_none(),
            "post-logout wire update must not resurrect session"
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
