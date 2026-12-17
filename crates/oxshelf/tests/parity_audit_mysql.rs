//! End-to-end BookStack v26.09.3 parity audit suite.
//!
//! Covers static invariants (views, translations, CSS defaults, route markers, no raw HTML stubs)
//! plus a richly populated MySQL HTTP crawl exercising every BookStack web flow where regressions
//! previously escaped isolated unit tests.

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    DomainError,
    collaboration::{CommentRepo, Tag, WatchLevel, Watches},
    config::OxShelfConfig,
    entities::{ContainerInput, FieldUpdate},
    media::{ImageService, MediaStorage, PageImageKind},
    models::{EntityKey, EntityType},
    permissions::Permission,
    revisions::PageInput,
    roles::RoleInput,
    search::SearchRunner,
    settings::SettingsRepo,
    trash::TrashCan,
    users::UserInput,
};
use oxshelf_mail::{ArrayTransport, EmailMessage, MailTransport, SendFuture};
use serde_json::json;
use sqlx::AssertSqlSafe;
use std::{path::Path, process::Command, sync::Arc, time::Duration};
use tower::ServiceExt;

struct MailSpy(Arc<ArrayTransport>);

impl MailTransport for MailSpy {
    fn send(&self, message: EmailMessage) -> SendFuture<'_> {
        self.0.send(message)
    }
}

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ADMIN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MEMBER: &str = "cccccccccccccccccccccccccccccccccccccccc";

fn tiny_png() -> Result<Vec<u8>> {
    Ok(laravel_rust_image::ImageManager::default()
        .create(16, 16)?
        .to_png()?
        .into_bytes())
}

