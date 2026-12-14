//! Wave 1A v2 UI shell integration tests: server-side dark mode, strict CSP,
//! legacy theme & ALLOW_CONTENT_SCRIPTS boundaries, lazy Shelf->Book->Chapter->Page
//! tree with negative ACLs, Cmd+K monotonic sequencing, Dense Library filtering/sorting/bulk
//! actions, Page Reading View with live permission-filtered backlinks, and real Chromium verification.

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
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
        f.install_oxshelf().await?;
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
                        Permission::BookshelfCreateAll,
                        Permission::BookViewAll,
                        Permission::BookCreateAll,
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

        // Seed an extra page inside secret_book with an explicit view grant for reader_role and its own tag + shared tag.
        // Because secret_book itself is hidden from reader_role, neither tag name/value nor usage count may leak in Cmd+K!
        let hidden_book_tagged_page = repo
            .create_page(
                &admin,
                secret_book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Orphan Visible Page"),
                    html: Some("<p>Tagged inside hidden book</p>"),
                    tags: Some(vec![
                        Tag {
                            name: "secret-tag".into(),
                            value: "classified".into(),
                        },
                        Tag {
                            name: "database".into(),
                            value: String::new(),
                        },
                    ]),
                    ..Default::default()
                },
            )
            .await?;

        // Seed a restricted chapter inside the visible handbook, with a visible published page inside it.
        // Reader may view the page, but the hidden chapter's name and numeric ID must never reach the browser!
        let hidden_chapter = repo
            .create_chapter(
                &admin,
                handbook.entity.key.id,
                &ContainerInput {
                    name: "Hidden Chapter Secret",
                    ..Default::default()
                },
            )
            .await?;
        let page_under_hidden_chapter = repo
            .create_page(
                &admin,
                handbook.entity.key.id,
                Some(hidden_chapter.entity.key.id),
                &PageInput {
                    name: Some("Accessible Under Restricted Chapter"),
                    html: Some("<p>Accessible page under restricted chapter.</p>"),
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

        // Restrict secret_book so reader cannot view it or secret_page, while granting direct view on hidden_book_tagged_page.
        let perms = PermissionsUpdater::new(&repo);
        perms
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
        perms
            .update_entity_permissions(
                &admin,
                hidden_book_tagged_page.entity.key,
                &[
                    EntityPermissionRule {
                        role_id: 1,
                        view: true,
                        create: true,
                        update: true,
                        delete: true,
                    },
                    EntityPermissionRule {
                        role_id: reader_role.id,
                        view: true,
                        create: false,
                        update: false,
                        delete: false,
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
        // Restrict hidden_chapter from reader_role while granting direct view on page_under_hidden_chapter.
        perms
            .update_entity_permissions(
                &admin,
                hidden_chapter.entity.key,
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
        perms
            .update_entity_permissions(
                &admin,
                page_under_hidden_chapter.entity.key,
                &[
                    EntityPermissionRule {
                        role_id: 1,
                        view: true,
                        create: true,
                        update: true,
                        delete: true,
                    },
                    EntityPermissionRule {
                        role_id: reader_role.id,
                        view: true,
                        create: false,
                        update: false,
                        delete: false,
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
        let strict_policy = resp
            .headers()
            .get("x-oxshelf-shell-policy")
            .and_then(|v| v.to_str().ok())
            .ok_or("missing x-oxshelf-shell-policy")?
            .to_owned();
        assert!(
            strict_policy.starts_with("v2-strict-"),
            "unexpected strict policy tag: {strict_policy}"
        );
        let csp = resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .ok_or("missing CSP")?;
        assert!(csp.contains("'strict-dynamic'") && !csp.contains("unsafe-eval"));
        assert!(!books_html.contains("class=\"dark\""));
        assert!(books_html.contains(&format!("/wiki/dist/v2.css?policy={strict_policy}")));
        assert!(books_html.contains("/wiki/dist/shell.js"));
        assert!(!books_html.contains("Ask the Wiki"), "must omit Ask the Wiki");
        assert!(!books_html.contains("Git sync"), "must omit Git sync");
        assert!(books_html.contains("Platform Handbook"));
        assert!(!books_html.contains("Secret Playbook"), "negative ACL on library");
        // Tag inside hidden book (even on directly-granted page) must NEVER leak into Cmd+K!
        assert!(
            !books_html.contains("secret-tag") && !books_html.contains("classified"),
            "palette tag list leaked tag from page under hidden book"
        );
        assert!(
            books_html.contains("id=\"ox-cmdk-tag-database-\"")
                && books_html.contains(">1</span>"),
            "shared tag count must exclude page under hidden book"
        );
        assert!(
            !books_html.contains("id=\"ox-cmdk-tag-database-\"")
                || !books_html.contains("<span>database</span><span class=\"badge\" data-variant=\"outline\">2</span>"),
            "shared tag count included hidden-book page"
        );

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
        // Reader lacks RevisionViewAll: page menu must hide both Revisions link and revision count!
        assert!(
            !page_html.contains("id=\"pm-4\"") && !page_html.contains("/revisions"),
            "page menu exposed Revisions link/count without RevisionViewAll"
        );

        // Verify visible page under a hidden chapter never leaks hidden chapter ID in breadcrumbs or ox-nav-tree snapshot!
        let hidden_ch_page_path = format!(
            "/books/{}/page/{}",
            handbook.entity.slug, page_under_hidden_chapter.entity.slug
        );
        let (hc_resp, hc_html) = h.get_html(&hidden_ch_page_path).await?;
        assert_eq!(hc_resp.status(), StatusCode::OK);
        assert!(!hc_html.contains("Hidden Chapter Secret"));
        let hc_tree_snap: Value = serde_json::from_str(&snapshot_for(&hc_html, "ox-nav-tree")?)?;
        assert_eq!(
            hc_tree_snap["data"]["active_chapter_id"],
            json!(0),
            "hidden chapter ID leaked into ox-nav-tree active_chapter_id: {hc_tree_snap}"
        );
        let expanded_chapters = hc_tree_snap["data"]["expanded_chapters"]
            .to_string();
        assert!(
            !expanded_chapters.contains(&hidden_chapter.entity.key.id.to_string()),
            "hidden chapter ID leaked into ox-nav-tree expanded_chapters: {hc_tree_snap}"
        );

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

        // Searching for tag belonging only to hidden-book page must return zero tag hits!
        let pal_snap_4 = pal_res_3["components"][0]["snapshot"]
            .as_str()
            .ok_or("missing pal snap 4")?;
        let (st, pal_res_4) = h
            .wire_update(json!([{
                "snapshot": pal_snap_4,
                "updates": {},
                "calls": [{"method": "set_query_seq", "params": ["secret-tag", 7]}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let pal_html_4 = pal_res_4["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(
            !pal_html_4.contains("secret-tag") && !pal_html_4.contains("classified"),
            "palette query leaked hidden-book tag: {pal_html_4}"
        );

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

        // Switch to admin -> verify Revisions IS visible with RevisionViewAll, and bulk_move_to_shelf works!
        h.sign_in_as(&f, 1).await?;
        let (_, admin_page_html) = h.get_html(&page_path).await?;
        assert!(
            admin_page_html.contains("id=\"pm-4\"") && admin_page_html.contains("/revisions"),
            "admin with RevisionViewAll should see Revisions link in page menu"
        );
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
        Ok(())
    })
    .await
}

#[tokio::test]
async fn wave1a_policy_permissions_and_url_security() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let repo = f.repo.clone();
        let perms = PermissionsUpdater::new(&repo);

        let (base_resp, _) = h.get_html("/books").await?;
        assert_eq!(base_resp.status(), StatusCode::OK);
        let strict_policy = base_resp
            .headers()
            .get("x-oxshelf-shell-policy")
            .and_then(|v| v.to_str().ok())
            .ok_or("missing x-oxshelf-shell-policy")?
            .to_owned();
        assert!(strict_policy.starts_with("v2-strict-"));

        // 1. Verify ALLOW_CONTENT_SCRIPTS=true disables wire:navigate (forcing full document loads)
        //    and emits X-OxShelf-Shell-Policy: v2-full-<hash> + versioned v2.css?policy=...
        let relaxed = Harness::new_with_extra(
            &f,
            "https://example.test/wiki",
            &[("ALLOW_CONTENT_SCRIPTS", "true")],
        )
        .await?;
        let (rel_resp, relaxed_html) = relaxed.get_html("/books").await?;
        assert_eq!(rel_resp.status(), StatusCode::OK);
        let relaxed_policy = rel_resp
            .headers()
            .get("x-oxshelf-shell-policy")
            .and_then(|v| v.to_str().ok())
            .ok_or("missing relaxed policy header")?;
        assert!(
            relaxed_policy.starts_with("v2-full-"),
            "unexpected relaxed policy tag: {relaxed_policy}"
        );
        assert!(
            !relaxed_html.contains("wire:navigate"),
            "ALLOW_CONTENT_SCRIPTS=true must force full document navigation without wire:navigate"
        );
        assert!(relaxed_html.contains(&format!("content=\"{relaxed_policy}\"")));
        assert!(relaxed_html.contains(&format!("/wiki/dist/v2.css?policy={relaxed_policy}")));

        // 2. Tightening other CSP directives (e.g. ALLOWED_IMAGE_SOURCES) while keeping strict scripts
        //    MUST produce a distinct v2-strict policy fingerprint so open tabs reload instead of swapping!
        let tighter =
            Harness::new_with_extra(&f, "https://example.test/wiki", &[("ALLOWED_IMAGE_SOURCES", "")])
                .await?;
        let (tight_resp, tight_html) = tighter.get_html("/books").await?;
        assert_eq!(tight_resp.status(), StatusCode::OK);
        let tight_policy = tight_resp
            .headers()
            .get("x-oxshelf-shell-policy")
            .and_then(|v| v.to_str().ok())
            .ok_or("missing tight policy header")?;
        assert!(tight_policy.starts_with("v2-strict-"));
        assert_ne!(
            tight_policy, strict_policy,
            "tightening ALLOWED_IMAGE_SOURCES must change the v2-strict policy marker"
        );
        assert!(tight_html.contains(&format!("/wiki/dist/v2.css?policy={tight_policy}")));

        // 3. Session / account switch under identical CSP MUST change the shell policy marker
        //    so a stale tab cannot SPA-swap across an authentication boundary!
        let rev_reader_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Revision Reader",
                    permissions: &[
                        Permission::BookViewAll,
                        Permission::PageViewAll,
                        Permission::RevisionViewAll,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let rev_reader = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Revision Reader User",
                    email: "rev-reader@example.test",
                    password: Some("password123456"),
                    role_ids: &[rev_reader_role.id],
                },
            )
            .await?;
        h.sign_in_as(&f, rev_reader.id).await?;
        let (reader_books_resp, _) = h.get_html("/books").await?;
        assert_eq!(reader_books_resp.status(), StatusCode::OK);
        let reader_policy = reader_books_resp
            .headers()
            .get("x-oxshelf-shell-policy")
            .and_then(|v| v.to_str().ok())
            .ok_or("missing reader policy header")?;
        assert!(reader_policy.starts_with("v2-strict-"));
        assert_ne!(
            reader_policy, strict_policy,
            "account/session switch must change shell policy marker even under identical CSP"
        );

        // 4. Already-open ox-page-menu MUST return 404 after parent-book access is revoked,
        //    even when the viewer retains a direct page grant and RevisionViewAll!
        let rev_book = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Revocable Book",
                    ..Default::default()
                },
            )
            .await?;
        let rev_page = repo
            .create_page(
                &admin,
                rev_book.entity.key.id,
                None,
                &PageInput {
                    name: Some("Revocable Page"),
                    html: Some("<p>Initial content</p>"),
                    ..Default::default()
                },
            )
            .await?;
        h.sign_in_as(&f, rev_reader.id).await?;
        let rev_page_path = format!("/books/{}/page/{}", rev_book.entity.slug, rev_page.entity.slug);
        let (rp_resp, rp_html) = h.get_html(&rev_page_path).await?;
        assert_eq!(rp_resp.status(), StatusCode::OK);
        assert!(rp_html.contains("id=\"pm-4\""));
        let open_menu_snap = snapshot_for(&rp_html, "ox-page-menu")?;

        // Revoke view on rev_book while explicitly granting direct view on rev_page.
        perms
            .update_entity_permissions(
                &admin,
                rev_book.entity.key,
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
        perms
            .update_entity_permissions(
                &admin,
                rev_page.entity.key,
                &[
                    EntityPermissionRule {
                        role_id: 1,
                        view: true,
                        create: true,
                        update: true,
                        delete: true,
                    },
                    EntityPermissionRule {
                        role_id: rev_reader_role.id,
                        view: true,
                        create: false,
                        update: false,
                        delete: false,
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
        let (revoked_st, revoked_body) = h
            .wire_update(json!([{
                "snapshot": open_menu_snap,
                "updates": {},
                "calls": []
            }]))
            .await?;
        assert_eq!(
            revoked_st,
            StatusCode::NOT_FOUND,
            "open ox-page-menu leaked metadata after parent-book revocation: {revoked_body}"
        );

        // Legacy routes emit X-OxShelf-Shell-Policy: legacy.
        h.sign_in_as(&f, 1).await?;
        let (settings_resp, _) = h.get_html("/settings/features").await?;
        assert_eq!(settings_resp.status(), StatusCode::OK);
        assert_eq!(
            settings_resp
                .headers()
                .get("x-oxshelf-shell-policy")
                .and_then(|v| v.to_str().ok()),
            Some("legacy")
        );

        // 7. Verify Settings shortcut routes UsersManage-only & UserRolesManage-only managers to destinations they can open!
        let users_mgr_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Users Manager Only",
                    permissions: &[Permission::BookViewAll, Permission::UsersManage],
                    ..Default::default()
                },
            )
            .await?;
        let users_mgr = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Users Manager",
                    email: "users-mgr@example.test",
                    password: Some("password123456"),
                    role_ids: &[users_mgr_role.id],
                },
            )
            .await?;
        h.sign_in_as(&f, users_mgr.id).await?;
        let (_, um_html) = h.get_html("/books").await?;
        assert!(
            um_html.contains("href=\"/wiki/settings/users\""),
            "UsersManage-only manager must link to /wiki/settings/users"
        );
        assert!(
            !um_html.contains("href=\"/wiki/settings\""),
            "UsersManage-only manager must not link to 403 /wiki/settings"
        );
        let (um_dest, _) = h.get_html("/settings/users").await?;
        assert_eq!(um_dest.status(), StatusCode::OK);

        let roles_mgr_role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Roles Manager Only",
                    permissions: &[Permission::BookViewAll, Permission::UserRolesManage],
                    ..Default::default()
                },
            )
            .await?;
        let roles_mgr = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Roles Manager",
                    email: "roles-mgr@example.test",
                    password: Some("password123456"),
                    role_ids: &[roles_mgr_role.id],
                },
            )
            .await?;
        h.sign_in_as(&f, roles_mgr.id).await?;
        let (_, rm_html) = h.get_html("/books").await?;
        assert!(
            rm_html.contains("href=\"/wiki/settings/roles\""),
            "UserRolesManage-only manager must link to /wiki/settings/roles"
        );
        assert!(
            !rm_html.contains("href=\"/wiki/settings\""),
            "UserRolesManage-only manager must not link to 403 /wiki/settings"
        );
        let (rm_dest, _) = h.get_html("/settings/roles").await?;
        assert_eq!(rm_dest.status(), StatusCode::OK);

        // 8. Verify app-logo scheme validation rejects javascript:/data:// protocol-relative URLs and accepts local & https URLs!
        h.sign_in_as(&f, 1).await?;
        let settings = SettingsRepo::new(&repo);
        settings.set("app-logo", &json!("javascript:alert(1)")).await?;
        let (_, bad_logo_html) = h.get_html("/books").await?;
        assert!(!bad_logo_html.contains("javascript:alert(1)"));
        settings.set("app-logo", &json!("//evil.test/logo.png")).await?;
        let (_, proto_rel_html) = h.get_html("/books").await?;
        assert!(!proto_rel_html.contains("evil.test/logo.png"));
        settings
            .set("app-logo", &json!("https://cdn.example.test/brand.png"))
            .await?;
        let (_, https_logo_html) = h.get_html("/books").await?;
        assert!(https_logo_html.contains("src=\"https://cdn.example.test/brand.png\""));
        settings
            .set("app-logo", &json!("/uploads/images/system/brand.png"))
            .await?;
        let (_, local_logo_html) = h.get_html("/books").await?;
        assert!(local_logo_html.contains("src=\"/wiki/uploads/images/system/brand.png\""));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn wave1a_library_full_catalog_and_pagination() -> Result {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let repo = f.repo.clone();

        // Seed 205 books (exceeding the previous 200-book cutoff), with book #1 given an old updated_at.
        let oldest = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Archive Zero Oldest",
                    ..Default::default()
                },
            )
            .await?;
        let entities_table = f.table("entities");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {entities_table} SET updated_at='2020-01-01 00:00:00', created_at='2020-01-01 00:00:00' WHERE id=? AND type='book'"
        )))
        .bind(oldest.entity.key.id)
        .execute(&f.pool)
        .await?;

        for i in 1..=204 {
            let name = format!("Catalog Book {i:03}");
            repo.create_book(
                &admin,
                &ContainerInput {
                    name: &name,
                    ..Default::default()
                },
            )
            .await?;
        }

        // Full authorized count (205) and default BookStack page size (18/page -> 12 pages) must work!
        let (resp, books_html) = h.get_html("/books").await?;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            books_html.contains("205 books"),
            "Library summary must count all 205 authorized books"
        );
        assert!(
            books_html.contains("Page 1 of 12") && books_html.contains("id=\"lib-book-pager\""),
            "Library must preserve default 18/page pagination controls"
        );

        // Exact-title filter must find the oldest (205th by updated_at) book!
        let lib_snap = snapshot_for(&books_html, "ox-library")?;
        let (st, search_res) = h
            .wire_update(json!([{
                "snapshot": lib_snap,
                "updates": {},
                "calls": [{"method": "set_query", "params": ["Archive Zero Oldest"]}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let search_html = search_res["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(
            search_html.contains("Archive Zero Oldest") && search_html.contains("1 of 205 books"),
            "Library filter missed book past offset 200: {search_html}"
        );

        // Paginating to page 12 renders the final books (using name sort default).
        let (st, page12_res) = h
            .wire_update(json!([{
                "snapshot": lib_snap,
                "updates": {},
                "calls": [{"method": "go_to_page", "params": [12]}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let page12_html = page12_res["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(
            page12_html.contains("Page 12 of 12") && page12_html.contains("Catalog Book 204"),
            "Library page 12 missing expected books"
        );

        // On a 205-book single page (>200), Select All must select ALL 205 books and toggle back to 0!
        SettingsRepo::new(&repo)
            .set("lists-page-count-books", &json!(205))
            .await?;
        let (_, big_page_html) = h.get_html("/books").await?;
        let big_snap = snapshot_for(&big_page_html, "ox-library")?;
        let (st, sel_all_res) = h
            .wire_update(json!([{
                "snapshot": big_snap,
                "updates": {},
                "calls": [{"method": "toggle_select_all", "params": []}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let sel_all_html = sel_all_res["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(
            sel_all_html.contains("205 selected"),
            "Select all on 205-book page must select all 205 books, got: {sel_all_html}"
        );
        let sel_snap_2 = sel_all_res["components"][0]["snapshot"]
            .as_str()
            .ok_or("missing sel_snap_2")?;
        let (st, clear_all_res) = h
            .wire_update(json!([{
                "snapshot": sel_snap_2,
                "updates": {},
                "calls": [{"method": "toggle_select_all", "params": []}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let clear_all_html = clear_all_res["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(
            clear_all_html.contains("0 selected"),
            "Second Select all click on 205-book page must clear all selections"
        );

        // Switching to Books tab from /shelves must encode tab=books and sync header/title/create button!
        let (_, shelves_html) = h.get_html("/shelves").await?;
        assert!(shelves_html.contains("id=\"lib-tabs-panel-2\""));
        assert!(
            shelves_html.contains("<title>Shelves | OxShelf</title>")
                && shelves_html.contains("id=\"crumb-title\">Shelves<")
                && shelves_html.contains("href=\"/wiki/create-shelf\"")
                && shelves_html.contains("New shelf"),
            "/shelves must render Shelves title, breadcrumb, and New shelf CTA"
        );
        let shelves_snap = snapshot_for(&shelves_html, "ox-library")?;
        let (st, to_books_res) = h
            .wire_update(json!([{
                "snapshot": shelves_snap,
                "updates": {},
                "calls": [{"method": "switch_tab", "params": ["books"]}]
            }]))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let to_books_snap: Value = serde_json::from_str(
            to_books_res["components"][0]["snapshot"]
                .as_str()
                .ok_or("missing to_books snapshot")?,
        )?;
        assert_eq!(
            to_books_snap["data"]["tab"],
            json!("books"),
            "switching to Books from /shelves must encode tab=books in URL state"
        );
        let dispatches = to_books_res["components"][0]["effects"]["dispatches"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            dispatches.iter().any(|ev| {
                ev.get("name").and_then(Value::as_str) == Some("ox-library-tab")
                    && ev["params"]["breadcrumb"] == json!("Books")
                    && ev["params"]["title"] == json!("Books | OxShelf")
                    && ev["params"]["new_url"] == json!("/wiki/create-book")
                    && ev["params"]["new_label"] == json!("New book")
            }),
            "switch_tab('books') must dispatch ox-library-tab with Books header metadata: {dispatches:?}"
        );
        let to_books_html = to_books_res["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default();
        assert!(
            to_books_html.contains("data-ox-lib-crumb=\"Books\"")
                && to_books_html.contains("data-ox-lib-title=\"Books | OxShelf\"")
                && to_books_html.contains("data-ox-lib-new-url=\"/wiki/create-book\"")
                && to_books_html.contains("data-ox-lib-new-label=\"New book\""),
            "switch_tab('books') render must embed synced Books header metadata"
        );
        let (_, restored_books_html) = h.get_html("/shelves?tab=books").await?;
        assert!(
            restored_books_html.contains("id=\"lib-tabs-panel-1\"")
                && restored_books_html.contains("id=\"lib-table\""),
            "reloading /shelves?tab=books must restore Books tab"
        );
        assert!(
            restored_books_html.contains("<title>Books | OxShelf</title>")
                && restored_books_html.contains("id=\"crumb-title\">Books<")
                && restored_books_html.contains("href=\"/wiki/create-book\"")
                && restored_books_html.contains("New book")
                && !restored_books_html.contains("New shelf"),
            "reloading /shelves?tab=books must render Books title, breadcrumb, and New book CTA"
        );
        let (_, restored_shelves_html) = h.get_html("/books?tab=shelves").await?;
        assert!(
            restored_shelves_html.contains("id=\"lib-tabs-panel-2\"")
                && restored_shelves_html.contains("<title>Shelves | OxShelf</title>")
                && restored_shelves_html.contains("id=\"crumb-title\">Shelves<")
                && restored_shelves_html.contains("href=\"/wiki/create-shelf\"")
                && restored_shelves_html.contains("New shelf")
                && !restored_shelves_html.contains("New book"),
            "loading /books?tab=shelves must render Shelves title, breadcrumb, and New shelf CTA"
        );

        // Batch APIs must deduplicate repeated input IDs across 500-ID chunk boundaries.
        let shelf = repo
            .create_shelf(
                &admin,
                &ContainerInput {
                    name: "Dedup Shelf",
                    ..Default::default()
                },
            )
            .await?;
        repo.attach_shelf_book(&admin, shelf.entity.key.id, oldest.entity.key.id)
            .await?;
        oxshelf_core::collaboration::TagRepo::new(&repo)
            .replace(
                &admin,
                oldest.entity.key,
                &[Tag {
                    name: "dedup".into(),
                    value: "yes".into(),
                }],
            )
            .await?;
        let mut dup_shelves = vec![shelf.entity.key.id];
        dup_shelves.extend(1_000_000u64..1_000_510u64);
        dup_shelves.push(shelf.entity.key.id);
        let shelf_links = repo.visible_shelf_book_links(&admin, &dup_shelves).await?;
        assert_eq!(
            shelf_links.get(&shelf.entity.key.id).map(Vec::len),
            Some(1),
            "duplicate shelf IDs across 500-ID chunks must not duplicate members"
        );
        let mut dup_books = vec![oldest.entity.key.id];
        dup_books.extend(1_000_000u64..1_000_510u64);
        dup_books.push(oldest.entity.key.id);
        let book_tags = oxshelf_core::collaboration::TagRepo::new(&repo)
            .for_entities(&admin, oxshelf_core::models::EntityType::Book, &dup_books)
            .await?;
        assert_eq!(
            book_tags.get(&oldest.entity.key.id).map(Vec::len),
            Some(1),
            "duplicate book IDs across 500-ID chunks must not duplicate tags"
        );

        // Recently Updated pagination: configure page size 2 and create 3 published pages.
        SettingsRepo::new(&repo)
            .set("lists-page-count-pages", &json!(2))
            .await?;
        for i in 1..=3 {
            let name = format!("Recent Page {i}");
            repo.create_page(
                &admin,
                oldest.entity.key.id,
                None,
                &PageInput {
                    name: Some(&name),
                    html: Some("<p>Body</p>"),
                    ..Default::default()
                },
            )
            .await?;
        }
        let (r1, recent1) = h.get_html("/pages/recently-updated").await?;
        assert_eq!(r1.status(), StatusCode::OK);
        assert!(
            recent1.contains("rel=\"next\"") && recent1.contains("page=2"),
            "Recently Updated page 1 must render Next link"
        );
        let (r2, recent2) = h.get_html("/pages/recently-updated?page=2").await?;
        assert_eq!(r2.status(), StatusCode::OK);
        assert!(
            recent2.contains("rel=\"prev\"") && recent2.contains("page=1") && recent2.contains("Page 2"),
            "Recently Updated page 2 must render Previous link"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn wave1a_browser_shell_end_to_end() -> Result {
    let enabled = std::env::var("OXSHELF_WAVE1A_BROWSER").as_deref() == Ok("1")
        || std::env::var("OXSHELF_RUN_BROWSER_TESTS").as_deref() == Ok("1")
        || std::env::var("OXSHELF_STRICT_CSP_TESTS").as_deref() == Ok("1");
    if !enabled {
        return Ok(());
    }
    let chromium = std::env::var("CHROMIUM")
        .ok()
        .filter(|path| !path.trim().is_empty())
        .ok_or("CHROMIUM env var is required when Wave 1A browser tests are enabled")?;
    if std::env::var("TEST_MYSQL_URL")
        .map(|v| v.trim().is_empty())
        .unwrap_or(true)
    {
        return Err("TEST_MYSQL_URL is required when Wave 1A browser tests are enabled".into());
    }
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
                        Permission::BookshelfCreateAll,
                        Permission::BookViewAll,
                        Permission::BookCreateAll,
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
        let flip_policy = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let delay_recent_mismatch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let delay_recent_same_policy = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let delay_recent_body = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_recent_body = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let redirect_books_head = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let recent_nav_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let flip_for_routes = flip_policy.clone();
        let flip_for_layer = flip_policy.clone();
        let delay_for_routes = delay_recent_mismatch.clone();
        let delay_for_layer = delay_recent_mismatch.clone();
        let same_delay_for_routes = delay_recent_same_policy.clone();
        let same_delay_for_layer = delay_recent_same_policy.clone();
        let body_delay_for_routes = delay_recent_body.clone();
        let body_delay_for_layer = delay_recent_body.clone();
        let body_fail_for_routes = fail_recent_body.clone();
        let body_fail_for_layer = fail_recent_body.clone();
        let redirect_books_for_routes = redirect_books_head.clone();
        let redirect_books_for_layer = redirect_books_head.clone();
        let count_for_reset = recent_nav_count.clone();
        let count_for_get = recent_nav_count.clone();
        let count_for_layer = recent_nav_count.clone();
        let test_router = h
            .router
            .route(
                "/__test/flip-policy",
                axum::routing::post({
                    let flag = flip_for_routes.clone();
                    move || async move {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/__test/reset-policy",
                axum::routing::post({
                    let flag = flip_for_routes;
                    let delay = delay_for_routes.clone();
                    let same_delay = same_delay_for_routes.clone();
                    let body_delay = body_delay_for_routes.clone();
                    let body_fail = body_fail_for_routes.clone();
                    let redirect_books = redirect_books_for_routes.clone();
                    let count = count_for_reset;
                    move || async move {
                        flag.store(false, std::sync::atomic::Ordering::SeqCst);
                        delay.store(false, std::sync::atomic::Ordering::SeqCst);
                        same_delay.store(false, std::sync::atomic::Ordering::SeqCst);
                        body_delay.store(false, std::sync::atomic::Ordering::SeqCst);
                        body_fail.store(false, std::sync::atomic::Ordering::SeqCst);
                        redirect_books.store(false, std::sync::atomic::Ordering::SeqCst);
                        count.store(0, std::sync::atomic::Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/__test/delay-recent-mismatch",
                axum::routing::post({
                    let delay = delay_for_routes;
                    move || async move {
                        delay.store(true, std::sync::atomic::Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/__test/delay-recent-same-policy",
                axum::routing::post({
                    let same_delay = same_delay_for_routes;
                    move || async move {
                        same_delay.store(true, std::sync::atomic::Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/__test/delay-recent-body",
                axum::routing::post({
                    let body_delay = body_delay_for_routes;
                    move || async move {
                        body_delay.store(true, std::sync::atomic::Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/__test/fail-recent-body",
                axum::routing::post({
                    let body_fail = body_fail_for_routes;
                    move || async move {
                        body_fail.store(true, std::sync::atomic::Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/__test/redirect-books",
                axum::routing::post({
                    let redirect_books = redirect_books_for_routes;
                    move || async move {
                        redirect_books.store(true, std::sync::atomic::Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }),
            )
            .route(
                "/__test/recent-nav-count",
                axum::routing::get({
                    let count = count_for_get;
                    move || async move { count.load(std::sync::atomic::Ordering::SeqCst).to_string() }
                }),
            )
            .layer(axum::middleware::from_fn(move |req: Request<Body>, next: axum::middleware::Next| {
                let flag = flip_for_layer.clone();
                let delay = delay_for_layer.clone();
                let same_delay = same_delay_for_layer.clone();
                let body_delay = body_delay_for_layer.clone();
                let body_fail = body_fail_for_layer.clone();
                let redirect_books = redirect_books_for_layer.clone();
                let count = count_for_layer.clone();
                let is_books_path = req.uri().path() == "/wiki/books";
                let is_recent_nav = req.uri().path().ends_with("/pages/recently-updated")
                    && req.headers().contains_key("x-livewire-navigate");
                async move {
                    if is_books_path && redirect_books.load(std::sync::atomic::Ordering::SeqCst) {
                        return axum::response::IntoResponse::into_response(
                            axum::response::Redirect::to("/wiki/shelves"),
                        );
                    }
                    if is_recent_nav {
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    if is_recent_nav && delay.load(std::sync::atomic::Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        let mut res = next.run(req).await;
                        res.headers_mut().insert(
                            "x-oxshelf-shell-policy",
                            axum::http::HeaderValue::from_static("v2-full-delayed"),
                        );
                        return res;
                    }
                    if is_recent_nav && same_delay.load(std::sync::atomic::Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        return next.run(req).await;
                    }
                    if is_recent_nav && body_fail.load(std::sync::atomic::Ordering::SeqCst) {
                        let res = next.run(req).await;
                        let (mut parts, _body) = res.into_parts();
                        parts.headers.remove(axum::http::header::CONTENT_LENGTH);
                        let broken = futures_util::stream::once(async move {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            Err::<axum::body::Bytes, std::io::Error>(std::io::Error::new(
                                std::io::ErrorKind::UnexpectedEof,
                                "simulated broken stream",
                            ))
                        });
                        return axum::response::Response::from_parts(parts, Body::from_stream(broken));
                    }
                    if is_recent_nav && body_delay.load(std::sync::atomic::Ordering::SeqCst) {
                        let res = next.run(req).await;
                        let (mut parts, body) = res.into_parts();
                        parts.headers.remove(axum::http::header::CONTENT_LENGTH);
                        let bytes = axum::body::to_bytes(body, 4 * 1024 * 1024)
                            .await
                            .unwrap_or_default();
                        let delayed = futures_util::stream::once(async move {
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            Ok::<_, std::io::Error>(bytes)
                        });
                        return axum::response::Response::from_parts(parts, Body::from_stream(delayed));
                    }
                    let mut res = next.run(req).await;
                    if flag.load(std::sync::atomic::Ordering::SeqCst)
                        && res.headers().contains_key("x-oxshelf-shell-policy")
                    {
                        res.headers_mut().insert(
                            "x-oxshelf-shell-policy",
                            axum::http::HeaderValue::from_static("v2-full-flipped"),
                        );
                    }
                    res
                }
            }));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, test_router).await;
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
