//! Live editor HTTP and Chromium integration coverage, mounted at /docs.

use oxshelf::{Services, WebApp};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    api_tokens::ApiTokenRepo,
    auth::UserContext,
    config::OxShelfConfig,
    db::{DbKind, DbPool, Sql},
    doc::PageDocPublishInput,
    entities::ContainerInput,
    models::{Entity, EntityKey, Page},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    references::ReferenceUpdater,
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::SearchIndex,
    users::UserInput,
};
use reqwest::{Client, Method, StatusCode, header};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

struct Wiki {
    pool: DbPool,
    _app: Arc<WebApp>,
    repo: Repository,
    admin: UserContext,
    book: Entity,
    base: String,
    cookie: String,
    sessions: FileSessions,
    client: Client,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    _tmp: tempfile::TempDir,
}

impl Drop for Wiki {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Wiki {
    async fn new(strict: bool) -> Result<Self> {
        Self::new_with_options(strict, &[]).await
    }

    async fn new_with_options(strict: bool, extra: &[(&str, &str)]) -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let pool = DbPool::connect(
            DbKind::Sqlite,
            &format!("sqlite://{}/wave3.db?mode=rwc", tmp.path().display()),
            4,
        )
        .await?;
        let prefix = TablePrefix::new("wave3_")?;
        schema::migrate_db(&pool, &prefix).await?;
        let users = prefix.quoted_table(DbKind::Sqlite, "users");
        pool.acquire()
            .await?
            .execute(
                Sql::new(sqlx::AssertSqlSafe(format!(
                    "UPDATE {users} SET password=? WHERE id=1"
                )))
                .bind(bcrypt::hash("fixture-only password", 4)?.as_str()),
            )
            .await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}/docs", listener.local_addr()?);
        let mut options = vec![
            ("APP_ENV", "testing"),
            ("APP_URL", &base),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
        ];
        if strict {
            options.push(("ALLOWED_STYLE_SOURCES", ""));
        }
        options.extend_from_slice(extra);
        let config = OxShelfConfig::from_pairs(options)?;
        let root = Path::new(ROOT);
        let mut services = Services::load(&config, root).map_err(|error| error.to_string())?;
        let sessions_path = tmp.path().join("sessions");
        let sessions = FileSessions::new(&sessions_path, Duration::from_secs(3600));
        services.sessions = Box::new(FileSessions::new(&sessions_path, Duration::from_secs(3600)));
        let repo = Repository::new(pool.clone(), prefix)
            .with_auth_options(&config)
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::from_config(&config));
        let admin = repo.user_context(1).await?;
        let book = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Editor Manual",
                    ..Default::default()
                },
            )
            .await?
            .entity;
        let cookie = config.session_cookie_name().to_owned();
        let app = Arc::new(WebApp::new(config, repo.clone(), services, tmp.path())?);
        let server = tokio::spawn(axum::serve(listener, app.manual_queue_router()).into_future());
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let wiki = Self {
            pool,
            _app: app,
            repo,
            admin,
            book,
            base,
            cookie,
            sessions,
            client,
            server,
            _tmp: tmp,
        };
        wiki.sign_in(1, SESSION).await?;
        Ok(wiki)
    }

    async fn sign_in(&self, user: u32, session: &str) -> Result {
        let actor = self
            .repo
            .session_user(user)
            .await?
            .ok_or("missing fixture user")?;
        self.sessions.write(
            session,
            &serde_json::to_vec(&json!({
                "csrf": CSRF, "user_id":user, "fingerprint":actor.session_fingerprint(CSRF.as_bytes()),
                "flash":{}, "old":{}, "errors":{}
            }))?,
        )?;
        Ok(())
    }

    async fn account(&self, edit: bool) -> Result<(u32, u32)> {
        let mut permissions = vec![
            Permission::BookViewAll,
            Permission::ChapterViewAll,
            Permission::PageViewAll,
        ];
        if edit {
            permissions.extend([Permission::PageUpdateAll, Permission::AccessApi]);
        }
        let label = if edit { "Editor" } else { "Reader" };
        self.account_with(label, &permissions).await
    }

    async fn account_with(&self, label: &str, permissions: &[Permission]) -> Result<(u32, u32)> {
        let role = self
            .repo
            .create_role(
                &self.admin,
                &RoleInput {
                    name: label,
                    permissions,
                    ..Default::default()
                },
            )
            .await?;
        let user = self
            .repo
            .create_user(
                &self.admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: &format!("{}@example.test", label.replace(' ', "-")),
                    password: Some("fixture-only password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        Ok((user.id, role.id))
    }

    async fn hide(&self, key: EntityKey, role_id: u32) -> Result {
        PermissionsUpdater::new(&self.repo)
            .update_entity_permissions(
                &self.admin,
                key,
                &[EntityPermissionRule {
                    role_id,
                    view: false,
                    create: false,
                    update: false,
                    delete: false,
                }],
                None,
            )
            .await?;
        Ok(())
    }

    async fn page(&self, name: &str, editor: &str, html: &str, markdown: Option<&str>) -> Result<Page> {
        Ok(self
            .repo
            .create_page(
                &self.admin,
                self.book.key.id,
                None,
                &PageInput {
                    name: Some(name),
                    editor: Some(editor),
                    html: Some(html),
                    markdown,
                    ..Default::default()
                },
            )
            .await?)
    }

    fn path(&self, page: &Page) -> String {
        format!("/books/{}/page/{}", self.book.slug, page.entity.slug)
    }

    async fn template(&self, book: u64, name: &str, html: &str, markdown: Option<&str>) -> Result<Page> {
        Ok(self
            .repo
            .create_page(
                &self.admin,
                book,
                None,
                &PageInput {
                    name: Some(name),
                    editor: Some(if markdown.is_some() { "markdown" } else { "wysiwyg" }),
                    template: Some(true),
                    html: Some(html),
                    markdown,
                    ..Default::default()
                },
            )
            .await?)
    }

    async fn reader_attachment(&self, page: u64) -> Result<u32> {
        use oxshelf_core::{
            attachments::{AttachmentService, AttachmentUpload},
            media::MediaStorage,
        };
        let disks = MediaStorage::new(
            &OxShelfConfig::from_pairs([("APP_ENV", "testing")])?,
            self._tmp.path(),
        )?;
        let service = AttachmentService::new(&self.repo, &disks);
        for n in 1..=25 {
            service
                .link(
                    &self.admin,
                    page,
                    &format!("Reader attachment {n:02}"),
                    "https://example.test/guide",
                )
                .await?;
        }
        let bytes = b"Reader attachment download";
        let mut file = tempfile::tempfile()?;
        use std::io::{Seek as _, Write as _};
        file.write_all(bytes)?;
        file.rewind()?;
        let row = service
            .upload(
                &self.admin,
                page,
                AttachmentUpload {
                    name: "Reader attachment 26.txt".into(),
                    file: tokio::fs::File::from_std(file),
                    len: bytes.len() as u64,
                },
            )
            .await?;
        for (name, url) in [
            ("Reader http link", "http://http.example.test/doc"),
            ("Reader https link", "https://https.example.test/doc"),
            ("Reader mailto link", "mailto:docs@example.test"),
            ("Reader tel link", "tel:+3212345678"),
            ("Reader sftp link", "sftp://sftp.example.test/file"),
            ("Reader ftp link", "ftp://files.example.test/manual.pdf"),
            ("Reader nntp link", "nntp://news.example.test/group"),
            ("Reader news link", "news:comp.lang.rust"),
        ] {
            service.link(&self.admin, page, name, url).await?;
        }
        Ok(row.id)
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        session: Option<&str>,
        csrf: bool,
    ) -> Result<reqwest::Response> {
        let mut req = self.client.request(method, format!("{}{path}", self.base));
        if let Some(session) = session {
            req = req.header("cookie", format!("{}={session}", self.cookie));
        }
        if csrf {
            req = req.header("x-csrf-token", CSRF);
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        Ok(req.send().await?)
    }

    async fn editor(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        status: StatusCode,
    ) -> Result<Value> {
        let res = self.request(method, path, body, Some(SESSION), true).await?;
        assert!(res.headers()["cache-control"].to_str()?.contains("no-store"));
        let actual = res.status();
        let body = res.text().await?;
        assert_eq!(actual, status, "{path}: {body}");
        Ok(serde_json::from_str(&body)?)
    }

    async fn token(&self) -> Result<String> {
        let token = ApiTokenRepo::new(&self.repo)
            .create(&self.admin, self.admin.id(), "Editor test", None)
            .await?;
        Ok(format!("Token {}:{}", token.token.token_id, token.secret))
    }

    async fn rest_write(&self, id: u64) -> Result {
        let (writer, _) = self.account(true).await?;
        let token = ApiTokenRepo::new(&self.repo)
            .create(&self.admin, writer, "Competing writer", None)
            .await?;
        let auth = format!("Token {}:{}", token.token.token_id, token.secret);
        let response = self
            .client
            .put(format!("{}/api/pages/{id}", self.base))
            .header("authorization", auth)
            .json(&json!({"html":"<p>Competing REST update</p>"}))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{}", response.text().await?);
        Ok(())
    }
}

fn route(page: &Page) -> String {
    format!("/ajax/pages/{}/doc", page.entity.key.id)
}

fn document(body: &str) -> Value {
    json!({"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":body}]}]})
}

fn edit(state: &Value, content: Value) -> Value {
    json!({
        "name": state["name"],
        "expected_revision_count": state["revision_count"],
        "expected_draft_generation": state["draft_generation"],
        "doc": content,
    })
}

