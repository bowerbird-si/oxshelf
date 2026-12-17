//! Editor, AJAX, copy, conversion and revision routes against live MariaDB.

use std::path::Path;

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{HeaderMap, Method, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use laravel_rust_image::Image;
use oxshelf::{Services, WebApp, web_router};
use oxshelf_core::{
    config::OxShelfConfig,
    entities::ContainerInput,
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    revisions::PageInput,
    roles::RoleInput,
    users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tower::ServiceExt;

const SOURCE: &str = env!("CARGO_MANIFEST_DIR");
const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ADMIN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const EDITOR: &str = "cccccccccccccccccccccccccccccccccccccccc";

struct Browser {
    _state: tempfile::TempDir,
    router: Router,
}

struct Reply(StatusCode, HeaderMap, Bytes);

impl Reply {
    #[track_caller]
    fn status(&self, status: StatusCode) {
        assert_eq!(
            self.0,
            status,
            "{}",
            String::from_utf8_lossy(&self.2)
                .chars()
                .take(400)
                .collect::<String>()
        );
    }

    fn text(&self) -> Result<&str> {
        Ok(std::str::from_utf8(&self.2)?)
    }

    fn value(&self) -> Result<Value> {
        self.status(StatusCode::OK);
        Ok(serde_json::from_slice(&self.2)?)
    }

    fn redirects(&self, path: &str) -> Result {
        self.status(StatusCode::FOUND);
        assert_eq!(
            self.1.get(header::LOCATION).ok_or("missing Location")?.to_str()?,
            format!("/wiki{path}")
        );
        Ok(())
    }
}

fn copy_tree(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    for item in std::fs::read_dir(source)? {
        let item = item?;
        let path = target.join(item.file_name());
        if item.file_type()?.is_dir() {
            copy_tree(&item.path(), &path)?;
        } else {
            std::fs::copy(item.path(), path)?;
        }
    }
    Ok(())
}

impl Browser {
    async fn new(fixture: &Fixture, editor: Option<u32>, options: &[(&str, &str)]) -> Result<Self> {
        let state = tempfile::tempdir()?;
        for dir in ["resources", "lang", "public"] {
            copy_tree(&Path::new(SOURCE).join(dir), &state.path().join(dir))?;
        }
        for file in ["LICENSE", "NOTICE"] {
            std::fs::copy(Path::new(SOURCE).join(file), state.path().join(file))?;
        }
        let config = OxShelfConfig::from_pairs(
            [
                ("APP_URL", "https://example.test/wiki"),
                ("MAIL_DRIVER", "array"),
                ("CACHE_DRIVER", "array"),
            ]
            .into_iter()
            .chain(options.iter().copied()),
        )?;
        let services = Services::load(&config, state.path()).map_err(|error| error.to_string())?;
        let users = fixture.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&fixture.pool)
            .await?;
        for (session, id) in [(ADMIN, Some(1)), (EDITOR, editor)] {
            if let Some(id) = id {
                let actor = fixture.repo.session_user(id).await?.ok_or("missing member")?;
                services.sessions.write(
                    session,
                    &serde_json::to_vec(&json!({
                        "user_id":id, "csrf":TOKEN, "fingerprint":actor.session_fingerprint(TOKEN.as_bytes()),
                    "flash":{}, "old":{}, "errors":{},
                    }))?,
                )?;
            }
        }
        let router = web_router(WebApp::new(config, fixture.repo.clone(), services, state.path())?);
        Ok(Self {
            _state: state,
            router,
        })
    }

    async fn send(
        &self,
        session: Option<&str>,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Reply> {
        self.send_with_referer(session, method, path, body, None).await
    }

    async fn send_with_referer(
        &self,
        session: Option<&str>,
        method: Method,
        path: &str,
        body: Option<Value>,
        referer: Option<&str>,
    ) -> Result<Reply> {
        let mut req = Request::builder().method(method).uri(format!("/wiki{path}"));
        if let Some(session) = session {
            req = req
                .header(header::COOKIE, format!("oxshelf_session={session}"))
                .header("X-CSRF-TOKEN", TOKEN);
        }
        if let Some(referer) = referer {
            req = req.header(header::REFERER, referer);
        }
        let body = if let Some(body) = body {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        } else {
            Body::empty()
        };
        let (parts, body) = self.router.clone().oneshot(req.body(body)?).await?.into_parts();
        Ok(Reply(
            parts.status,
            parts.headers,
            to_bytes(body, 4 * 1024 * 1024).await?,
        ))
    }

    async fn get(&self, path: &str) -> Result<Reply> {
        self.send(Some(ADMIN), Method::GET, path, None).await
    }

    async fn post(&self, path: &str, fields: Value) -> Result<Reply> {
        self.send(Some(ADMIN), Method::POST, path, Some(fields)).await
    }
}

fn container(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        ..Default::default()
    }
}

#[tokio::test]
async fn editors_help_and_own_draft_ajax_contract() -> Result {
    live(|f| async move {
        let admin = f.repo.user_context(1).await?;
        let role = f.repo.create_role(&admin, &RoleInput {
            name:"Plain editor",
            permissions:&[Permission::BookViewAll, Permission::PageViewAll, Permission::PageUpdateAll],
            ..Default::default()
        }).await?;
        let other = f.repo.create_user(&admin, &UserInput {
            name:"Other Editor", email:"plain-editor@example.test", password:Some("fixture-password"), role_ids:&[role.id],
        }).await?;
        let book = f.repo.create_book(&admin, &container("Handbook")).await?;
        let page = f.repo.create_page(&admin, book.entity.key.id, None, &PageInput {
            name:Some("Start"), html:Some("<h2>Published text</h2>"), editor:Some("wysiwyg"), ..Default::default()
        }).await?;
        let page_path = "/books/handbook/page/start";
        let ajax = format!("/ajax/page/{}", page.entity.key.id);
        let draft_url = format!("/page-revisions/user-drafts/{}", page.entity.key.id);
        let browser = Browser::new(&f, Some(other.id), &[("DRAWIO", "https://diagrams.example.test:8443/embed?q=a&b=c")]).await?;

        for (name, mode) in [("wysiwyg", "blocks"), ("wysiwyg2024", "blocks"), ("markdown", "markdown"), ("markdown-clean", "markdown"), ("markdown-stable", "markdown")] {
            let response = browser.get(&format!("{page_path}/edit?editor={name}")).await?;
            response.status(StatusCode::OK);
            let html = response.text()?;
            let edit_page = crate::inertia_test::parse_page(html).ok_or("expected Inertia Wiki/PageEdit")?;
            assert_eq!(edit_page["component"], "Wiki/PageEdit", "{name}");
            assert_eq!(edit_page["props"]["screen"]["mode"], mode, "{name}");
            assert!(!html.contains("/wiki/libs/tinymce/"));
            assert!(html.contains("/wiki/dist/app/assets/"));
            let policy = response.1.get(header::CONTENT_SECURITY_POLICY).ok_or("no CSP")?.to_str()?;
            assert!(policy.contains("frame-src 'self' about: https://diagrams.example.test:8443"), "{policy}");
        }
        let gated = browser.send(Some(EDITOR), Method::GET, &format!("{page_path}/edit?editor=markdown-clean"), None).await?;
        gated.status(StatusCode::OK);
        let gated_props = crate::inertia_test::parse_props(gated.text()?).ok_or("expected Inertia props")?;
        assert_eq!(gated_props["screen"]["mode"], "");
        for (path, expected) in [("/help/tinymce", "/wiki/licenses"), ("/help/wysiwyg", "Tiptap")] {
            let reply = browser.send(None, Method::GET, path, None).await?;
            reply.status(StatusCode::OK);
            assert!(reply.text()?.contains(expected));
        }
        let licenses = browser.send(None, Method::GET, "/licenses", None).await?;
        licenses.status(StatusCode::OK);
        assert!(licenses.text()?.contains("OxShelf Editor JavaScript"));
        let original = browser.get(&ajax).await?.value()?;
        assert_eq!(original["html"], "<h2>Published text</h2>");
        assert_eq!(original["markdown"], "");
        assert!(original.get("book").is_none() && original.get("text").is_none());
        for (session, name) in [(ADMIN, "My"), (EDITOR, "Their")] {
            let saved = browser.send(Some(session), Method::PUT, &format!("{ajax}/save-draft"), Some(json!({
                "name":format!("{name} draft"), "html":format!("<h2>{name} draft contents</h2>"), "editor":"markdown",
            }))).await?.value()?;
            assert_eq!(saved["status"], "success");
            assert_eq!(saved["message"], "Draft saved at ");
            assert!(saved["timestamp"].is_u64());
        }
        let clean = browser.get(&format!("{page_path}/edit?editor=markdown-clean")).await?;
        assert!(clean.text()?.contains("My draft"));
        assert!(!clean.text()?.contains("Their draft"));
        let doc = browser.get(&format!("/ajax/pages/{}/doc", page.entity.key.id)).await?.value()?;
        assert!(doc["raw_markdown"].as_str().unwrap_or_default().contains("My draft contents"));
        assert!(!doc["raw_markdown"].as_str().unwrap_or_default().contains("Their draft contents"));
        let deleted = browser.send(Some(ADMIN), Method::DELETE, &draft_url, None).await?;
        deleted.status(StatusCode::OK);
        assert!(deleted.2.is_empty());
        assert!(f.repo.user_draft(&admin, page.entity.key.id).await?.is_none());
        assert!(f.repo.user_draft(&f.repo.user_context(other.id).await?, page.entity.key.id).await?.is_some());
        assert_eq!(f.repo.list_revisions(&admin, page.entity.key.id).await?.len(), 1);
        let row = browser.get("/permissions/form-row/book/4").await?;
        row.status(StatusCode::OK);
        assert!(row.text()?.contains("permissions[4]"));
        browser.send(Some(EDITOR), Method::GET, "/permissions/form-row/book/4", None).await?.status(StatusCode::FORBIDDEN);
        browser.send(Some(EDITOR), Method::DELETE, &ajax, None).await?.status(StatusCode::FORBIDDEN);
        browser.send(Some(ADMIN), Method::DELETE, &ajax, None).await?.status(StatusCode::NO_CONTENT);
        browser.get(&ajax).await?.status(StatusCode::NOT_FOUND);
        Ok(())
    }).await
}

#[tokio::test]
async fn copy_convert_and_diff_use_canonical_mounted_routes() -> Result {
    live(|f| async move {
        let admin = f.repo.user_context(1).await?;
        let book = f.repo.create_book(&admin, &container("Handbook")).await?;
        let chapter = f.repo.create_chapter(&admin, book.entity.key.id, &container("Topics")).await?;
        let page = f.repo.create_page(&admin, book.entity.key.id, Some(chapter.entity.key.id),
            &PageInput {name:Some("Start"), html:Some("<p>Some old words.</p>"), ..Default::default()}).await?;
        let other_book = f.repo.create_book(&admin, &container("Destination")).await?;
        let other_chapter = f.repo.create_chapter(&admin, book.entity.key.id, &container("Extras")).await?;
        f.repo.create_page(&admin, book.entity.key.id, None, &PageInput {name:Some("Direct"), ..Default::default()}).await?;
        let browser = Browser::new(&f, None, &[("DRAWIO","false")]).await?;
        let edit = browser.get("/books/handbook/page/start/edit").await?;
        edit.status(StatusCode::OK);
        let edit_props = crate::inertia_test::parse_props(edit.text()?).ok_or("expected Inertia props")?;
        assert_eq!(edit_props["app"]["drawioEnabled"], false);
        for (path, key, name) in [
            ("/books/handbook/copy", "book", "Handbook"),
            ("/books/handbook/chapter/topics/copy", "chapter", "Topics"),
            ("/books/handbook/page/start/copy", "page", "Start"),
        ] {
            let reply = browser.get(path).await?;
            reply.status(StatusCode::OK);
            let copy_page = crate::inertia_test::parse_page(reply.text()?).ok_or("expected Inertia Wiki/EntityCopy")?;
            assert_eq!(copy_page["component"], "Wiki/EntityCopy");
            assert_eq!(copy_page["props"][key]["name"], name);
        }
        browser.post("/books/handbook/page/start/copy", json!({"name":"Copied page","entity_selection":format!("chapter:{}", chapter.entity.key.id)})).await?.redirects("/books/handbook/page/copied-page")?;
        browser.post("/books/handbook/chapter/topics/copy", json!({"name":"Copied chapter","entity_selection":format!("book:{}", other_book.entity.key.id)})).await?.redirects("/books/destination/chapter/copied-chapter")?;
        browser.post("/books/handbook/copy", json!({"name":"Copied handbook"})).await?.redirects("/books/copied-handbook")?;
        browser.post("/books/handbook/chapter/topics/copy", json!({"entity_selection":format!("chapter:{}", chapter.entity.key.id)})).await?.redirects("/books/handbook/chapter/topics/copy")?;
        f.repo.update_page(&admin, page.entity.key.id, &PageInput {html:Some("<p>Some &lt;script&gt;literal&lt;/script&gt; words.</p>"), ..Default::default()}).await?;
        let revision = f.repo.list_revisions(&admin, page.entity.key.id).await?.first().ok_or("missing current revision")?.id;
        let diff_path = format!("/books/handbook/page/start/revisions/{revision}/changes");
        let diff = browser.get(&diff_path).await?;
        diff.status(StatusCode::OK);
        let diff_props = crate::inertia_test::parse_props(diff.text()?).ok_or("expected Inertia PageRevisionShow props")?;
        let diff_html = diff_props["diff"].as_str().ok_or("missing diff prop")?;
        assert!(diff_html.contains("<del class=\"diff") && diff_html.contains("<ins class=\"diff"));
        assert!(!diff_html.contains("<script>literal"));
        assert!(!diff.text()?.contains("<script>literal"));
        let invalid = format!("/books/handbook/page/direct/revisions/{revision}/changes");
        browser.get(&invalid).await?.status(StatusCode::NOT_FOUND);
        browser.post("/books/handbook/chapter/topics/convert-to-book", json!({})).await?.redirects("/books/topics")?;
        assert_eq!(f.repo.visible_page(&admin, page.entity.key.id).await?.ok_or("missing moved page")?.entity.chapter_id, None);
        browser.get("/books/topics/page/start").await?.status(StatusCode::OK);
        browser.post("/books/handbook/convert-to-shelf", json!({})).await?.redirects("/shelves/handbook")?;
        let shelf = browser.get("/shelves/handbook").await?;
        shelf.status(StatusCode::OK);
        assert!(shelf.text()?.contains("Handbook Pages") && shelf.text()?.contains("Extras"));
        assert!(f.repo.visible_entity(&admin, other_chapter.entity.key).await?.is_none());
        Ok(())
    }).await
}

#[tokio::test]
async fn editor_projects_raw_stored_html_and_keeps_csp_sources_safe() -> Result {
    live(|f| async move {
        let admin = f.repo.user_context(1).await?;
        let other = f.repo.create_user(&admin, &UserInput {
            name: "Previous editor", email: "previous-editor@example.test",
            password: Some("fixture-password"), role_ids: &[1],
        }).await?;
        let book = f.repo.create_book(&admin, &container("Handbook")).await?.entity;
        let page = f.repo.create_page(&admin, book.key.id, None, &PageInput {
            name: Some("Start"), html: Some("<h2>Published text</h2>"), editor: Some("wysiwyg"),
            ..Default::default()
        }).await?.entity;
        let raw = "<h2>Published text</h2><input value=\"legacy source\" type=\"text\">";
        sqlx::query(AssertSqlSafe(format!("UPDATE {} SET html=? WHERE page_id=?", f.table("entity_page_data"))))
            .bind(raw).bind(page.key.id).execute(&f.pool).await?;
        sqlx::query(AssertSqlSafe(format!("UPDATE {} SET updated_by=? WHERE id=?", f.table("entities"))))
            .bind(other.id).bind(page.key.id).execute(&f.pool).await?;
        let browser = Browser::new(&f, None, &[
            ("DRAWIO", "https://diagrams.example.test:8443/embed"),
            ("ALLOWED_IFRAME_SOURCES", "https://*.embed.example.test https://video.example.test:444 https://bad.test/a,default-src https://bad.test;object-src 'unsafe-inline' https://bad.test/\nscript-src"),
        ]).await?;
        let path = "/books/handbook/page/start";
        let stable = format!("{path}/edit?editor=markdown-stable");
        let view = browser.get(&stable).await?;
        view.status(StatusCode::OK);
        let view_props = crate::inertia_test::parse_props(view.text()?).ok_or("expected Inertia props")?;
        assert_eq!(view_props["screen"]["mode"], "markdown");
        assert!(!view.text()?.contains("legacy source"));
        let policy = view.1.get(header::CONTENT_SECURITY_POLICY).ok_or("missing CSP")?.to_str()?;
        assert_eq!(policy.split("; ").find(|rule| rule.starts_with("frame-src ")),
            Some("frame-src 'self' about: https://diagrams.example.test:8443 https://*.embed.example.test https://video.example.test:444"));
        assert_eq!(policy.matches("; object-src").count(), 1);
        for directive in ["frame-src ", "script-src "] {
            let rule = policy.split("; ").find(|rule| rule.starts_with(directive))
                .ok_or("missing expected CSP directive")?;
            assert!(!rule.contains("bad.test") && !rule.contains("unsafe-inline"), "{rule}");
        }

        let html_editor = browser.get(&format!("{path}/edit?editor=wysiwyg")).await?;
        html_editor.status(StatusCode::OK);
        assert!(!html_editor.text()?.contains("legacy source"));
        assert!(!browser.get(path).await?.text()?.contains("legacy source"));

        let ajax = format!("/ajax/page/{}", page.key.id);
        let referer = format!("https://example.test/wiki{stable}");
        let published = browser.send_with_referer(Some(ADMIN), Method::GET, &ajax, None, Some(&referer)).await?.value()?;
        assert_eq!(published["html"], raw);
        assert_eq!(published["markdown"], "");

        browser.send(Some(ADMIN), Method::PUT, &format!("{ajax}/save-draft"), Some(json!({
            "name": "Draft title", "markdown": "## Draft source",
        }))).await?.status(StatusCode::OK);
        let overlay = browser.get(&stable).await?;
        assert!(overlay.text()?.contains("Draft title"));
        assert!(!overlay.text()?.contains("legacy source"));
        // Without a Referer or query string, AJAX discard still recovers the session's active editor.
        let no_referer = browser.send(Some(ADMIN), Method::GET, &ajax, None).await?.value()?;
        assert_eq!(no_referer["html"], raw);
        assert_eq!(no_referer["markdown"], "");
        // Returning to an HTML-based editor clears the markdown-stable override so discard purifies again.
        browser.get(&format!("{path}/edit")).await?.status(StatusCode::OK);
        let purified = browser.send(Some(ADMIN), Method::GET, &ajax, None).await?.value()?;
        assert!(!purified["html"].as_str().unwrap_or_default().contains("legacy source"));
        // Even with non-empty published Markdown, AJAX discard filters stored HTML directly
        // instead of regenerating HTML from Markdown.
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {} SET html=?,markdown=? WHERE page_id=?",
            f.table("entity_page_data")
        )))
        .bind("<p>Stored published HTML</p><input value=\"legacy source\" type=\"text\">")
        .bind("## Markdown that must not replace stored HTML")
        .bind(page.key.id)
        .execute(&f.pool)
        .await?;
        let mixed = browser.send(Some(ADMIN), Method::GET, &ajax, None).await?.value()?;
        assert!(mixed["html"].as_str().unwrap_or_default().contains("Stored published HTML"));
        assert!(!mixed["html"].as_str().unwrap_or_default().contains("legacy source"));
        assert!(!mixed["html"].as_str().unwrap_or_default().contains("Markdown that must not replace"));
        assert_eq!(mixed["markdown"], "## Markdown that must not replace stored HTML");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {} SET html=?,markdown='' WHERE page_id=?",
            f.table("entity_page_data")
        )))
        .bind(raw)
        .bind(page.key.id)
        .execute(&f.pool)
        .await?;
        assert_eq!(browser.get(&format!("{ajax}?editor=markdown-stable")).await?.value()?["html"], raw);
        assert_eq!(f.repo.page(page.key.id).await?.ok_or("missing page")?.html, raw);
        Ok(())
    }).await
}

