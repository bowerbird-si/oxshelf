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

    async fn ui_json(&self, method: Method, path: &str, body: Option<Value>) -> Result<(StatusCode, Value)> {
        let mut hdrs = vec![("accept", "application/json")];
        let payload = if let Some(val) = body {
            hdrs.push(("content-type", "application/json"));
            hdrs.push(("x-csrf-token", CSRF));
            val.to_string()
        } else {
            if method != Method::GET && method != Method::HEAD {
                hdrs.push(("x-csrf-token", CSRF));
            }
            String::new()
        };
        let resp = self.send(method, path, &hdrs, payload).await?;
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await?;
        let body = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        Ok((status, body))
    }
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
            strict_policy.starts_with("inertia-strict-"),
            "unexpected strict policy tag: {strict_policy}"
        );
        let csp = resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .ok_or("missing CSP")?;
        assert!(csp.contains("'strict-dynamic'") && !csp.contains("unsafe-eval"));
        assert!(!books_html.contains("class=\"dark\""));
        assert!(books_html.contains("/wiki/dist/app/assets/"));
        assert!(!books_html.contains("Ask the Wiki"), "must omit Ask the Wiki");
        assert!(!books_html.contains("Git sync"), "must omit Git sync");
        assert!(books_html.contains("Platform Handbook"));
        assert!(!books_html.contains("Secret Playbook"), "negative ACL on library");

        // Tag inside hidden book (even on directly-granted page) must NEVER leak into Cmd+K!
        let (pal_st, pal_default) = h.ui_json(Method::GET, "/ajax/ui/search?q=", None).await?;
        assert_eq!(pal_st, StatusCode::OK);
        let pal_default_str = pal_default.to_string();
        assert!(
            !pal_default_str.contains("secret-tag") && !pal_default_str.contains("classified"),
            "palette tag list leaked tag from page under hidden book"
        );
        let db_tag = pal_default["tags"]
            .as_array()
            .and_then(|tags| tags.iter().find(|t| t["name"] == "database"))
            .ok_or("missing database tag in palette")?;
        assert_eq!(
            db_tag["count"],
            json!(1),
            "shared tag count must exclude page under hidden book: {db_tag}"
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
        let page_props =
            crate::inertia_test::parse_props(&page_html).ok_or("expected Inertia PageShow props")?;
        assert!(page_html.contains("Zero-downtime migrations — OxShelf"));
        assert!(page_html.contains("Expand phase") && page_html.contains("expand"));
        assert!(page_html.contains("Contract phase") && page_html.contains("contract"));
        assert!(page_html.contains("Release checklist"), "visible backlink missing");
        assert!(
            !page_html.contains("Hidden Incident Note"),
            "restricted backlink leaked into page rail"
        );
        // Reader lacks RevisionViewAll: page_menu must hide Revisions link/count!
        assert!(
            page_props["screen"]["page_menu"]["can_revisions"] == json!(false)
                && page_props["screen"]["page_menu"]["revisions_url"] == json!("")
                && !page_html.contains("/revisions"),
            "page menu exposed Revisions link/count without RevisionViewAll"
        );

        // Verify visible page under a hidden chapter never leaks hidden chapter ID in breadcrumbs or shell props!
        let hidden_ch_page_path = format!(
            "/books/{}/page/{}",
            handbook.entity.slug, page_under_hidden_chapter.entity.slug
        );
        let (hc_resp, hc_html) = h.get_html(&hidden_ch_page_path).await?;
        assert_eq!(hc_resp.status(), StatusCode::OK);
        assert!(!hc_html.contains("Hidden Chapter Secret"));
        let hc_props = crate::inertia_test::parse_props(&hc_html).ok_or("missing hc props")?;
        assert!(
            hc_props["shell"]["activeChapterId"].is_null(),
            "hidden chapter ID leaked into shell.activeChapterId: {}",
            hc_props["shell"]
        );

        // Verify live Favourite & Watch toggle via /ajax/ui!
        let (st, fav_body) = h
            .ui_json(
                Method::POST,
                "/ajax/ui/favourites/toggle",
                Some(json!({"type": "page", "id": target_page.entity.key.id})),
            )
            .await?;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(fav_body["active"], json!(true));
        let (st, watch_body) = h
            .ui_json(
                Method::POST,
                "/ajax/ui/watches/update",
                Some(json!({"type": "page", "id": target_page.entity.key.id, "level": "updates"})),
            )
            .await?;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(watch_body["is_watching"], json!(true));

        // 3. Verify lazy nav tree (/ajax/ui/nav/book/{id}) + negative ACL.
        let books_props = crate::inertia_test::parse_props(&books_html).ok_or("missing books props")?;
        let nav_shelves = books_props["nav"]["shelves"].to_string();
        assert!(nav_shelves.contains(&eng_shelf.entity.key.id.to_string()));
        assert!(!nav_shelves.contains(&secret_book.entity.key.id.to_string()));
        let (st, book_tree) = h
            .ui_json(
                Method::GET,
                &format!("/ajax/ui/nav/book/{}", handbook.entity.key.id),
                None,
            )
            .await?;
        assert_eq!(st, StatusCode::OK);
        let tree_str = book_tree.to_string();
        assert!(tree_str.contains("Deployments"));
        assert!(tree_str.contains("Zero-downtime migrations"));
        assert!(!tree_str.contains("Hidden Incident Note"));
        let (st_secret, _) = h
            .ui_json(
                Method::GET,
                &format!("/ajax/ui/nav/book/{}", secret_book.entity.key.id),
                None,
            )
            .await?;
        assert_eq!(st_secret, StatusCode::NOT_FOUND);

        // 4. Verify Cmd+K search palette (/ajax/ui/search) & negative ACL.
        let (st, pal_zero) = h.ui_json(Method::GET, "/ajax/ui/search?q=Zero", None).await?;
        assert_eq!(st, StatusCode::OK);
        assert!(pal_zero.to_string().contains("Zero-downtime migrations"));
        let (st, pal_hidden) = h
            .ui_json(Method::GET, "/ajax/ui/search?q=Hidden+Incident", None)
            .await?;
        assert_eq!(st, StatusCode::OK);
        assert!(!pal_hidden.to_string().contains("Hidden Incident Note"));
        assert_eq!(pal_hidden["results"].as_array().map(Vec::len), Some(0));
        let (st, pal_secret_tag) = h
            .ui_json(Method::GET, "/ajax/ui/search?q=secret-tag", None)
            .await?;
        assert_eq!(st, StatusCode::OK);
        assert!(
            pal_secret_tag["results"] == json!([])
                && pal_secret_tag["tags"] == json!([])
                && !pal_secret_tag.to_string().contains("classified"),
            "palette query leaked hidden-book tag: {pal_secret_tag}"
        );

        // 5. Verify Library negative-ACL bulk delete/move via /ajax/ui/library/*!
        let (st, _) = h
            .ui_json(
                Method::POST,
                "/ajax/ui/library/bulk-delete",
                Some(json!({"book_ids": [handbook.entity.key.id]})),
            )
            .await?;
        assert_eq!(st, StatusCode::OK);
        // Reader lacks BookDelete, so handbook MUST still exist!
        assert!(
            repo.visible_book(&admin, handbook.entity.key.id)
                .await?
                .is_some(),
            "reader without BookDelete must not bulk-delete book"
        );

        // Switch to admin -> verify Revisions IS visible with RevisionViewAll, and bulk-move works!
        h.sign_in_as(&f, 1).await?;
        let (_, admin_page_html) = h.get_html(&page_path).await?;
        let admin_page_props =
            crate::inertia_test::parse_props(&admin_page_html).ok_or("missing admin page props")?;
        assert!(
            admin_page_props["screen"]["page_menu"]["revisions_url"]
                .as_str()
                .is_some_and(|u| u.ends_with("/revisions")),
            "admin with RevisionViewAll should see revisions_url in screen.page_menu"
        );
        let (st, move_res) = h
            .ui_json(
                Method::POST,
                "/ajax/ui/library/bulk-move",
                Some(json!({"shelf_id": ops_shelf.entity.key.id, "book_ids": [handbook.entity.key.id]})),
            )
            .await?;
        assert_eq!(st, StatusCode::OK);
        let ops_books = repo.shelf_books_meta(&admin, ops_shelf.entity.key.id).await?;
        assert!(ops_books.iter().any(|b| b.entity.key.id == handbook.entity.key.id));
        let _ = (linking_page, secret_page, move_res);

        // Verify home, shelves, book, chapter, recently-updated all return 200 on Inertia shell.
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
            assert!(body.contains("/wiki/dist/app/assets/"), "route {route} missing Vite bundle");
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

        let (base_resp, base_html) = h.get_html("/books").await?;
        assert_eq!(base_resp.status(), StatusCode::OK);
        let strict_policy = base_resp
            .headers()
            .get("x-oxshelf-shell-policy")
            .and_then(|v| v.to_str().ok())
            .ok_or("missing x-oxshelf-shell-policy")?
            .to_owned();
        assert!(strict_policy.starts_with("inertia-strict-"));
        let base_page = crate::inertia_test::parse_page(&base_html).ok_or("missing base Inertia page")?;
        let strict_version = base_page["version"].as_str().ok_or("missing version")?.to_owned();

        // 1. ALLOW_CONTENT_SCRIPTS=true emits inertia-full-<hash> and changes the Inertia version so
        //    an existing strict tab receives 409 X-Inertia-Location forcing a full document reload!
        let relaxed = Harness::new_with_extra(
            &f,
            "https://example.test/wiki",
            &[("ALLOW_CONTENT_SCRIPTS", "true")],
        )
        .await?;
        let (rel_resp, _) = relaxed.get_html("/books").await?;
        assert_eq!(rel_resp.status(), StatusCode::OK);
        let relaxed_policy = rel_resp
            .headers()
            .get("x-oxshelf-shell-policy")
            .and_then(|v| v.to_str().ok())
            .ok_or("missing relaxed policy header")?;
        assert!(
            relaxed_policy.starts_with("inertia-full-"),
            "unexpected relaxed policy tag: {relaxed_policy}"
        );
        let stale_spa = relaxed
            .send(
                Method::GET,
                "/books",
                &[
                    ("x-inertia", "true"),
                    ("x-inertia-version", strict_version.as_str()),
                ],
                String::new(),
            )
            .await?;
        assert_eq!(stale_spa.status(), StatusCode::CONFLICT);
        assert_eq!(stale_spa.headers()["x-inertia-location"], "/wiki/books");

        // 2. Tightening other CSP directives (e.g. ALLOWED_IMAGE_SOURCES) while keeping strict scripts
        //    MUST produce a distinct inertia-strict policy fingerprint so open tabs hard-reload!
        let tighter =
            Harness::new_with_extra(&f, "https://example.test/wiki", &[("ALLOWED_IMAGE_SOURCES", "")])
                .await?;
        let (tight_resp, _) = tighter.get_html("/books").await?;
        assert_eq!(tight_resp.status(), StatusCode::OK);
        let tight_policy = tight_resp
            .headers()
            .get("x-oxshelf-shell-policy")
            .and_then(|v| v.to_str().ok())
            .ok_or("missing tight policy header")?;
        assert!(tight_policy.starts_with("inertia-strict-"));
        assert_ne!(
            tight_policy, strict_policy,
            "tightening ALLOWED_IMAGE_SOURCES must change the inertia-strict policy marker"
        );

        // 3. Session / account switch under identical CSP MUST change the shell policy marker & Inertia version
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
        assert!(reader_policy.starts_with("inertia-strict-"));
        assert_ne!(
            reader_policy, strict_policy,
            "account/session switch must change shell policy marker even under identical CSP"
        );
        let cross_account_spa = h
            .send(
                Method::GET,
                "/books",
                &[
                    ("x-inertia", "true"),
                    ("x-inertia-version", strict_version.as_str()),
                ],
                String::new(),
            )
            .await?;
        assert_eq!(cross_account_spa.status(), StatusCode::CONFLICT);

        // 4. Page & comments endpoints MUST return 404 after parent-book access is revoked,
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
        let rp_props = crate::inertia_test::parse_props(&rp_html).ok_or("missing rp props")?;
        assert!(
            rp_props["screen"]["page_menu"]["revisions_url"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );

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
        let (revoked_st, _) = h
            .ui_json(
                Method::GET,
                &format!("/ajax/ui/pages/{}/comments", rev_page.entity.key.id),
                None,
            )
            .await?;
        assert_eq!(
            revoked_st,
            StatusCode::NOT_FOUND,
            "comments API leaked metadata after parent-book revocation"
        );
        let (revoked_page_resp, _) = h.get_html(&rev_page_path).await?;
        assert_eq!(revoked_page_resp.status(), StatusCode::NOT_FOUND);

        // Settings routes also render through the unified Inertia shell with inertia-strict-* policy.
        h.sign_in_as(&f, 1).await?;
        let (settings_resp, _) = h.get_html("/settings/features").await?;
        assert_eq!(settings_resp.status(), StatusCode::OK);
        assert!(
            settings_resp
                .headers()
                .get("x-oxshelf-shell-policy")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("inertia-strict-"))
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
        let um_props = crate::inertia_test::parse_props(&um_html).ok_or("missing um props")?;
        assert_eq!(
            um_props["auth"]["user"]["settings_url"],
            json!("/wiki/settings/users"),
            "UsersManage-only manager must link to /wiki/settings/users"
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
        let rm_props = crate::inertia_test::parse_props(&rm_html).ok_or("missing rm props")?;
        assert_eq!(
            rm_props["auth"]["user"]["settings_url"],
            json!("/wiki/settings/roles"),
            "UserRolesManage-only manager must link to /wiki/settings/roles"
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
        let https_props = crate::inertia_test::parse_props(&https_logo_html).ok_or("missing props")?;
        assert_eq!(
            https_props["app"]["logo"],
            json!("https://cdn.example.test/brand.png")
        );
        settings
            .set("app-logo", &json!("/uploads/images/system/brand.png"))
            .await?;
        let (_, local_logo_html) = h.get_html("/books").await?;
        let local_props = crate::inertia_test::parse_props(&local_logo_html).ok_or("missing props")?;
        assert_eq!(
            local_props["app"]["logo"],
            json!("/wiki/uploads/images/system/brand.png")
        );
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

        // Full authorized catalog (205 books, including oldest & 204th) must be loaded without a 200-book cutoff!
        let (resp, books_html) = h.get_html("/books").await?;
        assert_eq!(resp.status(), StatusCode::OK);
        let books_props = crate::inertia_test::parse_props(&books_html).ok_or("missing books props")?;
        let catalog = books_props["screen"]["books"]
            .as_array()
            .ok_or("missing screen.books")?;
        assert_eq!(catalog.len(), 205, "Library must include all 205 authorized books");
        assert!(catalog.iter().any(|b| b["name"] == "Archive Zero Oldest"));
        assert!(catalog.iter().any(|b| b["name"] == "Catalog Book 204"));

        // /shelves, /shelves?tab=books, and /books?tab=shelves sync tab, title, breadcrumb, and create CTA!
        let (_, shelves_html) = h.get_html("/shelves").await?;
        let shelves_props = crate::inertia_test::parse_props(&shelves_html).ok_or("missing shelves props")?;
        assert_eq!(shelves_props["screen"]["initialTab"], json!("shelves"));
        assert!(shelves_html.contains("<title>Shelves — OxShelf</title>"));
        assert_eq!(shelves_props["shell"]["newUrl"], json!("/wiki/create-shelf"));
        assert_eq!(shelves_props["shell"]["newLabel"], json!("New shelf"));

        let (_, restored_books_html) = h.get_html("/shelves?tab=books").await?;
        let restored_books_props =
            crate::inertia_test::parse_props(&restored_books_html).ok_or("missing restored books props")?;
        assert_eq!(restored_books_props["screen"]["initialTab"], json!("books"));
        assert!(restored_books_html.contains("<title>Books — OxShelf</title>"));
        assert_eq!(restored_books_props["shell"]["newUrl"], json!("/wiki/create-book"));
        assert_eq!(restored_books_props["shell"]["newLabel"], json!("New book"));

        let (_, restored_shelves_html) = h.get_html("/books?tab=shelves").await?;
        let restored_shelves_props =
            crate::inertia_test::parse_props(&restored_shelves_html).ok_or("missing restored shelves props")?;
        assert_eq!(restored_shelves_props["screen"]["initialTab"], json!("shelves"));
        assert!(restored_shelves_html.contains("<title>Shelves — OxShelf</title>"));
        assert_eq!(restored_shelves_props["shell"]["newUrl"], json!("/wiki/create-shelf"));
        assert_eq!(restored_shelves_props["shell"]["newLabel"], json!("New shelf"));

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
        let recent1_props = crate::inertia_test::parse_props(&recent1).ok_or("missing recent1 props")?;
        assert!(
            recent1_props["screen"]["next_url"]
                .as_str()
                .is_some_and(|u| u.contains("page=2")),
            "Recently Updated page 1 must provide next_url with page=2: {}",
            recent1_props["screen"]
        );
        let (r2, recent2) = h.get_html("/pages/recently-updated?page=2").await?;
        assert_eq!(r2.status(), StatusCode::OK);
        let recent2_props = crate::inertia_test::parse_props(&recent2).ok_or("missing recent2 props")?;
        assert!(
            recent2_props["screen"]["prev_url"]
                .as_str()
                .is_some_and(|u| u.contains("page=1"))
                && recent2_props["screen"]["page"] == json!(2),
            "Recently Updated page 2 must provide prev_url with page=1: {}",
            recent2_props["screen"]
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
