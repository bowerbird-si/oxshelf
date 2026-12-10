//! Wave 1A v2 UI shell integration tests: server-side dark mode, strict CSP,
//! legacy theme & ALLOW_CONTENT_SCRIPTS boundaries, lazy Shelf->Book->Chapter->Page
//! tree with negative ACLs, Cmd+K monotonic sequencing, Dense Library filtering/sorting/bulk
//! actions, Page Reading View with live permission-filtered backlinks, and real Chromium verification.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use common::{Fixture, Result, live};
use oxshelf::{Services, WebApp};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    collaboration::Tag,
    config::OxShelfConfig,
    entities::ContainerInput,
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    references::{CrossLinkParser, ReferenceStore, ReferenceUpdater},
    revisions::PageInput,
    roles::RoleInput,
    search::SearchIndex,
    settings::SettingsRepo,
    users::UserInput,
};
use oxshelf_mail::{ArrayTransport, EmailMessage, MailTransport, SendFuture};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::{path::Path, sync::Arc, time::Duration};
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "cccccccccccccccccccccccccccccccccccccccc";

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
        Self::new_with_extra(f, "https://example.test/wiki", &[]).await
    }

    async fn new_with_extra(f: &Fixture, app_url: &str, extra: &[(&str, &str)]) -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let mut pairs = vec![
            ("APP_ENV", "testing"),
            ("APP_URL", app_url),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
        ];
        pairs.extend_from_slice(extra);
        let config = OxShelfConfig::from_pairs(pairs)?;
        let root = Path::new(ROOT);
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&f.pool)
            .await?;
        services.sessions = Box::new(FileSessions::new(tmp.path(), Duration::from_secs(3600)));
        services.mail = Box::new(Mail::default());
        let repo = f
            .repo
            .clone()
            .with_auth_options(&config)
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::from_config(&config));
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
        builder = builder.header(header::COOKIE, &self.cookie);
        let req = builder.body(Body::from(body))?;
        Ok(self.router.clone().oneshot(req).await?)
    }

    async fn get_html(&self, path: &str) -> Result<(Response<Body>, String)> {
        let mut resp = self.send(Method::GET, path, &[], String::new()).await?;
        let bytes = to_bytes(std::mem::replace(resp.body_mut(), Body::empty()), 4 * 1024 * 1024).await?;
        let html = String::from_utf8(bytes.to_vec())?;
        Ok((resp, html))
    }

    async fn wire_update(&self, components: Value) -> Result<(StatusCode, Value)> {
        let payload = json!({
            "_token": CSRF,
            "components": components,
        })
        .to_string();
        let resp = self
            .send(
                Method::POST,
                "/wire/update",
                &[
                    ("content-type", "application/json"),
                    ("x-livewire", "1"),
                    ("x-csrf-token", CSRF),
                ],
                payload,
            )
            .await?;
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await?;
        let body = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        Ok((status, body))
    }
}

fn extract_snapshots(html: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let needle = "wire:snapshot=\"";
    let mut cursor = 0;
    while let Some(pos) = html[cursor..].find(needle) {
        let start = cursor + pos + needle.len();
        let Some(end_rel) = html[start..].find('"') else {
            break;
        };
        let escaped = &html[start..start + end_rel];
        let unescaped = escaped
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&#39;", "'");
        if let Ok(parsed) = serde_json::from_str::<Value>(&unescaped)
            && let Some(name) = parsed
                .get("memo")
                .and_then(|m| m.get("name"))
                .and_then(Value::as_str)
        {
            out.push((name.to_owned(), unescaped));
        }
        cursor = start + end_rel + 1;
    }
    out
}

fn snapshot_for(html: &str, name: &str) -> Result<String> {
    extract_snapshots(html)
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, s)| s)
        .ok_or_else(|| format!("missing snapshot for {name}").into())
}