#[tokio::test]
async fn block_editor_http_drafts_csrf_validation_and_conflicts() -> Result {
    let wiki = Wiki::new(true).await?;
    let page = wiki
        .page("Normal page", "wysiwyg", "<p>Public version</p>", None)
        .await?;
    let doc = route(&page);
    let draft = format!("{doc}-draft");
    let publish = format!("{doc}-publish");
    let opened = wiki.editor(Method::GET, &doc, None, StatusCode::OK).await?;
    assert_eq!(opened["page_url"], format!("/docs{}", wiki.path(&page)));
    assert_eq!(opened["edit_url"], format!("/docs{}/edit", wiki.path(&page)));
    let body = edit(&opened, document("Private version"));
    for (method, path) in [
        (Method::POST, &draft),
        (Method::POST, &publish),
        (Method::DELETE, &draft),
    ] {
        let res = wiki
            .request(method, path, Some(body.clone()), Some(SESSION), false)
            .await?;
        assert_eq!(res.status().as_u16(), 419);
        assert!(res.headers()["cache-control"].to_str()?.contains("no-store"));
    }
    let invalid = wiki
        .editor(
            Method::POST,
            &draft,
            Some(edit(&opened, json!({"type":"doc","attrs":{"bad":true}}))),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await?;
    assert_eq!(invalid["code"], "validation_error");
    assert_eq!(invalid["path"], "$");
    let saved = wiki
        .editor(Method::POST, &draft, Some(body.clone()), StatusCode::OK)
        .await?;
    assert_eq!(saved["revision_count"], opened["revision_count"]);
    let reloaded = wiki.editor(Method::GET, &doc, None, StatusCode::OK).await?;
    assert_eq!(reloaded["has_private_draft"], true);
    assert_eq!(reloaded["doc"], document("Private version"));
    let html = wiki
        .request(Method::GET, &wiki.path(&page), None, Some(SESSION), false)
        .await?
        .text()
        .await?;
    assert!(html.contains("Public version"));
    assert!(!html.contains("Private version"));
    let old = wiki
        .editor(Method::POST, &draft, Some(body), StatusCode::CONFLICT)
        .await?;
    assert_eq!(old["code"], "draft_generation_conflict");
    assert_eq!(old["draft_generation"], saved["draft_generation"]);
    wiki.rest_write(page.entity.key.id).await?;
    let stale = wiki
        .editor(
            Method::POST,
            &publish,
            Some(edit(&reloaded, document("Not published"))),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(stale["code"], "stale_draft_conflict");
    let stale_state = wiki.editor(Method::GET, &doc, None, StatusCode::OK).await?;
    assert_eq!(stale_state["private_draft_stale"], true);
    let bad_discard = wiki
        .editor(
            Method::DELETE,
            &draft,
            Some(json!({"expected_draft_generation":0})),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(bad_discard["code"], "draft_generation_conflict");
    let discard = wiki
        .editor(
            Method::DELETE,
            &draft,
            Some(json!({"expected_draft_generation":stale["draft_generation"]})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(discard["discarded"], true);
    assert_eq!(discard["page"]["private_draft_stale"], false);
    assert_eq!(discard["page"]["doc"], document("Competing REST update"));
    let revision = wiki
        .editor(
            Method::POST,
            &publish,
            Some(edit(&reloaded, document("Not published"))),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(revision["code"], "revision_conflict");
    let fresh = &discard["page"];
    let related = wiki
        .page("Related", "wysiwyg", "<p>Included fixture</p>", None)
        .await?;
    let projection = json!({"type":"doc","content":[
        {"type":"heading","attrs":{"level":2},"content":[{"type":"text","text":"Published"}]},
        {"type":"paragraph","content":[{"type":"wikilink","attrs":{"target":"Related","label":"See related"}}]},
        {"type":"paragraph","content":[{"type":"includeTag","attrs":{"target":format!("{{{{@{}}}}}", related.entity.key.id)}}]}
    ]});
    let result = wiki
        .editor(
            Method::POST,
            &publish,
            Some(edit(fresh, projection)),
            StatusCode::OK,
        )
        .await?;
    let html = result["html"].as_str().unwrap_or_default();
    assert!(html.contains("Published"));
    assert!(html.contains("Included fixture"), "{html}");
    assert!(
        html.contains("ox-wikilink") && html.contains("See related"),
        "{html}"
    );
    assert_eq!(result["draft"], false);
    Ok(())
}

#[tokio::test]
async fn editor_permission_and_hierarchy_for_documents_and_pickers() -> Result {
    let wiki = Wiki::new(true).await?;
    let page = wiki
        .page("Visible child", "wysiwyg", "<p>Visible</p>", None)
        .await?;
    let parent = wiki
        .page("Protected ancestor", "wysiwyg", "<p>Private</p>", None)
        .await?;
    wiki.repo
        .set_page_parent(&wiki.admin, page.entity.key.id, Some(parent.entity.key.id))
        .await?;
    let doc = route(&page);
    let (reader, _) = wiki.account(false).await?;
    let (editor, role) = wiki.account(true).await?;
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    assert_eq!(
        wiki.request(Method::GET, &doc, None, None, false).await?.status(),
        StatusCode::FORBIDDEN
    );
    wiki.sign_in(reader, OTHER).await?;
    for path in [
        &doc,
        "/ajax/editor/mentions?q=Jane",
        "/ajax/editor/wikilinks?q=Visible",
    ] {
        assert_eq!(
            wiki.request(Method::GET, path, None, Some(OTHER), false)
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    wiki.sign_in(editor, OTHER).await?;
    let get = |path| wiki.request(Method::GET, path, None, Some(OTHER), false);
    assert_eq!(get(&doc).await?.status(), StatusCode::OK);
    let mention = get("/ajax/editor/mentions?q=Jane").await?;
    assert!(mention.headers()["cache-control"].to_str()?.contains("no-store"));
    assert_eq!(
        mention.json::<Value>().await?["items"][0]["name"],
        "Jane Van Placeholder"
    );
    let picker = "/ajax/editor/wikilinks?q=Visible";
    let items = get(picker).await?;
    assert!(items.headers()["cache-control"].to_str()?.contains("no-store"));
    assert_eq!(items.json::<Value>().await?["items"][0]["name"], "Visible child");
    // Round 15, 16 & 17 Findings: pages whose title cannot pass doc validation
    // (such as containing `&`) must be excluded from the wikilink picker AND
    // must not crowd valid matches out of the 20-item result cap even when an
    // entire 64-row SQL batch precedes the valid match.
    for i in 1..=64 {
        let _ = wiki
            .page(&format!("Research & {i:02}"), "wysiwyg", "<p>Ampersand</p>", None)
            .await?;
    }
    let _clean_page = wiki
        .page("Research Guide", "wysiwyg", "<p>Clean</p>", None)
        .await?;
    let research_items = get("/ajax/editor/wikilinks?q=Research")
        .await?
        .json::<Value>()
        .await?["items"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !research_items
            .iter()
            .any(|item| item["name"].as_str().is_some_and(|n| n.contains('&'))),
        "wikilink picker must omit titles rejected by doc validation: {research_items:?}"
    );
    assert!(
        research_items.iter().any(|item| item["name"] == "Research Guide"),
        "wikilink picker must still offer valid matches past 21 invalid titles: {research_items:?}"
    );
    wiki.hide(parent.entity.key, role).await?;
    assert_eq!(get(&doc).await?.status(), StatusCode::NOT_FOUND);
    assert_eq!(get(picker).await?.json::<Value>().await?["items"], json!([]));
    wiki.hide(wiki.book.key, role).await?;
    assert_eq!(get(&route(&parent)).await?.status(), StatusCode::NOT_FOUND);
    let draft = format!("{doc}-draft");
    let denied = wiki
        .request(Method::POST, &draft, Some(json!({})), Some(OTHER), true)
        .await?;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn conversion_gate_and_markdown_source_roundtrip() -> Result {
    let wiki = Wiki::new(false).await?;
    for editor in ["wysiwyg", "wysiwyg2024"] {
        let page = wiki
            .page(editor, editor, "<p><sub>Legacy</sub></p>", None)
            .await?;
        let doc = route(&page);
        let state = wiki.editor(Method::GET, &doc, None, StatusCode::OK).await?;
        assert_eq!(state["lossless"], false);
        let publish = format!("{doc}-publish");
        let mut body = edit(&state, document("New content"));
        let rejected = wiki
            .editor(Method::POST, &publish, Some(body.clone()), StatusCode::CONFLICT)
            .await?;
        assert_eq!(rejected["code"], "conversion_loss_confirmation_required");
        body["confirm_conversion_loss"] = json!(true);
        wiki.editor(Method::POST, &publish, Some(body), StatusCode::OK)
            .await?;
    }
    let page = wiki
        .page(
            "Markdown Notes",
            "markdown",
            "",
            Some("# Source\n\n<sub>Legacy</sub>"),
        )
        .await?;
    let doc = route(&page);
    let draft = format!("{doc}-draft");
    let publish = format!("{doc}-publish");
    let opened = wiki.editor(Method::GET, &doc, None, StatusCode::OK).await?;
    assert_eq!(opened["editor"], "markdown");
    assert_eq!(opened["lossless"], false);
    let mut body = json!({
        "expected_revision_count":opened["revision_count"], "expected_draft_generation":opened["draft_generation"],
        "markdown":"## Markdown changed\n\nText **preserved**",
    });
    let saved = wiki
        .editor(Method::POST, &draft, Some(body.clone()), StatusCode::OK)
        .await?;
    let resumed = wiki.editor(Method::GET, &doc, None, StatusCode::OK).await?;
    assert_eq!(resumed["raw_markdown"], body["markdown"]);
    assert_eq!(resumed["draft_mode"], "markdown");
    let rejected = wiki
        .editor(Method::POST, &publish, Some(body.clone()), StatusCode::CONFLICT)
        .await?;
    assert_eq!(rejected["code"], "draft_generation_conflict");
    body["expected_draft_generation"] = saved["draft_generation"].clone();
    let result = wiki
        .editor(Method::POST, &publish, Some(body), StatusCode::OK)
        .await?;
    assert!(
        result["html"]
            .as_str()
            .unwrap_or_default()
            .contains("<strong>preserved</strong>")
    );
    assert_eq!(result["headings"][0]["text"], "Markdown changed");

    // Switching from a lossy block autosave back to Markdown must preserve the
    // conversion-loss confirmation gate even after subsequent Markdown edits,
    // while discarding the draft clears the gate cleanly.
    let lossy_md = wiki
        .page(
            "Lossy Markdown Switch",
            "markdown",
            "",
            Some("# Original\n\n<sub>Keep me</sub>"),
        )
        .await?;
    let lossy_doc = route(&lossy_md);
    let lossy_draft = format!("{lossy_doc}-draft");
    let lossy_publish = format!("{lossy_doc}-publish");
    let state = wiki.editor(Method::GET, &lossy_doc, None, StatusCode::OK).await?;
    assert_eq!(state["lossless"], false);
    assert_eq!(state["draft_has_conversion_loss"], false);
    let block_saved = wiki
        .editor(
            Method::POST,
            &lossy_draft,
            Some(edit(&state, document("Derived block text"))),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(block_saved["draft_has_conversion_loss"], true);
    let md_saved = wiki
        .editor(
            Method::POST,
            &lossy_draft,
            Some(json!({
                "expected_revision_count": state["revision_count"],
                "expected_draft_generation": block_saved["draft_generation"],
                "markdown": "Derived block text edited in CodeMirror",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(md_saved["draft_has_conversion_loss"], true);
    let blocked = wiki
        .editor(
            Method::POST,
            &lossy_publish,
            Some(json!({
                "expected_revision_count": state["revision_count"],
                "expected_draft_generation": md_saved["draft_generation"],
                "markdown": "Derived block text edited in CodeMirror",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(blocked["code"], "conversion_loss_confirmation_required");
    let discarded = wiki
        .editor(
            Method::DELETE,
            &lossy_draft,
            Some(json!({"expected_draft_generation": md_saved["draft_generation"]})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(discarded["page"]["draft_has_conversion_loss"], false);
    assert!(
        discarded["page"]["raw_markdown"]
            .as_str()
            .unwrap_or_default()
            .contains("<sub>Keep me</sub>")
    );
    let published_clean = wiki
        .editor(
            Method::POST,
            &lossy_publish,
            Some(json!({
                "expected_revision_count": discarded["page"]["revision_count"],
                "expected_draft_generation": discarded["draft_generation"],
                "markdown": "# Original\n\n<sub>Keep me</sub>\n\nAppended",
            })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        published_clean["html"]
            .as_str()
            .unwrap_or_default()
            .contains("Appended")
    );

    // Untouched legacy ordered lists and tables must publish as a no-op whether
    // unit defaults (`start: 1`, `colspan: 1`, `rowspan: 1`) are omitted or explicit.
    let legacy_list = wiki
        .page(
            "Legacy List Table",
            "wysiwyg",
            "<ol><li>One</li></ol><table><tr><td>Cell</td></tr></table>",
            None,
        )
        .await?;
    let list_doc = route(&legacy_list);
    let list_publish = format!("{list_doc}-publish");
    let list_state = wiki.editor(Method::GET, &list_doc, None, StatusCode::OK).await?;
    let rev_before = list_state["revision_count"].clone();
    let explicit_defaults = json!({
        "type": "doc",
        "content": [
            {
                "type": "orderedList",
                "attrs": {"start": 1},
                "content": [{"type": "listItem", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "One"}]}]}]
            },
            {
                "type": "table",
                "content": [{
                    "type": "tableRow",
                    "content": [{
                        "type": "tableCell",
                        "attrs": {"colspan": 1, "rowspan": 1},
                        "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Cell"}]}]
                    }]
                }]
            }
        ]
    });
    let noop = wiki
        .editor(
            Method::POST,
            &list_publish,
            Some(edit(&list_state, explicit_defaults)),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(noop["revision_count"], rev_before);

    // Pre-existing block drafts that lack stored conversion_warnings over a
    // lossy Markdown base must still enforce confirmation across reopen and
    // subsequent Markdown autosaves.
    let pre_fix = wiki
        .page(
            "Pre-fix Lossy Draft",
            "markdown",
            "",
            Some("# Base\n\n<sub>Lossy base</sub>"),
        )
        .await?;
    let pre_doc = route(&pre_fix);
    let pre_draft = format!("{pre_doc}-draft");
    let pre_publish = format!("{pre_doc}-publish");
    let pre_open = wiki.editor(Method::GET, &pre_doc, None, StatusCode::OK).await?;
    let pre_saved = wiki
        .editor(
            Method::POST,
            &pre_draft,
            Some(edit(&pre_open, document("Block draft without warnings"))),
            StatusCode::OK,
        )
        .await?;
    let docs_table = TablePrefix::new("wave3_")?.quoted_table(DbKind::Sqlite, "oxshelf_revision_docs");
    wiki.pool
        .acquire()
        .await?
        .execute(Sql::new(sqlx::AssertSqlSafe(format!(
            "UPDATE {docs_table} SET conversion_warnings = NULL"
        ))))
        .await?;
    let pre_reopen = wiki.editor(Method::GET, &pre_doc, None, StatusCode::OK).await?;
    assert_eq!(pre_reopen["draft_has_conversion_loss"], true);
    let pre_md_draft = wiki
        .editor(
            Method::POST,
            &pre_draft,
            Some(json!({
                "expected_revision_count": pre_reopen["revision_count"],
                "expected_draft_generation": pre_saved["draft_generation"],
                "markdown": "Markdown edit over pre-fix block draft",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(pre_md_draft["draft_has_conversion_loss"], true);
    let pre_reopen2 = wiki.editor(Method::GET, &pre_doc, None, StatusCode::OK).await?;
    assert_eq!(pre_reopen2["draft_has_conversion_loss"], true);
    let pre_blocked = wiki
        .editor(
            Method::POST,
            &pre_publish,
            Some(json!({
                "expected_revision_count": pre_reopen2["revision_count"],
                "expected_draft_generation": pre_reopen2["draft_generation"],
                "markdown": "Markdown edit over pre-fix block draft",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(pre_blocked["code"], "conversion_loss_confirmation_required");

    // Canonical block docs with drawing.scene on Markdown pages must preserve
    // the scene when unchanged Markdown is published, and require confirmation
    // when edited Markdown would discard the scene.
    let scene_page = wiki
        .page("Scene Markdown Page", "markdown", "", Some("# Initial"))
        .await?;
    let scene_doc_route = route(&scene_page);
    let scene_publish = format!("{scene_doc_route}-publish");
    let scene_open = wiki
        .editor(Method::GET, &scene_doc_route, None, StatusCode::OK)
        .await?;
    let scene_doc = json!({
        "type": "doc",
        "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "Scene intro"}]},
            {"type": "drawing", "attrs": {"kind": "excalidraw", "alt": "Architecture", "scene": {"elements": [{"id": "box-1"}]}}}
        ]
    });
    wiki.editor(
        Method::POST,
        &scene_publish,
        Some(edit(&scene_open, scene_doc)),
        StatusCode::OK,
    )
    .await?;
    let after_scene = wiki
        .editor(Method::GET, &scene_doc_route, None, StatusCode::OK)
        .await?;
    assert_eq!(after_scene["markdown_has_scene_loss"], true);
    let unchanged_md = after_scene["published_markdown"]
        .as_str()
        .expect("published_markdown")
        .to_owned();
    let kept = wiki
        .editor(
            Method::POST,
            &scene_publish,
            Some(json!({
                "expected_revision_count": after_scene["revision_count"],
                "expected_draft_generation": after_scene["draft_generation"],
                "name": "Scene Markdown Renamed",
                "markdown": unchanged_md,
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(kept["name"], "Scene Markdown Renamed");
    let still_scene = wiki
        .editor(Method::GET, &scene_doc_route, None, StatusCode::OK)
        .await?;
    assert_eq!(still_scene["markdown_has_scene_loss"], true);
    assert_eq!(
        still_scene["doc"]["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "box-1"
    );
    // Title-only Markdown autosave over a published canonical scene page must
    // preserve the canonical scene when switching back to Blocks, while a body
    // edit in Markdown must carry the scene-loss gate into Blocks publish too.
    let scene_draft_route = format!("{scene_doc_route}-draft");
    let title_only_md_draft = wiki
        .editor(
            Method::POST,
            &scene_draft_route,
            Some(json!({
                "expected_revision_count": still_scene["revision_count"],
                "expected_draft_generation": still_scene["draft_generation"],
                "name": "Scene Draft Title Only",
                "markdown": unchanged_md,
            })),
            StatusCode::OK,
        )
        .await?;
    let reopen_title_only = wiki
        .editor(Method::GET, &scene_doc_route, None, StatusCode::OK)
        .await?;
    assert_eq!(reopen_title_only["lossless"], true);
    assert_eq!(
        reopen_title_only["doc"]["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "box-1"
    );
    let body_edit_md_draft = wiki
        .editor(
            Method::POST,
            &scene_draft_route,
            Some(json!({
                "expected_revision_count": reopen_title_only["revision_count"],
                "expected_draft_generation": title_only_md_draft["draft_generation"],
                "markdown": "Edited markdown over published scene",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(body_edit_md_draft["draft_has_conversion_loss"], true);
    let reopen_edited_md = wiki
        .editor(Method::GET, &scene_doc_route, None, StatusCode::OK)
        .await?;
    assert_eq!(reopen_edited_md["lossless"], false);
    let blocks_blocked = wiki
        .editor(
            Method::POST,
            &scene_publish,
            Some(edit(&reopen_edited_md, reopen_edited_md["doc"].clone())),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(blocks_blocked["code"], "conversion_loss_confirmation_required");
    let discarded_scene_md = wiki
        .editor(
            Method::DELETE,
            &scene_draft_route,
            Some(json!({"expected_draft_generation": reopen_edited_md["draft_generation"]})),
            StatusCode::OK,
        )
        .await?;
    let still_scene = discarded_scene_md["page"].clone();
    let scene_blocked = wiki
        .editor(
            Method::POST,
            &scene_publish,
            Some(json!({
                "expected_revision_count": still_scene["revision_count"],
                "expected_draft_generation": still_scene["draft_generation"],
                "markdown": "Replaced markdown body",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(scene_blocked["code"], "conversion_loss_confirmation_required");
    wiki.editor(
        Method::POST,
        &scene_publish,
        Some(json!({
            "expected_revision_count": still_scene["revision_count"],
            "expected_draft_generation": still_scene["draft_generation"],
            "markdown": "Replaced markdown body",
            "confirm_conversion_loss": true,
        })),
        StatusCode::OK,
    )
    .await?;
    let after_discard_scene = wiki
        .editor(Method::GET, &scene_doc_route, None, StatusCode::OK)
        .await?;
    assert_eq!(after_discard_scene["markdown_has_scene_loss"], false);

    // A scene held ONLY in a private block draft over a lossless Markdown base
    // must survive title-only Markdown autosaves and enforce confirmation across
    // reopen and Markdown body edits.
    let draft_scene_page = wiki
        .page("Draft Only Scene", "markdown", "", Some("# Lossless Base"))
        .await?;
    let ds_doc = route(&draft_scene_page);
    let ds_draft = format!("{ds_doc}-draft");
    let ds_publish = format!("{ds_doc}-publish");
    let ds_open = wiki.editor(Method::GET, &ds_doc, None, StatusCode::OK).await?;
    assert_eq!(ds_open["lossless"], true);
    let ds_block_doc = json!({
        "type": "doc",
        "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "Draft scene intro"}]},
            {"type": "drawing", "attrs": {"kind": "excalidraw", "alt": "Draft", "scene": {"elements": [{"id": "draft-1"}]}}}
        ]
    });
    let ds_saved = wiki
        .editor(
            Method::POST,
            &ds_draft,
            Some(edit(&ds_open, ds_block_doc)),
            StatusCode::OK,
        )
        .await?;
    let ds_reopen = wiki.editor(Method::GET, &ds_doc, None, StatusCode::OK).await?;
    assert_eq!(ds_reopen["draft_has_block_only_scene"], true);
    let ds_derived_md = ds_reopen["raw_markdown"]
        .as_str()
        .expect("draft derived markdown")
        .to_owned();
    let ds_md_title = wiki
        .editor(
            Method::POST,
            &ds_draft,
            Some(json!({
                "expected_revision_count": ds_reopen["revision_count"],
                "expected_draft_generation": ds_saved["draft_generation"],
                "name": "Draft Only Scene Renamed",
                "markdown": ds_derived_md,
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(ds_md_title["draft_has_block_only_scene"], true);
    let ds_after_title = wiki.editor(Method::GET, &ds_doc, None, StatusCode::OK).await?;
    assert_eq!(ds_after_title["draft_has_block_only_scene"], true);
    assert_eq!(
        ds_after_title["doc"]["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "draft-1"
    );
    let ds_title_publish_blocked = wiki
        .editor(
            Method::POST,
            &ds_publish,
            Some(json!({
                "expected_revision_count": ds_after_title["revision_count"],
                "expected_draft_generation": ds_after_title["draft_generation"],
                "markdown": ds_derived_md,
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(
        ds_title_publish_blocked["code"],
        "conversion_loss_confirmation_required"
    );
    // Body-changing Markdown autosave without confirmation must fail with 409
    // and leave the private-only drawing.scene intact and recoverable on reopen.
    let ds_md_body_blocked = wiki
        .editor(
            Method::POST,
            &ds_draft,
            Some(json!({
                "expected_revision_count": ds_after_title["revision_count"],
                "expected_draft_generation": ds_after_title["draft_generation"],
                "markdown": "Overwrote draft scene in Markdown",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(
        ds_md_body_blocked["code"],
        "conversion_loss_confirmation_required"
    );
    assert!(
        ds_md_body_blocked["warnings"]
            .as_array()
            .is_some_and(|list| !list.is_empty())
    );
    let ds_still_intact = wiki.editor(Method::GET, &ds_doc, None, StatusCode::OK).await?;
    assert_eq!(ds_still_intact["draft_has_block_only_scene"], true);
    assert_eq!(
        ds_still_intact["doc"]["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "draft-1"
    );

    // Legacy PUT /ajax/page/{id}/save-draft must also refuse to overwrite a
    // private-only drawing.scene without confirmation.
    let legacy_res = wiki
        .client
        .put(format!(
            "{}/ajax/page/{}/save-draft",
            wiki.base, draft_scene_page.entity.key.id
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[("markdown", "Legacy autosave overwrite")])
        .send()
        .await?;
    assert_eq!(legacy_res.status(), StatusCode::CONFLICT);
    let legacy_body: Value = legacy_res.json().await?;
    assert_eq!(legacy_body["code"], "conversion_loss_confirmation_required");
    let ds_after_legacy = wiki.editor(Method::GET, &ds_doc, None, StatusCode::OK).await?;
    assert_eq!(ds_after_legacy["draft_has_block_only_scene"], true);
    assert_eq!(
        ds_after_legacy["doc"]["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "draft-1"
    );

    // Lossy page + private-only drawing scene: autosave 409 carries both the
    // legacy formatting warnings and the drawing-scene warning.
    let lossy_scene = wiki
        .page(
            "Lossy Draft Scene",
            "markdown",
            "",
            Some("# Heading\n\n<sub>Keep subscript</sub>"),
        )
        .await?;
    let ls_doc = format!("/ajax/pages/{}/doc", lossy_scene.entity.key.id);
    let ls_draft = format!("/ajax/pages/{}/doc-draft", lossy_scene.entity.key.id);
    let ls_open = wiki.editor(Method::GET, &ls_doc, None, StatusCode::OK).await?;
    let ls_saved = wiki
        .editor(
            Method::POST,
            &ls_draft,
            Some(edit(
                &ls_open,
                json!({
                    "type": "doc",
                    "content": [
                        {"type": "paragraph", "content": [{"type": "text", "text": "Lossy scene"}]},
                        {"type": "drawing", "attrs": {"kind": "excalidraw", "alt": "Lossy", "scene": {"elements": [{"id": "ls-1"}]}}}
                    ]
                }),
            )),
            StatusCode::OK,
        )
        .await?;
    let ls_blocked = wiki
        .editor(
            Method::POST,
            &ls_draft,
            Some(json!({
                "expected_revision_count": ls_saved["revision_count"],
                "expected_draft_generation": ls_saved["draft_generation"],
                "markdown": "# Overwrite lossy scene draft",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    let ls_warnings = ls_blocked["warnings"].as_array().expect("lossy scene warnings");
    assert!(
        ls_warnings
            .iter()
            .any(|w| w.as_str().is_some_and(|s| s.contains("drawing scene"))),
        "missing scene warning: {ls_warnings:?}"
    );
    assert!(
        ls_warnings
            .iter()
            .any(|w| w.as_str().is_some_and(|s| !s.contains("drawing scene"))),
        "missing legacy formatting warning alongside scene warning: {ls_warnings:?}"
    );

    // After explicit confirmation, the body-changing Markdown autosave succeeds
    // and returns refreshed conversion_warnings + lossless=false for the UI dialog.
    let ds_md_body = wiki
        .editor(
            Method::POST,
            &ds_draft,
            Some(json!({
                "expected_revision_count": ds_still_intact["revision_count"],
                "expected_draft_generation": ds_still_intact["draft_generation"],
                "markdown": "Overwrote draft scene in Markdown",
                "confirm_conversion_loss": true,
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(ds_md_body["draft_has_conversion_loss"], true);
    assert_eq!(ds_md_body["lossless"], false);
    assert!(
        ds_md_body["conversion_warnings"]
            .as_array()
            .is_some_and(|list| list
                .iter()
                .any(|w| { w.as_str().is_some_and(|s| s.contains("drawing scene")) })),
        "autosave response must include refreshed conversion_warnings"
    );
    let ds_after_body = wiki.editor(Method::GET, &ds_doc, None, StatusCode::OK).await?;
    assert_eq!(ds_after_body["draft_has_conversion_loss"], true);
    let ds_body_publish_blocked = wiki
        .editor(
            Method::POST,
            &ds_publish,
            Some(json!({
                "expected_revision_count": ds_after_body["revision_count"],
                "expected_draft_generation": ds_after_body["draft_generation"],
                "markdown": "Overwrote draft scene in Markdown",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(
        ds_body_publish_blocked["code"],
        "conversion_loss_confirmation_required"
    );

    // Finding 2 regression: unpublished Markdown draft pages support title-only
    // scene preservation, unconfirmed body-change blocking, and confirmed publish.
    let unpub = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Unpublished MD"),
                editor: Some("markdown"),
                markdown: Some("# Initial Draft"),
                html: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let up_doc = format!("/ajax/pages/{}/doc", unpub.entity.key.id);
    let up_draft = format!("/ajax/pages/{}/doc-draft", unpub.entity.key.id);
    let up_publish = format!("/ajax/pages/{}/doc-publish", unpub.entity.key.id);
    let up_open = wiki.editor(Method::GET, &up_doc, None, StatusCode::OK).await?;
    let up_block_doc = json!({
        "type": "doc",
        "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": "Unpublished scene"}]},
            {"type": "drawing", "attrs": {"kind": "excalidraw", "alt": "Unpub", "scene": {"elements": [{"id": "unpub-1"}]}}}
        ]
    });
    let up_saved = wiki
        .editor(
            Method::POST,
            &up_draft,
            Some(json!({
                "name": "Private Draft Title",
                "expected_revision_count": up_open["revision_count"],
                "expected_draft_generation": up_open["draft_generation"],
                "doc": up_block_doc,
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(up_saved["draft_has_block_only_scene"], true);
    let up_reopen = wiki.editor(Method::GET, &up_doc, None, StatusCode::OK).await?;
    assert_eq!(up_reopen["name"], "Private Draft Title");
    let up_derived_md = up_reopen["raw_markdown"]
        .as_str()
        .expect("unpublished derived markdown")
        .to_owned();
    // Omitting `name` on an unchanged-scene Markdown autosave must keep the
    // private draft's title instead of reverting to the page row's name.
    let up_omit_name = wiki
        .editor(
            Method::POST,
            &up_draft,
            Some(json!({
                "expected_revision_count": up_reopen["revision_count"],
                "expected_draft_generation": up_reopen["draft_generation"],
                "markdown": up_derived_md,
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(up_omit_name["draft_has_block_only_scene"], true);
    let up_after_omit = wiki.editor(Method::GET, &up_doc, None, StatusCode::OK).await?;
    assert_eq!(up_after_omit["name"], "Private Draft Title");
    let up_body_blocked = wiki
        .editor(
            Method::POST,
            &up_draft,
            Some(json!({
                "expected_revision_count": up_after_omit["revision_count"],
                "expected_draft_generation": up_after_omit["draft_generation"],
                "markdown": "# Changed Unpublished Body",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(up_body_blocked["code"], "conversion_loss_confirmation_required");
    let up_still_has_scene = wiki.editor(Method::GET, &up_doc, None, StatusCode::OK).await?;
    assert_eq!(
        up_still_has_scene["doc"]["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "unpub-1"
    );
    let up_publish_blocked = wiki
        .editor(
            Method::POST,
            &up_publish,
            Some(json!({
                "expected_revision_count": up_still_has_scene["revision_count"],
                "expected_draft_generation": up_still_has_scene["draft_generation"],
                "markdown": "# Published Markdown Draft",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(
        up_publish_blocked["code"],
        "conversion_loss_confirmation_required"
    );
    assert!(
        up_publish_blocked["warnings"]
            .as_array()
            .is_some_and(|list| !list.is_empty())
    );
    // Publishing with `name` omitted uses the preserved private draft title.
    let up_published = wiki
        .editor(
            Method::POST,
            &up_publish,
            Some(json!({
                "expected_revision_count": up_still_has_scene["revision_count"],
                "expected_draft_generation": up_still_has_scene["draft_generation"],
                "markdown": "# Published Markdown Draft",
                "confirm_conversion_loss": true,
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(up_published["draft"], false);
    assert_eq!(up_published["revision_count"], 1);
    assert_eq!(up_published["name"], "Private Draft Title");

    // Finding 1 & 3 regression: on a canonical Markdown page with empty Markdown
    // projection, a legacy HTML autosave with changed HTML opens in Blocks mode
    // as an HTML-backed draft and survives title-only autosave and publish verbatim.
    let empty_canonical = wiki.page("Empty Canonical", "markdown", "", Some("")).await?;
    let ec_doc = format!("/ajax/pages/{}/doc", empty_canonical.entity.key.id);
    let ec_draft = format!("/ajax/pages/{}/doc-draft", empty_canonical.entity.key.id);
    let ec_publish = format!("/ajax/pages/{}/doc-publish", empty_canonical.entity.key.id);
    let ec_open = wiki.editor(Method::GET, &ec_doc, None, StatusCode::OK).await?;
    wiki.editor(
        Method::POST,
        &ec_publish,
        Some(edit(
            &ec_open,
            json!({"type": "doc", "content": [{"type": "paragraph"}]}),
        )),
        StatusCode::OK,
    )
    .await?;
    wiki.repo
        .save_draft(
            &wiki.admin,
            empty_canonical.entity.key.id,
            &oxshelf_core::revisions::PageInput {
                html: Some("<p><sub>Legacy HTML Draft Body</sub></p>"),
                markdown: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let ec_reopen = wiki.editor(Method::GET, &ec_doc, None, StatusCode::OK).await?;
    assert_eq!(
        ec_reopen["doc"]["content"][0]["content"][0]["text"], "Legacy HTML Draft Body",
        "reopen must expose the edited legacy HTML draft instead of substituting the empty canonical doc"
    );
    assert_eq!(ec_reopen["draft_mode"], "blocks");
    assert_eq!(ec_reopen["html_draft"], true);
    assert!(
        ec_reopen["raw_markdown"]
            .as_str()
            .is_some_and(|md| md.contains("Legacy HTML Draft Body")),
        "HTML-backed draft must not expose an empty raw_markdown"
    );
    let ec_title_save = wiki
        .editor(
            Method::POST,
            &ec_draft,
            Some(json!({
                "expected_revision_count": ec_reopen["revision_count"],
                "expected_draft_generation": ec_reopen["draft_generation"],
                "name": "Renamed HTML Draft",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(ec_title_save["html_draft"], true);
    let ec_title_pub = wiki
        .editor(
            Method::POST,
            &ec_publish,
            Some(json!({
                "expected_revision_count": ec_title_save["revision_count"],
                "expected_draft_generation": ec_title_save["draft_generation"],
                "name": "Published HTML Draft",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(ec_title_pub["name"], "Published HTML Draft");
    assert!(
        ec_title_pub["html"]
            .as_str()
            .is_some_and(|html| html.contains("<sub>Legacy HTML Draft Body</sub>")),
        "title-only publish of HTML-backed draft must preserve raw HTML verbatim"
    );

    // Round 6 regressions:
    // 1) Unpublished HTML stored directly on a Markdown-configured page (no
    //    update_draft row) must open as html_draft and survive title-only save/publish.
    let unpub_html = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Unpub HTML Page"),
                editor: Some("markdown"),
                html: Some("<p><sub>Direct Unpublished HTML</sub></p>"),
                markdown: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let uh_doc = format!("/ajax/pages/{}/doc", unpub_html.entity.key.id);
    let uh_draft = format!("/ajax/pages/{}/doc-draft", unpub_html.entity.key.id);
    let uh_publish = format!("/ajax/pages/{}/doc-publish", unpub_html.entity.key.id);
    let uh_open = wiki.editor(Method::GET, &uh_doc, None, StatusCode::OK).await?;
    assert_eq!(uh_open["draft_mode"], "blocks");
    assert_eq!(uh_open["html_draft"], true);
    assert!(
        uh_open["raw_markdown"]
            .as_str()
            .is_some_and(|md| md.contains("Direct Unpublished HTML"))
    );
    let uh_title_save = wiki
        .editor(
            Method::POST,
            &uh_draft,
            Some(json!({
                "expected_revision_count": uh_open["revision_count"],
                "expected_draft_generation": uh_open["draft_generation"],
                "name": "Unpub HTML Renamed",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(uh_title_save["html_draft"], true);
    // 4) Concurrent change on an HTML draft must return 409 conflict (not 400).
    let stale_title_save = wiki
        .editor(
            Method::POST,
            &uh_draft,
            Some(json!({
                "expected_revision_count": uh_open["revision_count"],
                "expected_draft_generation": uh_open["draft_generation"],
                "name": "Stale Title",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(stale_title_save["code"], "draft_generation_conflict");
    let uh_title_pub = wiki
        .editor(
            Method::POST,
            &uh_publish,
            Some(json!({
                "expected_revision_count": uh_title_save["revision_count"],
                "expected_draft_generation": uh_title_save["draft_generation"],
                "name": "Unpub HTML Published",
            })),
            StatusCode::OK,
        )
        .await?;
    assert!(
        uh_title_pub["html"]
            .as_str()
            .is_some_and(|html| html.contains("<sub>Direct Unpublished HTML</sub>")),
        "unpublished page HTML must survive title-only save and publish"
    );
    // Replace with canonical blocks so html_source is now false, and verify a
    // stale title-only request still receives 409 conflict instead of 400.
    let uh_after_pub = wiki.editor(Method::GET, &uh_doc, None, StatusCode::OK).await?;
    wiki.editor(
        Method::POST,
        &uh_publish,
        Some(json!({
            "expected_revision_count": uh_after_pub["revision_count"],
            "expected_draft_generation": uh_after_pub["draft_generation"],
            "doc": {"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Now canonical"}]}]},
            "confirm_conversion_loss": true,
        })),
        StatusCode::OK,
    )
    .await?;
    let replaced_stale = wiki
        .editor(
            Method::POST,
            &uh_draft,
            Some(json!({
                "expected_revision_count": uh_title_save["revision_count"],
                "expected_draft_generation": uh_title_save["draft_generation"],
                "name": "Late Title After Canonical Publish",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(replaced_stale["code"], "revision_conflict");

    // 2) Clearing Markdown to "" over a lossy HTML-backed draft must retain
    //    conversion warnings so publish still requires confirmation.
    let clear_html = wiki
        .page("Clear HTML Base", "markdown", "", Some("# Clean"))
        .await?;
    let ch_doc = format!("/ajax/pages/{}/doc", clear_html.entity.key.id);
    let ch_draft = format!("/ajax/pages/{}/doc-draft", clear_html.entity.key.id);
    let ch_publish = format!("/ajax/pages/{}/doc-publish", clear_html.entity.key.id);
    wiki.repo
        .save_draft(
            &wiki.admin,
            clear_html.entity.key.id,
            &oxshelf_core::revisions::PageInput {
                html: Some("<p><sub>Lossy Private HTML</sub></p>"),
                markdown: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let ch_open = wiki.editor(Method::GET, &ch_doc, None, StatusCode::OK).await?;
    let ch_cleared = wiki
        .editor(
            Method::POST,
            &ch_draft,
            Some(json!({
                "expected_revision_count": ch_open["revision_count"],
                "expected_draft_generation": ch_open["draft_generation"],
                "markdown": "",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(ch_cleared["draft_has_conversion_loss"], true);
    let ch_pub_blocked = wiki
        .editor(
            Method::POST,
            &ch_publish,
            Some(json!({
                "expected_revision_count": ch_cleared["revision_count"],
                "expected_draft_generation": ch_cleared["draft_generation"],
                "markdown": "",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(ch_pub_blocked["code"], "conversion_loss_confirmation_required");

    // 3) Body-only Markdown autosave on an unpublished page preserves an
    //    ordinary (non-scene, non-warning) private block draft's title.
    let unpub_ord = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Original Unpub Title"),
                editor: Some("markdown"),
                markdown: Some("# Start"),
                html: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let uo_doc = format!("/ajax/pages/{}/doc", unpub_ord.entity.key.id);
    let uo_draft = format!("/ajax/pages/{}/doc-draft", unpub_ord.entity.key.id);
    let uo_publish = format!("/ajax/pages/{}/doc-publish", unpub_ord.entity.key.id);
    let uo_open = wiki.editor(Method::GET, &uo_doc, None, StatusCode::OK).await?;
    let uo_block = wiki
        .editor(
            Method::POST,
            &uo_draft,
            Some(json!({
                "name": "Renamed Block Draft",
                "expected_revision_count": uo_open["revision_count"],
                "expected_draft_generation": uo_open["draft_generation"],
                "doc": {"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Plain"}]}]},
            })),
            StatusCode::OK,
        )
        .await?;
    let uo_md = wiki
        .editor(
            Method::POST,
            &uo_draft,
            Some(json!({
                "expected_revision_count": uo_block["revision_count"],
                "expected_draft_generation": uo_block["draft_generation"],
                "markdown": "# Body Only Edit",
            })),
            StatusCode::OK,
        )
        .await?;
    let uo_pub = wiki
        .editor(
            Method::POST,
            &uo_publish,
            Some(json!({
                "expected_revision_count": uo_md["revision_count"],
                "expected_draft_generation": uo_md["draft_generation"],
                "markdown": "# Body Only Edit",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(uo_pub["name"], "Renamed Block Draft");

    // 5) Pre-fix scene draft with NULL stored warnings over a lossy base still
    //    returns both inferred base warnings and the scene warning on 409.
    let legacy_null_warnings = wiki
        .page(
            "Null Warnings Scene",
            "markdown",
            "",
            Some("# Base\n\n<sub>Inferred base loss</sub>"),
        )
        .await?;
    let nw_doc = format!("/ajax/pages/{}/doc", legacy_null_warnings.entity.key.id);
    let nw_draft = format!("/ajax/pages/{}/doc-draft", legacy_null_warnings.entity.key.id);
    let nw_open = wiki.editor(Method::GET, &nw_doc, None, StatusCode::OK).await?;
    let nw_saved = wiki
        .editor(
            Method::POST,
            &nw_draft,
            Some(edit(
                &nw_open,
                json!({
                    "type": "doc",
                    "content": [
                        {"type": "paragraph", "content": [{"type": "text", "text": "Scene"}]},
                        {"type": "drawing", "attrs": {"kind": "excalidraw", "alt": "S", "scene": {"elements": [{"id": "nw-1"}]}}}
                    ]
                }),
            )),
            StatusCode::OK,
        )
        .await?;
    // Simulate a pre-fix row with NULL stored conversion_warnings.
    let rev_docs_table = TablePrefix::new("wave3_")?.quoted_table(DbKind::Sqlite, "oxshelf_revision_docs");
    wiki.pool
        .acquire()
        .await?
        .execute(Sql::new(sqlx::AssertSqlSafe(format!(
            "UPDATE {rev_docs_table} SET conversion_warnings=NULL"
        ))))
        .await?;
    let nw_blocked = wiki
        .editor(
            Method::POST,
            &nw_draft,
            Some(json!({
                "expected_revision_count": nw_saved["revision_count"],
                "expected_draft_generation": nw_saved["draft_generation"],
                "markdown": "# Overwrite null-warning scene",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    let nw_warnings = nw_blocked["warnings"]
        .as_array()
        .expect("inferred + scene warnings");
    assert!(
        nw_warnings
            .iter()
            .any(|w| w.as_str().is_some_and(|s| s.contains("drawing scene"))),
        "missing scene warning: {nw_warnings:?}"
    );
    assert!(
        nw_warnings
            .iter()
            .any(|w| w.as_str().is_some_and(|s| !s.contains("drawing scene"))),
        "missing inferred base loss warning on NULL-warnings draft: {nw_warnings:?}"
    );

    // Round 7 regressions:
    // 1) Legacy Markdown autosave sending BOTH nonempty markdown and rendered
    //    HTML over a lossy HTML-backed private draft must preserve loss warnings.
    let legacy_both = wiki
        .page("Legacy Both Base", "markdown", "", Some("# Clean"))
        .await?;
    let lb_doc = format!("/ajax/pages/{}/doc", legacy_both.entity.key.id);
    let lb_publish = format!("/ajax/pages/{}/doc-publish", legacy_both.entity.key.id);
    wiki.repo
        .save_draft(
            &wiki.admin,
            legacy_both.entity.key.id,
            &oxshelf_core::revisions::PageInput {
                html: Some("<p><sub>Legacy Private Loss</sub></p>"),
                markdown: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let lb_legacy_res = wiki
        .client
        .put(format!(
            "{}/ajax/page/{}/save-draft",
            wiki.base, legacy_both.entity.key.id
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[
            ("markdown", "# Replaced via Legacy"),
            ("html", "<h1>Replaced via Legacy</h1>"),
        ])
        .send()
        .await?;
    assert_eq!(lb_legacy_res.status(), StatusCode::OK);
    let lb_after = wiki.editor(Method::GET, &lb_doc, None, StatusCode::OK).await?;
    assert_eq!(lb_after["draft_has_conversion_loss"], true);
    let lb_pub_blocked = wiki
        .editor(
            Method::POST,
            &lb_publish,
            Some(json!({
                "expected_revision_count": lb_after["revision_count"],
                "expected_draft_generation": lb_after["draft_generation"],
                "markdown": "# Replaced via Legacy",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(lb_pub_blocked["code"], "conversion_loss_confirmation_required");

    // 2) Markdown autosave over an unpublished lossy HTML page keeps the original
    //    HTML on the page row so discarding the draft recovers it verbatim.
    let unpub_recover = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Unpub Recover"),
                editor: Some("markdown"),
                html: Some("<p><sub>Recoverable Unpublished HTML</sub></p>"),
                markdown: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let ur_doc = format!("/ajax/pages/{}/doc", unpub_recover.entity.key.id);
    let ur_draft = format!("/ajax/pages/{}/doc-draft", unpub_recover.entity.key.id);
    let ur_open = wiki.editor(Method::GET, &ur_doc, None, StatusCode::OK).await?;
    let ur_md_save = wiki
        .editor(
            Method::POST,
            &ur_draft,
            Some(json!({
                "expected_revision_count": ur_open["revision_count"],
                "expected_draft_generation": ur_open["draft_generation"],
                "markdown": "# Pending Markdown Conversion",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(ur_md_save["draft_has_conversion_loss"], true);
    // Round 8 Finding 1: opening the legacy draft edit form must show the pending
    // update_draft Markdown body instead of reverting to the untouched page row.
    let full_edit_res = wiki
        .client
        .get(format!(
            "{}/books/{}/draft/{}",
            wiki.base, wiki.book.slug, unpub_recover.entity.key.id
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .send()
        .await?;
    assert_eq!(full_edit_res.status(), StatusCode::OK);
    let full_edit_html = full_edit_res.text().await?;
    let full_edit_page =
        crate::inertia_test::parse_page(&full_edit_html).ok_or("expected Inertia PageEdit")?;
    assert_eq!(full_edit_page["component"], "Wiki/PageEdit");
    assert_eq!(full_edit_page["props"]["screen"]["draft"], true);
    let pending = wiki.editor(Method::GET, &ur_doc, None, StatusCode::OK).await?;
    assert_eq!(pending["raw_markdown"], "# Pending Markdown Conversion");
    let ur_discarded = wiki
        .editor(
            Method::DELETE,
            &ur_draft,
            Some(json!({"expected_draft_generation": ur_md_save["draft_generation"]})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(ur_discarded["page"]["html_draft"], true);
    let ur_page = wiki
        .repo
        .resolve_link(&wiki.admin, unpub_recover.entity.key.id)
        .await?
        .expect("unpublished page")
        .page;
    assert!(
        ur_page.html.contains("<sub>Recoverable Unpublished HTML</sub>"),
        "discarding pending Markdown draft must recover untouched unpublished HTML: {}",
        ur_page.html
    );

    // 3) Older non-scene unpublished block draft with NULL warnings over a lossy
    //    base keeps its inferred warnings across a body-only Markdown autosave.
    let unpub_null_warn = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Unpub Null Warn"),
                editor: Some("markdown"),
                html: Some(""),
                markdown: Some("# Base\n\n<sub>Unpublished Base Loss</sub>"),
                ..Default::default()
            },
        )
        .await?;
    let unw_doc = format!("/ajax/pages/{}/doc", unpub_null_warn.entity.key.id);
    let unw_draft = format!("/ajax/pages/{}/doc-draft", unpub_null_warn.entity.key.id);
    let unw_publish = format!("/ajax/pages/{}/doc-publish", unpub_null_warn.entity.key.id);
    let unw_open = wiki.editor(Method::GET, &unw_doc, None, StatusCode::OK).await?;
    let unw_block = wiki
        .editor(
            Method::POST,
            &unw_draft,
            Some(edit(
                &unw_open,
                json!({"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Plain block"}]}]}),
            )),
            StatusCode::OK,
        )
        .await?;
    wiki.pool
        .acquire()
        .await?
        .execute(Sql::new(sqlx::AssertSqlSafe(format!(
            "UPDATE {rev_docs_table} SET conversion_warnings=NULL"
        ))))
        .await?;
    let unw_md = wiki
        .editor(
            Method::POST,
            &unw_draft,
            Some(json!({
                "expected_revision_count": unw_block["revision_count"],
                "expected_draft_generation": unw_block["draft_generation"],
                "markdown": "# Converted Body Only",
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(unw_md["draft_has_conversion_loss"], true);
    let unw_pub_blocked = wiki
        .editor(
            Method::POST,
            &unw_publish,
            Some(json!({
                "expected_revision_count": unw_md["revision_count"],
                "expected_draft_generation": unw_md["draft_generation"],
                "markdown": "# Converted Body Only",
            })),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(unw_pub_blocked["code"], "conversion_loss_confirmation_required");

    // 4) Title-only publish of an HTML-backed page/draft must preserve stored
    //    HTML verbatim without re-running the purifier over untouched markup.
    let raw_html_page = wiki.page("Raw Policy HTML", "markdown", "", Some("")).await?;
    let raw_markup = "<p>Keep</p><style>.custom-policy{color:blue}</style>";
    let page_data_table = TablePrefix::new("wave3_")?.quoted_table(DbKind::Sqlite, "entity_page_data");
    wiki.pool
        .acquire()
        .await?
        .execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "UPDATE {page_data_table} SET html=?,markdown='' WHERE page_id=?"
            )))
            .bind(raw_markup)
            .bind(i64::try_from(raw_html_page.entity.key.id)?),
        )
        .await?;
    let rh_doc = format!("/ajax/pages/{}/doc", raw_html_page.entity.key.id);
    let rh_publish = format!("/ajax/pages/{}/doc-publish", raw_html_page.entity.key.id);
    let rh_open = wiki.editor(Method::GET, &rh_doc, None, StatusCode::OK).await?;
    assert_eq!(rh_open["html_draft"], true);
    wiki.editor(
        Method::POST,
        &rh_publish,
        Some(json!({
            "expected_revision_count": rh_open["revision_count"],
            "expected_draft_generation": rh_open["draft_generation"],
            "name": "Raw Policy HTML Renamed",
        })),
        StatusCode::OK,
    )
    .await?;
    let rh_after = wiki
        .repo
        .resolve_link(&wiki.admin, raw_html_page.entity.key.id)
        .await?
        .expect("published raw HTML page")
        .page;
    assert_eq!(
        rh_after.html, raw_markup,
        "title-only publish must not re-purify or alter untouched stored HTML"
    );

    // Round 8 Finding 2: an ordinary warning-free v2 Markdown autosave on an
    // unpublished page stores its pending body in update_draft so Discard recovers
    // the original base body.
    let unpub_clean = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Unpub Clean Base"),
                editor: Some("markdown"),
                html: Some(""),
                markdown: Some("# Original Clean Base"),
                ..Default::default()
            },
        )
        .await?;
    let uc_doc = format!("/ajax/pages/{}/doc", unpub_clean.entity.key.id);
    let uc_draft = format!("/ajax/pages/{}/doc-draft", unpub_clean.entity.key.id);
    let uc_open = wiki.editor(Method::GET, &uc_doc, None, StatusCode::OK).await?;
    let uc_saved = wiki
        .editor(
            Method::POST,
            &uc_draft,
            Some(json!({
                "expected_revision_count": uc_open["revision_count"],
                "expected_draft_generation": uc_open["draft_generation"],
                "markdown": "# Edited Pending Body",
            })),
            StatusCode::OK,
        )
        .await?;
    let uc_discarded = wiki
        .editor(
            Method::DELETE,
            &uc_draft,
            Some(json!({"expected_draft_generation": uc_saved["draft_generation"]})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(uc_discarded["discarded"], true);
    assert_eq!(uc_discarded["page"]["raw_markdown"], "# Original Clean Base");

    // Round 8 Finding 3: unpublished save_draft hitting the revision-preserving
    // path must still persist supplied tags, editor, and template metadata.
    let unpub_meta = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Unpub Meta"),
                editor: Some("markdown"),
                html: Some("<p><sub>Lossy Base Meta</sub></p>"),
                markdown: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let meta_tags = vec![oxshelf_core::collaboration::Tag {
        name: "Release".into(),
        value: "v2".into(),
    }];
    wiki.repo
        .save_draft(
            &wiki.admin,
            unpub_meta.entity.key.id,
            &oxshelf_core::revisions::PageInput {
                markdown: Some("# Pending With Metadata"),
                html: Some(""),
                editor: Some("wysiwyg"),
                template: Some(true),
                tags: Some(meta_tags),
                ..Default::default()
            },
        )
        .await?;
    let meta_page = wiki
        .repo
        .resolve_link(&wiki.admin, unpub_meta.entity.key.id)
        .await?
        .expect("unpublished metadata page")
        .page;
    assert_eq!(meta_page.editor, "wysiwyg");
    assert!(meta_page.template);
    assert!(
        meta_page.html.contains("<sub>Lossy Base Meta</sub>"),
        "base HTML stays intact while metadata is persisted"
    );
    let saved_tags = oxshelf_core::collaboration::TagRepo::new(&wiki.repo)
        .for_entity(
            &wiki.admin,
            oxshelf_core::models::EntityKey::new(
                unpub_meta.entity.key.id,
                oxshelf_core::models::EntityType::Page,
            ),
        )
        .await?;
    assert!(
        saved_tags
            .iter()
            .any(|tag| tag.name == "Release" && tag.value == "v2"),
        "tags must be persisted on unpublished revision-backed save_draft: {saved_tags:?}"
    );

    // Round 9 Finding 2: publishing an unpublished page from the legacy form with
    // an unchanged body preserves its private block draft's canonical scene.
    let unpub_legacy_scene = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Unpub Legacy Scene"),
                editor: Some("markdown"),
                html: Some(""),
                markdown: Some("# Start"),
                ..Default::default()
            },
        )
        .await?;
    let uls_doc = format!("/ajax/pages/{}/doc", unpub_legacy_scene.entity.key.id);
    let uls_draft = format!("/ajax/pages/{}/doc-draft", unpub_legacy_scene.entity.key.id);
    let uls_open = wiki.editor(Method::GET, &uls_doc, None, StatusCode::OK).await?;
    wiki.editor(
        Method::POST,
        &uls_draft,
        Some(edit(
            &uls_open,
            json!({
                "type": "doc",
                "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "Scene body"}]},
                    {"type": "drawing", "attrs": {"kind": "drawio", "src": "/docs/logo.png", "alt": "Legacy Form Drawing", "scene": "drawio-legacy-9"}}
                ]
            }),
        )),
        StatusCode::OK,
    )
    .await?;
    let uls_reopen = wiki.editor(Method::GET, &uls_doc, None, StatusCode::OK).await?;
    let uls_md_crlf = uls_reopen["raw_markdown"]
        .as_str()
        .expect("scene draft markdown")
        .replace('\n', "\r\n");
    let legacy_pub_res = wiki
        .client
        .post(format!(
            "{}/books/{}/draft/{}",
            wiki.base, wiki.book.slug, unpub_legacy_scene.entity.key.id
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[
            ("name", "Published Legacy Scene"),
            ("markdown", uls_md_crlf.as_str()),
            ("html", "<p>Rendered preview</p>"),
        ])
        .send()
        .await?;
    assert_eq!(legacy_pub_res.status(), StatusCode::FOUND);
    let uls_after_pub = wiki.editor(Method::GET, &uls_doc, None, StatusCode::OK).await?;
    assert_eq!(
        uls_after_pub["doc"]["content"][1]["attrs"]["scene"], "drawio-legacy-9",
        "unchanged legacy form publish must preserve the private block draft's scene"
    );

    // Round 9 Finding 3: a bodyless generation-checked save on an unpublished page
    // must keep the base title intact so Discard cleanly undoes the rename.
    let unpub_bodyless = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Original Bodyless Title"),
                editor: Some("markdown"),
                html: Some(""),
                markdown: Some("# Base Body"),
                ..Default::default()
            },
        )
        .await?;
    let ub_open = wiki
        .repo
        .load_page_doc_for_edit(&wiki.admin, unpub_bodyless.entity.key.id)
        .await?;
    let ub_gen = wiki
        .repo
        .save_markdown_doc_draft(
            &wiki.admin,
            unpub_bodyless.entity.key.id,
            &oxshelf_core::revisions::PageInput {
                name: Some("Renamed Pending Title"),
                expected_revision_count: Some(ub_open.revision_count),
                ..Default::default()
            },
            ub_open.draft_generation,
            false,
        )
        .await?;
    let discarded = wiki
        .repo
        .discard_page_doc_draft(&wiki.admin, unpub_bodyless.entity.key.id, ub_gen)
        .await?;
    assert!(
        discarded,
        "bodyless generation-checked save must create a discardable draft"
    );
    let ub_reopen = wiki
        .repo
        .load_page_doc_for_edit(&wiki.admin, unpub_bodyless.entity.key.id)
        .await?;
    assert_eq!(ub_reopen.title, "Original Bodyless Title");

    // Round 10 Finding 1: unchanged legacy Markdown publish (no private draft,
    // title-only change) must preserve an already-published canonical scene.
    let uls_pub_page = wiki
        .repo
        .resolve_link(&wiki.admin, unpub_legacy_scene.entity.key.id)
        .await?
        .expect("published scene page")
        .page;
    let legacy_md_rename = wiki
        .client
        .put(format!(
            "{}/books/{}/page/{}",
            wiki.base, wiki.book.slug, uls_pub_page.entity.slug
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[
            ("name", "Legacy Renamed Published Scene"),
            ("markdown", uls_pub_page.markdown.replace('\n', "\r\n").as_str()),
            ("html", "<p>Rendered preview</p>"),
        ])
        .send()
        .await?;
    assert_eq!(legacy_md_rename.status(), StatusCode::FOUND);
    let uls_after_rename = wiki.editor(Method::GET, &uls_doc, None, StatusCode::OK).await?;
    assert_eq!(
        uls_after_rename["doc"]["content"][1]["attrs"]["scene"], "drawio-legacy-9",
        "title-only legacy Markdown publish must preserve the published canonical scene"
    );

    // Round 10 Finding 2 & 3: unchanged legacy WYSIWYG publish (posting the
    // Markdown-projected HTML from Editor::Wysiwyg) preserves a scene-only private
    // draft update AND records a version revision snapshot for the new scene.
    let wysiwyg_scene = wiki.page("WYSIWYG Scene", "wysiwyg", "<p>Init</p>", None).await?;
    let ws_doc = format!("/ajax/pages/{}/doc", wysiwyg_scene.entity.key.id);
    let ws_draft = format!("/ajax/pages/{}/doc-draft", wysiwyg_scene.entity.key.id);
    let ws_publish = format!("/ajax/pages/{}/doc-publish", wysiwyg_scene.entity.key.id);
    let ws_open = wiki.editor(Method::GET, &ws_doc, None, StatusCode::OK).await?;
    wiki.editor(
        Method::POST,
        &ws_publish,
        Some(edit(
            &ws_open,
            json!({
                "type": "doc",
                "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "Same body"}]},
                    {"type": "paragraph"},
                    {"type": "drawing", "attrs": {"kind": "drawio", "src": "/docs/logo.png", "alt": "W", "scene": "scene-v1"}}
                ]
            }),
        )),
        StatusCode::OK,
    )
    .await?;
    let ws_before_revs = wiki
        .repo
        .list_revisions(&wiki.admin, wysiwyg_scene.entity.key.id)
        .await?
        .len();
    let ws_v1 = wiki.editor(Method::GET, &ws_doc, None, StatusCode::OK).await?;
    wiki.editor(
        Method::POST,
        &ws_draft,
        Some(edit(
            &ws_v1,
            json!({
                "type": "doc",
                "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "Same body"}]},
                    {"type": "paragraph"},
                    {"type": "drawing", "attrs": {"kind": "drawio", "src": "/docs/logo.png", "alt": "W", "scene": "scene-v2"}}
                ]
            }),
        )),
        StatusCode::OK,
    )
    .await?;
    let ws_draft_rev = wiki
        .repo
        .user_draft(&wiki.admin, wysiwyg_scene.entity.key.id)
        .await?
        .expect("wysiwyg private draft");
    let (ws_form_html, _) =
        oxshelf_core::editors::Editor::TinyMce.content(ws_draft_rev.html, ws_draft_rev.markdown, None)?;
    assert!(
        ws_form_html.contains("src=\"/docs/logo.png\""),
        "TinyMCE receives root-relative image URL before serializing it as absolute"
    );
    // Round 11 & 12 Findings: TinyMCE serializes relative URLs against
    // window.baseUrl("/") as absolute URLs, pads empty paragraphs with &nbsp;,
    // and may reorder attributes, self-close void tags, and drop trailing
    // newlines. Unchanged TinyMCE submits must preserve both a private scene
    // draft and an already-published canonical scene, while a real URL edit
    // must still invalidate the canonical document.
    let ws_origin = wiki.base.trim_end_matches("/docs");
    let ws_tinymce_html = format!(
        "<p>Same body</p><p>&nbsp;</p><div class=\"ox-drawing drawio\"><img alt=\"W\" src=\"{ws_origin}/docs/logo.png\" /></div>",
    );
    let ws_pub_page = wiki
        .repo
        .resolve_link(&wiki.admin, wysiwyg_scene.entity.key.id)
        .await?
        .expect("wysiwyg page")
        .page;
    let ws_legacy_res = wiki
        .client
        .put(format!(
            "{}/books/{}/page/{}",
            wiki.base, wiki.book.slug, ws_pub_page.entity.slug
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[("name", "WYSIWYG Scene"), ("html", ws_tinymce_html.as_str())])
        .send()
        .await?;
    assert_eq!(ws_legacy_res.status(), StatusCode::FOUND);
    let ws_after = wiki.editor(Method::GET, &ws_doc, None, StatusCode::OK).await?;
    assert_eq!(
        ws_after["doc"]["content"][2]["attrs"]["scene"], "scene-v2",
        "unchanged TinyMCE absolute-URL + empty-paragraph publish must preserve the private draft's scene-v2"
    );
    let ws_after_revs = wiki
        .repo
        .list_revisions(&wiki.admin, wysiwyg_scene.entity.key.id)
        .await?
        .len();
    assert_eq!(
        ws_after_revs,
        ws_before_revs + 1,
        "scene-only legacy publish must record a new version snapshot"
    );
    // Now with no private draft, an unchanged TinyMCE title-change submit must
    // preserve the already-published canonical scene-v2.
    let ws_rename_res = wiki
        .client
        .put(format!(
            "{}/books/{}/page/{}",
            wiki.base, wiki.book.slug, ws_pub_page.entity.slug
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[
            ("name", "WYSIWYG Scene Renamed"),
            ("html", ws_tinymce_html.as_str()),
        ])
        .send()
        .await?;
    assert_eq!(ws_rename_res.status(), StatusCode::FOUND);
    let ws_renamed = wiki.editor(Method::GET, &ws_doc, None, StatusCode::OK).await?;
    assert_eq!(
        ws_renamed["doc"]["content"][2]["attrs"]["scene"], "scene-v2",
        "unchanged TinyMCE publish with no private draft must preserve published scene-v2"
    );
    // Changing the image URL in TinyMCE must invalidate the canonical scene.
    let ws_renamed_page = wiki
        .repo
        .resolve_link(&wiki.admin, wysiwyg_scene.entity.key.id)
        .await?
        .expect("renamed wysiwyg page")
        .page;
    let ws_changed_html = format!(
        "<p>Same body</p><p>&nbsp;</p><div class=\"ox-drawing drawio\"><img alt=\"W\" src=\"{ws_origin}/docs/icon.png\" /></div>",
    );
    let ws_changed_res = wiki
        .client
        .put(format!(
            "{}/books/{}/page/{}",
            wiki.base, wiki.book.slug, ws_renamed_page.entity.slug
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[
            ("name", "WYSIWYG Scene Renamed"),
            ("html", ws_changed_html.as_str()),
        ])
        .send()
        .await?;
    assert_eq!(ws_changed_res.status(), StatusCode::FOUND);
    let ws_changed_doc = wiki.editor(Method::GET, &ws_doc, None, StatusCode::OK).await?;
    assert!(
        ws_changed_doc["doc"]["content"][2]["attrs"]
            .get("scene")
            .is_none(),
        "changing the image URL in TinyMCE must invalidate the stale canonical scene"
    );

    // Round 11 Finding 2: a title-only legacy publish (or stale-body legacy
    // publish) must never promote a stale private scene draft over another
    // editor's newer published revision.
    let (co_editor_id, _) = wiki.account(true).await?;
    let co_editor = wiki.repo.user_context(co_editor_id).await?;
    let stale_page = wiki
        .page("Stale Scene Guard", "wysiwyg", "<p>Body v1</p>", None)
        .await?;
    let stale_doc_url = format!("/ajax/pages/{}/doc", stale_page.entity.key.id);
    let stale_draft_url = format!("/ajax/pages/{}/doc-draft", stale_page.entity.key.id);
    let stale_open = wiki
        .editor(Method::GET, &stale_doc_url, None, StatusCode::OK)
        .await?;
    wiki.editor(
        Method::POST,
        &stale_draft_url,
        Some(edit(
            &stale_open,
            json!({
                "type": "doc",
                "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "Stale Draft A"}]},
                    {"type": "drawing", "attrs": {"kind": "drawio", "src": "/docs/logo.png", "alt": "Stale", "scene": "stale-scene-a"}}
                ]
            }),
        )),
        StatusCode::OK,
    )
    .await?;
    // Co-editor publishes revision 2 while admin's private scene draft sits on revision 1.
    let newer_open = wiki
        .repo
        .load_page_doc_for_edit(&co_editor, stale_page.entity.key.id)
        .await?;
    wiki.repo
        .publish_page_doc(
            &co_editor,
            stale_page.entity.key.id,
            &PageDocPublishInput::new(
                json!({
                    "type": "doc",
                    "content": [
                        {"type": "paragraph", "content": [{"type": "text", "text": "Newer Body B"}]}
                    ]
                }),
                newer_open.revision_count,
                newer_open.draft_generation,
            ),
        )
        .await?;
    let stale_live = wiki
        .repo
        .resolve_link(&wiki.admin, stale_page.entity.key.id)
        .await?
        .expect("stale guard page")
        .page;
    // Submitting the stale private draft's HTML via the legacy form must return
    // 409 Conflict and leave co-editor's newer published body intact.
    let stale_submit_html = format!(
        "<p>Stale Draft A</p><div class=\"ox-drawing drawio\"><img alt=\"Stale\" src=\"{ws_origin}/docs/logo.png\" /></div>",
    );
    let stale_submit_res = wiki
        .client
        .put(format!(
            "{}/books/{}/page/{}",
            wiki.base, wiki.book.slug, stale_live.entity.slug
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[
            ("name", "Stale Scene Guard"),
            ("html", stale_submit_html.as_str()),
        ])
        .send()
        .await?;
    assert_eq!(
        stale_submit_res.status(),
        StatusCode::CONFLICT,
        "submitting an unchanged stale private draft via legacy form must return 409 Conflict"
    );
    let after_stale_submit = wiki
        .repo
        .page(stale_page.entity.key.id)
        .await?
        .expect("page after rejected stale submit");
    assert!(
        after_stale_submit.html.contains("Newer Body B")
            && !after_stale_submit.html.contains("Stale Draft A"),
        "rejected stale legacy publish must leave co-editor's newer body untouched"
    );

    // Title-only legacy publish preserves co-editor's newer body AND does not
    // delete admin's stale private scene draft.
    let title_only_res = wiki
        .client
        .put(format!(
            "{}/books/{}/page/{}",
            wiki.base, wiki.book.slug, stale_live.entity.slug
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[("name", "Renamed After Co-Editor")])
        .send()
        .await?;
    assert_eq!(title_only_res.status(), StatusCode::FOUND);
    let after_title_only = wiki
        .repo
        .page(stale_page.entity.key.id)
        .await?
        .expect("updated stale guard page");
    assert_eq!(after_title_only.entity.name, "Renamed After Co-Editor");
    assert!(
        after_title_only.html.contains("Newer Body B"),
        "title-only legacy publish must preserve co-editor's newer published body, got: {}",
        after_title_only.html
    );
    assert!(
        !after_title_only.html.contains("Stale Draft A"),
        "title-only legacy publish must not overwrite newer body with stale private draft"
    );
    let after_title_doc = wiki
        .editor(Method::GET, &stale_doc_url, None, StatusCode::OK)
        .await?;
    assert_eq!(
        after_title_doc["doc"]["content"][0]["content"][0]["text"], "Newer Body B",
        "title-only legacy publish must keep co-editor's canonical document"
    );
    assert_eq!(
        after_title_doc["has_private_draft"], true,
        "title-only legacy publish must not delete the actor's stale private draft"
    );
    assert_eq!(after_title_doc["private_draft_stale"], true);
    let stale_state = wiki
        .repo
        .load_page_doc_for_edit(&wiki.admin, stale_page.entity.key.id)
        .await?;
    assert_eq!(
        stale_state
            .stale_draft
            .expect("preserved stale private draft")
            .doc
            .as_json()["content"][1]["attrs"]["scene"],
        "stale-scene-a",
        "stale private scene must remain recoverable after title-only rename"
    );

    // Title-only legacy publish with a FRESH (non-stale) private scene draft
    // must keep the published body untouched AND preserve the fresh private
    // scene so reopening the editor loads it directly without staleness.
    let fresh_rename_page = wiki
        .page("Fresh Scene Rename", "wysiwyg", "<p>Published Base</p>", None)
        .await?;
    let fresh_doc_url = format!("/ajax/pages/{}/doc", fresh_rename_page.entity.key.id);
    let fresh_draft_url = format!("/ajax/pages/{}/doc-draft", fresh_rename_page.entity.key.id);
    let fresh_open = wiki
        .editor(Method::GET, &fresh_doc_url, None, StatusCode::OK)
        .await?;
    wiki.editor(
        Method::POST,
        &fresh_draft_url,
        Some(edit(
            &fresh_open,
            json!({
                "type": "doc",
                "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "Unsubmitted Private Body"}]},
                    {"type": "drawing", "attrs": {"kind": "drawio", "src": "/docs/logo.png", "alt": "Private", "scene": "fresh-only-scene"}}
                ]
            }),
        )),
        StatusCode::OK,
    )
    .await?;
    let fresh_rename_res = wiki
        .client
        .put(format!(
            "{}/books/{}/page/{}",
            wiki.base, wiki.book.slug, fresh_rename_page.entity.slug
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[("name", "Fresh Scene Renamed")])
        .send()
        .await?;
    assert_eq!(fresh_rename_res.status(), StatusCode::FOUND);
    let fresh_pub_after = wiki
        .repo
        .page(fresh_rename_page.entity.key.id)
        .await?
        .expect("renamed page");
    assert_eq!(fresh_pub_after.entity.name, "Fresh Scene Renamed");
    assert!(
        fresh_pub_after.html.contains("Published Base")
            && !fresh_pub_after.html.contains("Unsubmitted Private Body"),
        "title-only rename must leave published body untouched"
    );
    let fresh_reopened = wiki
        .editor(Method::GET, &fresh_doc_url, None, StatusCode::OK)
        .await?;
    assert_eq!(fresh_reopened["has_private_draft"], true);
    assert_eq!(fresh_reopened["private_draft_stale"], false);
    assert_eq!(
        fresh_reopened["name"], "Fresh Scene Renamed",
        "rebased draft that inherited the old published title must carry the title-only rename"
    );
    assert_eq!(
        fresh_reopened["doc"]["content"][1]["attrs"]["scene"], "fresh-only-scene",
        "reopening after a title-only rename must preserve the actor's unsubmitted private scene"
    );

    // Independently edited draft titles must be preserved across a title-only rename.
    let mut custom_title_edit = edit(
        &fresh_reopened,
        json!({
            "type": "doc",
            "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "Unsubmitted Private Body"}]},
                {"type": "drawing", "attrs": {"kind": "drawio", "src": "/docs/logo.png", "alt": "Private", "scene": "fresh-only-scene"}}
            ]
        }),
    );
    custom_title_edit["name"] = json!("Custom Draft Title");
    wiki.editor(
        Method::POST,
        &fresh_draft_url,
        Some(custom_title_edit),
        StatusCode::OK,
    )
    .await?;
    let fresh_live = wiki
        .repo
        .resolve_link(&wiki.admin, fresh_rename_page.entity.key.id)
        .await?
        .expect("fresh renamed page")
        .page;
    let custom_rename_res = wiki
        .client
        .put(format!(
            "{}/books/{}/page/{}",
            wiki.base, wiki.book.slug, fresh_live.entity.slug
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[("name", "Fresh Scene Renamed Again")])
        .send()
        .await?;
    assert_eq!(custom_rename_res.status(), StatusCode::FOUND);
    let custom_reopened = wiki
        .editor(Method::GET, &fresh_doc_url, None, StatusCode::OK)
        .await?;
    assert_eq!(
        custom_reopened["name"], "Custom Draft Title",
        "independently edited draft title must not be overwritten by a title-only rename"
    );

    // Round 13 Finding 1: opening a stale HTML-only private draft with
    // ?editor=markdown-clean and submitting the converted Markdown must still
    // be rejected with 409 Conflict instead of overwriting a co-editor's body.
    let clean_md_page = wiki
        .page("Stale Clean Markdown", "wysiwyg", "<p>Original HTML</p>", None)
        .await?;
    wiki.repo
        .save_draft(
            &wiki.admin,
            clean_md_page.entity.key.id,
            &oxshelf_core::revisions::PageInput {
                name: Some("Stale Clean Markdown"),
                html: Some("<p>Stale HTML Draft</p>"),
                ..Default::default()
            },
        )
        .await?;
    wiki.repo
        .update_page(
            &co_editor,
            clean_md_page.entity.key.id,
            &oxshelf_core::revisions::PageInput {
                name: Some("Stale Clean Markdown"),
                html: Some("<p>Co-Editor Newer HTML</p>"),
                ..Default::default()
            },
        )
        .await?;
    let stale_html_draft = wiki
        .repo
        .user_draft(&wiki.admin, clean_md_page.entity.key.id)
        .await?
        .expect("stale html-only draft");
    let (_, converted_md) = oxshelf_core::editors::Editor::Markdown.content(
        stale_html_draft.html,
        stale_html_draft.markdown,
        Some("markdown-clean"),
    )?;
    assert!(!converted_md.is_empty());
    let clean_md_live = wiki
        .repo
        .resolve_link(&wiki.admin, clean_md_page.entity.key.id)
        .await?
        .expect("clean md page")
        .page;
    let clean_md_res = wiki
        .client
        .put(format!(
            "{}/books/{}/page/{}",
            wiki.base, wiki.book.slug, clean_md_live.entity.slug
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[
            ("name", "Stale Clean Markdown"),
            ("markdown", converted_md.as_str()),
        ])
        .send()
        .await?;
    assert_eq!(
        clean_md_res.status(),
        StatusCode::CONFLICT,
        "submitting markdown-clean output from a stale HTML-only draft must return 409 Conflict"
    );
    let clean_md_after = wiki
        .repo
        .page(clean_md_page.entity.key.id)
        .await?
        .expect("page after rejected markdown-clean submit");
    assert!(
        clean_md_after.html.contains("Co-Editor Newer HTML"),
        "co-editor body must survive rejected markdown-clean stale draft submit"
    );

    // Round 13 Finding 2: a bodyless first publish of an unpublished draft page
    // must preserve pending private block text edits even without a drawing scene.
    let first_pub_draft = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("First Pub Base"),
                editor: Some("wysiwyg"),
                html: Some("<p>Base Placeholder</p>"),
                ..Default::default()
            },
        )
        .await?;
    let fp_doc = format!("/ajax/pages/{}/doc", first_pub_draft.entity.key.id);
    let fp_draft = format!("/ajax/pages/{}/doc-draft", first_pub_draft.entity.key.id);
    let fp_open = wiki.editor(Method::GET, &fp_doc, None, StatusCode::OK).await?;
    wiki.editor(
        Method::POST,
        &fp_draft,
        Some(edit(&fp_open, document("Pending Private Text Without Scene"))),
        StatusCode::OK,
    )
    .await?;
    let fp_res = wiki
        .client
        .post(format!(
            "{}/books/{}/draft/{}",
            wiki.base, wiki.book.slug, first_pub_draft.entity.key.id
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[("name", "First Pub Final")])
        .send()
        .await?;
    assert_eq!(fp_res.status(), StatusCode::FOUND);
    let fp_published = wiki
        .repo
        .page(first_pub_draft.entity.key.id)
        .await?
        .expect("published first draft");
    assert!(!fp_published.draft);
    assert_eq!(fp_published.entity.name, "First Pub Final");
    assert!(
        fp_published.html.contains("Pending Private Text Without Scene"),
        "bodyless first publish must preserve pending private block text edits, got: {}",
        fp_published.html
    );
    let fp_after_doc = wiki.editor(Method::GET, &fp_doc, None, StatusCode::OK).await?;
    assert_eq!(
        fp_after_doc["doc"]["content"][0]["content"][0]["text"],
        "Pending Private Text Without Scene"
    );

    // Round 14 Finding 1: clearing a nonempty unpublished Markdown page via
    // private autosave and then issuing a title-only first publish must publish
    // an empty page and empty version 1 rather than restoring the cleared body.
    let cleared_draft = wiki
        .repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Cleared First Pub"),
                editor: Some("markdown"),
                markdown: Some("# Content To Clear\n\nDo not restore me"),
                html: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let clr_doc = format!("/ajax/pages/{}/doc", cleared_draft.entity.key.id);
    let clr_draft = format!("/ajax/pages/{}/doc-draft", cleared_draft.entity.key.id);
    let clr_open = wiki.editor(Method::GET, &clr_doc, None, StatusCode::OK).await?;
    wiki.editor(
        Method::POST,
        &clr_draft,
        Some(json!({
            "expected_revision_count": clr_open["revision_count"],
            "expected_draft_generation": clr_open["draft_generation"],
            "markdown": "",
        })),
        StatusCode::OK,
    )
    .await?;
    let clr_res = wiki
        .client
        .post(format!(
            "{}/books/{}/draft/{}",
            wiki.base, wiki.book.slug, cleared_draft.entity.key.id
        ))
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .header("x-csrf-token", CSRF)
        .form(&[("name", "Cleared First Pub Final")])
        .send()
        .await?;
    assert_eq!(clr_res.status(), StatusCode::FOUND);
    let clr_pub = wiki
        .repo
        .page(cleared_draft.entity.key.id)
        .await?
        .expect("published cleared draft");
    assert!(!clr_pub.draft);
    assert_eq!(clr_pub.entity.name, "Cleared First Pub Final");
    assert_eq!(clr_pub.html, "");
    assert_eq!(clr_pub.markdown, "");
    assert_eq!(clr_pub.text, "");
    let clr_revs = wiki
        .repo
        .list_revisions(&wiki.admin, cleared_draft.entity.key.id)
        .await?;
    assert_eq!(clr_revs.len(), 1);
    assert_eq!(clr_revs[0].html, "");
    assert_eq!(clr_revs[0].markdown, "");
    assert_eq!(clr_revs[0].text, "");

    // Round 10 Finding 4: initial publish via publish_draft_under must honor
    // REVISION_LIMIT=0 by pruning the initial version revision.
    let zero_limit_cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("APP_URL", &wiki.base),
        ("REVISION_LIMIT", "0"),
    ])?;
    let zero_repo = Repository::new(wiki.pool.clone(), TablePrefix::new("wave3_")?).with_content_options(
        oxshelf_core::entities::ContentOptions::from_config(&zero_limit_cfg),
    );
    let zero_draft = zero_repo
        .create_draft_page_with_input(
            &wiki.admin,
            wiki.book.key.id,
            None,
            &oxshelf_core::revisions::PageInput {
                name: Some("Zero Limit Initial"),
                editor: Some("markdown"),
                markdown: Some("# Pruned"),
                html: Some(""),
                ..Default::default()
            },
        )
        .await?;
    let zero_pub = zero_repo
        .publish_draft_under(&wiki.admin, zero_draft.entity.key.id, &Default::default(), None)
        .await?;
    assert!(
        zero_repo
            .list_revisions(&wiki.admin, zero_pub.entity.key.id)
            .await?
            .is_empty(),
        "initial publish must prune revisions when REVISION_LIMIT=0"
    );
    Ok(())
}

#[tokio::test]
async fn reactive_page_actions_reject_cross_page_ids_and_revoked_ancestors() -> Result {
    use oxshelf_core::collaboration::CommentRepo;
    let wiki = Wiki::new(true).await?;
    let chapter = wiki
        .repo
        .create_chapter(
            &wiki.admin,
            wiki.book.key.id,
            &ContainerInput {
                name: "Restricted chapter",
                ..Default::default()
            },
        )
        .await?;
    let page = wiki
        .repo
        .create_page(
            &wiki.admin,
            wiki.book.key.id,
            Some(chapter.entity.key.id),
            &PageInput {
                name: Some("Discuss"),
                ..Default::default()
            },
        )
        .await?;
    let unrelated = wiki.page("Unrelated", "wysiwyg", "", None).await?;
    let comments = CommentRepo::new(&wiki.repo);
    let valid = comments
        .create(
            &wiki.admin,
            page.entity.key.id,
            "<p>Private discussion</p>",
            None,
            "",
        )
        .await?;
    let wrong = comments
        .create(
            &wiki.admin,
            unrelated.entity.key.id,
            "<p>Unrelated discussion</p>",
            None,
            "",
        )
        .await?;
    let path = wiki.path(&page);
    let page_id = page.entity.key.id;
    let comments_url = format!("{}/ajax/ui/pages/{page_id}/comments", wiki.base);
    let list_as = |session: &str| {
        wiki.client
            .get(&comments_url)
            .header("cookie", format!("{}={session}", wiki.cookie))
            .header("accept", "application/json")
            .send()
    };
    let delete_as = |comment_id: u32, session: &str| {
        wiki.client
            .delete(format!("{comments_url}/{comment_id}"))
            .header("cookie", format!("{}={session}", wiki.cookie))
            .header("x-csrf-token", CSRF)
            .header("accept", "application/json")
            .send()
    };
    assert_eq!(list_as(SESSION).await?.status(), StatusCode::OK);
    let response = delete_as(wrong.id, SESSION).await?;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        comments
            .list(&wiki.admin, unrelated.entity.key.id)
            .await?
            .unwrap_or_default()
            .len(),
        1
    );
    let (reader, role) = wiki.account(false).await?;
    const OTHER: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    wiki.sign_in(reader, OTHER).await?;
    let reader_list: Value = list_as(OTHER).await?.error_for_status()?.json().await?;
    assert_eq!(reader_list["active"][0]["can_delete"], json!(false));
    let response = delete_as(valid.id, OTHER).await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    wiki.hide(chapter.entity.key, role).await?;
    assert_eq!(list_as(OTHER).await?.status(), StatusCode::NOT_FOUND);
    let html = wiki
        .request(Method::GET, &path, None, Some(OTHER), false)
        .await?
        .text()
        .await?;
    assert!(!html.contains("Private discussion"));
    Ok(())
}

#[tokio::test]
async fn chromium_default_csp() -> Result {
    chromium(false).await
}

#[tokio::test]
async fn chromium_nonce_only_styles() -> Result {
    chromium(true).await
}

async fn chromium(strict: bool) -> Result {
    let required = std::env::var("OXSHELF_RUN_BROWSER_TESTS").as_deref() == Ok("1")
        || std::env::var("OXSHELF_STRICT_CSP_TESTS").as_deref() == Ok("1");
    let browser = match std::env::var_os("CHROMIUM") {
        Some(path) if !path.is_empty() => path,
        _ if required => {
            return Err("CHROMIUM env var is required when Wave 3 browser tests are enabled".into());
        }
        _ => return Ok(()),
    };
    let wiki = Wiki::new(strict).await?;
    let normal = wiki
        .page(
            "Browser Page",
            "wysiwyg",
            "<h2>Original heading</h2><p>Reader body</p>",
            None,
        )
        .await?;
    let tiny = wiki
        .page(
            "TinyMCE Page",
            "wysiwyg",
            "<p><sub>Legacy TinyMCE</sub></p>",
            None,
        )
        .await?;
    let lexical = wiki
        .page(
            "Lexical Page",
            "wysiwyg2024",
            "<p><sub>Legacy Lexical</sub></p>",
            None,
        )
        .await?;
    let markdown = wiki
        .page(
            "Markdown Page",
            "markdown",
            "",
            Some("# Original Markdown\n\n<sub>Legacy Markdown</sub>"),
        )
        .await?;
    let setext = wiki
        .page(
            "Setext Page",
            "markdown",
            "",
            Some("Setext Heading\r\n==============\r\n\r\nPlain body"),
        )
        .await?;
    let _backlink_source = wiki
        .page(
            "Backlink Source",
            "markdown",
            "",
            Some("Pending link to [[Setext Direct Publish]]."),
        )
        .await?;
    let diagram = wiki
        .page("Diagram Page", "wysiwyg", "<p>Diagram</p>", None)
        .await?;
    let opened = wiki
        .repo
        .load_page_doc_for_edit(&wiki.admin, diagram.entity.key.id)
        .await?;
    wiki.repo.publish_page_doc(&wiki.admin, diagram.entity.key.id, &PageDocPublishInput::new(
        json!({"type":"doc","content":[
            {"type":"mermaid","attrs":{
                "code":"flowchart LR\n A[\"<img src=x onerror=alert(1)>\"] --> B[Finish]\n click A \"javascript:alert(1)\""
            }},
            {"type":"mermaid","attrs":{
                "code":"flowchart LR\n S1[Start] e1@--> S2[Step Done]\n e1@{ step: 1 }"
            }},
            {"type":"taskList","content":[
                {"type":"taskItem","attrs":{"checked":false},"content":[{"type":"paragraph","content":[{"type":"text","text":"Check task"}]}]}
            ]},
            {"type":"callout","attrs":{"kind":"info"},"content":[{"type":"paragraph","content":[{"type":"text","text":"Note body"}]}]},
            {"type":"details","attrs":{"summary":"Initial summary","open":false},"content":[{"type":"paragraph","content":[{"type":"text","text":"Detail body"}]}]},
            {"type":"drawing","attrs":{"kind":"drawio","src":"/docs/logo.png","alt":"Clip Diagram","scene":{"elements":[{"id":"clip-1","bigId":9007199254740993_u64}]}}},
            {"type":"drawing","attrs":{"kind":"drawio","src":"/docs/logo.png","alt":"String Scene","scene":"drawio-42"}},
            {"type":"drawing","attrs":{"kind":"excalidraw","src":"/docs/logo.png","alt":"Array Scene","scene":["step-a"]}},
            {"type":"image","attrs":{"src":"/docs/logo.png","alt":"Standalone Image","title":"Stand"}},
            {"type":"paragraph","content":[
                {"type":"text","text":"Zero mention: "},
                {"type":"mention","attrs":{"userId":0,"label":""}},
                {"type":"image","attrs":{"src":"/docs/logo.png","alt":"123","title":"true"}},
                {"type":"text","text":" "},
                {"type":"text","text":"Manual","marks":[{"type":"link","attrs":{"href":"/books/editor-manual","title":"false"}}]}
            ]},
            {"type":"paragraph","content":[{"type":"text","text":"Trailing break line"},{"type":"hardBreak"}]},
            {"type":"codeBlock","attrs":{"language":"c#"},"content":[{"type":"text","text":"let code_value = 1;"}]},
            {"type":"codeBlock","attrs":{"language":"foo.bar"},"content":[{"type":"text","text":"dotted = true"}]},
            {"type":"heading","attrs":{"level":2,"id":"ox-toc-drawer-tab-2"},"content":[{"type":"text","text":"Author Tab Heading"}]},
            {"type":"heading","attrs":{"level":2,"id":"ox-toc-drawer-panel-2"},"content":[{"type":"text","text":"Author Panel Heading"}]},
            {"type":"heading","attrs":{"level":2,"id":"ox-toc-drawer-panel-1"},"content":[{"type":"text","text":"Author TOC Heading"}]},
            {"type":"heading","attrs":{"level":2,"id":"ox-editor-host"},"content":[{"type":"text","text":"Author Host Heading"}]},
            {"type":"heading","attrs":{"level":2,"id":"toc-panel"},"content":[{"type":"text","text":"Author Drawer Heading"}]},
            {"type":"heading","attrs":{"level":2,"id":"dox-diagram-1"},"content":[{"type":"text","text":"Mermaid Protected Heading"}]}
        ]}), opened.revision_count, opened.draft_generation,
    )).await?;
    let long_page = wiki
        .page("Long Paragraph Page", "wysiwyg", "<p>Init</p>", None)
        .await?;
    let long_open = wiki
        .repo
        .load_page_doc_for_edit(&wiki.admin, long_page.entity.key.id)
        .await?;
    // Two adjacent marked UTF-8 text chunks whose merged stream puts a 4-byte
    // scalar (`😀`) straddling byte 131,072 (128 KiB): bytes 131070..131074.
    // ProseMirror merges them on load, toWire() must split before `😀` while
    // preserving the bold mark, and an untouched Publish must be a no-op.
    let chunk_a = "a".repeat(70 * 1024);
    let chunk_b = format!(
        "{}😀{}",
        "b".repeat(128 * 1024 - 70 * 1024 - 2),
        "c".repeat(10 * 1024)
    );
    assert_eq!(chunk_a.len() + (128 * 1024 - 70 * 1024 - 2), 128 * 1024 - 2);
    let expected_long_len = chunk_a.len() + chunk_b.len();
    wiki.repo
        .publish_page_doc(
            &wiki.admin,
            long_page.entity.key.id,
            &PageDocPublishInput::new(
                json!({
                    "type": "doc",
                    "content": [{
                        "type": "paragraph",
                        "content": [
                            {"type": "text", "text": chunk_a, "marks": [{"type": "bold"}]},
                            {"type": "text", "text": chunk_b, "marks": [{"type": "bold"}]}
                        ]
                    }]
                }),
                long_open.revision_count,
                long_open.draft_generation,
            ),
        )
        .await?;
    let empty_page = wiki.page("Empty Block Page", "wysiwyg", "", None).await?;
    let empty_open = wiki
        .repo
        .load_page_doc_for_edit(&wiki.admin, empty_page.entity.key.id)
        .await?;
    wiki.repo
        .publish_page_doc(
            &wiki.admin,
            empty_page.entity.key.id,
            &PageDocPublishInput::new(
                json!({"type": "doc"}),
                empty_open.revision_count,
                empty_open.draft_generation,
            ),
        )
        .await?;
    let managed = wiki
        .page(
            "Managed Page",
            "wysiwyg",
            "<h2 id=\"ox-media-dialog\">Media heading</h2>\
             <h2 id=\"ox-media-title\">Title heading</h2>\
             <h2 id=\"ox-image-upload\">Image upload heading</h2>\
             <h2 id=\"ox-attachment-upload\">Attachment upload heading</h2>\
             <h2 id=\"ox-attachment-name\">Attachment name heading</h2>\
             <h2 id=\"ox-attachment-url\">Attachment url heading</h2>\
             <h2 id=\"ox-media-search\">Media search heading</h2>\
             <h2 id=\"ox-media-filter\">Media filter heading</h2>\
             <h2 id=\"ox-image-name\">Image name heading</h2>\
             <h2 id=\"ox-comment-body\">Comment body heading</h2>\
             <h2 id=\"discussion-heading\">Discussion heading</h2>\
             <p>Manage this page</p>",
            None,
        )
        .await?;
    let (reader, _) = wiki.account(false).await?;
    const READER: &str = "ffffffffffffffffffffffffffffffffffffffff";
    wiki.sign_in(reader, READER).await?;
    let (editor, editor_role) = wiki.account(true).await?;
    const EDITOR: &str = "7777777777777777777777777777777777777777";
    wiki.sign_in(editor, EDITOR).await?;
    let entities_tbl = TablePrefix::new("wave3_")?.quoted_table(DbKind::Sqlite, "entities");
    wiki.pool
        .acquire()
        .await?
        .execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "UPDATE {entities_tbl} SET updated_by=? WHERE id=? AND type='page'"
            )))
            .bind(i64::from(reader))
            .bind(setext.entity.key.id as i64),
        )
        .await?;
    let sibling = wiki
        .page(
            "Breadcrumb sibling",
            "wysiwyg",
            "<p>Sibling destination</p>",
            None,
        )
        .await?;
    let book = wiki.book.key.id;
    for n in 1..=25 {
        wiki.template(
            book,
            &format!("Browser template {n:02}"),
            "<p>Other template</p>",
            None,
        )
        .await?;
    }
    let template = wiki
        .template(book, "Browser template 26", "<p>Inserted from template</p>", None)
        .await?;
    let hidden_book = wiki
        .repo
        .create_book(
            &wiki.admin,
            &ContainerInput {
                name: "Restricted browser templates",
                ..Default::default()
            },
        )
        .await?
        .entity;
    wiki.hide(hidden_book.key, editor_role).await?;
    wiki.template(
        hidden_book.key.id,
        "Browser template hidden",
        "<p>Private template</p>",
        None,
    )
    .await?;
    let native_markdown = "Template Setext\n===============\n\nRaw **source**";
    let native = wiki
        .template(book, "Native Markdown template", "", Some(native_markdown))
        .await?;
    let lossy = wiki
        .template(
            book,
            "Lossy HTML template",
            "<p><sub>Legacy template text</sub></p>",
            None,
        )
        .await?;
    let rejected = wiki
        .template(book, "Rejected HTML template", "<p>Placeholder</p>", None)
        .await?;
    oxshelf_core::db::query("UPDATE wave3_entity_page_data SET html=? WHERE page_id=?")
        .bind("x".repeat(2_097_153))
        .bind(rejected.entity.key.id)
        .execute(&wiki.pool)
        .await?;
    let rejected_md = wiki
        .template(book, "Rejected Markdown template", "", Some("# Placeholder"))
        .await?;
    oxshelf_core::db::query("UPDATE wave3_entity_page_data SET markdown=? WHERE page_id=?")
        .bind("m".repeat(2_097_153))
        .bind(rejected_md.entity.key.id)
        .execute(&wiki.pool)
        .await?;
    let reader_page = wiki
        .page("Reader attachments", "wysiwyg", "<p>Reader body</p>", None)
        .await?;
    let reader_attachment = wiki.reader_attachment(reader_page.entity.key.id).await?;
    let coauthor = wiki
        .page("Coauthor metadata", "markdown", "", Some("# Shared heading"))
        .await?;
    let (writer, _) = wiki
        .account_with(
            "Coauthor",
            &[
                Permission::BookViewAll,
                Permission::ChapterViewAll,
                Permission::PageViewAll,
                Permission::PageUpdateAll,
                Permission::TemplatesManage,
            ],
        )
        .await?;
    const COAUTHOR: &str = "8888888888888888888888888888888888888888";
    wiki.sign_in(writer, COAUTHOR).await?;
    let fixtures = json!({
        "base":wiki.base, "cookie":wiki.cookie, "session":SESSION, "reader":READER, "editor":EDITOR,
        "normal":wiki.path(&normal), "id":normal.entity.key.id,
        "tiny":wiki.path(&tiny), "lexical":wiki.path(&lexical), "markdown":wiki.path(&markdown),
        "setext":wiki.path(&setext), "setext_id":setext.entity.key.id,
        "diagram":wiki.path(&diagram), "diagram_id":diagram.entity.key.id,
        "long_page":wiki.path(&long_page), "long_page_id":long_page.entity.key.id, "long_page_bytes":expected_long_len,
        "empty_page":wiki.path(&empty_page), "empty_page_id":empty_page.entity.key.id,
        "managed":wiki.path(&managed), "managed_id":managed.entity.key.id,
        "sibling":wiki.path(&sibling), "template_id":template.entity.key.id,
        "native_id":native.entity.key.id, "native_markdown":native_markdown, "lossy_id":lossy.entity.key.id,
        "rejected_id":rejected.entity.key.id, "rejected_md_id":rejected_md.entity.key.id,
        "reader_page":wiki.path(&reader_page), "reader_attachment":reader_attachment,
        "coauthor":COAUTHOR, "shared_page":wiki.path(&coauthor), "shared_id":coauthor.entity.key.id,

        "create":format!("/books/{}/create-page", wiki.book.slug),
        "book":format!("/books/{}", wiki.book.slug),
        "authorization":wiki.token().await?,
        "strict":strict,
    });
    use tokio::io::AsyncWriteExt as _;
    let mut child = tokio::process::Command::new("node")
        .current_dir(ROOT)
        .env("CHROMIUM", browser)
        .arg("scripts/test-wave3-editor-browser.mjs")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("missing browser fixture input")?
        .write_all(&serde_json::to_vec(&fixtures)?)
        .await?;
    let output = child.wait_with_output().await?;
    print!("{}", String::from_utf8_lossy(&output.stdout));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[tokio::test]
async fn palette_refresh_uses_purified_heading_ids() -> Result {
    let wiki = Wiki::new(false).await?;
    let page = wiki
        .page("Imported Headings", "wysiwyg", "<p>Initial</p>", None)
        .await?;
    let page_data = TablePrefix::new("wave3_")?.quoted_table(DbKind::Sqlite, "entity_page_data");
    wiki.pool
        .acquire()
        .await?
        .execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "UPDATE {page_data} SET html=? WHERE page_id=?"
            )))
            .bind(r#"<script id="ox-heading-1">alert(1)</script><h2>Imported Target</h2>"#)
            .bind(page.entity.key.id as i64),
        )
        .await?;
    let url = format!("{}{}", wiki.base, wiki.path(&page));
    let html = wiki
        .client
        .get(&url)
        .header("cookie", format!("{}={SESSION}", wiki.cookie))
        .send()
        .await?
        .text()
        .await?;
    let props = crate::inertia_test::parse_props(&html).ok_or("expected Inertia PageShow props")?;
    let prose = props["screen"]["html"].as_str().ok_or("missing screen.html")?;
    assert!(
        prose.contains(r#"<h2 id="ox-heading-1">Imported Target</h2>"#),
        "reader prose must allocate ox-heading-1 after purifying stripped script ID: {prose}"
    );
    let headings = props["shell"]["pageHeadings"]
        .as_array()
        .ok_or("missing shell.pageHeadings")?;
    assert!(
        headings
            .iter()
            .any(|h| h["id"] == "ox-heading-1" && h["text"] == "Imported Target"),
        "command palette headings must assign ox-heading-1 matching reader prose: {headings:?}"
    );
    assert!(
        !headings.iter().any(|h| h["id"] == "ox-heading-2"),
        "command palette headings must not reserve stripped script IDs: {headings:?}"
    );
    Ok(())
}

async fn status(response: reqwest::Response, expected: StatusCode) -> Result<String> {
    let code = response.status();
    let text = response.text().await?;
    assert_eq!(code, expected, "{text}");
    Ok(text)
}

#[tokio::test]
async fn wire_upload_grants_bind_page_member_and_field_at_ingress() -> Result {
    let wiki = Wiki::new(true).await?;
    let (reader, _) = wiki.account(false).await?;
    let base = [
        Permission::BookViewAll,
        Permission::PageViewAll,
        Permission::PageUpdateAll,
    ];
    let image = [base.as_slice(), &[Permission::ImageCreateAll]].concat();
    let both = [image.as_slice(), &[Permission::AttachmentCreateAll]].concat();
    let (uploader, role) = wiki.account_with("Uploader", &image).await?;
    const READ: &str = "1111111111111111111111111111111111111111";
    const WRITE: &str = "2222222222222222222222222222222222222222";
    wiki.sign_in(reader, READ).await?;
    wiki.sign_in(uploader, WRITE).await?;
    let page = wiki.page("Uploads", "wysiwyg", "<p>Body</p>", None).await?;
    let page_id = page.entity.key.id;
    let path = wiki.path(&page);
    let read_html = wiki
        .request(Method::GET, &path, None, Some(READ), false)
        .await?
        .text()
        .await?;
    let read_props = crate::inertia_test::parse_props(&read_html).ok_or("missing read props")?;
    assert_eq!(read_props["screen"]["can_manage_media"], json!(false));
    let write_html = wiki
        .request(Method::GET, &path, None, Some(WRITE), false)
        .await?
        .text()
        .await?;
    let write_props = crate::inertia_test::parse_props(&write_html).ok_or("missing write props")?;
    assert_eq!(write_props["screen"]["can_manage_media"], json!(true));

    let tiny_png = laravel_rust_image::Image::create(8, 8)?.to_png()?.into_bytes();
    let media_url = format!("{}/ajax/ui/pages/{page_id}/media", wiki.base);
    let attach_url = format!("{}/ajax/ui/pages/{page_id}/attachments/upload", wiki.base);
    let post_media = |session: &str, csrf: &str, bytes: Vec<u8>| {
        let mut body = Vec::new();
        body.extend_from_slice(b"--fixture\r\nContent-Disposition: form-data; name=\"file\"; filename=\"fixture.png\"\r\nContent-Type: image/png\r\n\r\n");
        body.extend_from_slice(&bytes);
        body.extend_from_slice(b"\r\n--fixture--\r\n");
        wiki.client
            .post(&media_url)
            .header("cookie", format!("{}={session}", wiki.cookie))
            .header("x-csrf-token", csrf)
            .header("content-type", "multipart/form-data; boundary=fixture")
            .body(body)
            .send()
    };
    let post_attach = |session: &str, csrf: &str| {
        wiki.client
            .post(&attach_url)
            .header("cookie", format!("{}={session}", wiki.cookie))
            .header("x-csrf-token", csrf)
            .header("content-type", "multipart/form-data; boundary=fixture")
            .body("--fixture\r\nContent-Disposition: form-data; name=\"file\"; filename=\"doc.txt\"\r\nContent-Type: text/plain\r\n\r\nabc\r\n--fixture--\r\n")
            .send()
    };

    // Reader without edit/image grant gets 403; uploader without AttachmentCreateAll gets 403 on attachments; bad CSRF gets 419.
    status(
        post_media(READ, CSRF, tiny_png.clone()).await?,
        StatusCode::FORBIDDEN,
    )
    .await?;
    status(post_attach(WRITE, CSRF).await?, StatusCode::FORBIDDEN).await?;
    status(
        post_media(WRITE, "bad-csrf", tiny_png.clone()).await?,
        StatusCode::from_u16(419)?,
    )
    .await?;
    status(
        post_media(WRITE, CSRF, tiny_png.clone()).await?,
        StatusCode::CREATED,
    )
    .await?;

    let change = async |permissions: &[Permission]| {
        wiki.repo
            .update_role(
                &wiki.admin,
                role,
                &RoleInput {
                    name: "Uploader",
                    permissions,
                    ..Default::default()
                },
            )
            .await
    };
    change(&both).await?;
    status(post_attach(WRITE, CSRF).await?, StatusCode::CREATED).await?;
    let storage_before = file_snapshot(&wiki._tmp.path().join("storage"))?;

    // Revoking ImageCreateAll / AttachmentCreateAll immediately blocks uploads without writing files.
    change(&base).await?;
    status(
        post_media(WRITE, CSRF, tiny_png.clone()).await?,
        StatusCode::FORBIDDEN,
    )
    .await?;
    status(post_attach(WRITE, CSRF).await?, StatusCode::FORBIDDEN).await?;

    // Retaining AttachmentCreateAll without PageUpdateAll still blocks uploads.
    let no_edit = [
        Permission::BookViewAll,
        Permission::PageViewAll,
        Permission::AttachmentCreateAll,
    ];
    change(&no_edit).await?;
    status(post_attach(WRITE, CSRF).await?, StatusCode::FORBIDDEN).await?;

    // Hiding the page immediately rejects uploads (403/404) without writing files.
    change(&both).await?;
    wiki.hide(page.entity.key, role).await?;
    let hidden_resp = post_attach(WRITE, CSRF).await?;
    assert!(
        matches!(
            hidden_resp.status(),
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        ),
        "unexpected hidden upload status: {}",
        hidden_resp.status()
    );
    assert_eq!(
        file_snapshot(&wiki._tmp.path().join("storage"))?,
        storage_before,
        "denied uploads must not write new files"
    );
    Ok(())
}

#[tokio::test]
async fn create_only_author_publishes_all_sources_with_committed_tokens() -> Result {
    let wiki = Wiki::new(true).await?;
    let (author, _) = wiki
        .account_with(
            "Create only",
            &[
                Permission::BookViewAll,
                Permission::PageViewAll,
                Permission::PageCreateAll,
            ],
        )
        .await?;
    let actor = wiki.repo.user_context(author).await?;
    assert!(!actor.has(Permission::PageUpdateAll));
    const AUTHOR: &str = "3333333333333333333333333333333333333333";
    wiki.sign_in(author, AUTHOR).await?;
    for (editor, key, content) in [
        ("wysiwyg", "doc", document("Blocks first version")),
        ("markdown", "markdown", json!("# Markdown first version")),
        ("wysiwyg", "html", Value::Null),
    ] {
        oxshelf_core::settings::SettingsRepo::new(&wiki.repo)
            .set("app-editor", &json!(editor))
            .await?;
        let draft = wiki
            .repo
            .create_draft_page_with_input(
                &actor,
                wiki.book.key.id,
                None,
                &PageInput {
                    name: Some("Author draft"),
                    editor: Some(editor),
                    html: Some(if key == "html" {
                        "<p>HTML first version</p>"
                    } else {
                        ""
                    }),
                    ..Default::default()
                },
            )
            .await?;
        let path = route(&draft);
        let opened: Value = wiki
            .request(Method::GET, &path, None, Some(AUTHOR), false)
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut body = json!({
            "name":format!("Publish {key}"),
            "expected_revision_count": opened["revision_count"],
            "expected_draft_generation": opened["draft_generation"],
        });
        if key != "html" {
            body[key] = content;
        }
        let result: Value = serde_json::from_str(
            &status(
                wiki.request(
                    Method::POST,
                    &format!("{path}-publish"),
                    Some(body),
                    Some(AUTHOR),
                    true,
                )
                .await?,
                StatusCode::OK,
            )
            .await?,
        )?;
        assert_eq!(result["draft"], false);
        assert!(
            result["page_url"]
                .as_str()
                .is_some_and(|url| url.starts_with("/docs/books/"))
        );
        assert_eq!(result["revision_count"], 1);
        assert!(result["draft_generation"].as_u64() > opened["draft_generation"].as_u64());
        assert_eq!(
            wiki.repo
                .list_revisions(&wiki.admin, draft.entity.key.id)
                .await?
                .len(),
            1
        );
    }
    Ok(())
}

#[tokio::test]
async fn html_editor_variants_and_metadata_use_authorized_source_and_publish_path() -> Result {
    let wiki = Wiki::new(true).await?;
    let page = wiki
        .page(
            "HTML source",
            "wysiwyg",
            "<h2>Legacy source</h2><p><strong>Bold</strong></p>",
            None,
        )
        .await?;
    let (editor, _) = wiki
        .account_with(
            "Metadata editor",
            &[
                Permission::BookViewAll,
                Permission::PageViewAll,
                Permission::PageUpdateAll,
            ],
        )
        .await?;
    const EDITOR: &str = "4444444444444444444444444444444444444444";
    wiki.sign_in(editor, EDITOR).await?;
    let path = route(&page);
    let check = |variant: &str| format!("{path}?editor=markdown-{variant}");
    for private in [false, true] {
        let html = if private {
            wiki.repo
                .save_draft(
                    &wiki.admin,
                    page.entity.key.id,
                    &PageInput {
                        html: Some("<h2>Private source</h2><p><em>Italic</em></p>"),
                        ..Default::default()
                    },
                )
                .await?;
            wiki.repo
                .load_page_doc_for_edit(&wiki.admin, page.entity.key.id)
                .await?
                .raw_html
                .ok_or("private HTML source")?
        } else {
            page.html.clone()
        };
        let stable = wiki
            .editor(Method::GET, &check("stable"), None, StatusCode::OK)
            .await?;
        let clean = wiki
            .editor(Method::GET, &check("clean"), None, StatusCode::OK)
            .await?;
        assert_eq!(stable["raw_markdown"], html);
        assert_eq!(
            clean["raw_markdown"],
            oxshelf_core::markdown::html_to_markdown(&html)?
        );
        assert_ne!(stable["raw_markdown"], clean["raw_markdown"]);
        assert_eq!(stable["html_draft"], true);
    }
    let edit_path = format!("{}/edit?editor=markdown-stable", wiki.path(&page));
    let shell = wiki
        .request(Method::GET, &edit_path, None, Some(SESSION), false)
        .await?
        .text()
        .await?;
    let shell_props = crate::inertia_test::parse_props(&shell).ok_or("expected Inertia PageEdit props")?;
    assert_eq!(shell_props["screen"]["editor_variant"], "markdown-stable");
    let unauthorized: Value = wiki
        .request(Method::GET, &check("stable"), None, Some(EDITOR), false)
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(unauthorized["editor_variant"], Value::Null);
    assert_ne!(unauthorized["raw_markdown"], page.html);
    let mut denied = edit(&unauthorized, document("Should not publish"));
    denied["template"] = json!(true);
    status(
        wiki.request(
            Method::POST,
            &format!("{path}-publish"),
            Some(denied),
            Some(EDITOR),
            true,
        )
        .await?,
        StatusCode::FORBIDDEN,
    )
    .await?;
    for source in ["html", "doc", "markdown"] {
        let state = wiki.editor(Method::GET, &path, None, StatusCode::OK).await?;
        let template = state["template"] == false;
        let mut body = json!({
            "expected_revision_count":state["revision_count"], "expected_draft_generation":state["draft_generation"],
            "summary":format!("Change from {source}"), "template": template, "tags":[{"name":"Source","value":source}],
        });
        if source == "doc" {
            body["doc"] = document("Published block body");
        }
        if source == "markdown" {
            body["markdown"] = json!("# Markdown body");
            body["switch_to_markdown"] = json!(true);
        }
        wiki.editor(
            Method::POST,
            &format!("{path}-publish"),
            Some(body),
            StatusCode::OK,
        )
        .await?;
        let next = wiki.editor(Method::GET, &path, None, StatusCode::OK).await?;
        assert_eq!(next["template"], template);
        assert_eq!(next["tags"], json!([{"name":"Source","value":source}]));
        let revisions = wiki.repo.list_revisions(&wiki.admin, page.entity.key.id).await?;
        assert_eq!(
            revisions[0].summary.as_deref(),
            Some(format!("Change from {source}").as_str())
        );
        if template {
            let picker = wiki
                .editor(Method::GET, "/ajax/editor/templates", None, StatusCode::OK)
                .await?;
            assert!(
                picker["templates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["id"] == page.entity.key.id)
            );
            wiki.editor(
                Method::GET,
                &format!("/ajax/editor/templates/{}", page.entity.key.id),
                None,
                StatusCode::OK,
            )
            .await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn reactive_large_discussions_and_attachments_remain_bounded_and_actionable() -> Result {
    use oxshelf_core::{attachments::AttachmentService, collaboration::CommentRepo, media::MediaStorage};
    let wiki = Wiki::new(true).await?;
    let page = wiki
        .page("Long lists", "wysiwyg", "<p>Published</p>", None)
        .await?;
    let id = page.entity.key.id;
    let comments = CommentRepo::new(&wiki.repo);
    let disks = MediaStorage::new(
        &OxShelfConfig::from_pairs([("APP_ENV", "testing")])?,
        wiki._tmp.path(),
    )?;
    let attachments = AttachmentService::new(&wiki.repo, &disks).for_page_manager();
    let mut root = None;
    let mut attachment = None;
    for n in 1..=62 {
        root = Some(
            comments
                .create(
                    &wiki.admin,
                    id,
                    &format!("<p>Discussion root {n:03}</p>"),
                    None,
                    "",
                )
                .await?,
        );
        attachment = Some(
            attachments
                .link(
                    &wiki.admin,
                    id,
                    &format!("Attachment row {n:03}"),
                    "https://example.test/guide",
                )
                .await?,
        );
    }
    let root = root.ok_or("last root")?;
    let attachment = attachment.ok_or("last attachment")?;
    let mut nested_parent = None;
    for n in 1..=22 {
        let reply = comments
            .create(
                &wiki.admin,
                id,
                &format!("<p>Reply row {n:03}</p>"),
                Some(i64::from(root.local_id)),
                "",
            )
            .await?;
        if n == 22 {
            nested_parent = Some(reply.id);
            comments
                .create(
                    &wiki.admin,
                    id,
                    "<p>Nested reply</p>",
                    Some(i64::from(reply.local_id)),
                    "",
                )
                .await?;
        }
    }
    let comments_url = format!("{}/ajax/ui/pages/{id}/comments", wiki.base);
    let attach_url = format!("{}/ajax/ui/pages/{id}/attachments", wiki.base);
    let list_comments: Value = serde_json::from_str(
        &status(
            wiki.client
                .get(&comments_url)
                .header("cookie", format!("{}={SESSION}", wiki.cookie))
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?,
    )?;
    let list_str = list_comments.to_string();
    assert!(list_str.contains("Discussion root 062") && list_str.contains("Reply row 022"));
    assert!(list_str.contains("Nested reply"));
    let _ = nested_parent;

    status(
        wiki.client
            .put(format!("{comments_url}/{}", root.id))
            .header("cookie", format!("{}={SESSION}", wiki.cookie))
            .header("x-csrf-token", CSRF)
            .json(&json!({"body": "Last edit"}))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    status(
        wiki.client
            .post(format!("{comments_url}/{}/archive", root.id))
            .header("cookie", format!("{}={SESSION}", wiki.cookie))
            .header("x-csrf-token", CSRF)
            .json(&json!({"archived": true}))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(comments.get_for_page(&wiki.admin, id, root.id).await?.archived);
    let after_archive: Value = serde_json::from_str(
        &status(
            wiki.client
                .get(&comments_url)
                .header("cookie", format!("{}={SESSION}", wiki.cookie))
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?,
    )?;
    assert!(after_archive["archived"].to_string().contains("Last edit"));
    status(
        wiki.client
            .delete(format!("{comments_url}/{}", root.id))
            .header("cookie", format!("{}={SESSION}", wiki.cookie))
            .header("x-csrf-token", CSRF)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(comments.get_for_page(&wiki.admin, id, root.id).await.is_err());

    let p1: Value = serde_json::from_str(
        &status(
            wiki.client
                .get(format!("{attach_url}?limit=25&offset=0"))
                .header("cookie", format!("{}={SESSION}", wiki.cookie))
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?,
    )?;
    assert_eq!(p1["attachments"].as_array().map(Vec::len), Some(25));
    assert_eq!(p1["has_more"], json!(true));
    assert!(p1["attachments"].to_string().contains("Attachment row 001"));
    let p3: Value = serde_json::from_str(
        &status(
            wiki.client
                .get(format!("{attach_url}?limit=25&offset=50"))
                .header("cookie", format!("{}={SESSION}", wiki.cookie))
                .send()
                .await?,
            StatusCode::OK,
        )
        .await?,
    )?;
    let p3_str = p3["attachments"].to_string();
    assert!(
        p3_str.contains("Attachment row 062") && !p3_str.contains("Attachment row 001"),
        "attachment list must paginate cleanly to page 3: {p3_str}"
    );
    status(
        wiki.client
            .put(format!("{attach_url}/{}", attachment.id))
            .header("cookie", format!("{}={SESSION}", wiki.cookie))
            .header("x-csrf-token", CSRF)
            .json(&json!({"name": "Last attachment edit", "link": "https://example.test/guide"}))
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        attachments
            .get_for_page(&wiki.admin, id, attachment.id)
            .await?
            .name,
        "Last attachment edit"
    );
    status(
        wiki.client
            .delete(format!("{attach_url}/{}", attachment.id))
            .header("cookie", format!("{}={SESSION}", wiki.cookie))
            .header("x-csrf-token", CSRF)
            .send()
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(
        attachments
            .get_for_page(&wiki.admin, id, attachment.id)
            .await
            .is_err()
    );
    Ok(())
}

fn file_snapshot(root: &Path) -> Result<std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>> {
    fn walk(
        dir: &Path,
        entries: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
    ) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                walk(&path, entries)?;
            } else {
                entries.insert(path.clone(), std::fs::read(path)?);
            }
        }
        Ok(())
    }
    let mut entries = Default::default();
    walk(root, &mut entries)?;
    Ok(entries)
}

#[tokio::test]
async fn gallery_mutations_recheck_manager_edit_grant_with_stale_actor() -> Result {
    use oxshelf_core::{
        DomainError,
        media::{ImageService, MediaStorage, PageImageKind},
    };
    let wiki = Wiki::new(true).await?;
    let manager = wiki.page("Manager view", "wysiwyg", "<p>Body</p>", None).await?;
    let owner = wiki.page("Image owner", "wysiwyg", "<p>Body</p>", None).await?;
    let retained = [
        Permission::BookViewAll,
        Permission::PageViewAll,
        Permission::ImageUpdateAll,
        Permission::ImageDeleteAll,
    ];
    let (writer, role) = wiki
        .account_with(
            "Gallery editor",
            &[retained.as_slice(), &[Permission::PageUpdateAll]].concat(),
        )
        .await?;
    let stale = wiki.repo.user_context(writer).await?;
    let disks = MediaStorage::new(
        &OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("STORAGE_TYPE", "local")])?,
        wiki._tmp.path(),
    )?;
    let service = ImageService::new(&wiki.repo, &disks);
    let png = laravel_rust_image::Image::create(32, 32)?.to_png()?.into_bytes();
    let image = service
        .create(
            &wiki.admin,
            PageImageKind::Gallery,
            owner.entity.key.id,
            "original.png",
            png,
        )
        .await?;
    let root = wiki._tmp.path().join("public/uploads");
    let files = file_snapshot(&root)?;
    assert!(!files.is_empty());
    let row = serde_json::to_value(service.details(&wiki.admin, image.id).await?)?;
    assert!(stale.has(Permission::PageUpdateAll));
    wiki.repo
        .update_role(
            &wiki.admin,
            role,
            &RoleInput {
                name: "Gallery editor",
                permissions: &retained,
                ..Default::default()
            },
        )
        .await?;
    let current = wiki.repo.user_context(writer).await?;
    assert!(service.can_update(&current, &image) && service.can_delete(&current, &image));
    assert!(matches!(
        service
            .update_for_page(&stale, manager.entity.key.id, image.id, "renamed")
            .await,
        Err(DomainError::Forbidden)
    ));
    assert!(matches!(
        service
            .delete_for_page(&stale, manager.entity.key.id, image.id)
            .await,
        Err(DomainError::Forbidden)
    ));
    assert_eq!(
        serde_json::to_value(service.details(&wiki.admin, image.id).await?)?,
        row
    );
    assert_eq!(file_snapshot(&root)?, files);
    Ok(())
}

#[tokio::test]
async fn revoked_settings_grant_cannot_mutate_recycle_bin_or_system_images() -> Result {
    use oxshelf_core::{
        DomainError,
        media::{ImageService, MediaStorage},
        settings::SettingsRepo,
        trash::TrashCan,
    };
    let wiki = Wiki::new(true).await?;
    let (user, role) = wiki
        .account_with("Settings operator", &[Permission::SettingsManage])
        .await?;
    let stale = wiki.repo.user_context(user).await?;
    let page = wiki.page("Recoverable", "wysiwyg", "<p>Body</p>", None).await?;
    let trash = TrashCan::new(&wiki.repo);
    let deletion = trash.soft_destroy_page(&wiki.admin, page.entity.key.id).await?;
    let disks = MediaStorage::new(
        &OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("STORAGE_TYPE", "local")])?,
        wiki._tmp.path(),
    )?;
    let images = ImageService::new(&wiki.repo, &disks);
    let png = laravel_rust_image::Image::create(32, 32)?.to_png()?.into_bytes();
    let image = images
        .save_system_image(&stale, "app-logo.png", png.clone(), None, None)
        .await?;
    let root = wiki._tmp.path().join("public/uploads");
    let files = file_snapshot(&root)?;
    assert!(!files.is_empty());
    wiki.repo
        .update_role(
            &wiki.admin,
            role,
            &RoleInput {
                name: "Settings operator",
                ..Default::default()
            },
        )
        .await?;

    let activity = || {
        oxshelf_core::db::query_scalar::<i64>("SELECT COUNT(*) FROM wave3_activities").fetch_one(&wiki.pool)
    };
    let before = activity().await?;
    let image_count =
        || oxshelf_core::db::query_scalar::<i64>("SELECT COUNT(*) FROM wave3_images").fetch_one(&wiki.pool);
    let count = image_count().await?;
    let settings = SettingsRepo::new(&wiki.repo);
    let queue = "oxshelf-pending-system-image-cleanups";
    let old_queue = settings.get(queue).await?;

    assert!(matches!(
        trash.restore_from_deletion(&stale, deletion).await,
        Err(DomainError::Forbidden)
    ));
    assert!(matches!(
        trash.restore_api_deletion(&stale, deletion).await,
        Err(DomainError::Forbidden)
    ));
    assert!(matches!(
        trash.destroy_from_deletion(&stale, deletion).await,
        Err(DomainError::Forbidden)
    ));
    assert!(matches!(
        trash.empty_recycle_bin(&stale).await,
        Err(DomainError::Forbidden)
    ));
    assert!(matches!(
        images
            .save_system_image(&stale, "app-logo.png", png, None, None)
            .await,
        Err(DomainError::Forbidden)
    ));
    assert!(matches!(
        images
            .record_pending_system_image_cleanup(&stale, &image.url)
            .await,
        Err(DomainError::Forbidden)
    ));
    assert!(matches!(
        images.delete_system_image_by_url(&stale, &image.url).await,
        Err(DomainError::Forbidden)
    ));

    assert_eq!(activity().await?, before);
    let remaining = trash.list_deletions(&wiki.admin).await?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, deletion);
    assert!(wiki.repo.page(page.entity.key.id).await?.is_none());
    assert_eq!(image_count().await?, count);
    assert!(images.serve(Some(&wiki.admin), &image.path).await.is_ok());
    assert_eq!(settings.get(queue).await?, old_queue);
    assert_eq!(file_snapshot(&root)?, files);
    Ok(())
}

#[tokio::test]
async fn readers_can_page_and_download_attachments_but_hidden_pages_stay_hidden() -> Result {
    let wiki = Wiki::new(true).await?;
    let page = wiki.page("Reader files", "wysiwyg", "<p>Body</p>", None).await?;
    let (reader, role) = wiki.account(false).await?;
    const READ: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    wiki.sign_in(reader, READ).await?;
    let attachment = wiki.reader_attachment(page.entity.key.id).await?;
    let path = wiki.path(&page);
    let list = format!("/ajax/pages/{}/attachments?page=2", page.entity.key.id);
    let html = status(
        wiki.request(Method::GET, &path, None, Some(READ), false).await?,
        StatusCode::OK,
    )
    .await?;
    assert!(html.contains("Reader attachment 25") && !html.contains("Reader attachment 26"));
    assert!(!html.contains("data-ox-media-manager"));
    let html = status(
        wiki.request(
            Method::GET,
            &format!("{path}?attachments_page=2"),
            None,
            Some(READ),
            false,
        )
        .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(!html.contains("Reader attachment 25") && html.contains("Reader attachment 26"));
    assert!(!html.contains("data-ox-media-manager"));
    let result: Value = wiki
        .request(Method::GET, &list, None, Some(READ), false)
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        result,
        json!({"page":2, "has_more":false, "attachments":[
            {"name":"Reader attachment 26.txt","url":format!("/docs/attachments/{attachment}")},
            {"name":"Reader http link","url":"http://http.example.test/doc"},
            {"name":"Reader https link","url":"https://https.example.test/doc"},
            {"name":"Reader mailto link","url":"mailto:docs@example.test"},
            {"name":"Reader tel link","url":"tel:+3212345678"},
            {"name":"Reader sftp link","url":"sftp://sftp.example.test/file"},
            {"name":"Reader ftp link","url":"ftp://files.example.test/manual.pdf"},
            {"name":"Reader nntp link","url":"nntp://news.example.test/group"},
            {"name":"Reader news link","url":"news:comp.lang.rust"}
        ]})
    );
    let download = format!("/attachments/{attachment}");
    let body = status(
        wiki.request(Method::GET, &download, None, Some(READ), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(body, "Reader attachment download");
    wiki.hide(page.entity.key, role).await?;
    for path in [path, list, download] {
        status(
            wiki.request(Method::GET, &path, None, Some(READ), false).await?,
            StatusCode::NOT_FOUND,
        )
        .await?;
    }

    // Revoking chapter visibility must hide the reader list, legacy list, and file GET/HEAD
    // even when the reader retains an explicit PageView grant on the page itself.
    // Authorized file responses must emit Cache-Control: private, no-store while keeping ETag/If-Range.
    let chapter = wiki
        .repo
        .create_chapter(
            &wiki.admin,
            wiki.book.key.id,
            &ContainerInput {
                name: "Chapter attachment gate",
                ..Default::default()
            },
        )
        .await?
        .entity;
    let chapter_page = wiki
        .repo
        .create_page(
            &wiki.admin,
            wiki.book.key.id,
            Some(chapter.key.id),
            &PageInput {
                name: Some("Chapter guarded page"),
                editor: Some("wysiwyg"),
                html: Some("<p>Guarded</p>"),
                ..Default::default()
            },
        )
        .await?;
    let chapter_attachment = wiki.reader_attachment(chapter_page.entity.key.id).await?;
    PermissionsUpdater::new(&wiki.repo)
        .update_entity_permissions(
            &wiki.admin,
            chapter_page.entity.key,
            &[EntityPermissionRule {
                role_id: role,
                view: true,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;
    let chapter_list = format!("/ajax/pages/{}/attachments?page=2", chapter_page.entity.key.id);
    let chapter_legacy_list = format!("/attachments/get/page/{}", chapter_page.entity.key.id);
    let chapter_download = format!("/attachments/{chapter_attachment}");
    status(
        wiki.request(Method::GET, &chapter_list, None, Some(READ), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    let legacy_html = status(
        wiki.request(Method::GET, &chapter_legacy_list, None, Some(READ), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(legacy_html.contains("Reader attachment 26.txt"));

    let get_resp = wiki
        .request(Method::GET, &chapter_download, None, Some(READ), false)
        .await?;
    assert_eq!(get_resp.status(), StatusCode::OK);
    assert_eq!(
        get_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    let etag = get_resp
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .ok_or("missing ETag on attachment download")?
        .to_owned();
    assert_eq!(get_resp.text().await?, "Reader attachment download");

    let head_resp = wiki
        .request(Method::HEAD, &chapter_download, None, Some(READ), false)
        .await?;
    assert_eq!(head_resp.status(), StatusCode::OK);
    assert_eq!(
        head_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(
        head_resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok()),
        Some(etag.as_str())
    );

    let ranged_resp = wiki
        .client
        .get(format!("{}{chapter_download}", wiki.base))
        .header(header::COOKIE, format!("{}={READ}", wiki.cookie))
        .header(header::RANGE, "bytes=0-5")
        .header(header::IF_RANGE, &etag)
        .send()
        .await?;
    assert_eq!(ranged_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        ranged_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(
        ranged_resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok()),
        Some(etag.as_str())
    );
    assert_eq!(
        ranged_resp
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some("bytes 0-5/26")
    );
    assert_eq!(ranged_resp.text().await?, "Reader");

    let mismatch_resp = wiki
        .client
        .get(format!("{}{chapter_download}", wiki.base))
        .header(header::COOKIE, format!("{}={READ}", wiki.cookie))
        .header(header::RANGE, "bytes=0-5")
        .header(header::IF_RANGE, "\"stale-etag\"")
        .send()
        .await?;
    assert_eq!(mismatch_resp.status(), StatusCode::OK);
    assert_eq!(
        mismatch_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(mismatch_resp.text().await?, "Reader attachment download");

    wiki.hide(chapter.key, role).await?;
    for (method, target) in [
        (Method::GET, chapter_list.as_str()),
        (Method::GET, chapter_legacy_list.as_str()),
        (Method::GET, chapter_download.as_str()),
        (Method::HEAD, chapter_download.as_str()),
    ] {
        status(
            wiki.request(method, target, None, Some(READ), false).await?,
            StatusCode::NOT_FOUND,
        )
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn template_search_and_conversion_keep_visibility_native_source_and_diagnostics() -> Result {
    let wiki = Wiki::new(true).await?;
    let (reader, role) = wiki.account(false).await?;
    const READ: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    wiki.sign_in(reader, READ).await?;
    let book = wiki.book.key.id;
    let mut last_id = None;
    for n in 1..=26 {
        let template = wiki
            .template(
                book,
                &format!("Guided template {n:02}"),
                "<p>Visible template</p>",
                None,
            )
            .await?;
        last_id = Some(template.entity.key.id);
    }
    let hidden_book = wiki
        .repo
        .create_book(
            &wiki.admin,
            &ContainerInput {
                name: "Hidden templates",
                ..Default::default()
            },
        )
        .await?
        .entity;
    let hidden = wiki
        .template(
            hidden_book.key.id,
            "Guided template hidden",
            "<p>Private</p>",
            None,
        )
        .await?;
    wiki.hide(hidden_book.key, role).await?;
    let picker = |page| format!("/ajax/editor/templates?search=gUiDeD&page={page}");
    for (page, len, more) in [(1, 25, true), (2, 1, false)] {
        let result: Value = wiki
            .request(Method::GET, &picker(page), None, Some(READ), false)
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(result["total"], 26);
        assert_eq!(result["page"], page);
        assert_eq!(result["has_more"], more);
        assert_eq!(result["templates"].as_array().ok_or("template list")?.len(), len);
        if page == 2 {
            assert_eq!(result["templates"][0]["id"], last_id.ok_or("last template")?);
        }
    }

    let path = |id| format!("/ajax/editor/templates/{id}");
    status(
        wiki.request(Method::GET, &path(hidden.entity.key.id), None, Some(READ), false)
            .await?,
        StatusCode::NOT_FOUND,
    )
    .await?;
    let markdown = "Setext heading\r\n==============\r\n\r\nRaw **source**";
    let native = wiki.template(book, "Native", "", Some(markdown)).await?;
    let result = wiki
        .editor(
            Method::GET,
            &format!("{}?mode=markdown", path(native.entity.key.id)),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(result["markdown"], markdown);
    assert_eq!(result["lossless"], true);
    let lossy = wiki
        .template(book, "Lossy", "<p><sub>Legacy formatting</sub></p>", None)
        .await?;
    let result = wiki
        .editor(Method::GET, &path(lossy.entity.key.id), None, StatusCode::OK)
        .await?;
    assert_eq!(result["lossless"], false);
    assert!(
        result["conversion_warnings"]
            .as_array()
            .is_some_and(|warnings| !warnings.is_empty())
    );
    assert_eq!(result["doc"]["type"], "doc");

    let rejected = wiki
        .template(book, "Rejected", "<p>Placeholder</p>", None)
        .await?;
    // Import-like fixture bypasses editor limits and stores an oversized legacy source.
    oxshelf_core::db::query("UPDATE wave3_entity_page_data SET html=? WHERE page_id=?")
        .bind("x".repeat(2_097_153))
        .bind(rejected.entity.key.id)
        .execute(&wiki.pool)
        .await?;
    let result = wiki
        .editor(
            Method::GET,
            &path(rejected.entity.key.id),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await?;
    assert_eq!(result["code"], "validation_error");
    assert!(result.get("doc").is_none());
    assert!(
        result["conversion_warnings"]
            .as_array()
            .is_some_and(|warnings| !warnings.is_empty())
    );

    let rejected_md = wiki
        .template(book, "Rejected Markdown", "", Some("# Placeholder"))
        .await?;
    oxshelf_core::db::query("UPDATE wave3_entity_page_data SET markdown=? WHERE page_id=?")
        .bind("m".repeat(2_097_153))
        .bind(rejected_md.entity.key.id)
        .execute(&wiki.pool)
        .await?;
    let result = wiki
        .editor(
            Method::GET,
            &format!("{}?mode=markdown", path(rejected_md.entity.key.id)),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await?;
    assert_eq!(result["code"], "validation_error");
    assert_eq!(result["lossless"], false);
    assert!(result.get("markdown").is_none());
    assert!(
        result["conversion_warnings"]
            .as_array()
            .is_some_and(|warnings| !warnings.is_empty())
    );
    Ok(())
}

#[tokio::test]
async fn large_pages_enforce_write_view_and_html_export_limits_with_rest_fallback() -> Result {
    let wiki = Wiki::new(true).await?;
    let token = wiki.token().await?;
    let paragraph = format!("<p>{}</p>", "x".repeat(2_097_152 / 2 - 7));
    let bytes = paragraph.repeat(2);
    let nodes = format!("{}<hr />", "<p>Node marker</p>".repeat(65_534));

    for (name, at_limit) in [("Byte limit", bytes), ("Node limit", nodes)] {
        let page = wiki.page(name, "wysiwyg", &at_limit, None).await?;
        assert!(page.html == at_limit, "{name} write changed the HTML");
        let over_limit = format!("{at_limit}<hr />");
        let failure = wiki
            .repo
            .create_page(
                &wiki.admin,
                wiki.book.key.id,
                None,
                &PageInput {
                    name: Some("Too large"),
                    editor: Some("wysiwyg"),
                    html: Some(&over_limit),
                    ..Default::default()
                },
            )
            .await;
        assert!(
            matches!(
                failure,
                Err(oxshelf_core::DomainError::Html(error))
                    if error.to_string() == "purifier resource limit exceeded"
            ),
            "{name} write must hit the sanitizer limit"
        );

        // Older imports may have written directly to storage.
        oxshelf_core::db::query("UPDATE wave3_entity_page_data SET html=? WHERE page_id=?")
            .bind(&over_limit)
            .bind(page.entity.key.id)
            .execute(&wiki.pool)
            .await?;
        let path = wiki.path(&page);
        let response = wiki
            .request(Method::GET, &path, None, Some(SESSION), false)
            .await?;
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{name} reader"
        );

        let response = wiki
            .client
            .get(format!("{}/api/pages/{}", wiki.base, page.entity.key.id))
            .header("authorization", &token)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{name} REST");
        let payload: Value = response.json().await?;
        assert!(
            payload["html"].as_str() == Some(over_limit.as_str()),
            "{name} REST"
        );
        assert_eq!(payload["raw_html"], over_limit);

        let response = wiki
            .request(
                Method::GET,
                &format!("{path}/export/html"),
                None,
                Some(SESSION),
                false,
            )
            .await?;
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{name} export"
        );
    }
    // Verify a 1.5 MiB HTML page (above the old 1 MiB cap, within the 2 MiB budget)
    // can be written end-to-end through the REST API and read back across REST, web, and HTML export.
    let large_rest_html = format!("<p>{}</p>", "r".repeat(1_500_000));
    let created = wiki
        .client
        .post(format!("{}/api/pages", wiki.base))
        .header("authorization", &token)
        .json(&json!({
            "book_id": wiki.book.key.id,
            "name": "Large REST page",
            "html": &large_rest_html,
        }))
        .send()
        .await?;
    assert_eq!(created.status(), StatusCode::OK, "POST /api/pages 1.5 MiB");
    let created_json: Value = created.json().await?;
    assert_eq!(created_json["html"].as_str(), Some(large_rest_html.as_str()));
    let created_id = created_json["id"].as_u64().ok_or("missing created page id")?;
    let created_page = wiki
        .repo
        .page(created_id)
        .await?
        .ok_or("missing created REST page")?;
    let web_resp = wiki
        .request(Method::GET, &wiki.path(&created_page), None, Some(SESSION), false)
        .await?;
    assert_eq!(web_resp.status(), StatusCode::OK, "web view 1.5 MiB");
    let export_resp = wiki
        .request(
            Method::GET,
            &format!("{}/export/html", wiki.path(&created_page)),
            None,
            Some(SESSION),
            false,
        )
        .await?;
    assert_eq!(export_resp.status(), StatusCode::OK, "HTML export 1.5 MiB");
    Ok(())
}

#[tokio::test]
async fn large_pages_rest_uses_legacy_fragment_sanitizing() -> Result {
    let wiki = Wiki::new(true).await?;
    let token = wiki.token().await?;
    let page = wiki
        .page("Legacy import", "wysiwyg", "<p>Placeholder</p>", None)
        .await?;
    let imported = format!(
        "<h2 id='outline'>Outline</h2><pre>{}<script>discard()</script></pre><p>End marker</p>",
        "x".repeat(2_097_152),
    );
    oxshelf_core::db::query("UPDATE wave3_entity_page_data SET html=? WHERE page_id=?")
        .bind(&imported)
        .bind(page.entity.key.id)
        .execute(&wiki.pool)
        .await?;
    let response = wiki
        .client
        .get(format!("{}/api/pages/{}", wiki.base, page.entity.key.id))
        .header("authorization", token)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value = response.json().await?;
    let html = payload["html"].as_str().ok_or("missing REST HTML")?;
    let split = imported.len() / 2;
    let first_len = split - "<h2 id='outline'>Outline</h2><pre>".len();
    let expected = format!(
        "<h2 id=\"outline\">Outline</h2><pre>{}</pre>{}<p>End marker</p>",
        "x".repeat(first_len),
        "x".repeat(2_097_152 - first_len),
    );
    assert!(html == expected);
    Ok(())
}

#[tokio::test]
async fn reader_surfaces_reject_unstable_stored_html_except_markdown_export() -> Result {
    let wiki = Wiki::new(true).await?;
    let token = wiki.token().await?;
    let page = wiki
        .page("Old notes", "wysiwyg", "<p>Placeholder</p>", None)
        .await?;
    let stored = format!("<!-- notes -->{}<p>Old source</p>", "\u{feff}".repeat(5));
    oxshelf_core::db::query("UPDATE wave3_entity_page_data SET html=? WHERE page_id=?")
        .bind(&stored)
        .bind(page.entity.key.id)
        .execute(&wiki.pool)
        .await?;
    assert!(matches!(
        oxshelf_core::entities::ContentOptions::default().prepare(&stored),
        Err(oxshelf_core::DomainError::Html(_))
    ));

    let path = wiki.path(&page);
    let response = wiki
        .request(Method::GET, &path, None, Some(SESSION), false)
        .await?;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let response = wiki
        .client
        .get(format!("{}/api/pages/{}", wiki.base, page.entity.key.id))
        .header("authorization", token)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let data: Value = response.json().await?;
    assert_eq!(data["error"]["validation"]["request"][0], "Invalid HTML content");

    for format in ["html", "plaintext"] {
        let response = wiki
            .request(
                Method::GET,
                &format!("{path}/export/{format}"),
                None,
                Some(SESSION),
                false,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY, "{format}");
    }

    let response = wiki
        .request(
            Method::GET,
            &format!("{path}/export/markdown"),
            None,
            Some(SESSION),
            false,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let markdown = response.text().await?;
    assert!(markdown.starts_with("# Old notes\n\n"));
    assert!(markdown.ends_with("Old source"));
    Ok(())
}

#[tokio::test]
async fn reader_and_api_preserve_leading_blank_lines_in_pre_blocks() -> Result {
    let wiki = Wiki::new(true).await?;
    let token = wiki.token().await?;
    let target = wiki
        .page(
            "Pre Target",
            "wysiwyg",
            "<pre id=\"inc-code\">\n\nIncluded</pre>",
            None,
        )
        .await?;
    let source_html = format!(
        "<h2>Code</h2><pre>\n\nNotes</pre><p>See [[Pre Target]] and {{{{@{}#inc-code}}}}</p>",
        target.entity.key.id
    );
    let page = wiki.page("Pre Host", "wysiwyg", &source_html, None).await?;
    assert!(page.html.contains("<pre>\n\nNotes</pre>"), "{}", page.html);

    // Web reader runs PageIncludeParser, graph::page_prose_for_actor_with_anchors,
    // and wiki::v2_prose_for_actor_inner (heading projection).
    let path = wiki.path(&page);
    let response = wiki
        .request(Method::GET, &path, None, Some(SESSION), false)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await?;
    let props = crate::inertia_test::parse_props(&body).ok_or("missing Wiki/PageShow props")?;
    let reader_html = props["screen"]["html"]
        .as_str()
        .ok_or_else(|| format!("missing screen.html in props: {props}"))?;
    assert!(
        reader_html.contains(">\n\nNotes</pre>"),
        "web reader dropped leading <pre> blank line: {reader_html}"
    );
    assert!(
        reader_html.contains("\n\nIncluded</pre>"),
        "web reader dropped leading <pre> blank line from include: {reader_html}"
    );

    // REST API renders HTML via PageIncludeParser::render_api.
    let response = wiki
        .client
        .get(format!("{}/api/pages/{}", wiki.base, page.entity.key.id))
        .header("authorization", token)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let payload: Value = response.json().await?;
    let api_html = payload["html"].as_str().ok_or("missing REST html")?;
    assert!(
        api_html.contains("<pre>\n\nNotes</pre>") || api_html.contains(">\n\nNotes</pre>"),
        "REST API dropped leading <pre> blank line: {api_html}"
    );
    assert!(
        api_html.contains("\n\nIncluded</pre>"),
        "REST API dropped leading <pre> blank line from include: {api_html}"
    );
    Ok(())
}

#[tokio::test]
async fn tags_only_publish_records_version_for_all_sources() -> Result {
    let wiki = Wiki::new(true).await?;
    for mode in ["html", "blocks", "markdown"] {
        let source = if mode == "markdown" {
            Some("# Existing")
        } else {
            None
        };
        let page = wiki
            .page(
                &format!("Tags only {mode}"),
                if source.is_some() { "markdown" } else { "wysiwyg" },
                if source.is_some() { "" } else { "<p>Existing</p>" },
                source,
            )
            .await?;
        let id = page.entity.key.id;
        let path = format!("/ajax/pages/{id}/doc");
        if mode == "blocks" {
            let open = wiki.editor(Method::GET, &path, None, StatusCode::OK).await?;
            wiki.editor(
                Method::POST,
                &format!("{path}-publish"),
                Some(edit(&open, document("Canonical body"))),
                StatusCode::OK,
            )
            .await?;
        }
        let before = wiki.repo.page(id).await?.ok_or("missing page")?;
        let revisions_before = wiki.repo.list_revisions(&wiki.admin, id).await?.len();
        let open = wiki.editor(Method::GET, &path, None, StatusCode::OK).await?;
        let mut payload = json!({
            "expected_revision_count": open["revision_count"], "expected_draft_generation": open["draft_generation"],
            "tags": [{"name": "Topic", "value": "Notes"}],
        });
        if mode == "markdown" {
            payload["markdown"] = open["raw_markdown"].clone();
        } else if mode == "blocks" {
            payload["doc"] = open["doc"].clone();
        }
        let published = wiki
            .editor(
                Method::POST,
                &format!("{path}-publish"),
                Some(payload),
                StatusCode::OK,
            )
            .await?;
        assert_eq!(published["tags"][0]["name"], "Topic");
        assert_eq!(published["tags"][0]["value"], "Notes");
        assert_eq!(
            published["tags"][0]["url"],
            "/docs/search?term=%5BTopic%3DNotes%5D"
        );
        let after = wiki.repo.page(id).await?.ok_or("missing published page")?;
        assert_eq!(after.revision_count, before.revision_count + 1, "{mode}");
        assert_eq!(after.html, before.html, "{mode}");
        assert_eq!(after.markdown, before.markdown, "{mode}");
        assert_eq!(
            wiki.repo.list_revisions(&wiki.admin, id).await?.len(),
            revisions_before + 1,
            "{mode}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn publish_summary_counts_unicode_characters_without_touching_draft_on_rejection() -> Result {
    let wiki = Wiki::new(true).await?;
    let page = wiki
        .page("Summary boundary", "wysiwyg", "<p>Existing</p>", None)
        .await?;
    let id = page.entity.key.id;
    let path = format!("/ajax/pages/{id}/doc");
    let open = wiki.editor(Method::GET, &path, None, StatusCode::OK).await?;
    let saved = wiki
        .editor(
            Method::POST,
            &format!("{path}-draft"),
            Some(edit(&open, document("Private draft"))),
            StatusCode::OK,
        )
        .await?;
    let mut before = wiki.editor(Method::GET, &path, None, StatusCode::OK).await?;
    let revisions = wiki.repo.list_revisions(&wiki.admin, id).await?.len();
    let mut submit = edit(&saved, document("Private draft"));
    submit["summary"] = json!("😀".repeat(192));
    let rejected = wiki
        .editor(
            Method::POST,
            &format!("{path}-publish"),
            Some(submit.clone()),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await?;
    assert_eq!(rejected["code"], "validation_error");
    let mut after = wiki.editor(Method::GET, &path, None, StatusCode::OK).await?;
    before.as_object_mut().map(|o| o.remove("updated_relative"));
    after.as_object_mut().map(|o| o.remove("updated_relative"));
    assert_eq!(after, before);
    assert_eq!(wiki.repo.list_revisions(&wiki.admin, id).await?.len(), revisions);
    let summary = "😀".repeat(191);
    submit["summary"] = json!(summary);
    wiki.editor(
        Method::POST,
        &format!("{path}-publish"),
        Some(submit),
        StatusCode::OK,
    )
    .await?;
    let versions = wiki.repo.list_revisions(&wiki.admin, id).await?;
    assert_eq!(versions[0].summary.as_deref(), Some(summary.as_str()));
    Ok(())
}

#[tokio::test]
async fn restricted_images_and_legacy_attachment_edit_require_chapter_visibility() -> Result {
    use oxshelf_core::{
        attachments::AttachmentService,
        media::{ImageService, MediaStorage, PageImageKind},
    };
    let wiki = Wiki::new_with_options(true, &[("STORAGE_TYPE", "local_secure_restricted")]).await?;
    let (editor_id, role) = wiki
        .account_with(
            "Chapter editor",
            &[
                Permission::BookViewAll,
                Permission::ChapterViewAll,
                Permission::PageViewAll,
                Permission::PageUpdateAll,
                Permission::AttachmentUpdateAll,
            ],
        )
        .await?;
    const EDIT: &str = "abababababababababababababababababababab";
    wiki.sign_in(editor_id, EDIT).await?;
    let chapter = wiki
        .repo
        .create_chapter(
            &wiki.admin,
            wiki.book.key.id,
            &ContainerInput {
                name: "Restricted chapter",
                ..Default::default()
            },
        )
        .await?
        .entity;
    let page = wiki
        .repo
        .create_page(
            &wiki.admin,
            wiki.book.key.id,
            Some(chapter.key.id),
            &PageInput {
                name: Some("Restricted chapter page"),
                editor: Some("wysiwyg"),
                html: Some("<p>Guarded</p>"),
                ..Default::default()
            },
        )
        .await?;
    PermissionsUpdater::new(&wiki.repo)
        .update_entity_permissions(
            &wiki.admin,
            page.entity.key,
            &[EntityPermissionRule {
                role_id: role,
                view: true,
                create: false,
                update: true,
                delete: false,
            }],
            None,
        )
        .await?;
    let config = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("APP_URL", &wiki.base),
        ("STORAGE_TYPE", "local_secure_restricted"),
    ])?;
    let disks = MediaStorage::new(&config, wiki._tmp.path())?;
    let images = ImageService::new(&wiki.repo, &disks).for_page_manager();
    let png = std::fs::read(Path::new(ROOT).join("crates/oxshelf/public/logo.png"))?;
    let gallery = images
        .create(
            &wiki.admin,
            PageImageKind::Gallery,
            page.entity.key.id,
            "ChapterSecretGallery.png",
            png.clone(),
        )
        .await?;
    let drawing = images
        .create(
            &wiki.admin,
            PageImageKind::Drawio,
            page.entity.key.id,
            "ChapterSecretDrawing.png",
            png,
        )
        .await?;
    let gallery_json = serde_json::to_value(&gallery)?;
    let drawing_json = serde_json::to_value(&drawing)?;
    let gallery_thumb = gallery_json["thumbs"]["gallery"]
        .as_str()
        .ok_or("missing gallery thumb")?
        .strip_prefix(&wiki.base)
        .ok_or("gallery thumb prefix")?
        .to_owned();
    let drawing_thumb = drawing_json["thumbs"]["gallery"]
        .as_str()
        .ok_or("missing drawing thumb")?
        .strip_prefix(&wiki.base)
        .ok_or("drawing thumb prefix")?
        .to_owned();
    let attachments = AttachmentService::new(&wiki.repo, &disks).for_page_manager();
    let link = attachments
        .link(
            &wiki.admin,
            page.entity.key.id,
            "Chapter secret link",
            "https://secret.example.test/chapter-doc",
        )
        .await?;

    let gallery_orig = gallery.path.clone();
    let drawing_orig = drawing.path.clone();
    let gallery_page_list = format!(
        "/images/gallery?uploaded_to={}&filter_type=page",
        page.entity.key.id
    );
    let gallery_details = format!("/images/edit/{}", gallery.id);
    let drawing_bytes = format!("/images/drawio/base64/{}", drawing.id);
    let attachment_edit = format!("/attachments/edit/{}", link.id);

    // Before chapter revocation, all file reads, gallery/drawing reads, and legacy edit form succeed.
    for path in [&gallery_orig, &gallery_thumb, &drawing_orig, &drawing_thumb] {
        for method in [Method::GET, Method::HEAD] {
            let resp = wiki.request(method, path, None, Some(EDIT), false).await?;
            assert_eq!(resp.status(), StatusCode::OK, "before revoke {path}");
            assert_eq!(
                resp.headers()
                    .get(header::CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("private, no-store")
            );
        }
    }
    let list_before = status(
        wiki.request(Method::GET, "/images/gallery", None, Some(EDIT), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(list_before.contains("ChapterSecretGallery.png"));
    let drawio_list_before = status(
        wiki.request(Method::GET, "/images/drawio", None, Some(EDIT), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(drawio_list_before.contains("ChapterSecretDrawing.png"));
    let page_list_before = status(
        wiki.request(Method::GET, &gallery_page_list, None, Some(EDIT), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(page_list_before.contains("ChapterSecretGallery.png"));
    let details_before = status(
        wiki.request(Method::GET, &gallery_details, None, Some(EDIT), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(details_before.contains("ChapterSecretGallery.png"));
    status(
        wiki.request(Method::GET, &drawing_bytes, None, Some(EDIT), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    let edit_form_before = status(
        wiki.request(Method::GET, &attachment_edit, None, Some(EDIT), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(
        edit_form_before.contains("Chapter secret link")
            && edit_form_before.contains("https://secret.example.test/chapter-doc")
    );

    // Revoke chapter visibility while retaining explicit PageView + PageUpdate grants on the page.
    wiki.hide(chapter.key, role).await?;

    for path in [&gallery_orig, &gallery_thumb, &drawing_orig, &drawing_thumb] {
        for method in [Method::GET, Method::HEAD] {
            status(
                wiki.request(method, path, None, Some(EDIT), false).await?,
                StatusCode::NOT_FOUND,
            )
            .await?;
        }
    }
    for path in [
        &gallery_page_list,
        &gallery_details,
        &drawing_bytes,
        &attachment_edit,
    ] {
        status(
            wiki.request(Method::GET, path, None, Some(EDIT), false).await?,
            StatusCode::NOT_FOUND,
        )
        .await?;
    }
    let list_after = status(
        wiki.request(Method::GET, "/images/gallery", None, Some(EDIT), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(!list_after.contains("ChapterSecretGallery.png"));
    let drawio_list_after = status(
        wiki.request(Method::GET, "/images/drawio", None, Some(EDIT), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(!drawio_list_after.contains("ChapterSecretDrawing.png"));
    Ok(())
}

#[tokio::test]
async fn image_usage_enforces_chapter_visibility_and_keeps_visible_references() -> Result {
    use oxshelf_core::media::{ImageService, MediaStorage, PageImageKind};

    let wiki = Wiki::new(false).await?;
    let (viewer_id, role) = wiki
        .account_with(
            "Usage Viewer",
            &[
                Permission::BookViewAll,
                Permission::ChapterViewAll,
                Permission::PageViewAll,
            ],
        )
        .await?;
    const VIEWER: &str = "abababababababababababababababababababab";
    wiki.sign_in(viewer_id, VIEWER).await?;

    let owner_page = wiki
        .page("Visible image owner", "wysiwyg", "<p>Owner</p>", None)
        .await?;
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", &wiki.base)])?;
    let disks = MediaStorage::new(&config, wiki._tmp.path())?;
    let images = ImageService::new(&wiki.repo, &disks).with_strict_hierarchy();
    let png = std::fs::read(Path::new(ROOT).join("crates/oxshelf/public/logo.png"))?;
    let gallery = images
        .create(
            &wiki.admin,
            PageImageKind::Gallery,
            owner_page.entity.key.id,
            "SharedUsagePhoto.png",
            png,
        )
        .await?;

    let visible_ref = wiki
        .page(
            "Visible usage reference",
            "wysiwyg",
            &format!(r#"<p><img src="{}" alt="shared"></p>"#, gallery.url),
            None,
        )
        .await?;
    let chapter = wiki
        .repo
        .create_chapter(
            &wiki.admin,
            wiki.book.key.id,
            &ContainerInput {
                name: "Usage Secret Chapter",
                ..Default::default()
            },
        )
        .await?
        .entity;
    let chapter_ref = wiki
        .repo
        .create_page(
            &wiki.admin,
            wiki.book.key.id,
            Some(chapter.key.id),
            &PageInput {
                name: Some("Chapter secret usage reference"),
                editor: Some("wysiwyg"),
                html: Some(&format!(r#"<p><img src="{}" alt="shared"></p>"#, gallery.url)),
                ..Default::default()
            },
        )
        .await?;
    // Give the viewer an explicit page-view override on the chapter page so only chapter revocation hides it.
    PermissionsUpdater::new(&wiki.repo)
        .update_entity_permissions(
            &wiki.admin,
            chapter_ref.entity.key,
            &[EntityPermissionRule {
                role_id: role,
                view: true,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;

    let usage_path = format!("/images/edit/{}?delete=1", gallery.id);
    let visible_link = format!("/link/{}", visible_ref.entity.key.id);
    let chapter_link = format!("/link/{}", chapter_ref.entity.key.id);

    let before = status(
        wiki.request(Method::GET, &usage_path, None, Some(VIEWER), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(before.contains("SharedUsagePhoto.png"));
    assert!(before.contains("Visible usage reference") && before.contains(&visible_link));
    assert!(before.contains("Chapter secret usage reference") && before.contains(&chapter_link));

    wiki.hide(chapter.key, role).await?;

    let after = status(
        wiki.request(Method::GET, &usage_path, None, Some(VIEWER), false)
            .await?,
        StatusCode::OK,
    )
    .await?;
    assert!(after.contains("SharedUsagePhoto.png"));
    assert!(after.contains("Visible usage reference") && after.contains(&visible_link));
    assert!(
        !after.contains("Chapter secret usage reference") && !after.contains(&chapter_link),
        "revoked chapter referencing page must be omitted from usage results: {after}"
    );
    Ok(())
}

#[tokio::test]
async fn legacy_media_and_attachment_writes_preserve_page_update_and_chapter_visibility_on_drafts() -> Result
{
    use base64::Engine as _;

    let wiki = Wiki::new(false).await?;
    let chapter = wiki
        .repo
        .create_chapter(
            &wiki.admin,
            wiki.book.key.id,
            &ContainerInput {
                name: "Draft Media Chapter",
                ..Default::default()
            },
        )
        .await?
        .entity;

    let png = std::fs::read(Path::new(ROOT).join("crates/oxshelf/public/logo.png"))?;
    let drawio_uri = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&png)
    );

    let send_multipart = |session: &str,
                          path: &str,
                          fields: &[(&str, &str)],
                          file: Option<(&str, &str, &str, &[u8])>| {
        let mut body = Vec::new();
        for (name, value) in fields {
            body.extend_from_slice(
                format!(
                    "--oxshelf-wave3\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        if let Some((field, filename, content_type, bytes)) = file {
            body.extend_from_slice(
                format!(
                    "--oxshelf-wave3\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--oxshelf-wave3--\r\n");
        wiki.client
            .post(format!("{}{path}", wiki.base))
            .header("cookie", format!("{}={session}", wiki.cookie))
            .header("x-csrf-token", CSRF)
            .header("content-type", "multipart/form-data; boundary=oxshelf-wave3")
            .body(body)
            .send()
    };

    // Case A: Draft owner with PageCreate + upload perms, but WITHOUT PageUpdate,
    // must be denied by legacy HTTP attachment and image write routes.
    let (create_only_id, _) = wiki
        .account_with(
            "Draft Create Only",
            &[
                Permission::BookViewAll,
                Permission::ChapterViewAll,
                Permission::PageViewAll,
                Permission::PageCreateAll,
                Permission::AttachmentCreateAll,
                Permission::ImageCreateAll,
            ],
        )
        .await?;
    const CREATE_ONLY: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
    wiki.sign_in(create_only_id, CREATE_ONLY).await?;
    let create_only_ctx = wiki.repo.user_context(create_only_id).await?;
    let draft_a = wiki
        .repo
        .create_draft_page(&create_only_ctx, wiki.book.key.id, Some(chapter.key.id))
        .await?;
    let draft_a_id = draft_a.entity.key.id.to_string();

    for (label, resp) in [
        (
            "link",
            send_multipart(
                CREATE_ONLY,
                "/attachments/link",
                &[
                    ("uploaded_to", &draft_a_id),
                    ("name", "Denied link"),
                    ("url", "https://example.test/denied"),
                ],
                None,
            )
            .await?,
        ),
        (
            "upload",
            send_multipart(
                CREATE_ONLY,
                "/attachments/upload",
                &[("uploaded_to", &draft_a_id)],
                Some(("file", "denied.txt", "text/plain", b"denied")),
            )
            .await?,
        ),
        (
            "gallery",
            send_multipart(
                CREATE_ONLY,
                "/images/gallery",
                &[("uploaded_to", &draft_a_id)],
                Some(("file", "denied.png", "image/png", &png)),
            )
            .await?,
        ),
        (
            "drawio",
            send_multipart(
                CREATE_ONLY,
                "/images/drawio",
                &[("uploaded_to", &draft_a_id), ("image", &drawio_uri)],
                None,
            )
            .await?,
        ),
    ] {
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "create-only draft owner must be denied legacy {label} write without PageUpdate"
        );
    }

    // Case B: Draft owner who retains PageUpdate + upload perms, after losing parent PageCreate,
    // must still succeed on legacy HTTP attachment and image write routes while the chapter is visible,
    // and be blocked (404) once the chapter is hidden even with an explicit page update grant.
    let (update_only_id, update_only_role) = wiki
        .account_with(
            "Draft Update Without Create",
            &[
                Permission::BookViewAll,
                Permission::ChapterViewAll,
                Permission::PageViewAll,
                Permission::PageCreateAll,
                Permission::PageUpdateOwn,
                Permission::RestrictionsManageOwn,
                Permission::AttachmentCreateAll,
                Permission::ImageCreateAll,
            ],
        )
        .await?;
    const UPDATE_ONLY: &str = "efefefefefefefefefefefefefefefefefefefef";
    wiki.sign_in(update_only_id, UPDATE_ONLY).await?;
    let update_only_ctx = wiki.repo.user_context(update_only_id).await?;
    let draft_b = wiki
        .repo
        .create_draft_page(&update_only_ctx, wiki.book.key.id, Some(chapter.key.id))
        .await?;
    let draft_b_id = draft_b.entity.key.id.to_string();
    // Give the draft an explicit PageView + PageUpdate grant so only chapter revocation hides it later.
    PermissionsUpdater::new(&wiki.repo)
        .update_entity_permissions(
            &update_only_ctx,
            draft_b.entity.key,
            &[EntityPermissionRule {
                role_id: update_only_role,
                view: true,
                create: false,
                update: true,
                delete: false,
            }],
            None,
        )
        .await?;

    // Remove PageCreateAll and RestrictionsManageOwn so the owner has PageUpdateOwn without parent PageCreate.
    wiki.repo
        .update_role(
            &wiki.admin,
            update_only_role,
            &RoleInput {
                name: "Draft Update Without Create",
                permissions: &[
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                    Permission::PageUpdateOwn,
                    Permission::AttachmentCreateAll,
                    Permission::ImageCreateAll,
                ],
                ..Default::default()
            },
        )
        .await?;

    for (label, resp) in [
        (
            "link",
            send_multipart(
                UPDATE_ONLY,
                "/attachments/link",
                &[
                    ("uploaded_to", &draft_b_id),
                    ("name", "Allowed legacy link"),
                    ("url", "https://example.test/allowed"),
                ],
                None,
            )
            .await?,
        ),
        (
            "upload",
            send_multipart(
                UPDATE_ONLY,
                "/attachments/upload",
                &[("uploaded_to", &draft_b_id)],
                Some(("file", "allowed.txt", "text/plain", b"allowed")),
            )
            .await?,
        ),
        (
            "gallery",
            send_multipart(
                UPDATE_ONLY,
                "/images/gallery",
                &[("uploaded_to", &draft_b_id)],
                Some(("file", "allowed.png", "image/png", &png)),
            )
            .await?,
        ),
        (
            "drawio",
            send_multipart(
                UPDATE_ONLY,
                "/images/drawio",
                &[("uploaded_to", &draft_b_id), ("image", &drawio_uri)],
                None,
            )
            .await?,
        ),
    ] {
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "draft owner with PageUpdateOwn and no parent PageCreate must still succeed on legacy {label} write"
        );
    }

    // Revoking chapter visibility still blocks legacy writes even with the explicit PageView + PageUpdate grant on the draft.
    wiki.hide(chapter.key, update_only_role).await?;

    for (label, resp) in [
        (
            "link",
            send_multipart(
                UPDATE_ONLY,
                "/attachments/link",
                &[
                    ("uploaded_to", &draft_b_id),
                    ("name", "Hidden chapter link"),
                    ("url", "https://example.test/hidden"),
                ],
                None,
            )
            .await?,
        ),
        (
            "upload",
            send_multipart(
                UPDATE_ONLY,
                "/attachments/upload",
                &[("uploaded_to", &draft_b_id)],
                Some(("file", "hidden.txt", "text/plain", b"hidden")),
            )
            .await?,
        ),
        (
            "gallery",
            send_multipart(
                UPDATE_ONLY,
                "/images/gallery",
                &[("uploaded_to", &draft_b_id)],
                Some(("file", "hidden.png", "image/png", &png)),
            )
            .await?,
        ),
        (
            "drawio",
            send_multipart(
                UPDATE_ONLY,
                "/images/drawio",
                &[("uploaded_to", &draft_b_id), ("image", &drawio_uri)],
                None,
            )
            .await?,
        ),
    ] {
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "revoked chapter must still block legacy {label} write on draft"
        );
    }
    Ok(())
}

#[tokio::test]
async fn api_image_mutations_enforce_chapter_visibility_and_preserve_records_on_revocation() -> Result {
    use oxshelf_core::media::{GalleryFilter, ImageService, MediaStorage, PageImageKind};

    let wiki = Wiki::new_with_options(false, &[("STORAGE_TYPE", "local_secure_restricted")]).await?;
    let (user_id, role) = wiki
        .account_with(
            "API Image Editor",
            &[
                Permission::BookViewAll,
                Permission::ChapterViewAll,
                Permission::PageViewAll,
                Permission::PageUpdateAll,
                Permission::ImageCreateAll,
                Permission::ImageUpdateAll,
                Permission::ImageDeleteAll,
                Permission::AccessApi,
            ],
        )
        .await?;
    let token = ApiTokenRepo::new(&wiki.repo)
        .create(&wiki.admin, user_id, "API image mutation token", None)
        .await?;
    let auth = format!("Token {}:{}", token.token.token_id, token.secret);

    let chapter = wiki
        .repo
        .create_chapter(
            &wiki.admin,
            wiki.book.key.id,
            &ContainerInput {
                name: "API Secret Chapter",
                ..Default::default()
            },
        )
        .await?
        .entity;
    let page = wiki
        .repo
        .create_page(
            &wiki.admin,
            wiki.book.key.id,
            Some(chapter.key.id),
            &PageInput {
                name: Some("API chapter page"),
                editor: Some("wysiwyg"),
                html: Some("<p>API chapter body</p>"),
                ..Default::default()
            },
        )
        .await?;
    // Explicit page view + update override ensures only chapter revocation removes access.
    PermissionsUpdater::new(&wiki.repo)
        .update_entity_permissions(
            &wiki.admin,
            page.entity.key,
            &[EntityPermissionRule {
                role_id: role,
                view: true,
                create: false,
                update: true,
                delete: false,
            }],
            None,
        )
        .await?;

    let png = std::fs::read(Path::new(ROOT).join("crates/oxshelf/public/logo.png"))?;
    // Distinct valid 1x1 red PNG so any erroneous in-place overwrite changes stored bytes.
    let alt_png: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00,
        0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xde, 0x00,
        0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01,
        0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60,
        0x82,
    ];
    assert_ne!(png.as_slice(), alt_png);
    let page_id_str = page.entity.key.id.to_string();

    let send_api_multipart = |method: Method,
                              path: &str,
                              fields: &[(&str, &str)],
                              file: Option<(&str, &str, &[u8])>| {
        let mut body = Vec::new();
        for (name, value) in fields {
            body.extend_from_slice(
                format!(
                    "--oxshelf-api\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        if let Some((filename, content_type, bytes)) = file {
            body.extend_from_slice(
                format!(
                    "--oxshelf-api\r\nContent-Disposition: form-data; name=\"image\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--oxshelf-api--\r\n");
        wiki.client
            .request(method, format!("{}{path}", wiki.base))
            .header("authorization", &auth)
            .header("content-type", "multipart/form-data; boundary=oxshelf-api")
            .body(body)
            .send()
    };

    // Before chapter revocation: create, list, detail, data, update/replace, and delete succeed.
    let created_keep_resp = send_api_multipart(
        Method::POST,
        "/api/image-gallery",
        &[
            ("type", "gallery"),
            ("uploaded_to", &page_id_str),
            ("name", "KeepBeforeRevoke"),
        ],
        Some(("keep.png", "image/png", &png)),
    )
    .await?;
    assert_eq!(created_keep_resp.status(), StatusCode::OK);
    let created_keep: Value = created_keep_resp.json().await?;
    let keep_id = created_keep["id"].as_u64().ok_or("missing keep id")? as u32;

    let created_del_resp = send_api_multipart(
        Method::POST,
        "/api/image-gallery",
        &[
            ("type", "gallery"),
            ("uploaded_to", &page_id_str),
            ("name", "DeleteBeforeRevoke"),
        ],
        Some(("delete.png", "image/png", &png)),
    )
    .await?;
    assert_eq!(created_del_resp.status(), StatusCode::OK);
    let created_del: Value = created_del_resp.json().await?;
    let del_id = created_del["id"].as_u64().ok_or("missing del id")? as u32;

    let updated_before = send_api_multipart(
        Method::PUT,
        &format!("/api/image-gallery/{keep_id}"),
        &[("name", "RenamedBeforeRevoke")],
        Some(("replaced.png", "image/png", &png)),
    )
    .await?;
    assert_eq!(updated_before.status(), StatusCode::OK);

    let list_before: Value = wiki
        .client
        .get(format!("{}/api/image-gallery", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?
        .json()
        .await?;
    assert!(
        list_before["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == keep_id))
    );
    let detail_before = wiki
        .client
        .get(format!("{}/api/image-gallery/{keep_id}", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?;
    assert_eq!(detail_before.status(), StatusCode::OK);
    let data_before = wiki
        .client
        .get(format!("{}/api/image-gallery/{keep_id}/data", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?;
    assert_eq!(data_before.status(), StatusCode::OK);
    assert!(!data_before.bytes().await?.is_empty());

    let deleted_before = wiki
        .client
        .delete(format!("{}/api/image-gallery/{del_id}", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?;
    assert_eq!(deleted_before.status(), StatusCode::NO_CONTENT);

    // Snapshot surviving image record, page image IDs, and served bytes before revoking chapter visibility.
    let config = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("APP_URL", &wiki.base),
        ("STORAGE_TYPE", "local_secure_restricted"),
    ])?;
    let disks = MediaStorage::new(&config, wiki._tmp.path())?;
    let admin_images = ImageService::new(&wiki.repo, &disks);
    let page_ids_before: Vec<u32> = admin_images
        .list(
            &wiki.admin,
            PageImageKind::Gallery,
            GalleryFilter {
                page: 1,
                uploaded_to: Some(page.entity.key.id),
                filter_type: Some("page"),
                search: None,
            },
        )
        .await?
        .0
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(page_ids_before, vec![keep_id]);
    let before_record = admin_images.details(&wiki.admin, keep_id).await?;
    let before_file = wiki
        .request(Method::GET, &before_record.path, None, Some(SESSION), false)
        .await?;
    assert_eq!(before_file.status(), StatusCode::OK);
    let before_bytes = before_file.bytes().await?;
    assert!(!before_bytes.is_empty());

    // Revoke chapter visibility while retaining explicit page view + update and image grants.
    wiki.hide(chapter.key, role).await?;

    let list_after: Value = wiki
        .client
        .get(format!("{}/api/image-gallery", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?
        .json()
        .await?;
    assert!(
        list_after["data"]
            .as_array()
            .is_some_and(|rows| !rows.iter().any(|row| row["id"] == keep_id))
    );
    let detail_after = wiki
        .client
        .get(format!("{}/api/image-gallery/{keep_id}", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?;
    assert_eq!(detail_after.status(), StatusCode::NOT_FOUND);
    let data_after = wiki
        .client
        .get(format!("{}/api/image-gallery/{keep_id}/data", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?;
    assert_eq!(data_after.status(), StatusCode::NOT_FOUND);

    let create_after = send_api_multipart(
        Method::POST,
        "/api/image-gallery",
        &[
            ("type", "gallery"),
            ("uploaded_to", &page_id_str),
            ("name", "CreateAfterRevoke"),
        ],
        Some(("after.png", "image/png", alt_png)),
    )
    .await?;
    assert_eq!(create_after.status(), StatusCode::NOT_FOUND);

    let update_after = send_api_multipart(
        Method::PUT,
        &format!("/api/image-gallery/{keep_id}"),
        &[("name", "TamperedAfterRevoke")],
        Some(("tampered.png", "image/png", alt_png)),
    )
    .await?;
    assert_eq!(update_after.status(), StatusCode::NOT_FOUND);

    let delete_after = wiki
        .client
        .delete(format!("{}/api/image-gallery/{keep_id}", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?;
    assert_eq!(delete_after.status(), StatusCode::NOT_FOUND);

    // Confirm page image IDs, surviving record, and served file bytes remain intact.
    let page_ids_after: Vec<u32> = admin_images
        .list(
            &wiki.admin,
            PageImageKind::Gallery,
            GalleryFilter {
                page: 1,
                uploaded_to: Some(page.entity.key.id),
                filter_type: Some("page"),
                search: None,
            },
        )
        .await?
        .0
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(page_ids_after, page_ids_before);
    let after_record = admin_images.details(&wiki.admin, keep_id).await?;
    assert_eq!(after_record.name, before_record.name);
    assert_eq!(after_record.path, before_record.path);
    assert_eq!(after_record.url, before_record.url);
    let after_file = wiki
        .request(Method::GET, &after_record.path, None, Some(SESSION), false)
        .await?;
    assert_eq!(after_file.status(), StatusCode::OK);
    let after_bytes = after_file.bytes().await?;
    assert_eq!(after_bytes, before_bytes);
    Ok(())
}

#[tokio::test]
async fn api_attachments_enforce_chapter_visibility_across_list_read_and_mutations() -> Result {
    let wiki = Wiki::new(false).await?;
    let (user_id, role) = wiki
        .account_with(
            "API Attachment Editor",
            &[
                Permission::BookViewAll,
                Permission::ChapterViewAll,
                Permission::PageViewAll,
                Permission::PageCreateAll,
                Permission::PageUpdateAll,
                Permission::AttachmentCreateAll,
                Permission::AttachmentUpdateAll,
                Permission::AttachmentDeleteAll,
                Permission::AccessApi,
            ],
        )
        .await?;
    let token = ApiTokenRepo::new(&wiki.repo)
        .create(&wiki.admin, user_id, "API attachment token", None)
        .await?;
    let auth = format!("Token {}:{}", token.token.token_id, token.secret);
    let admin_auth = wiki.token().await?;

    let chapter = wiki
        .repo
        .create_chapter(
            &wiki.admin,
            wiki.book.key.id,
            &ContainerInput {
                name: "API Attachment Chapter",
                ..Default::default()
            },
        )
        .await?
        .entity;
    let visible_chapter = wiki
        .repo
        .create_chapter(
            &wiki.admin,
            wiki.book.key.id,
            &ContainerInput {
                name: "Visible Draft Chapter",
                ..Default::default()
            },
        )
        .await?
        .entity;
    let chapter_page = wiki
        .repo
        .create_page(
            &wiki.admin,
            wiki.book.key.id,
            Some(chapter.key.id),
            &PageInput {
                name: Some("Attachment chapter page"),
                editor: Some("wysiwyg"),
                html: Some("<p>Chapter attachments</p>"),
                ..Default::default()
            },
        )
        .await?;
    let visible_page = wiki
        .page(
            "Attachment visible page",
            "wysiwyg",
            "<p>Visible attachments</p>",
            None,
        )
        .await?;
    let actor_ctx = wiki.repo.user_context(user_id).await?;
    let visible_draft = wiki
        .repo
        .create_draft_page(&actor_ctx, wiki.book.key.id, Some(visible_chapter.key.id))
        .await?;

    PermissionsUpdater::new(&wiki.repo)
        .update_entity_permissions(
            &wiki.admin,
            chapter_page.entity.key,
            &[EntityPermissionRule {
                role_id: role,
                view: true,
                create: false,
                update: true,
                delete: false,
            }],
            None,
        )
        .await?;

    let send_att_multipart = |method: Method,
                              path: &str,
                              fields: &[(&str, &str)],
                              file: Option<(&str, &str, &[u8])>| {
        let mut body = Vec::new();
        for (name, value) in fields {
            body.extend_from_slice(
                format!(
                    "--oxshelf-att\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        if let Some((filename, content_type, bytes)) = file {
            body.extend_from_slice(
                format!(
                    "--oxshelf-att\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--oxshelf-att--\r\n");
        wiki.client
            .request(method, format!("{}{path}", wiki.base))
            .header("authorization", &auth)
            .header("content-type", "multipart/form-data; boundary=oxshelf-att")
            .body(body)
            .send()
    };

    let chapter_page_id = chapter_page.entity.key.id.to_string();
    let visible_page_id = visible_page.entity.key.id.to_string();
    let visible_draft_id = visible_draft.entity.key.id.to_string();

    // Visible-chapter owned draft attachment create/read still works.
    let draft_att_resp = send_att_multipart(
        Method::POST,
        "/api/attachments",
        &[
            ("uploaded_to", &visible_draft_id),
            ("name", "Draft visible link"),
            ("link", "https://example.test/draft-visible"),
        ],
        None,
    )
    .await?;
    assert_eq!(draft_att_resp.status(), StatusCode::OK);
    let draft_att: Value = draft_att_resp.json().await?;
    let draft_att_id = draft_att["id"].as_u64().ok_or("missing draft att id")? as u32;
    assert_eq!(
        wiki.client
            .get(format!("{}/api/attachments/{draft_att_id}", wiki.base))
            .header("authorization", &auth)
            .send()
            .await?
            .status(),
        StatusCode::OK
    );

    // Before chapter revocation: create, list, and read on chapter page and visible page succeed.
    let ch_att_resp = send_att_multipart(
        Method::POST,
        "/api/attachments",
        &[("uploaded_to", &chapter_page_id), ("name", "Chapter secret file")],
        Some(("secret.txt", "text/plain", b"chapter secret bytes")),
    )
    .await?;
    assert_eq!(ch_att_resp.status(), StatusCode::OK);
    let ch_att: Value = ch_att_resp.json().await?;
    let ch_att_id = ch_att["id"].as_u64().ok_or("missing ch att id")? as u32;

    let vis_att_resp = send_att_multipart(
        Method::POST,
        "/api/attachments",
        &[
            ("uploaded_to", &visible_page_id),
            ("name", "Visible link"),
            ("link", "https://example.test/visible"),
        ],
        None,
    )
    .await?;
    assert_eq!(vis_att_resp.status(), StatusCode::OK);
    let vis_att: Value = vis_att_resp.json().await?;
    let vis_att_id = vis_att["id"].as_u64().ok_or("missing vis att id")? as u32;

    let list_before: Value = wiki
        .client
        .get(format!("{}/api/attachments", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?
        .json()
        .await?;
    assert!(
        list_before["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == ch_att_id)
                && rows.iter().any(|row| row["id"] == vis_att_id))
    );
    let read_before = wiki
        .client
        .get(format!("{}/api/attachments/{ch_att_id}", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?;
    assert_eq!(read_before.status(), StatusCode::OK);
    let before_json: Value = read_before.json().await?;

    // Revoke chapter visibility while retaining explicit page view + update and attachment grants.
    wiki.hide(chapter.key, role).await?;

    let list_after: Value = wiki
        .client
        .get(format!("{}/api/attachments", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?
        .json()
        .await?;
    assert!(list_after["data"].as_array().is_some_and(|rows| {
        !rows.iter().any(|row| row["id"] == ch_att_id) && rows.iter().any(|row| row["id"] == vis_att_id)
    }));
    assert_eq!(
        wiki.client
            .get(format!("{}/api/attachments/{ch_att_id}", wiki.base))
            .header("authorization", &auth)
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send_att_multipart(
            Method::POST,
            "/api/attachments",
            &[
                ("uploaded_to", &chapter_page_id),
                ("name", "Blocked create"),
                ("link", "https://example.test/blocked"),
            ],
            None,
        )
        .await?
        .status(),
        StatusCode::NOT_FOUND
    );
    // Block update/replacement on revoked source page and reassignment out of revoked source page.
    assert_eq!(
        send_att_multipart(
            Method::PUT,
            &format!("/api/attachments/{ch_att_id}"),
            &[("name", "Tampered chapter file")],
            Some(("tampered.txt", "text/plain", b"overwritten")),
        )
        .await?
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send_att_multipart(
            Method::PUT,
            &format!("/api/attachments/{ch_att_id}"),
            &[("uploaded_to", &visible_page_id), ("name", "Exfiltrated")],
            None,
        )
        .await?
        .status(),
        StatusCode::NOT_FOUND
    );
    // Block reassignment from visible source page INTO revoked destination chapter page.
    assert_eq!(
        send_att_multipart(
            Method::PUT,
            &format!("/api/attachments/{vis_att_id}"),
            &[("uploaded_to", &chapter_page_id), ("name", "Moved into hidden")],
            None,
        )
        .await?
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        wiki.client
            .delete(format!("{}/api/attachments/{ch_att_id}", wiki.base))
            .header("authorization", &auth)
            .send()
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );

    // Confirm both chapter attachment (metadata + file content) and visible attachment remain intact,
    // and visible-chapter draft attachment remains accessible.
    let admin_check: Value = wiki
        .client
        .get(format!("{}/api/attachments/{ch_att_id}", wiki.base))
        .header("authorization", &admin_auth)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(admin_check["name"], before_json["name"]);
    assert_eq!(admin_check["uploaded_to"], chapter_page.entity.key.id);
    assert_eq!(admin_check["content"], before_json["content"]);

    let vis_check: Value = wiki
        .client
        .get(format!("{}/api/attachments/{vis_att_id}", wiki.base))
        .header("authorization", &auth)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(vis_check["uploaded_to"], visible_page.entity.key.id);
    assert_eq!(
        wiki.client
            .get(format!("{}/api/attachments/{draft_att_id}", wiki.base))
            .header("authorization", &auth)
            .send()
            .await?
            .status(),
        StatusCode::OK
    );
    Ok(())
}

#[tokio::test]
async fn chromium_markdown_mirror() -> Result {
    if std::env::var("OXSHELF_RUN_BROWSER_TESTS").as_deref() != Ok("1") {
        return Ok(());
    }
    let browser = std::env::var_os("CHROMIUM").ok_or("CHROMIUM is required for the mirror browser test")?;
    let wiki = Wiki::new(false).await?;
    let folder = tempfile::tempdir()?;
    std::fs::write(
        folder.path().join("guide.md"),
        r#"# Guide

[Jump to details](other.md#some-heading)

```mermaid
flowchart TD
  A --> B
```

```mermaid
sequenceDiagram
  A->>B: Hello
```

```mermaid
stateDiagram-v2
  [*] --> Ready
```

```mermaid
xychart-beta
  x-axis [A, B]
  y-axis 0 --> 10
  bar [2, 5]
```

```mermaid
gantt
  dateFormat YYYY-MM-DD
  Plan :a1, 2026-01-01, 2d
```

```mermaid
erDiagram
  TEAM ||--o{ MEMBER : includes
```

```mermaid
timeline
  2026 : First entry
```
"#,
    )?;
    std::fs::write(
        folder.path().join("other.md"),
        format!(
            "# Other\n\n{}\n## Some heading\n\n{}",
            "A paragraph before the destination.\n\n".repeat(75),
            "A paragraph after the destination.\n\n".repeat(35),
        ),
    )?;
    let report = oxshelf_core::mirror::apply::run(
        &wiki.repo,
        &wiki.admin,
        &wiki.book.slug,
        folder.path(),
        &Default::default(),
    )
    .await?;
    assert_eq!(report.pages.created, 2);
    let fixtures = json!({
        "base": wiki.base,
        "cookie": wiki.cookie,
        "session": SESSION,
        "guide": format!("/books/{}/page/guide", wiki.book.slug),
        "other": format!("/books/{}/page/other", wiki.book.slug),
    });
    run_mirror_browser(&browser, &fixtures).await
}

#[tokio::test]
async fn chromium_markdown_mirror_multiple_tables() -> Result {
    if std::env::var("OXSHELF_RUN_BROWSER_TESTS").as_deref() != Ok("1") {
        return Ok(());
    }
    let browser = std::env::var_os("CHROMIUM").ok_or("CHROMIUM is required for the mirror browser test")?;

    use std::fmt::Write as _;
    const TABLES: usize = 16;
    const BODY_ROWS: usize = 20;
    const ROWS: usize = TABLES * (BODY_ROWS + 1);
    const MARKER: &str = "zebracorn";
    let marker_label = format!("Tray label: {MARKER}.");
    let mut markdown = String::from("# Large tables\n\n");
    let mut item = 0;
    for table in 1..=TABLES {
        writeln!(
            markdown,
            "## Batch {table:03}\n\nItems recorded during the shelf inventory.\n"
        )?;
        markdown.push_str(
            "| Item | Type | Label | Quantity | Date | Packing notes |\n\
             | --- | --- | --- | --- | --- | --- |\n",
        );
        for quantity in 1..=BODY_ROWS {
            item += 1;
            let label = if table == TABLES / 2 && quantity == 1 {
                marker_label.as_str()
            } else {
                "Tray label: standard."
            };
            writeln!(
                markdown,
                "| Item {item:04} | Small modular shelf widget | {label:30} | {quantity:6} | 2026-01-15 | \
                 Packed in a plain carton and set aside for the next stock and shelf review |"
            )?;
        }
        markdown.push('\n');
    }
    assert_eq!(markdown.matches(MARKER).count(), 1);
    let wiki = Wiki::new(false).await?;
    let folder = tempfile::tempdir()?;
    std::fs::write(folder.path().join("large-tables.md"), markdown.as_bytes())?;
    let report = oxshelf_core::mirror::apply::run(
        &wiki.repo,
        &wiki.admin,
        &wiki.book.slug,
        folder.path(),
        &Default::default(),
    )
    .await?;
    assert_eq!(report.pages.created, 1);

    let pages = wiki
        .repo
        .list_visible_entities(&wiki.admin, oxshelf_core::models::EntityType::Page)
        .await?;
    let row = pages
        .iter()
        .find(|row| row.book_id == Some(wiki.book.key.id))
        .ok_or("missing mirrored page")?;
    let page = wiki.repo.page(row.key.id).await?.ok_or("missing mirrored page")?;
    println!(
        "Mirrored table fixture: {} Markdown bytes, {} stored HTML bytes",
        markdown.len(),
        page.html.len()
    );
    assert_eq!(page.html.matches("<table").count(), TABLES);
    assert_eq!(page.html.matches("<tr").count(), ROWS);

    let search: Value = wiki
        .client
        .get(format!("{}/api/search?query={MARKER}", wiki.base))
        .header("authorization", wiki.token().await?)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(
        search["data"].as_array().is_some_and(|results| {
            results
                .iter()
                .any(|result| result["type"] == "page" && result["id"] == page.entity.key.id)
        }),
        "search for {MARKER} did not return the mirrored page: {search}"
    );

    let fixtures = json!({
        "base": wiki.base,
        "cookie": wiki.cookie,
        "session": SESSION,
        "largeTables": {
            "page": wiki.path(&page),
            "book": format!("/books/{}", wiki.book.slug),
            "marker": MARKER,
            "tables": TABLES,
            "rows": ROWS,
        },
    });
    run_mirror_browser(&browser, &fixtures).await
}

async fn run_mirror_browser(browser: &std::ffi::OsStr, fixtures: &Value) -> Result {
    use tokio::io::AsyncWriteExt as _;
    let mut child = tokio::process::Command::new("node")
        .current_dir(ROOT)
        .env("CHROMIUM", browser)
        .arg("scripts/test-mirror-browser.mjs")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("missing browser fixture input")?
        .write_all(&serde_json::to_vec(fixtures)?)
        .await?;
    let output = child.wait_with_output().await?;
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    print!("{}", String::from_utf8_lossy(&output.stdout));
    Ok(())
}

#[tokio::test]
async fn markdown_mirror_rest_reads_pages_and_rejects_writes() -> Result {
    let wiki = Wiki::new(false).await?;
    let folder = tempfile::tempdir()?;
    std::fs::write(
        folder.path().join("bytes.md"),
        format!(
            "# Many bytes\n\n{}",
            format!("{}\n\n", "a".repeat(1024)).repeat(500)
        ),
    )?;
    std::fs::write(
        folder.path().join("nodes.md"),
        format!("# Many nodes\n\n{}", "A **bold** word.\n\n".repeat(1000)),
    )?;
    oxshelf_core::mirror::apply::run(
        &wiki.repo,
        &wiki.admin,
        &wiki.book.slug,
        folder.path(),
        &Default::default(),
    )
    .await?;
    let auth = wiki.token().await?;
    let pages = wiki
        .repo
        .list_visible_entities(&wiki.admin, oxshelf_core::models::EntityType::Page)
        .await?;
    for page in pages {
        let path = format!("{}/api/pages/{}", wiki.base, page.key.id);
        let response = wiki
            .client
            .get(&path)
            .header("authorization", &auth)
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let data: Value = response.json().await?;
        assert_eq!(data["markdown"], "");
        let html = data["html"].as_str().ok_or("missing HTML")?;
        if page.name == "Many bytes" {
            assert_eq!(html.matches(&"a".repeat(1024)).count(), 500);
        } else {
            assert_eq!(html.matches("<strong>").count(), 1000);
        }
        let response = wiki
            .client
            .put(&path)
            .header("authorization", &auth)
            .json(&json!({"name":"New title"}))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(
            response.json::<Value>().await?["error"]["message"]
                .as_str()
                .is_some_and(|text| text.contains("is read-only"))
        );
    }
    Ok(())
}

#[tokio::test]
async fn markdown_mirror_rejects_an_oversized_table_then_exports_a_smaller_table() -> Result {
    let wiki = Wiki::new(true).await?;
    let folder = tempfile::tempdir()?;
    // Exceeds the raised 131,072 HTML node budget while staying under the 2 MiB file cap.
    std::fs::write(
        folder.path().join("inventory.md"),
        format!("{}\n", "<p>x</p>".repeat(65_535)),
    )?;
    let result = oxshelf_core::mirror::apply::run(
        &wiki.repo,
        &wiki.admin,
        &wiki.book.slug,
        folder.path(),
        &Default::default(),
    )
    .await;
    let Err(oxshelf_core::mirror::apply::Error::Plan(oxshelf_core::mirror::plan::PlanError::Render(errors))) =
        result
    else {
        return Err("expected the oversized page to fail mirror rendering".into());
    };
    assert!(matches!(
        errors.as_slice(),
        [oxshelf_core::mirror::render::RenderError::TooLarge { path, bytes, nodes }]
            if path == "inventory.md" && *bytes < 2_097_152 && *nodes > 131_072
    ));
    assert!(
        wiki.repo
            .list_visible_entities(&wiki.admin, oxshelf_core::models::EntityType::Page)
            .await?
            .is_empty()
    );

    // A large 300-row x 10-column table (~15,000+ nodes, over the default 8,192
    // purifier cap) now mirrors, stores, and reads back byte-for-byte cleanly (#58).
    let headers = format!("|{}\n|{}\n", " Item |".repeat(10), " ---: |".repeat(10));
    let row = format!(
        "|{}\n",
        " [Guide](https://example.test/guide) `Stock marker` |".repeat(10)
    );
    std::fs::write(
        folder.path().join("inventory.md"),
        format!("{headers}{}", row.repeat(300)),
    )?;
    let report = oxshelf_core::mirror::apply::run(
        &wiki.repo,
        &wiki.admin,
        &wiki.book.slug,
        folder.path(),
        &Default::default(),
    )
    .await?;
    assert_eq!(report.pages.created, 1);
    let pages = wiki
        .repo
        .list_visible_entities(&wiki.admin, oxshelf_core::models::EntityType::Page)
        .await?;
    let row = pages
        .iter()
        .find(|row| row.book_id == Some(wiki.book.key.id))
        .ok_or("missing mirrored page")?;
    let page = wiki.repo.page(row.key.id).await?.ok_or("missing mirrored page")?;
    assert!(
        oxshelf_core::entities::ContentOptions::default()
            .prepare(&page.html)?
            .1
            == page.html,
        "mirrored HTML changed on read"
    );
    let response = wiki
        .client
        .get(format!("{}/api/pages/{}", wiki.base, row.key.id))
        .header("authorization", wiki.token().await?)
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let data: Value = response.json().await?;
    assert_eq!(data["markdown"], "");
    let html = data["html"].as_str().ok_or("missing HTML")?;
    assert_eq!(html.matches("<code>Stock marker</code>").count(), 3_000);
    for format in ["html", "markdown"] {
        let response = wiki
            .request(
                Method::GET,
                &format!("{}/export/{format}", wiki.path(&page)),
                None,
                Some(SESSION),
                false,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK, "{format} export");
        assert_eq!(
            response.text().await?.matches("Stock marker").count(),
            3_000,
            "{format} export"
        );
    }
    Ok(())
}
