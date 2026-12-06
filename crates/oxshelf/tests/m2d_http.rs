//! Editor, AJAX, copy, conversion and revision routes against live MariaDB.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use std::path::Path;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{HeaderMap, Method, StatusCode, header},
};
use common::{Fixture, Result, live};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_core::{
    config::OxShelfConfig, entities::ContainerInput, permissions::Permission, revisions::PageInput,
    roles::RoleInput, users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tower::ServiceExt;

const SOURCE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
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

impl Browser {
    async fn new(fixture: &Fixture, editor: Option<u32>, options: &[(&str, &str)]) -> Result<Self> {
        let state = tempfile::tempdir()?;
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
        let router = web_router(WebApp::new(
            config,
            fixture.repo.clone(),
            services,
            Path::new(SOURCE),
        )?);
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
        let mut req = Request::builder().method(method).uri(format!("/wiki{path}"));
        if let Some(session) = session {
            req = req
                .header(header::COOKIE, format!("oxshelf_session={session}"))
                .header("X-CSRF-TOKEN", TOKEN);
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

        for (name, component) in [("wysiwyg", "wysiwyg-editor-tinymce"), ("wysiwyg2024", "wysiwyg-editor"), ("markdown", "markdown-editor")] {
            let response = browser.get(&format!("{page_path}/edit?editor={name}")).await?;
            response.status(StatusCode::OK);
            let html = response.text()?;
            assert!(html.contains(&format!("component=\"{component}\"")), "{name}");
            assert!(html.contains(&format!("name=\"editor\" value=\"{name}\"")), "{name}");
            assert_eq!(html.contains("/wiki/libs/tinymce/tinymce.min.js"), name == "wysiwyg");
            assert!(html.contains("drawio-url=\"https://diagrams.example.test:8443/embed?q=a&amp;b=c\""), "{name}");
            let policy = response.1.get(header::CONTENT_SECURITY_POLICY).ok_or("no CSP")?.to_str()?;
            assert!(policy.contains("frame-src 'self' about: https://diagrams.example.test:8443"), "{policy}");
        }
        browser.get("/libs/tinymce/tinymce.min.js").await?.status(StatusCode::OK);
        let stable = browser.get(&format!("{page_path}/edit?editor=markdown-stable")).await?;
        assert!(stable.text()?.contains("&lt;h2&gt;Published text&lt;/h2&gt;"));
        let clean = browser.get(&format!("{page_path}/edit?editor=markdown-clean")).await?;
        assert!(clean.text()?.contains("## Published text"));
        let gated = browser.send(Some(EDITOR), Method::GET, &format!("{page_path}/edit?editor=markdown-clean"), None).await?;
        gated.status(StatusCode::OK);
        assert!(gated.text()?.contains("component=\"wysiwyg-editor-tinymce\""));
        assert!(!gated.text()?.contains("## Published text"));

        for (path, expected) in [("/help/tinymce", "/wiki/libs/tinymce/license.txt"), ("/help/wysiwyg", "https://lexical.dev/")] {
            let reply = browser.send(None, Method::GET, path, None).await?;
            reply.status(StatusCode::OK);
            assert!(reply.text()?.contains(expected));
        }
        let licenses = browser.send(None, Method::GET, "/licenses", None).await?;
        licenses.status(StatusCode::OK);
        assert!(licenses.text()?.contains("Meta Platforms"));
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
        assert!(clean.text()?.contains("## My draft contents"));
        assert!(!clean.text()?.contains("## Their draft contents"));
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
        assert!(!edit.text()?.contains("drawio-url="));
        for (path, name) in [
            ("/books/handbook/copy", "Handbook"),
            ("/books/handbook/chapter/topics/copy", "Topics"),
            ("/books/handbook/page/start/copy", "Start"),
        ] {
            let reply = browser.get(path).await?;
            reply.status(StatusCode::OK);
            assert!(reply.text()?.contains(&format!("value=\"{name}\"")));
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
        assert!(diff.text()?.contains("class=\"diffdel\">old ") && diff.text()?.contains("class=\"diffins\""));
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