#[tokio::test]
async fn unsaved_editors_are_read_only_then_persisted_drafts_enable_media_and_editor_switches() -> Result {
    live(|f| async move {
        let admin = f.repo.user_context(1).await?;
        let book = f.repo.create_book(&admin, &container("Handbook")).await?.entity;
        f.repo
            .create_chapter(&admin, book.key.id, &container("Section"))
            .await?;
        let browser = Browser::new(
            &f,
            None,
            &[("DRAWIO", "true"), ("STORAGE_TYPE", "local_secure_restricted")],
        )
        .await?;
        let direct = "/books/handbook/create-page";
        let in_chapter = "/books/handbook/chapter/section/create-page";
        for path in [direct, in_chapter] {
            let new_page = browser.get(path).await?;
            new_page.status(StatusCode::OK);
            let new_inertia =
                crate::inertia_test::parse_page(new_page.text()?).ok_or("expected Inertia PageCreate")?;
            assert_eq!(new_inertia["component"], "Wiki/PageCreate");
            assert_eq!(new_inertia["props"]["screen"]["action"], format!("/wiki{path}"));
            assert!(new_inertia["props"]["screen"]["id"].is_null());
            let md_page = browser.get(&format!("{path}?editor=markdown-clean")).await?;
            md_page.status(StatusCode::OK);
            let md_props = crate::inertia_test::parse_props(md_page.text()?)
                .ok_or("expected Inertia PageCreate props")?;
            assert_eq!(md_props["screen"]["editor"], "markdown");
        }
        let pages = f.table("entity_page_data");
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {pages}")))
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(count, 0);
        // Switching editors after typing persists the draft and converts the typed content.
        let switched = browser
            .post(
                direct,
                json!({
                    "name": "Typed before switch",
                    "editor": "wysiwyg2024",
                    "html": "<h2>Keep these edits</h2>",
                    "switch_editor": "markdown-clean",
                }),
            )
            .await?;
        switched.status(StatusCode::FOUND);
        let switch_loc = switched
            .1
            .get(header::LOCATION)
            .ok_or("missing switch location")?
            .to_str()?;
        assert!(
            switch_loc.starts_with("/wiki/books/handbook/draft/")
                && switch_loc.ends_with("?editor=markdown-clean"),
            "{switch_loc}"
        );
        let switched_draft = browser
            .get(switch_loc.strip_prefix("/wiki").ok_or("missing mount")?)
            .await?;
        switched_draft.status(StatusCode::OK);
        let switched_html = switched_draft.text()?;
        let switched_props =
            crate::inertia_test::parse_props(switched_html).ok_or("expected Inertia PageEdit props")?;
        assert_eq!(switched_props["screen"]["name"], "Typed before switch");
        assert_eq!(switched_props["screen"]["mode"], "markdown");
        let saved = browser.post(in_chapter, json!({
            "name": "Draft with drawing", "editor": "markdown", "markdown": "# Draft body", "save_draft": "1",
        })).await?;
        saved.status(StatusCode::FOUND);
        let location = saved
            .1
            .get(header::LOCATION)
            .ok_or("missing draft location")?
            .to_str()?;
        let id: u64 = location
            .strip_prefix("/wiki/books/handbook/draft/")
            .ok_or("not a draft route")?
            .parse()?;
        assert!(id > 0);
        let draft = browser
            .get(location.strip_prefix("/wiki").ok_or("missing mount")?)
            .await?;
        draft.status(StatusCode::OK);
        let html = draft.text()?;
        let draft_page = crate::inertia_test::parse_page(html).ok_or("expected Inertia PageEdit")?;
        assert_eq!(draft_page["component"], "Wiki/PageEdit");
        assert_eq!(draft_page["props"]["screen"]["id"], id);
        assert_eq!(draft_page["props"]["app"]["drawioEnabled"], true);
        assert!(!html.contains("/libs/tinymce/"));
        let png = Image::create(32, 24)?.to_png()?.into_bytes();
        let image = browser
            .post(
                "/images/drawio",
                json!({
                    "image": format!("data:image/png;base64,{}", STANDARD.encode(png)), "uploaded_to": id,
                }),
            )
            .await?
            .value()?;
        assert_eq!(image["uploaded_to"], id);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn conversion_clones_a_restricted_cover_and_retains_a_max_length_book_name() -> Result {
    live(|f| async move {
        let admin = f.repo.user_context(1).await?;
        let role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Shelf reader",
                    permissions: &[Permission::BookshelfViewAll],
                    ..Default::default()
                },
            )
            .await?;
        let reader = f
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Shelf reader",
                    email: "shelf-reader@example.test",
                    password: Some("fixture-password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        let name = "é".repeat(191);
        let book = f.repo.create_book(&admin, &container(&name)).await?.entity;
        f.repo
            .create_page(
                &admin,
                book.key.id,
                None,
                &PageInput {
                    name: Some("Direct"),
                    ..Default::default()
                },
            )
            .await?;
        PermissionsUpdater::new(&f.repo)
            .update_entity_permissions(
                &admin,
                book.key,
                &[EntityPermissionRule {
                    role_id: role.id,
                    ..Default::default()
                }],
                None,
            )
            .await?;

        let browser = Browser::new(
            &f,
            Some(reader.id),
            &[("STORAGE_TYPE", "local_secure_restricted")],
        )
        .await?;
        let path = "/uploads/images/cover_book/cover.png";
        let disk_path = browser
            ._state
            .path()
            .join("storage")
            .join(path.trim_start_matches('/'));
        std::fs::create_dir_all(disk_path.parent().ok_or("no parent")?)?;
        std::fs::write(&disk_path, Image::create(220, 180)?.to_png()?.into_bytes())?;
        let images = f.table("images");
        let cover = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {images} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at)
             VALUES ('cover.png',?,?,'cover_book',?,1,1,NOW(),NOW())"
        )))
        .bind(path)
        .bind(format!("https://example.test/wiki{path}"))
        .bind(book.key.id)
        .execute(&f.pool)
        .await?
        .last_insert_id();
        let containers = f.table("entity_container_data");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {containers} SET image_id=? WHERE entity_id=? AND entity_type='book'"
        )))
        .bind(cover)
        .bind(book.key.id)
        .execute(&f.pool)
        .await?;

        let book_path = format!("/books/{}", book.slug);
        let reply = browser
            .post(&format!("{book_path}/convert-to-shelf"), json!({}))
            .await?;
        reply.status(StatusCode::FOUND);
        let location = reply
            .1
            .get(header::LOCATION)
            .ok_or("missing converted shelf")?
            .to_str()?;
        let shelf = location.strip_prefix("/wiki").ok_or("missing mount")?;
        // Conversion copies book overrides. Grant the reader shelf access only.
        let shelf_entity = f
            .repo
            .visible_by_slug(
                &admin,
                oxshelf_core::models::EntityType::Shelf,
                shelf.trim_start_matches("/shelves/"),
                None,
            )
            .await?
            .ok_or("missing shelf")?;
        PermissionsUpdater::new(&f.repo)
            .update_entity_permissions(
                &admin,
                shelf_entity.key,
                &[EntityPermissionRule {
                    role_id: role.id,
                    view: true,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        browser
            .send(Some(EDITOR), Method::GET, shelf, None)
            .await?
            .status(StatusCode::OK);
        browser
            .send(Some(EDITOR), Method::GET, &book_path, None)
            .await?
            .status(StatusCode::NOT_FOUND);
        browser
            .send(Some(EDITOR), Method::GET, path, None)
            .await?
            .status(StatusCode::NOT_FOUND);
        let (new_id, new_path, owner, kind): (u32, String, u64, String) =
            sqlx::query_as(AssertSqlSafe(format!(
            "SELECT i.id,i.path,i.uploaded_to,i.type FROM {images} i JOIN {containers} c ON i.id=c.image_id
             WHERE c.entity_id=? AND c.entity_type='bookshelf'"
        )))
            .bind(shelf_entity.key.id)
            .fetch_one(&f.pool)
            .await?;
        assert_ne!(u64::from(new_id), cover);
        assert_ne!(new_path, path);
        assert_eq!((owner, kind.as_str()), (shelf_entity.key.id, "cover_bookshelf"));
        browser
            .send(Some(EDITOR), Method::GET, &new_path, None)
            .await?
            .status(StatusCode::OK);
        let (folder, filename) = new_path.rsplit_once('/').ok_or("missing file name")?;
        browser
            .send(
                Some(EDITOR),
                Method::GET,
                &format!("{folder}/thumbs-150-150/{filename}"),
                None,
            )
            .await?
            .status(StatusCode::OK);
        let retained = f.repo.book(book.key.id).await?.ok_or("missing retained book")?;
        assert_eq!(retained.entity.name, format!("{} Pages", "é".repeat(185)));
        assert_eq!(retained.data.image_id.map(u64::from), Some(cover));

        // Copying a covered book and converting that copy also creates an independent shelf cover,
        // both when the copy retains direct pages and when it has none (shared-cover fallback).
        let copy_path = format!("/books/{}/copy", retained.entity.slug);
        for (copy_name, strip_pages) in [
            ("Copied Covered Book", false),
            ("Copied Empty Covered Book", true),
        ] {
            let copy_resp = browser
                .post(&copy_path, json!({"name": copy_name}))
                .await?;
            copy_resp.status(StatusCode::FOUND);
            let copied_slug = copy_resp
                .1
                .get(header::LOCATION)
                .ok_or("missing copy location")?
                .to_str()?
                .strip_prefix("/wiki/books/")
                .ok_or("not a book copy")?;
            if strip_pages {
                let copied_book = f
                    .repo
                    .visible_by_slug(
                        &admin,
                        oxshelf_core::models::EntityType::Book,
                        copied_slug,
                        None,
                    )
                    .await?
                    .ok_or("missing copied book")?;
                let entities = f.table("entities");
                sqlx::query(AssertSqlSafe(format!(
                    "DELETE FROM {entities} WHERE type='page' AND book_id=?"
                )))
                .bind(copied_book.key.id)
                .execute(&f.pool)
                .await?;
            }
            let copied_convert = browser
                .post(&format!("/books/{copied_slug}/convert-to-shelf"), json!({}))
                .await?;
            copied_convert.status(StatusCode::FOUND);
            let copied_shelf_slug = copied_convert
                .1
                .get(header::LOCATION)
                .ok_or("missing copied shelf location")?
                .to_str()?
                .strip_prefix("/wiki/shelves/")
                .ok_or("not a shelf")?;
            let copied_shelf = f
                .repo
                .visible_by_slug(
                    &admin,
                    oxshelf_core::models::EntityType::Shelf,
                    copied_shelf_slug,
                    None,
                )
                .await?
                .ok_or("missing copied shelf")?;
            PermissionsUpdater::new(&f.repo)
                .update_entity_permissions(
                    &admin,
                    copied_shelf.key,
                    &[EntityPermissionRule {
                        role_id: role.id,
                        view: true,
                        ..Default::default()
                    }],
                    None,
                )
                .await?;
            let (copy_cover_id, copy_cover_path, copy_cover_owner, copy_cover_kind): (u32, String, u64, String) =
                sqlx::query_as(AssertSqlSafe(format!(
                "SELECT i.id,i.path,i.uploaded_to,i.type FROM {images} i JOIN {containers} c ON i.id=c.image_id
                 WHERE c.entity_id=? AND c.entity_type='bookshelf'"
            )))
                .bind(copied_shelf.key.id)
                .fetch_one(&f.pool)
                .await?;
            assert_ne!(u64::from(copy_cover_id), cover);
            assert_ne!(copy_cover_path, path);
            assert_eq!(
                (copy_cover_owner, copy_cover_kind.as_str()),
                (copied_shelf.key.id, "cover_bookshelf")
            );
            browser
                .send(Some(EDITOR), Method::GET, &copy_cover_path, None)
                .await?
                .status(StatusCode::OK);
        }
        // The original cover row remains owned by the original retained book.
        let (orig_owner, orig_kind): (u64, String) = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT uploaded_to,type FROM {images} WHERE id=?"
        )))
        .bind(cover)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!((orig_owner, orig_kind.as_str()), (book.key.id, "cover_book"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn copy_form_rejects_names_longer_than_191_characters_at_the_field() -> Result {
    live(|f| async move {
        let admin = f.repo.user_context(1).await?;
        f.repo.create_book(&admin, &container("Handbook")).await?;
        let browser = Browser::new(&f, None, &[]).await?;
        let path = "/books/handbook/copy";
        let form = browser.get(path).await?;
        form.status(StatusCode::OK);
        let form_page = crate::inertia_test::parse_page(form.text()?).ok_or("expected Inertia EntityCopy")?;
        assert_eq!(form_page["component"], "Wiki/EntityCopy");
        browser
            .post(path, json!({"name": "é".repeat(192)}))
            .await?
            .redirects(path)?;
        let error = browser.get(path).await?;
        error.status(StatusCode::OK);
        assert!(error.text()?.contains("Enter a name of at most 191 characters."));
        Ok(())
    })
    .await
}