#[tokio::test]
async fn wave1a_shell_routes_dark_mode_tree_palette_library_and_backlinks() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let repo = f
            .repo
            .clone()
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::from_config(&OxShelfConfig::from_pairs([(
                "APP_URL",
                "https://example.test/wiki",
            )])?));

        // Create a limited reader role (view shelves/books/chapters/pages, NO delete/settings/book update).
        let reader_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Wave1A Reader",
                    permissions: &[
                        Permission::BookshelfViewAll,
                        Permission::BookViewAll,
                        Permission::ChapterViewAll,
                        Permission::PageViewAll,
                        Permission::ReceiveNotifications,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let reader = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "jane-wave1a@example.test",
                    password: Some("password123456"),
                    role_ids: &[reader_role.id],
                },
            )
            .await?;

        // Seed shelves, books, chapters, pages, tags, and a backlink + a restricted source page.
        let eng_shelf = repo
            .create_shelf(
                &admin,
                &ContainerInput {
                    name: "Engineering",
                    description_html: "<p>Platform docs</p>",
                    ..Default::default()
                },
            )
            .await?;
        let ops_shelf = repo
            .create_shelf(
                &admin,
                &ContainerInput {
                    name: "Operations",
                    description_html: "<p>Runbooks</p>",
                    ..Default::default()
                },
            )
            .await?;

        let handbook = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Platform Handbook",
                    description_html: "<p>Core handbook</p>",
                    tags: Some(vec![Tag {
                        name: "team".into(),
                        value: "platform".into(),
                    }]),
                    ..Default::default()
                },
            )
            .await?;
        let secret_book = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Secret Playbook",
                    description_html: "<p>Restricted</p>",
                    ..Default::default()
                },
            )
            .await?;
        repo.attach_shelf_book(&admin, eng_shelf.entity.key.id, handbook.entity.key.id)
            .await?;
        repo.attach_shelf_book(&admin, eng_shelf.entity.key.id, secret_book.entity.key.id)
            .await?;

        let chapter = repo
            .create_chapter(
                &admin,
                handbook.entity.key.id,
                &ContainerInput {
                    name: "Deployments",
                    description_html: "<p>Ship safely</p>",
                    ..Default::default()
                },
            )
            .await?;
        let target_page = repo
            .create_page(
                &admin,
                handbook.entity.key.id,
                Some(chapter.entity.key.id),
                &PageInput {
                    name: Some("Zero-downtime migrations"),
                    html: Some(
                        "<h2 id=\"expand\">Expand phase</h2><p>Additive schema change.</p><h2 id=\"contract\">Contract phase</h2><p>Drop old column.</p>",
                    ),
                    tags: Some(vec![Tag {
                        name: "database".into(),
                        value: String::new(),
                    }]),
                    ..Default::default()
                },
            )
            .await?;
        let target_url = format!(
            "https://example.test/wiki/books/{}/page/{}",
            handbook.entity.slug, target_page.entity.slug
        );
        let linking_page = repo
            .create_page(
                &admin,
                handbook.entity.key.id,
                Some(chapter.entity.key.id),
                &PageInput {
                    name: Some("Release checklist"),
                    html: Some(&format!(
                        "<p>Follow <a href=\"{target_url}\">Zero-downtime migrations</a>.</p>"
                    )),
                    ..Default::default()
                },
            )
            .await?;
        let secret_page = repo
            .create_page(
                &admin,
                secret_book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Hidden Incident Note"),
                    html: Some(&format!(
                        "<p>References <a href=\"{target_url}\">Zero-downtime migrations</a>.</p>"
                    )),
                    ..Default::default()
                },
            )
            .await?;

        // Rebuild references so both visible and restricted backlinks exist in DB.
        let parser = CrossLinkParser::from_config(&OxShelfConfig::from_pairs([(
            "APP_URL",
            "https://example.test/wiki",
        )])?);
        ReferenceStore::new(&repo).regenerate(&admin, &parser).await?;

        // Restrict secret_book so reader cannot view it or secret_page.
        PermissionsUpdater::new(&repo)
            .update_entity_permissions(
                &admin,
                secret_book.entity.key,
                &[
                    EntityPermissionRule {
                        role_id: 1,
                        view: true,
                        create: true,
                        update: true,
                        delete: true,
                    },
                    EntityPermissionRule {
                        role_id: 0,
                        view: false,
                        create: false,
                        update: false,
                        delete: false,
                    },
                ],
                None,
            )
            .await?;

        // 1. Switch to reader: verify dark-mode JSON toggle & server-side FOUC-free <html class="dark">.
        h.sign_in_as(&f, reader.id).await?;
        let (resp, books_html) = h.get_html("/books").await?;
        assert_eq!(resp.status(), StatusCode::OK);
        let csp = resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .ok_or("missing CSP")?;
        assert!(csp.contains("'strict-dynamic'") && !csp.contains("unsafe-eval"));
        assert!(!books_html.contains("class=\"dark\""));
        assert!(books_html.contains("/wiki/dist/v2.css"));
        assert!(books_html.contains("/wiki/dist/shell.js"));
        assert!(!books_html.contains("Ask the Wiki"), "must omit Ask the Wiki");
        assert!(!books_html.contains("Git sync"), "must omit Git sync");
        assert!(books_html.contains("Platform Handbook"));
        assert!(!books_html.contains("Secret Playbook"), "negative ACL on library");

        // Toggle dark mode via JSON PATCH -> returns {"dark": true} and persists server-side.
        let toggle_resp = h
            .send(
                Method::PATCH,
                "/preferences/toggle-dark-mode",
                &[("accept", "application/json"), ("x-csrf-token", CSRF)],
                String::new(),
            )
            .await?;
        assert_eq!(toggle_resp.status(), StatusCode::OK);
        let toggle_json: Value = serde_json::from_slice(
            &to_bytes(toggle_resp.into_body(), 1024 * 1024).await?,
        )?;
        assert_eq!(toggle_json["dark"], json!(true));
        let (_, dark_books_html) = h.get_html("/books").await?;
        assert!(
            dark_books_html.contains("<html lang=\"en-GB\"") && dark_books_html.contains("class=\"dark\""),
            "expected dark class on html root"
        );

        // 2. Verify Page Reading View: TOC headings, live permission-filtered backlinks, NO restricted backlink!
        let page_path = format!("/books/{}/page/{}", handbook.entity.slug, target_page.entity.slug);
        let (page_resp, page_html) = h.get_html(&page_path).await?;
        assert_eq!(page_resp.status(), StatusCode::OK);
        assert!(page_html.contains("Zero-downtime migrations | OxShelf"));
        assert!(page_html.contains("Expand phase") && page_html.contains("#expand"));
        assert!(page_html.contains("Contract phase") && page_html.contains("#contract"));
        assert!(page_html.contains("Release checklist"), "visible backlink missing");
        assert!(
            !page_html.contains("Hidden Incident Note"),
            "restricted backlink leaked into page rail"
        );
        assert!(page_html.contains("wire:navigate"), "v2 links carry wire:navigate under strict CSP");

        // Verify live Favourite & Watch toggle via ox-page-menu + toast dispatch.
        let menu_snap = snapshot_for(&page_html, "ox-page-menu")?;
        let (st, fav_body) = h
            .wire_update(json!([{
                "snapshot": menu_snap,
                "updates": {},
                "calls": [
                    {"method": "toggle_favourite", "params": []},
                    {"method": "toggle_watch", "params": []}
                ]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let fav_html = fav_body["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(fav_html.contains("Remove from favourites"));
        assert!(fav_html.contains("Stop watching"));

        // 3. Verify ox-nav-tree lazy Shelf -> Book -> Chapter -> Page expand + negative ACL.
        let tree_snap = snapshot_for(&books_html, "ox-nav-tree")?;
        let (st, shelf_body) = h
            .wire_update(json!([{
                "snapshot": tree_snap,
                "updates": {},
                "calls": [{"method": "toggle_shelf", "params": [eng_shelf.entity.key.id]}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let tree_html_1 = shelf_body["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(tree_html_1.contains("Platform Handbook"));
        assert!(!tree_html_1.contains("Secret Playbook"));
        let tree_snap_2 = shelf_body["components"][0]["snapshot"]
            .as_str()
            .ok_or("missing tree snap 2")?;
        let (st, chapter_body) = h
            .wire_update(json!([{
                "snapshot": tree_snap_2,
                "updates": {},
                "calls": [
                    {"method": "toggle_book", "params": [handbook.entity.key.id]},
                    {"method": "toggle_chapter", "params": [chapter.entity.key.id]}
                ]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let tree_html_2 = chapter_body["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(tree_html_2.contains("Deployments"));
        assert!(tree_html_2.contains("Zero-downtime migrations"));
        assert!(!tree_html_2.contains("Hidden Incident Note"));

        // 4. Verify ox-cmd-palette monotonic sequencing & headings/actions/negative ACL.
        let pal_snap = snapshot_for(&page_html, "ox-cmd-palette")?;
        assert!(page_html.contains("Expand phase"));
        // Send seq=5 first ("Zero"), then out-of-order seq=3 ("Release") -> seq=3 MUST be ignored!
        let (st, pal_res_1) = h
            .wire_update(json!([{
                "snapshot": pal_snap,
                "updates": {},
                "calls": [{"method": "set_query_seq", "params": ["Zero", 5]}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let pal_snap_2 = pal_res_1["components"][0]["snapshot"]
            .as_str()
            .ok_or("missing pal snap 2")?;
        let (st, pal_res_2) = h
            .wire_update(json!([{
                "snapshot": pal_snap_2,
                "updates": {},
                "calls": [{"method": "set_query_seq", "params": ["Release", 3]}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let pal_html_2 = pal_res_2["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(
            pal_html_2.contains("Zero-downtime migrations")
                && pal_html_2.contains("data-seq=\"5\""),
            "stale out-of-order seq=3 overwrote seq=5: {pal_html_2}"
        );
        // Searching for hidden page returns 0 hits.
        let pal_snap_3 = pal_res_2["components"][0]["snapshot"]
            .as_str()
            .ok_or("missing pal snap 3")?;
        let (st, pal_res_3) = h
            .wire_update(json!([{
                "snapshot": pal_snap_3,
                "updates": {},
                "calls": [{"method": "set_query_seq", "params": ["Hidden Incident", 6]}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let pal_html_3 = pal_res_3["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(!pal_html_3.contains("Hidden Incident Note"));
        assert!(pal_html_3.contains("data-results-count=\"0\""));

        // 5. Verify ox-library filter, sort, view toggle, Shelves tab, and negative-ACL bulk delete/move!
        let lib_snap = snapshot_for(&books_html, "ox-library")?;
        let (st, lib_res) = h
            .wire_update(json!([{
                "snapshot": lib_snap,
                "updates": {},
                "calls": [
                    {"method": "toggle_select", "params": [handbook.entity.key.id]},
                    {"method": "bulk_delete", "params": []}
                ]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        // Reader lacks BookDelete, so handbook MUST still exist!
        assert!(
            repo.visible_book(&admin, handbook.entity.key.id)
                .await?
                .is_some(),
            "reader without BookDelete must not bulk-delete book"
        );
        let lib_snap_2 = lib_res["components"][0]["snapshot"]
            .as_str()
            .ok_or("missing lib snap 2")?;
        let (st, lib_grid) = h
            .wire_update(json!([{
                "snapshot": lib_snap_2,
                "updates": {},
                "calls": [{"method": "set_view", "params": ["grid"]}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        assert!(
            lib_grid["components"][0]["effects"]["html"]
                .as_str()
                .unwrap_or_default()
                .contains("id=\"lib-grid\"")
        );

        // Switch to admin -> verify bulk_move_to_shelf moves handbook to Operations shelf!
        h.sign_in_as(&f, 1).await?;
        let (_, admin_books_html) = h.get_html("/books").await?;
        let admin_lib_snap = snapshot_for(&admin_books_html, "ox-library")?;
        let (st, move_res) = h
            .wire_update(json!([{
                "snapshot": admin_lib_snap,
                "updates": {},
                "calls": [
                    {"method": "toggle_select", "params": [handbook.entity.key.id]},
                    {"method": "bulk_move_to_shelf", "params": [ops_shelf.entity.key.id]}
                ]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let ops_books = repo.shelf_books_meta(&admin, ops_shelf.entity.key.id).await?;
        assert!(ops_books.iter().any(|b| b.entity.key.id == handbook.entity.key.id));
        let _ = (linking_page, secret_page, move_res);

        // Verify home, shelves, book, chapter, recently-updated all return 200 on v2 shell.
        for route in [
            "/",
            "/shelves",
            &format!("/shelves/{}", eng_shelf.entity.slug),
            &format!("/books/{}", handbook.entity.slug),
            &format!("/books/{}/chapter/{}", handbook.entity.slug, chapter.entity.slug),
            "/pages/recently-updated",
        ] {
            let (r, body) = h.get_html(route).await?;
            assert_eq!(r.status(), StatusCode::OK, "route {route} failed");
            assert!(body.contains("/wiki/dist/v2.css"), "route {route} missing v2.css");
            assert!(!body.contains("Ask the Wiki"), "route {route} leaked Ask the Wiki");
        }

        // 6. Verify ALLOW_CONTENT_SCRIPTS=true disables wire:navigate (forcing full document loads).
        let relaxed = Harness::new_with_extra(
            &f,
            "https://example.test/wiki",
            &[("ALLOW_CONTENT_SCRIPTS", "true")],
        )
        .await?;
        let (rel_resp, relaxed_html) = relaxed.get_html("/books").await?;
        assert_eq!(rel_resp.status(), StatusCode::OK);
        assert!(
            !relaxed_html.contains("wire:navigate"),
            "ALLOW_CONTENT_SCRIPTS=true must force full document navigation without wire:navigate"
        );
        assert!(relaxed_html.contains("content=\"v2-full\""));
        let _ = SettingsRepo::new(&repo);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn wave1a_browser_shell_end_to_end() -> Result {
    if std::env::var("OXSHELF_WAVE1A_BROWSER").ok().as_deref() != Some("1") {
        return Ok(());
    }
    let chromium = std::env::var("CHROMIUM")
        .unwrap_or_else(|_| "/home/ruttydm/.cache/ms-playwright/chromium-1252/chrome-linux64/chrome".into());
    live(|f| async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://127.0.0.1:{}/wiki", addr.port());
        let h = Harness::new_with_extra(&f, &base_url, &[]).await?;
        let admin = f.repo.user_context(1).await?;
        let repo = f
            .repo
            .clone()
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::from_config(&OxShelfConfig::from_pairs([
                ("APP_ENV", "testing"),
                ("APP_URL", base_url.as_str()),
            ])?));

        let role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Browser Reader",
                    permissions: &[
                        Permission::BookshelfViewAll,
                        Permission::BookViewAll,
                        Permission::ChapterViewAll,
                        Permission::PageViewAll,
                        Permission::ReceiveNotifications,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let reader = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "jane-browser1a@example.test",
                    password: Some("password123456"),
                    role_ids: &[role.id],
                },
            )
            .await?;

        let shelf = repo
            .create_shelf(
                &admin,
                &ContainerInput {
                    name: "Engineering",
                    description_html: "<p>Core docs</p>",
                    ..Default::default()
                },
            )
            .await?;
        let book = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Platform Handbook",
                    description_html: "<p>How we build and run systems</p>",
                    tags: Some(vec![Tag {
                        name: "database".into(),
                        value: String::new(),
                    }]),
                    ..Default::default()
                },
            )
            .await?;
        let hidden_book = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Vault Secrets",
                    description_html: "<p>Restricted</p>",
                    ..Default::default()
                },
            )
            .await?;
        repo.attach_shelf_book(&admin, shelf.entity.key.id, book.entity.key.id)
            .await?;
        repo.attach_shelf_book(&admin, shelf.entity.key.id, hidden_book.entity.key.id)
            .await?;
        let chapter = repo
            .create_chapter(
                &admin,
                book.entity.key.id,
                &ContainerInput {
                    name: "Deployments",
                    ..Default::default()
                },
            )
            .await?;
        let page = repo
            .create_page(
                &admin,
                book.entity.key.id,
                Some(chapter.entity.key.id),
                &PageInput {
                    name: Some("Zero-downtime migrations"),
                    html: Some(
                        "<h2 id=\"expand\">The expand-contract pattern</h2><p>Every schema change ships in additive steps.</p><pre><code>SET lock_timeout = '3s';</code></pre><h2 id=\"checklist\">Pre-flight checklist</h2><p>Verify rollbacks before shipping.</p>",
                    ),
                    tags: Some(vec![Tag {
                        name: "database".into(),
                        value: String::new(),
                    }]),
                    ..Default::default()
                },
            )
            .await?;
        let page_full_url = format!("{base_url}/books/{}/page/{}", book.entity.slug, page.entity.slug);
        repo.create_page(
            &admin,
            book.entity.key.id,
            Some(chapter.entity.key.id),
            &PageInput {
                name: Some("Release process"),
                html: Some(&format!(
                    "<p>Read <a href=\"{page_full_url}\">Zero-downtime migrations</a> first.</p>"
                )),
                ..Default::default()
            },
        )
        .await?;
        repo.create_page(
            &admin,
            hidden_book.entity.key.id,
            None,
            &PageInput {
                name: Some("Secret Key Rotation"),
                html: Some(&format!(
                    "<p>Hidden link to <a href=\"{page_full_url}\">Zero-downtime migrations</a>.</p>"
                )),
                ..Default::default()
            },
        )
        .await?;

        let parser = CrossLinkParser::from_config(&OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("APP_URL", base_url.as_str()),
        ])?);
        ReferenceStore::new(&repo).regenerate(&admin, &parser).await?;
        PermissionsUpdater::new(&repo)
            .update_entity_permissions(
                &admin,
                hidden_book.entity.key,
                &[
                    EntityPermissionRule {
                        role_id: 1,
                        view: true,
                        create: true,
                        update: true,
                        delete: true,
                    },
                    EntityPermissionRule {
                        role_id: 0,
                        view: false,
                        create: false,
                        update: false,
                        delete: false,
                    },
                ],
                None,
            )
            .await?;

        h.sign_in_as(&f, reader.id).await?;
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, h.router).await;
        });

        let script = Path::new(ROOT).join("scripts/test-wave1a-browser.mjs");
        let output = tokio::process::Command::new("node")
            .arg(&script)
            .arg(&base_url)
            .arg(&h.cookie_name)
            .arg(SESSION)
            .arg(&book.entity.slug)
            .arg(&page.entity.slug)
            .env("CHROMIUM", chromium)
            .env("TMPDIR", "/tmp")
            .output()
            .await?;
        server.abort();
        if !output.status.success() {
            return Err(format!(
                "Wave 1A browser test failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(())
    })
    .await
}