fn multipart_body(boundary: &str, fields: &[(&str, &str)], files: &[(&str, &str, &str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in fields {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        out.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
        );
    }
    for (name, filename, content_type, data) in files {
        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        out.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\n\
                 Content-Type: {content_type}\r\n\r\n"
            )
            .as_bytes(),
        );
        out.extend_from_slice(data);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

#[test]
fn static_parity_audit_passes() -> Result<()> {
    let root = Path::new(ROOT);
    let audit = Command::new("python3")
        .arg("-B")
        .arg(root.join("conformance/bookstack/audit-parity.py"))
        .arg("--static")
        .arg("--repo")
        .arg(root)
        .output()?;
    assert!(
        audit.status.success(),
        "audit-parity.py --static failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&audit.stdout),
        String::from_utf8_lossy(&audit.stderr)
    );
    let unit = Command::new("python3")
        .arg("-B")
        .arg(root.join("conformance/bookstack/test_audit_parity.py"))
        .output()?;
    assert!(
        unit.status.success(),
        "test_audit_parity.py failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&unit.stdout),
        String::from_utf8_lossy(&unit.stderr)
    );
    Ok(())
}

struct Harness {
    router: Router,
    member_id: u32,
    mail: Arc<ArrayTransport>,
    _dir: tempfile::TempDir,
}

impl Harness {
    async fn new(f: &Fixture) -> Result<Self> {
        Self::with_mount(f, "").await
    }

    async fn with_mount(f: &Fixture, mount: &str) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        f.install_oxshelf().await?;
        let sessions = FileSessions::new(dir.path().join("sessions"), Duration::from_secs(3600));
        let admin = f.repo.user_context(1).await?;
        let role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Parity Members",
                    description: "Members for parity audit",
                    permissions: &[Permission::BookViewAll],
                    ..Default::default()
                },
            )
            .await?;
        let member = f
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "jane-parity@example.test",
                    password: Some("fixture-only-password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only-password", 4)?)
            .execute(&f.pool)
            .await?;
        for (sid, uid) in [(ADMIN, 1), (MEMBER, member.id)] {
            let actor = f
                .repo
                .session_user(uid)
                .await?
                .ok_or("missing authenticatable user")?;
            sessions.write(
                sid,
                &serde_json::to_vec(&json!({
                    "csrf": TOKEN,
                    "user_id": uid,
                    "fingerprint": actor.session_fingerprint(TOKEN.as_bytes()),
                    "flash": {},
                    "old": {},
                    "errors": {},
                }))?,
            )?;
        }
        let app_url = format!("https://example.test{mount}");
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", app_url.as_str()),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("STORAGE_TYPE", "local_secure_restricted"),
        ])?;
        let mut services = Services::load(&config, dir.path()).map_err(|error| error.to_string())?;
        services.sessions = Box::new(sessions);
        let mail = Arc::new(ArrayTransport::default());
        services.mail = Box::new(MailSpy(mail.clone()));
        let router = web_router(WebApp::new(config, f.repo.clone(), services, dir.path())?);
        Ok(Self {
            router,
            member_id: member.id,
            mail,
            _dir: dir,
        })
    }

    async fn send_headers(
        &self,
        session: Option<&str>,
        method: Method,
        path: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Result<(StatusCode, HeaderMap, Vec<u8>)> {
        let mut builder = Request::builder().method(method.clone()).uri(path);
        if let Some(session) = session {
            builder = builder.header(header::COOKIE, format!("oxshelf_session={session}"));
        }
        if method != Method::GET && method != Method::HEAD {
            builder = builder.header("x-csrf-token", TOKEN);
        }
        if let Some(ct) = content_type {
            builder = builder.header(header::CONTENT_TYPE, ct);
        }
        let response = self
            .router
            .clone()
            .oneshot(builder.body(Body::from(body))?)
            .await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024).await?.to_vec();
        Ok((status, headers, bytes))
    }

    async fn send_raw(
        &self,
        session: Option<&str>,
        method: Method,
        path: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Result<(StatusCode, Option<String>, Option<String>, Vec<u8>)> {
        let (status, headers, bytes) = self
            .send_headers(session, method, path, content_type, body)
            .await?;
        let location = headers
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let ct = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        Ok((status, location, ct, bytes))
    }

    async fn send(
        &self,
        session: &str,
        method: Method,
        path: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Result<(StatusCode, Option<String>, String)> {
        let (status, location, _, bytes) = self
            .send_raw(Some(session), method, path, content_type, body)
            .await?;
        Ok((status, location, String::from_utf8_lossy(&bytes).into_owned()))
    }

    async fn get(&self, session: &str, path: &str) -> Result<(StatusCode, Option<String>, String)> {
        self.send(session, Method::GET, path, None, Vec::new()).await
    }
}

fn assert_clean_html_invariants(path: &str, html: &str) -> Result<()> {
    if path == "/licenses" {
        assert!(
            html.contains("<style nonce="),
            "{path}: missing standalone nonce-tagged stylesheet"
        );
    } else {
        assert!(
            html.contains("/dist/app/assets/") && html.contains("id=\"app-page\""),
            "{path}: missing Vite Inertia bundle or page payload (unstyled HTML stub)"
        );
    }
    assert!(
        !html.contains("--color-book: ;") && !html.contains("--color-primary-light: ;"),
        "{path}: empty CSS color custom properties rendered"
    );
    assert!(
        !html.contains(">Created <") && !html.contains(">Updated <") && !html.contains("User for <"),
        "{path}: blank relative timestamp rendered"
    );
    if path != "/" {
        let start = html.find("<title>").ok_or("missing <title>")?;
        let end = html[start..].find("</title>").ok_or("unterminated <title>")?;
        let title = &html[start + 7..start + end];
        assert!(
            title.contains(" — ") || title.contains('|'),
            "{path}: missing page_title in <title>: {title:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn populated_web_parity_audit_passes() -> Result<()> {
    live(|f| async move {
        let h = Harness::new(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let png = tiny_png()?;

        // 1. Create a shelf and book WITH cover uploads through the web multipart forms
        let boundary = "----OxShelfParityBoundary";
        let ct = format!("multipart/form-data; boundary={boundary}");

        let shelf_body = multipart_body(
            boundary,
            &[
                ("_token", TOKEN),
                ("name", "Engineering Handbook"),
                ("description_html", "<p>Core engineering docs.</p>"),
            ],
            &[("image", "shelf-cover.png", "image/png", &png)],
        );
        let (st, loc, _) = h
            .send(ADMIN, Method::POST, "/shelves", Some(&ct), shelf_body)
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        let shelf_url = loc.ok_or("missing shelf redirect")?;

        let book_body = multipart_body(
            boundary,
            &[
                ("_token", TOKEN),
                ("name", "Platform Guide"),
                ("description_html", "<p>Architecture and operations.</p>"),
            ],
            &[("image", "book-cover.png", "image/png", &png)],
        );
        let (st, loc, _) = h
            .send(
                ADMIN,
                Method::POST,
                &format!("{shelf_url}/create-book"),
                Some(&ct),
                book_body,
            )
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        let book_url = loc.ok_or("missing book redirect")?;

        let book_slug = book_url.strip_prefix("/books/").ok_or("book slug")?;
        let shelf_slug = shelf_url.strip_prefix("/shelves/").ok_or("shelf slug")?;
        let book_row = f
            .repo
            .visible_by_slug(&admin, oxshelf_core::models::EntityType::Book, book_slug, None)
            .await?
            .ok_or("book row")?;
        let shelf_row = f
            .repo
            .visible_by_slug(&admin, oxshelf_core::models::EntityType::Shelf, shelf_slug, None)
            .await?
            .ok_or("shelf row")?;

        // 2. Add chapter, page with tags, watch, and an EDITED comment (`is_updated = true`)
        let chapter = f
            .repo
            .create_chapter(
                &admin,
                book_row.key.id,
                &ContainerInput {
                    name: "Core Services",
                    description_html: "<p>Core services chapter.</p>",
                    ..Default::default()
                },
            )
            .await?;
        let page = f
            .repo
            .create_page(
                &admin,
                book_row.key.id,
                Some(chapter.entity.key.id),
                &PageInput {
                    name: Some("System Overview"),
                    html: Some("<p>Welcome to the overview.</p>"),
                    tags: Some(vec![Tag {
                        name: "area".into(),
                        value: "platform".into(),
                    }]),
                    ..Default::default()
                },
            )
            .await?;
        Watches::new(&f.repo)
            .set(&admin, book_row.key, WatchLevel::Updates)
            .await?;

        let comments = CommentRepo::new(&f.repo);
        let comment = comments
            .create(&admin, page.entity.key.id, "<p>Initial comment</p>", None, "")
            .await?;
        // Force created_at != updated_at so `comment.is_updated` renders the `updated_by` path
        let comments_table = f.table("comments");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {comments_table} SET created_at=DATE_SUB(NOW(), INTERVAL 10 MINUTE), updated_at=NOW(), updated_by=1 WHERE id=?"
        )))
        .bind(comment.id)
        .execute(&f.pool)
        .await?;

        // 3. Record views so `popular` and `recents` are BOTH non-empty (prevents /books & /shelves 500)
        let runner = SearchRunner::new(&f.repo, &admin);
        runner.record_view(shelf_row.key).await?;
        runner.record_view(book_row.key).await?;
        runner.record_view(chapter.entity.key).await?;
        runner.record_view(page.entity.key).await?;

        // 4. Upload an unused gallery image so cleanup-images dry-run & confirm both exercise real rows
        let media = oxshelf_core::media::MediaStorage::new(
            &OxShelfConfig::from_pairs([
                ("APP_URL", "https://example.test"),
                ("STORAGE_TYPE", "local_secure_restricted"),
            ])?,
            h._dir.path(),
        )
        .map_err(|e| e.to_string())?;
        let orphan = ImageService::new(&f.repo, &media)
            .create(&admin, PageImageKind::Gallery, page.entity.key.id, "orphan.png", png.clone())
            .await?;

        // 5. Upload user avatar via /my-account/profile
        let avatar_body = multipart_body(
            boundary,
            &[
                ("_token", TOKEN),
                ("_method", "PUT"),
                ("name", "Admin"),
                ("email", "admin@admin.com"),
            ],
            &[("profile_image", "avatar.png", "image/png", &png)],
        );
        let (st, loc, _) = h
            .send(ADMIN, Method::POST, "/my-account/profile", Some(&ct), avatar_body)
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(loc.as_deref(), Some("/my-account/profile"));

        // 6. Save shortcuts, footer links, app_logo, app_icon, and custom colors
        let (st, _, _) = h
            .send(
                ADMIN,
                Method::PUT,
                "/my-account/shortcuts",
                Some("application/x-www-form-urlencoded"),
                "_token=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa&enabled=true&shortcut[global_search]=k".into(),
            )
            .await?;
        assert_eq!(st, StatusCode::FOUND);

        let custom_body = multipart_body(
            boundary,
            &[
                ("_token", TOKEN),
                ("setting-app-name", "OxShelf Parity"),
                ("setting-app-color", "#123456"),
                ("setting-app-footer-links[0][label]", "Docs"),
                ("setting-app-footer-links[0][url]", "https://example.test/docs"),
            ],
            &[
                ("app_logo", "logo.png", "image/png", &png),
                ("app_icon", "icon.png", "image/png", &png),
            ],
        );
        let (st, loc, _) = h
            .send(ADMIN, Method::POST, "/settings/customization", Some(&ct), custom_body)
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(loc.as_deref(), Some("/settings/customization"));

        // 7. Create a soft-deleted book with child page so recycle-bin summary renders real children
        let doomed = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Doomed Book",
                    ..Default::default()
                },
            )
            .await?;
        f.repo
            .create_page(
                &admin,
                doomed.entity.key.id,
                None,
                &PageInput {
                    name: Some("Doomed Page"),
                    html: Some("<p>bye</p>"),
                    ..Default::default()
                },
            )
            .await?;
        let deletion_id = TrashCan::new(&f.repo)
            .soft_destroy_book(&admin, doomed.entity.key.id)
            .await?;

        // 8. Crawl all critical pages and verify zero 500s, zero empty CSS vars, covers, avatars, metadata, titles
        let page_url = format!("{book_url}/page/{}", page.entity.slug);
        let chapter_url = format!("{book_url}/chapter/{}", chapter.entity.slug);
        let crawl_paths = [
            "/".to_owned(),
            "/books".to_owned(),
            "/books?view=list".to_owned(),
            "/books?view=grid".to_owned(),
            "/shelves".to_owned(),
            "/shelves?view=list".to_owned(),
            "/shelves?view=grid".to_owned(),
            shelf_url.clone(),
            format!("{shelf_url}?view=grid"),
            format!("{shelf_url}/edit"),
            book_url.clone(),
            format!("{book_url}/edit"),
            format!("{book_url}/sort"),
            format!("{book_url}/permissions"),
            chapter_url.clone(),
            page_url.clone(),
            format!("{page_url}/edit"),
            format!("{page_url}/revisions"),
            "/pages/recently-updated".to_owned(),
            "/search?term=overview".to_owned(),
            "/tags".to_owned(),
            "/favourites".to_owned(),
            "/licenses".to_owned(),
            "/settings/features".to_owned(),
            "/settings/customization".to_owned(),
            "/settings/registration".to_owned(),
            "/settings/sorting".to_owned(),
            "/settings/maintenance".to_owned(),
            "/settings/audit".to_owned(),
            "/settings/users".to_owned(),
            "/settings/users/1".to_owned(),
            "/settings/roles".to_owned(),
            "/settings/webhooks".to_owned(),
            "/settings/recycle-bin".to_owned(),
            format!("/settings/recycle-bin/{deletion_id}/restore"),
            format!("/settings/recycle-bin/{deletion_id}/destroy"),
            "/my-account/profile".to_owned(),
            "/my-account/interface".to_owned(),
            "/my-account/shortcuts".to_owned(),
            "/my-account/notifications".to_owned(),
            "/my-account/auth".to_owned(),
            "/my-account/delete".to_owned(),
            "/import".to_owned(),
            "/api/docs".to_owned(),
        ];
        for path in &crawl_paths {
            let (st, _, html) = h.get(ADMIN, path).await?;
            assert_eq!(st, StatusCode::OK, "expected 200 on {path}");
            assert_clean_html_invariants(path, &html)?;
        }

        // Verify specific parity assertions on rendered pages:
        let (_, _, home_html) = h.get(ADMIN, "/").await?;
        let home_props =
            crate::inertia_test::parse_props(&home_html).ok_or("expected Inertia Wiki/Home props")?;
        assert!(
            home_html.contains("/dist/app/assets/"),
            "Inertia app bundle missing on /"
        );
        assert!(home_html.contains("https://example.test/docs"), "footer link missing on /");
        assert!(home_html.contains("/uploads/images/system/"), "custom app-logo missing on /");
        assert!(home_html.contains("/uploads/images/user/"), "custom user avatar missing on /");
        assert!(home_props["app"]["footerLinks"].to_string().contains("https://example.test/docs"));

        let (_, _, books_html) = h.get(ADMIN, "/books?view=grid").await?;
        assert!(books_html.contains("/uploads/images/cover_book/"), "book cover missing on /books");

        let (_, _, shelf_grid_html) = h.get(ADMIN, &format!("{shelf_url}?view=grid")).await?;
        let shelf_props = crate::inertia_test::parse_props(&shelf_grid_html)
            .ok_or("expected Inertia Wiki/ShelfShow props")?;
        assert_eq!(shelf_props["screen"]["view_mode"], "grid", "shelf ?view=grid ignored");
        assert!(shelf_grid_html.contains("/uploads/images/cover_book/"), "book cover missing on shelf show");

        let (_, _, book_html) = h.get(ADMIN, &book_url).await?;
        assert!(!book_html.contains("Book Navigation"), "books-show must not render duplicate book-tree sidebar");
        assert!(book_html.contains("Admin"), "book entity-meta missing author attribution");

        let (_, _, page_html) = h.get(ADMIN, &page_url).await?;
        let page_props =
            crate::inertia_test::parse_props(&page_html).ok_or("expected Inertia Wiki/PageShow props")?;
        let page_id = page_props["screen"]["id"].as_u64().ok_or("missing page id")?;
        let (cst, _, comments_body) = h.get(ADMIN, &format!("/ajax/ui/pages/{page_id}/comments")).await?;
        assert_eq!(cst, StatusCode::OK);
        assert!(comments_body.contains("Initial comment"), "edited comment missing on page comments API");

        let (_, _, tags_html) = h.get(ADMIN, "/tags").await?;
        assert!(tags_html.contains("area"), "/tags missing tag row");

        let (_, _, trash_html) = h.get(ADMIN, "/settings/recycle-bin").await?;
        assert!(trash_html.contains("Doomed Book"), "recycle bin missing deleted book");
        let trash_props =
            crate::inertia_test::parse_props(&trash_html).ok_or("expected Inertia RecycleBin props")?;
        assert!(
            trash_props["deletions"]
                .as_array()
                .is_some_and(|list| list.iter().any(|d| {
                    d["deletable"]["pages"].as_array().map(Vec::len) == Some(1)
                })),
            "recycle bin missing child page count: {trash_props}"
        );

        // 9. GET /books/{slug}/create-page keeps CSRF-safe read-only GET (200), then Save Draft redirects -> /draft/{id}
        let (st, _, create_html) = h.get(ADMIN, &format!("{book_url}/create-page")).await?;
        assert_eq!(st, StatusCode::OK);
        let create_page = crate::inertia_test::parse_page(&create_html).ok_or("expected Inertia Wiki/PageCreate")?;
        assert_eq!(create_page["component"], "Wiki/PageCreate");
        let (st, loc, _) = h
            .send(
                ADMIN,
                Method::POST,
                &format!("{book_url}/create-page"),
                Some("application/x-www-form-urlencoded"),
                format!("_token={TOKEN}&name=Parity+Draft&html=%3Cp%3Ehi%3C%2Fp%3E&save_draft=1").into_bytes(),
            )
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        let draft_url = loc.ok_or("missing draft redirect")?;
        assert!(draft_url.starts_with(&format!("{book_url}/draft/")), "unexpected create-page redirect: {draft_url}");
        let (st, _, draft_html) = h.get(ADMIN, &draft_url).await?;
        assert_eq!(st, StatusCode::OK);
        let draft_page = crate::inertia_test::parse_page(&draft_html).ok_or("expected Inertia Wiki/PageEdit")?;
        assert_eq!(draft_page["component"], "Wiki/PageEdit");

        // Verify role edit page renders real assigned users & avatars, and audit log renders real avatars
        let (st, _, role_edit_html) = h.get(ADMIN, "/settings/roles/1").await?;
        assert_eq!(st, StatusCode::OK);
        assert!(role_edit_html.contains("Admin"), "role edit missing assigned user");
        assert!(role_edit_html.contains("/uploads/images/user/"), "role edit missing real user avatar");
        let (_, _, audit_html) = h.get(ADMIN, "/settings/audit").await?;
        assert!(audit_html.contains("/uploads/images/user/"), "audit log missing real user avatar");

        // 10. Maintenance cleanup-images (dry-run + confirm) & send-test-email with outcome assertions
        let images_table = f.table("images");
        let (st, loc, _) = h
            .send(ADMIN, Method::DELETE, "/settings/maintenance/cleanup-images", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(loc.as_deref(), Some("/settings/maintenance#image-cleanup"));
        let (_, _, maint_html) = h.get(ADMIN, "/settings/maintenance").await?;
        assert!(maint_html.contains("potential unused images"), "cleanup dry-run warning missing");
        let still_there: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(orphan.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(still_there, 1, "dry-run must not delete orphan image");

        let (st, loc, _) = h
            .send(
                ADMIN,
                Method::DELETE,
                "/settings/maintenance/cleanup-images",
                Some("application/x-www-form-urlencoded"),
                b"confirm=true".to_vec(),
            )
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(loc.as_deref(), Some("/settings/maintenance#image-cleanup"));
        let after_confirm: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(orphan.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(after_confirm, 0, "confirmed cleanup must remove orphan image row");

        let (st, loc, _) = h
            .send(ADMIN, Method::POST, "/settings/maintenance/send-test-email", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(loc.as_deref(), Some("/settings/maintenance#send-test-email"));
        let sent_mail = h.mail.take()?;
        assert_eq!(sent_mail.len(), 1, "expected test email delivery");
        assert!(
            sent_mail[0].to.iter().any(|addr| addr.address == "admin@admin.com"),
            "unexpected test email recipients: {:?}",
            sent_mail[0]
                .to
                .iter()
                .map(|addr| addr.address.as_str())
                .collect::<Vec<_>>()
        );

        // 10b. Verify failed icon upload never breaks existing custom logo, and invalid avatar never creates user
        let saved_logo_val = oxshelf_core::settings::SettingsRepo::new(&f.repo)
            .get("app-logo")
            .await?;
        let saved_logo = saved_logo_val.as_str().ok_or("missing saved app-logo")?;
        assert!(saved_logo.starts_with("/uploads/images/system/"));
        let bad_custom = multipart_body(
            boundary,
            &[("_token", TOKEN), ("setting-app-name", "Broken Upload")],
            &[
                ("app_logo", "logo2.png", "image/png", &png),
                ("app_icon", "bad.png", "image/png", b"not-a-valid-png"),
            ],
        );
        let (st, loc, _) = h
            .send(ADMIN, Method::POST, "/settings/customization", Some(&ct), bad_custom)
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(loc.as_deref(), Some("/settings/customization"));
        let logo_after = oxshelf_core::settings::SettingsRepo::new(&f.repo)
            .get("app-logo")
            .await?;
        assert_eq!(
            logo_after.as_str(),
            Some(saved_logo),
            "rejected icon upload must preserve existing app-logo setting"
        );
        let (logo_st, _, _, _) = h.send_raw(None, Method::GET, saved_logo, None, Vec::new()).await?;
        assert_eq!(logo_st, StatusCode::OK, "existing app-logo file must remain intact");

        let bad_user = multipart_body(
            boundary,
            &[
                ("_token", TOKEN),
                ("name", "Should Not Exist"),
                ("email", "bad-avatar@example.test"),
                ("password", "valid-password-123"),
                ("password-confirm", "valid-password-123"),
            ],
            &[("profile_image", "bad.png", "image/png", b"not-an-image")],
        );
        let (st, loc, _) = h
            .send(ADMIN, Method::POST, "/settings/users/create", Some(&ct), bad_user)
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(loc.as_deref(), Some("/settings/users/create"));
        let users_table = f.table("users");
        let ghost_count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {users_table} WHERE email='bad-avatar@example.test'"
        )))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(ghost_count, 0, "invalid avatar upload must not create user account");

        // 10c. Custom app-icon updates /favicon.ico and reset restores bundled icon.ico bytes & MIME
        let bundled_ico = std::fs::read(Path::new(ROOT).join("crates/oxshelf/public/icon.ico"))?;
        let (fav_st, _, fav_ct, fav_bytes) =
            h.send_raw(None, Method::GET, "/favicon.ico", None, Vec::new()).await?;
        assert_eq!(fav_st, StatusCode::OK);
        assert_eq!(fav_ct.as_deref(), Some("image/png"), "custom app-icon should serve on /favicon.ico");
        assert!(fav_bytes.starts_with(b"\x89PNG"), "custom favicon should be PNG bytes");
        assert_ne!(fav_bytes, bundled_ico, "custom favicon should differ from bundled icon.ico");

        let reset_icon = multipart_body(
            boundary,
            &[("_token", TOKEN), ("app_icon_reset", "true")],
            &[],
        );
        let (st, _, _) = h
            .send(ADMIN, Method::POST, "/settings/customization", Some(&ct), reset_icon)
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        let (fav_st, _, fav_ct, restored_bytes) =
            h.send_raw(None, Method::GET, "/favicon.ico", None, Vec::new()).await?;
        assert_eq!(fav_st, StatusCode::OK);
        assert_eq!(
            fav_ct.as_deref(),
            Some("image/png"),
            "bundled 48x48 PNG icon.ico should advertise image/png"
        );
        assert_eq!(
            restored_bytes, bundled_ico,
            "resetting app-icon should restore bundled icon.ico bytes on /favicon.ico"
        );

        // 11. 403 web view renders styled Inertia Error page (not plain text fallback)
        let (st, _, forbidden_html) = h.get(MEMBER, "/settings/features").await?;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let forbidden_page =
            crate::inertia_test::parse_page(&forbidden_html).ok_or("expected Inertia Error page")?;
        assert_eq!(forbidden_page["component"], "Error");
        assert_eq!(forbidden_page["props"]["statusCode"], "403");
        assert!(forbidden_html.contains("/dist/app/assets/"), "403 page did not include Vite bundle");

        // 11b. Read-only viewer sending invalid cover image to PUT /books/{slug} gets 403 before decode
        let (st, _, _) = h.get(MEMBER, &book_url).await?;
        assert_eq!(st, StatusCode::OK, "member with BookViewAll should be able to view the book");
        let bad_cover_put = multipart_body(
            boundary,
            &[("_token", TOKEN), ("name", "Unauthorized Edit")],
            &[("image", "bad.png", "image/png", b"not-a-valid-png")],
        );
        let (st, _, _) = h
            .send(MEMBER, Method::PUT, &book_url, Some(&ct), bad_cover_put)
            .await?;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "viewer without Update permission must get 403 before cover validation/decode"
        );

        // 12. Role delete confirmation renders assigned user migration dropdown
        let roles = f.repo.list_roles(&admin).await?;
        let parity_role = roles
            .iter()
            .find(|r| r.display_name.as_deref() == Some("Parity Members"))
            .ok_or("missing Parity Members role")?;
        let (st, _, role_del_html) = h
            .get(ADMIN, &format!("/settings/roles/delete/{}", parity_role.id))
            .await?;
        assert_eq!(st, StatusCode::OK);
        let role_del_page =
            crate::inertia_test::parse_page(&role_del_html).ok_or("expected Inertia Settings/RoleForm")?;
        assert_eq!(role_del_page["component"], "Settings/RoleForm");
        assert_eq!(role_del_page["props"]["action"], "delete");
        assert!(
            role_del_page["props"]["roles"]
                .as_array()
                .is_some_and(|roles| !roles.is_empty()),
            "role delete missing migration role list for assigned users"
        );

        // 13. Member self-delete via DELETE /my-account
        let (st, loc, _) = h
            .send(MEMBER, Method::DELETE, "/my-account", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(loc.as_deref(), Some("/"));
        assert!(f.repo.user(h.member_id).await?.is_none(), "self-deleted member still exists");

        Ok(())
    })
    .await
}

#[tokio::test]
async fn mounted_favicon_tracks_custom_icon_upload_and_reset() -> Result<()> {
    live(|f| async move {
        let h = Harness::with_mount(&f, "/wiki").await?;
        let png = tiny_png()?;
        let boundary = "----OxShelfMountFavBoundary";
        let ct = format!("multipart/form-data; boundary={boundary}");

        // Default bundled favicon under /wiki (48x48 PNG asset serves image/png with exact bytes)
        let bundled_ico = std::fs::read(Path::new(ROOT).join("crates/oxshelf/public/icon.ico"))?;
        let (st, _, mime, default_bytes) = h
            .send_raw(None, Method::GET, "/wiki/favicon.ico", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(mime.as_deref(), Some("image/png"));
        assert_eq!(default_bytes, bundled_ico);
        let (st, _, manifest_bytes) = h
            .send_headers(None, Method::GET, "/wiki/manifest.json", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::OK);
        let manifest_json: serde_json::Value = serde_json::from_slice(&manifest_bytes)?;
        let default_fav = manifest_json["icons"]
            .as_array()
            .and_then(|arr| arr.iter().find(|i| i["src"].as_str().is_some_and(|s| s.ends_with("/favicon.ico"))))
            .ok_or("missing default favicon.ico entry")?;
        assert_eq!(default_fav["sizes"], "48x48");
        assert_eq!(default_fav["type"], "image/png");

        // Upload custom icon under /wiki
        let upload = multipart_body(
            boundary,
            &[("_token", TOKEN)],
            &[("app_icon", "icon.png", "image/png", &png)],
        );
        let (st, loc, _) = h
            .send(
                ADMIN,
                Method::POST,
                "/wiki/settings/customization",
                Some(&ct),
                upload,
            )
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(loc.as_deref(), Some("/wiki/settings/customization"));

        let (st, _, mime, bytes) = h
            .send_raw(None, Method::GET, "/wiki/favicon.ico", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(mime.as_deref(), Some("image/png"));
        assert!(bytes.starts_with(b"\x89PNG"));
        assert_ne!(bytes, bundled_ico);

        // Reset restores bundled icon.ico under /wiki
        let reset = multipart_body(boundary, &[("_token", TOKEN), ("app_icon_reset", "true")], &[]);
        let (st, _, _) = h
            .send(
                ADMIN,
                Method::POST,
                "/wiki/settings/customization",
                Some(&ct),
                reset,
            )
            .await?;
        assert_eq!(st, StatusCode::FOUND);

        let (st, headers, restored_bytes) = h
            .send_headers(None, Method::GET, "/wiki/favicon.ico?version=1", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert_eq!(restored_bytes, bundled_ico);
        assert_eq!(
            headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-cache"),
            "bundled /favicon.ico must not send immutable caching even with ?version=1"
        );

        // External host whose name shares the app host prefix must redirect instead of falling back.
        let settings = SettingsRepo::new(&f.repo);
        let ext_host = "https://example.test.cdn.example/uploads/images/system/2026-12/ext.png";
        settings.set("app-icon-32", &json!(ext_host)).await?;
        let (st, headers, _) = h
            .send_headers(None, Method::GET, "/wiki/favicon.ico", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(
            headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some(ext_host)
        );
        assert_eq!(
            headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );

        // Same origin outside mount path boundary (/wiki-cdn vs /wiki) must also redirect.
        let outside_mount = "https://example.test/wiki-cdn/icon.png";
        settings.set("app-icon-32", &json!(outside_mount)).await?;
        let (st, headers, _) = h
            .send_headers(None, Method::GET, "/wiki/favicon.ico", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(
            headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some(outside_mount)
        );

        // Same origin with storage prefix inside the mount (/wiki/assets/uploads/...) must redirect,
        // and manifest/OpenSearch must emit accurate MIME types for non-PNG icon URLs.
        let nested_storage = "https://example.test/wiki/assets/uploads/images/system/2026-12/ext.webp?v=2";
        settings.set("app-icon-32", &json!(nested_storage)).await?;
        let (st, headers, _) = h
            .send_headers(None, Method::GET, "/wiki/favicon.ico", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::FOUND);
        assert_eq!(
            headers.get(header::LOCATION).and_then(|v| v.to_str().ok()),
            Some(nested_storage)
        );
        let (st, _, manifest_bytes) = h
            .send_headers(None, Method::GET, "/wiki/manifest.json", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::OK);
        let manifest_json: serde_json::Value = serde_json::from_slice(&manifest_bytes)?;
        let icon32 = manifest_json["icons"]
            .as_array()
            .and_then(|arr| arr.iter().find(|i| i["sizes"] == "32x32"))
            .ok_or("missing 32x32 manifest icon")?;
        assert_eq!(icon32["type"], "image/webp");
        let (st, _, xml_bytes) = h
            .send_headers(None, Method::GET, "/wiki/opensearch.xml", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::OK);
        let xml_text = String::from_utf8_lossy(&xml_bytes);
        assert!(
            xml_text.contains(r#"width="32" height="32" type="image/webp""#),
            "opensearch.xml should emit image/webp for .webp icon URL: {xml_text}"
        );

        // External .svg icon emits image/svg+xml, and extensionless icon omits optional type.
        settings
            .set("app-icon-32", &json!("https://cdn.example.test/brand.svg"))
            .await?;
        settings
            .set("app-icon-64", &json!("https://cdn.example.test/icon-endpoint"))
            .await?;
        let (st, _, manifest_bytes) = h
            .send_headers(None, Method::GET, "/wiki/manifest.json", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::OK);
        let manifest_json: serde_json::Value = serde_json::from_slice(&manifest_bytes)?;
        let icons_arr = manifest_json["icons"].as_array().ok_or("manifest icons array")?;
        let icon32 = icons_arr
            .iter()
            .find(|i| i["sizes"] == "32x32")
            .ok_or("missing 32x32")?;
        assert_eq!(icon32["type"], "image/svg+xml");
        let icon64 = icons_arr
            .iter()
            .find(|i| i["sizes"] == "64x64")
            .ok_or("missing 64x64")?;
        assert!(icon64.get("type").is_none(), "unknown icon URL must omit type");
        let fav_entry = icons_arr
            .iter()
            .find(|i| i["src"].as_str().is_some_and(|s| s.ends_with("/favicon.ico")))
            .ok_or("missing favicon.ico manifest entry")?;
        assert_eq!(
            fav_entry["type"], "image/svg+xml",
            "external SVG favicon redirect must not advertise image/vnd.microsoft.icon"
        );
        assert!(
            fav_entry.get("sizes").is_none(),
            "external favicon redirect must not claim bundled 48x48 size"
        );
        let (st, _, xml_bytes) = h
            .send_headers(None, Method::GET, "/wiki/opensearch.xml", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::OK);
        let xml_text = String::from_utf8_lossy(&xml_bytes);
        assert!(xml_text.contains(r#"width="32" height="32" type="image/svg+xml""#));
        assert!(xml_text.contains(r#"<Image width="64" height="64">https://cdn.example.test/icon-endpoint</Image>"#));

        // Percent-encoded local system favicon (including encoded directory prefix /%75ploads/...)
        // decodes once after origin/mount check and serves locally, and manifest emits 32x32 image/png.
        let space_dir = h._dir.path().join("public/uploads/images/system/2026-12");
        std::fs::create_dir_all(&space_dir)?;
        std::fs::write(space_dir.join("my icon.png"), &png)?;
        let images_table = f.table("images");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {images_table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) \
             VALUES ('my icon.png','/uploads/images/system/2026-12/my icon.png','https://example.test/wiki/uploads/images/system/2026-12/my%20icon.png','system',0,1,1,NOW(),NOW())"
        )))
        .execute(&f.pool)
        .await?;
        for encoded_url in [
            "https://example.test/wiki/uploads/images/system/2026-12/my%20icon.png",
            "https://example.test/wiki/%75ploads/images/system/2026-12/my%20icon.png",
        ] {
            settings.set("app-icon-32", &json!(encoded_url)).await?;
            let (st, _, mime, bytes) = h
                .send_raw(None, Method::GET, "/wiki/favicon.ico", None, Vec::new())
                .await?;
            assert_eq!(st, StatusCode::OK, "local encoded favicon failed for {encoded_url}");
            assert_eq!(
                mime.as_deref(),
                Some("image/png"),
                "percent-encoded local favicon must serve PNG for {encoded_url}"
            );
            assert!(bytes.starts_with(b"\x89PNG"));
        }
        let (st, _, manifest_bytes) = h
            .send_headers(None, Method::GET, "/wiki/manifest.json", None, Vec::new())
            .await?;
        assert_eq!(st, StatusCode::OK);
        let manifest_json: serde_json::Value = serde_json::from_slice(&manifest_bytes)?;
        let fav_entry = manifest_json["icons"]
            .as_array()
            .and_then(|arr| arr.iter().find(|i| i["src"].as_str().is_some_and(|s| s.ends_with("/favicon.ico"))))
            .ok_or("missing favicon.ico entry")?;
        assert_eq!(fav_entry["sizes"], "32x32");
        assert_eq!(fav_entry["type"], "image/png");

        // Webhook listing honors BOTH persisted sort column AND direction (3 hooks so endpoint-desc is unique).
        let wh_repo = oxshelf_core::webhooks::WebhookRepo::new(&f.repo);
        let admin_ctx = f.repo.user_context(1).await?;
        for (name, endpoint) in [
            ("Alpha Hook", "https://m.example.test/hook"),
            ("Beta Hook", "https://z.example.test/hook"),
            ("Gamma Hook", "https://a.example.test/hook"),
        ] {
            wh_repo
                .save(
                    &admin_ctx,
                    None,
                    oxshelf_core::webhooks::WebhookInput {
                        name,
                        endpoint,
                        timeout: 3,
                        active: true,
                        events: &["all"],
                    },
                )
                .await?;
        }
        settings.set_user(1, "webhooks_sort", "endpoint").await?;
        settings.set_user(1, "webhooks_sort_order", "desc").await?;
        let (st, _, wh_html) = h.get(ADMIN, "/wiki/settings/webhooks").await?;
        assert_eq!(st, StatusCode::OK);
        let z_pos = wh_html.find("https://z.example.test/hook").ok_or("missing z hook")?;
        let m_pos = wh_html.find("https://m.example.test/hook").ok_or("missing m hook")?;
        let a_pos = wh_html.find("https://a.example.test/hook").ok_or("missing a hook")?;
        assert!(
            z_pos < m_pos && m_pos < a_pos,
            "webhooks listing must honor stored endpoint desc sort preference (Beta/z, Alpha/m, Gamma/a)"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn repository_cover_membership_and_system_image_invariants() -> Result<()> {
    live(|f| async move {
        f.install_oxshelf().await?;
        let dir = tempfile::tempdir()?;
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", "https://example.test"),
            ("STORAGE_TYPE", "local_secure_restricted"),
        ])?;
        let media = MediaStorage::new(&config, dir.path())?;
        let admin = f.repo.user_context(1).await?;

        // 1. update_container_with_cover rejects shelf memberships on a Book and rejects Chapters.
        let book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Book Alpha",
                    ..Default::default()
                },
            )
            .await?;
        let other_book = f
            .repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Book Beta",
                    ..Default::default()
                },
            )
            .await?;
        let shelf = f
            .repo
            .create_shelf_with_books(
                &admin,
                &ContainerInput {
                    name: "Shelf Alpha",
                    ..Default::default()
                },
                &[book.entity.key.id],
            )
            .await?;
        let chapter = f
            .repo
            .create_chapter(
                &admin,
                book.entity.key.id,
                &ContainerInput {
                    name: "Chapter Alpha",
                    ..Default::default()
                },
            )
            .await?;

        let err = f
            .repo
            .update_container_with_cover(
                &admin,
                &media,
                EntityKey::new(book.entity.key.id, EntityType::Book),
                &ContainerInput {
                    name: "Book Alpha Updated",
                    ..Default::default()
                },
                Some(&[other_book.entity.key.id]),
                FieldUpdate::Keep,
            )
            .await
            .expect_err("books must reject shelf memberships in update_container_with_cover");
        assert!(matches!(err, DomainError::Invalid(_)));

        let err = f
            .repo
            .update_container_with_cover(
                &admin,
                &media,
                EntityKey::new(chapter.entity.key.id, EntityType::Chapter),
                &ContainerInput {
                    name: "Chapter Alpha Updated",
                    ..Default::default()
                },
                None,
                FieldUpdate::Keep,
            )
            .await
            .expect_err("chapters must be rejected by update_container_with_cover");
        assert!(matches!(err, DomainError::Invalid(_)));

        let shelf_books = f.repo.shelf_books(&admin, shelf.entity.key.id).await?;
        assert_eq!(
            shelf_books.iter().map(|b| b.entity.key.id).collect::<Vec<_>>(),
            vec![book.entity.key.id],
            "rejected book update must not alter shelf memberships"
        );

        // 2. Replacing a cover via update_container_with_cover succeeds without deadlock and cleans old cover.
        let png = tiny_png()?;
        let images = ImageService::new(&f.repo, &media);
        let cover1 = images.prepare_cover("cover1.png", png.clone()).await?;
        f.repo
            .update_container_with_cover(
                &admin,
                &media,
                EntityKey::new(book.entity.key.id, EntityType::Book),
                &ContainerInput {
                    name: "Book Alpha",
                    ..Default::default()
                },
                None,
                FieldUpdate::Set(Some(cover1)),
            )
            .await?;
        let cover2 = images.prepare_cover("cover2.png", png.clone()).await?;
        f.repo
            .update_container_with_cover(
                &admin,
                &media,
                EntityKey::new(book.entity.key.id, EntityType::Book),
                &ContainerInput {
                    name: "Book Alpha",
                    ..Default::default()
                },
                None,
                FieldUpdate::Set(Some(cover2)),
            )
            .await?;
        let images_table = f.table("images");
        let cover_rows: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE type='cover_book'"
        )))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(cover_rows, 1, "superseded book cover should be cleaned up");

        // 2b. Conflicting ContainerInput.image_id + cover update is rejected.
        let conflict_cover = images.prepare_cover("conflict.png", png.clone()).await?;
        let conflict_err = f
            .repo
            .update_container_with_cover(
                &admin,
                &media,
                EntityKey::new(book.entity.key.id, EntityType::Book),
                &ContainerInput {
                    name: "Book Alpha",
                    image_id: Some(999),
                    ..Default::default()
                },
                None,
                FieldUpdate::Set(Some(conflict_cover)),
            )
            .await
            .expect_err("conflicting image_id and cover update must be rejected");
        assert!(matches!(conflict_err, DomainError::Invalid(_)));

        // 2c. Custom icon preparation encodes inputs as PNG regardless of source format.
        let prepared_icon = images.prepare_system_icon("logo.png", png.clone(), 32).await?;
        let saved_icon = images.save_prepared_system_image(&admin, prepared_icon).await?;
        assert!(saved_icon.path.ends_with(".png"));
        images.delete_system_image_by_url(&admin, &saved_icon.path).await?;

        // 3. System image cleanup preserves images referenced via query-bearing absolute URLs,
        //    deletes once unreferenced, and retries failed cleanups via cleanup_unused_images.
        let sys_img = images
            .save_system_image(&admin, "shared.png", png.clone(), Some(32), Some(32))
            .await?;
        let query_icon_url = format!("https://example.test{}?v=1", sys_img.path);
        let settings = SettingsRepo::new(&f.repo);
        settings
            .update_application_settings(
                &admin,
                "customization",
                &[
                    ("app-logo", json!(sys_img.path)),
                    ("app-icon-32", json!(query_icon_url)),
                ],
            )
            .await?;
        let previous = settings
            .update_application_settings_returning_previous(
                &admin,
                "customization",
                &[("app-logo", json!(""))],
            )
            .await?;
        assert_eq!(
            previous.get("app-logo").and_then(|v| v.as_deref()),
            Some(sys_img.path.as_str())
        );
        images.delete_system_image_by_url(&admin, &sys_img.path).await?;
        let still_exists: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(sys_img.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(
            still_exists, 1,
            "system image still referenced by query-bearing app-icon-32 URL must not be deleted"
        );
        settings
            .update_application_settings(&admin, "customization", &[("app-icon-32", json!(""))])
            .await?;
        images.delete_system_image_by_url(&admin, &query_icon_url).await?;
        let after_clear: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(sys_img.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(
            after_clear, 0,
            "unreferenced system image should be deleted cleanly even via query-bearing URL"
        );

        // 3b. Pending system image cleanup queue respects compound HTML5 named-entity + percent-encoded
        //     custom-head references, deletes once cleared, and cleans up rowless orphan files.
        let queued_img = images
            .save_system_image(&admin, "queued.png", png.clone(), Some(32), Some(32))
            .await?;
        let (dir_prefix, file_name) = queued_img
            .path
            .rsplit_once('/')
            .ok_or("expected slash in system image path")?;
        let entity_file = file_name.replace('.', "&period;");
        let custom_head = format!(r#"<link rel="icon" href="{dir_prefix}/{entity_file}">"#);
        settings
            .update_application_settings(&admin, "customization", &[("app-custom-head", json!(custom_head))])
            .await?;
        images.delete_system_image_by_url(&admin, &queued_img.path).await?;
        images
            .record_pending_system_image_cleanup(&admin, &queued_img.path)
            .await?;
        let dry_while_referenced = images.cleanup_unused_images(true, true).await?;
        assert!(
            !dry_while_referenced.contains(&queued_img.path),
            "queued cleanup must not target image referenced via HTML5 named entity (&period;) in app-custom-head"
        );
        let force_while_referenced = images.cleanup_unused_images(true, false).await?;
        assert!(!force_while_referenced.contains(&queued_img.path));
        let still_ref_row: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(queued_img.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(
            still_ref_row, 1,
            "HTML5 entity (&period;) custom-head reference must preserve system image in both cleanup paths"
        );

        // Once custom-head reference is cleared, deferred entry MUST be retained and cleaned WITHOUT re-queuing.
        settings
            .update_application_settings(&admin, "customization", &[("app-custom-head", json!(""))])
            .await?;
        let dry_paths = images.cleanup_unused_images(true, true).await?;
        assert!(
            dry_paths.contains(&queued_img.path),
            "dry-run cleanup should still report deferred queued system image without re-queuing"
        );
        let force_paths = images.cleanup_unused_images(true, false).await?;
        assert!(
            force_paths.contains(&queued_img.path),
            "forced cleanup should remove deferred queued system image without re-queuing"
        );
        let queued_after: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(queued_img.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(queued_after, 0, "queued system image row should be removed on retry");

        // 3b2. JSON-escaped array setting (app-footer-links with `\/`) preserves referenced system image,
        //      and direct deletion auto-defers it so clearing the link + sweeping removes it WITHOUT manual enqueue.
        let footer_img = images
            .save_system_image(&admin, "footer.png", png.clone(), Some(32), Some(32))
            .await?;
        let settings_table = f.table("settings");
        let escaped_footer_json = format!(
            r#"[{{"label":"Brand","link":"{}"}}]"#,
            footer_img.path.replace('/', r"\/")
        );
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {settings_table} (setting_key,value,type,created_at,updated_at) \
             VALUES ('app-footer-links',?,'array',NOW(),NOW()) \
             ON DUPLICATE KEY UPDATE value=VALUES(value),type='array',updated_at=NOW()"
        )))
        .bind(&escaped_footer_json)
        .execute(&f.pool)
        .await?;
        images.delete_system_image_by_url(&admin, &footer_img.path).await?;
        let footer_force = images.cleanup_unused_images(true, false).await?;
        assert!(!footer_force.contains(&footer_img.path));
        let footer_exists: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(footer_img.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(
            footer_exists, 1,
            "JSON-escaped app-footer-links reference must preserve system image in both cleanup paths"
        );
        settings
            .update_application_settings(&admin, "customization", &[("app-footer-links", json!([]))])
            .await?;
        let footer_cleared = images.cleanup_unused_images(true, false).await?;
        assert!(
            footer_cleared.contains(&footer_img.path),
            "auto-deferred footer-link image must be cleaned on next sweep once footer link is cleared"
        );

        // 3b2b. Ambiguous duplicate system-image metadata defers cleanup and retries after repair WITHOUT re-queuing.
        let dup_dir = dir.path().join("public/uploads/images/system/2026-12");
        std::fs::create_dir_all(&dup_dir)?;
        let dup_rel = "/uploads/images/system/2026-12/dup-logo.png";
        std::fs::write(dup_dir.join("dup-logo.png"), &png)?;
        let dup_id_1: u32 = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {images_table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) \
             VALUES ('dup-logo.png',?,?, 'system',0,1,1,NOW(),NOW())"
        )))
        .bind(dup_rel)
        .bind(format!("https://example.test{dup_rel}"))
        .execute(&f.pool)
        .await?
        .last_insert_id() as u32;
        let dup_id_2: u32 = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {images_table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) \
             VALUES ('dup-logo.png',?,?, 'system',0,1,1,NOW(),NOW())"
        )))
        .bind(dup_rel)
        .bind(format!("https://example.test{dup_rel}"))
        .execute(&f.pool)
        .await?
        .last_insert_id() as u32;
        images.delete_system_image_by_url(&admin, dup_rel).await?;
        let ambig_sweep = images.cleanup_unused_images(true, false).await?;
        assert!(!ambig_sweep.iter().any(|p| p == dup_rel));
        assert!(dup_dir.join("dup-logo.png").exists());
        // Repair duplicate row; next sweep MUST clean the unique remaining row & file without re-queuing.
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {images_table} WHERE id=?")))
            .bind(dup_id_2)
            .execute(&f.pool)
            .await?;
        let repaired_sweep = images.cleanup_unused_images(true, false).await?;
        assert!(
            repaired_sweep.iter().any(|p| p == dup_rel),
            "repaired ambiguous system image must be cleaned on next sweep without re-queuing"
        );
        let dup_left: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(dup_id_1)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(dup_left, 0);
        assert!(!dup_dir.join("dup-logo.png").exists());

        // 3b3. Case-differing system image paths match byte-for-byte (never deleting the wrong file).
        let case_dir = dir.path().join("public/uploads/images/system/2026-12");
        std::fs::create_dir_all(&case_dir)?;
        std::fs::write(case_dir.join("CaseLogo.png"), &png)?;
        std::fs::write(case_dir.join("caselogo.png"), &png)?;
        let upper_id: u32 = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {images_table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) \
             VALUES ('CaseLogo.png','/uploads/images/system/2026-12/CaseLogo.png','https://example.test/uploads/images/system/2026-12/CaseLogo.png','system',0,1,1,NOW(),NOW())"
        )))
        .execute(&f.pool)
        .await?
        .last_insert_id() as u32;
        let lower_id: u32 = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {images_table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) \
             VALUES ('caselogo.png','/uploads/images/system/2026-12/caselogo.png','https://example.test/uploads/images/system/2026-12/caselogo.png','system',0,1,1,NOW(),NOW())"
        )))
        .execute(&f.pool)
        .await?
        .last_insert_id() as u32;
        images
            .delete_system_image_by_url(&admin, "/uploads/images/system/2026-12/caselogo.png")
            .await?;
        let upper_remains: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(upper_id)
        .fetch_one(&f.pool)
        .await?;
        let lower_remains: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {images_table} WHERE id=?"
        )))
        .bind(lower_id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(upper_remains, 1, "CaseLogo.png must NOT be deleted when removing caselogo.png");
        assert!(case_dir.join("CaseLogo.png").exists());
        assert_eq!(lower_remains, 0, "exact caselogo.png row should be deleted");
        assert!(!case_dir.join("caselogo.png").exists());
        images
            .delete_system_image_by_url(&admin, "/uploads/images/system/2026-12/CaseLogo.png")
            .await?;

        // Rowless queued orphan file (structured `{value, orphan: true}`) is cleaned on retry,
        // while public `record_pending_system_image_cleanup` cannot trigger rowless deletion.
        let orphan_rel = "/uploads/images/system/2026-12/orphan-file.png";
        let orphan_disk = dir.path().join("public/uploads/images/system/2026-12/orphan-file.png");
        std::fs::create_dir_all(orphan_disk.parent().ok_or("orphan parent")?)?;
        std::fs::write(&orphan_disk, &png)?;
        images
            .record_pending_system_image_cleanup(&admin, &format!("orphan: {orphan_rel}"))
            .await?;
        let non_orphan_force = images.cleanup_unused_images(true, false).await?;
        assert!(!non_orphan_force.iter().any(|p| p == orphan_rel));
        assert!(
            orphan_disk.exists(),
            "public queue API must never delete a rowless file via prefix smuggling"
        );
        settings
            .set(
                "oxshelf-pending-system-image-cleanups",
                &json!([{"value": orphan_rel, "orphan": true}]),
            )
            .await?;
        let orphan_dry = images.cleanup_unused_images(true, true).await?;
        assert!(
            orphan_dry.iter().any(|p| p == orphan_rel),
            "dry-run cleanup must report rowless orphan system image file"
        );
        let orphan_force = images.cleanup_unused_images(true, false).await?;
        assert!(
            orphan_force.iter().any(|p| p == orphan_rel),
            "forced cleanup must delete rowless orphan system image file"
        );
        assert!(!orphan_disk.exists(), "rowless orphan system image file must be deleted from disk");

        // 3c. Pagination supports page sizes above 100 without truncating at 101.
        let entities_table = f.table("entities");
        let joint_table = f.table("joint_permissions");
        for i in 0..105u64 {
            let id = 10_000 + i;
            let slug = format!("bulk-book-{i}");
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {entities_table} (id,type,name,slug,created_by,updated_by,owned_by,created_at,updated_at) \
                 VALUES (?,'book',?,?,1,1,1,NOW(),NOW())"
            )))
            .bind(id)
            .bind(format!("Bulk Book {i:03}"))
            .bind(&slug)
            .execute(&f.pool)
            .await?;
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {joint_table} (role_id,entity_type,entity_id,status,owner_id) VALUES (1,'book',?,1,1)"
            )))
            .bind(id)
            .execute(&f.pool)
            .await?;
        }
        let page = f
            .repo
            .visible_entities_page(
                &admin,
                EntityType::Book,
                (oxshelf_core::entities::ListingSort::Name, false),
                105,
                0,
            )
            .await?;
        assert_eq!(
            page.len(),
            105,
            "visible_entities_page must return >101 rows when configured page size exceeds 100"
        );

        // 4. Avatar storage failure rolls back user creation (including invite/language) and self-profile edits.
        let broken_dir = tempfile::tempdir()?;
        std::fs::create_dir_all(broken_dir.path().join("storage/uploads/images"))?;
        std::fs::write(broken_dir.path().join("storage/uploads/images/user"), b"blocker")?;
        let broken_media = MediaStorage::new(&config, broken_dir.path())?;
        let broken_images = ImageService::new(&f.repo, &broken_media);
        let prepared = broken_images.prepare_user_avatar(tiny_png()?).await?;
        let create_res = f
            .repo
            .create_user_with_avatar(
                &admin,
                &broken_media,
                &UserInput {
                    name: "Atomic Invite User",
                    email: "atomic-invite@example.test",
                    password: None,
                    role_ids: &[],
                },
                true,
                None,
                Some("nl"),
                Some(prepared),
            )
            .await;
        assert!(
            create_res.is_err(),
            "avatar storage failure must abort user creation"
        );
        let users_table = f.table("users");
        let created_count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {users_table} WHERE email='atomic-invite@example.test'"
        )))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(
            created_count, 0,
            "failed avatar storage must roll back invited user row"
        );

        let prepared = broken_images.prepare_user_avatar(tiny_png()?).await?;
        let profile_res = f
            .repo
            .update_profile_with_avatar(
                &admin,
                &broken_media,
                "Rolled Back Name",
                None,
                Some("de"),
                FieldUpdate::Set(Some(prepared)),
            )
            .await;
        assert!(
            profile_res.is_err(),
            "avatar storage failure must abort self-profile update"
        );
        let admin_after = f.repo.user(1).await?.ok_or("missing admin")?;
        assert_ne!(admin_after.name, "Rolled Back Name");
        assert_ne!(
            settings.get_user(1, "language").await?.as_str(),
            Some("de"),
            "failed avatar storage must roll back language setting"
        );
        Ok(())
    })
    .await
}
