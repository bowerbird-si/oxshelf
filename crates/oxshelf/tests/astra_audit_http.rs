//! HTTP, OxWire, OpenAPI 3.1, and CLI regressions for the Astra 6.3 full-codebase audit.

use std::{
    io::{Seek, Write},
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use dom_query::Document;
use oxshelf::{Services, WebApp, cli};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    api_tokens::ApiTokenRepo,
    attachments::{AttachmentService, AttachmentUpload},
    auth::UserContext,
    collaboration::{CommentRepo, Tag, TagRepo, WatchLevel, Watches},
    config::OxShelfConfig,
    db::{DbKind, DbPool, Sql, query},
    doc::{PageDocDraftInput, PageDocPublishInput},
    entities::ContainerInput,
    media::MediaStorage,
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    references::ReferenceUpdater,
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::SearchIndex,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tower::ServiceExt;

use crate::common::Result;

const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "cccccccccccccccccccccccccccccccccccccccc";

struct Harness {
    router: Router,
    repo: Repository,
    config: OxShelfConfig,
    pool: DbPool,
    prefix: TablePrefix,
    admin: UserContext,
    cookie_name: String,
    sessions: FileSessions,
    storage_root: tempfile::TempDir,
}

impl Harness {
    async fn new(extra_cfg: &[(&str, &str)]) -> Result<Self> {
        let storage_root = tempfile::tempdir()?;
        let db_url = format!("sqlite://{}/audit.sqlite?mode=rwc", storage_root.path().display());
        let pool = DbPool::connect(DbKind::Sqlite, &db_url, 4).await?;
        let prefix = TablePrefix::new("a3http_")?;
        schema::migrate_db(&pool, &prefix).await?;
        let users = prefix.quoted_table(DbKind::Sqlite, "users");
        pool.acquire()
            .await?
            .execute(
                Sql::new(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
                    .bind(bcrypt::hash("fixture-only password", 4)?.as_str()),
            )
            .await?;

        let mut pairs: Vec<(&str, &str)> = vec![
            ("APP_ENV", "testing"),
            ("APP_URL", "http://localhost:8080"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_TABLE_PREFIX", "a3http_"),
            ("MAIL_DRIVER", "array"),
            ("MAIL_FROM", "noreply@example.test"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
            ("STORAGE_TYPE", "local_secure"),
        ];
        for &(k, v) in extra_cfg {
            if let Some(slot) = pairs.iter_mut().find(|(ek, _)| *ek == k) {
                slot.1 = v;
            } else {
                pairs.push((k, v));
            }
        }
        let config = OxShelfConfig::from_pairs(pairs.clone())?;
        let app_config = OxShelfConfig::from_pairs(pairs)?;
        let sessions_dir = storage_root.path().join("storage/framework/sessions");
        let sessions = FileSessions::new(&sessions_dir, Duration::from_secs(3600));
        let mut services = Services::load(&config, storage_root.path()).map_err(|e| e.to_string())?;
        services.sessions = Box::new(FileSessions::new(&sessions_dir, Duration::from_secs(3600)));

        let repo = Repository::new(pool.clone(), prefix.clone())
            .with_auth_options(&config)
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::from_config(&config));
        let admin = repo.user_context(1).await?;
        let cookie_name = config.session_cookie_name().to_owned();
        let app = Arc::new(WebApp::new(
            app_config,
            repo.clone(),
            services,
            storage_root.path(),
        )?);
        let h = Self {
            router: app.manual_queue_router(),
            repo,
            config,
            pool,
            prefix,
            admin,
            cookie_name,
            sessions,
            storage_root,
        };
        h.sign_in(1).await?;
        Ok(h)
    }

    async fn sign_in(&self, user_id: u32) -> Result {
        let actor = self
            .repo
            .session_user(user_id)
            .await?
            .ok_or("missing session user")?;
        self.sessions.write(
            SESSION,
            &serde_json::to_vec(&json!({
                "csrf": CSRF,
                "user_id": user_id,
                "fingerprint": actor.session_fingerprint(CSRF.as_bytes()),
                "flash": {},
                "old": {},
                "errors": {}
            }))?,
        )?;
        Ok(())
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        headers: &[(&str, &str)],
        body: String,
    ) -> Result<(StatusCode, String)> {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, format!("{}={SESSION}", self.cookie_name));
        for &(k, v) in headers {
            req = req.header(k, v);
        }
        let resp = self.router.clone().oneshot(req.body(Body::from(body))?).await?;
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 8 * 1024 * 1024).await?;
        Ok((status, String::from_utf8(bytes.to_vec())?))
    }

    async fn get(&self, uri: &str) -> Result<(StatusCode, String)> {
        self.send(Method::GET, uri, &[], String::new()).await
    }

    async fn wire_call(
        &self,
        snapshot: &mut String,
        method: &str,
        params: Value,
        updates: Value,
    ) -> Result<(StatusCode, Value, String)> {
        let payload = json!({
            "_token": CSRF,
            "components": [{
                "snapshot": snapshot,
                "updates": updates,
                "calls": [{"method": method, "params": params}]
            }]
        })
        .to_string();
        let (status, raw) = self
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
        let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        if status == StatusCode::OK
            && let Some(next_snap) = parsed["components"][0]["snapshot"].as_str()
        {
            *snapshot = next_snap.to_owned();
        }
        let html = parsed["components"][0]["effects"]["html"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        Ok((status, parsed, html))
    }
}

fn snapshot_for(html: &str, name: &str) -> Result<String> {
    let needle = "wire:snapshot=\"";
    let mut cursor = 0;
    while let Some(pos) = html[cursor..].find(needle) {
        let start = cursor + pos + needle.len();
        let Some(end_rel) = html[start..].find('"') else {
            break;
        };
        let unescaped = html[start..start + end_rel]
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&#39;", "'");
        if let Ok(parsed) = serde_json::from_str::<Value>(&unescaped)
            && parsed["memo"]["name"].as_str() == Some(name)
        {
            return Ok(unescaped);
        }
        cursor = start + end_rel + 1;
    }
    Err(format!("missing wire snapshot for {name}").into())
}

fn excalidraw_doc(text: &str, scene_id: &str) -> Value {
    json!({
        "type": "doc",
        "content": [
            {"type": "paragraph", "content": [{"type": "text", "text": text}]},
            {
                "type": "drawing",
                "attrs": {
                    "kind": "excalidraw",
                    "src": "/uploads/images/drawings/scene.png",
                    "alt": "Diagram",
                    "scene": {"elements": [{"id": scene_id, "type": "rectangle"}]}
                }
            }
        ]
    })
}

/// A2-5 and A2-6: GET /ajax/pages/{id}/doc returns recoverable stale_draft payloads (both block
/// scene and raw_markdown), and legacy draft save/delete endpoints reject unversioned calls on
/// v2-managed drafts with 409 while accepting the matching expected_draft_generation.
#[tokio::test]
async fn ajax_doc_stale_draft_and_legacy_draft_generation_guards() -> Result {
    let h = Harness::new(&[]).await?;
    let book = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "Draft HTTP Book",
                ..Default::default()
            },
        )
        .await?;

    // Block page with stale private drawing-scene draft after same-account API update.
    let block_page = h
        .repo
        .create_page(
            &h.admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Block Recovery"),
                html: Some("<p>seed</p>"),
                ..Default::default()
            },
        )
        .await?;
    let bid = block_page.entity.key.id;
    let opened = h.repo.load_page_doc_for_edit(&h.admin, bid).await?;
    let pub1 = h
        .repo
        .publish_page_doc(
            &h.admin,
            bid,
            &PageDocPublishInput::new(
                excalidraw_doc("Published scene", "pub-scene"),
                opened.revision_count,
                opened.draft_generation,
            ),
        )
        .await?;
    let priv_draft = h
        .repo
        .save_page_doc_draft(
            &h.admin,
            bid,
            &PageDocDraftInput::new(
                excalidraw_doc("Private draft", "private-scene-recover"),
                i32::try_from(pub1.page.revision_count)?,
                pub1.draft_generation,
            ),
        )
        .await?;
    h.repo
        .api_update_page(
            &h.admin,
            bid,
            &PageInput {
                html: Some("<p>External API edit</p>"),
                ..Default::default()
            },
            None,
            None,
        )
        .await?;

    let (status, body) = h.get(&format!("/ajax/pages/{bid}/doc")).await?;
    assert_eq!(status, StatusCode::OK);
    let payload: Value = serde_json::from_str(&body)?;
    assert_eq!(payload["private_draft_stale"], json!(true));
    assert_eq!(
        payload["stale_draft"]["draft_generation"],
        json!(priv_draft.draft_generation)
    );
    assert_eq!(
        payload["stale_draft"]["doc"]["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        json!("private-scene-recover")
    );

    // Markdown stale draft exposes raw_markdown verbatim inside stale_draft.
    let md_page = h
        .repo
        .create_page(
            &h.admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Markdown Recovery"),
                markdown: Some("# Published MD"),
                editor: Some("markdown"),
                ..Default::default()
            },
        )
        .await?;
    let mid = md_page.entity.key.id;
    let md_open = h.repo.load_page_doc_for_edit(&h.admin, mid).await?;
    h.repo
        .save_markdown_doc_draft(
            &h.admin,
            mid,
            &PageInput {
                markdown: Some("# Unpublished Private MD"),
                expected_revision_count: Some(md_open.revision_count),
                ..Default::default()
            },
            md_open.draft_generation,
            false,
        )
        .await?;
    h.repo
        .api_update_page(
            &h.admin,
            mid,
            &PageInput {
                markdown: Some("# Newer API MD"),
                ..Default::default()
            },
            None,
            None,
        )
        .await?;
    let (md_status, md_body) = h.get(&format!("/ajax/pages/{mid}/doc")).await?;
    assert_eq!(md_status, StatusCode::OK);
    let md_json: Value = serde_json::from_str(&md_body)?;
    assert_eq!(
        md_json["stale_draft"]["raw_markdown"],
        json!("# Unpublished Private MD")
    );

    // P1-3 HTTP: Atomic POST /doc-draft-rebase rejects mismatched revision/generation with 409,
    // and succeeds with 200 preserving raw_markdown verbatim without deleting the draft.
    let md_rev = md_json["revision_count"].as_u64().ok_or("missing md revision")?;
    let md_gen = md_json["draft_generation"].as_u64().ok_or("missing md gen")?;
    let (bad_rebase_status, _) = h
        .send(
            Method::POST,
            &format!("/ajax/pages/{mid}/doc-draft-rebase"),
            &[("content-type", "application/json"), ("x-csrf-token", CSRF)],
            json!({
                "expected_revision_count": md_rev.saturating_sub(1),
                "expected_draft_generation": md_gen,
            })
            .to_string(),
        )
        .await?;
    assert_eq!(bad_rebase_status, StatusCode::CONFLICT);
    let (rebase_status, rebase_body) = h
        .send(
            Method::POST,
            &format!("/ajax/pages/{mid}/doc-draft-rebase"),
            &[("content-type", "application/json"), ("x-csrf-token", CSRF)],
            json!({
                "expected_revision_count": md_rev,
                "expected_draft_generation": md_gen,
            })
            .to_string(),
        )
        .await?;
    assert_eq!(rebase_status, StatusCode::OK, "rebase failed: {rebase_body}");
    let rebase_json: Value = serde_json::from_str(&rebase_body)?;
    assert_eq!(rebase_json["rebased"], json!(true));
    assert_eq!(rebase_json["page"]["private_draft_stale"], json!(false));
    assert_eq!(
        rebase_json["page"]["raw_markdown"],
        json!("# Unpublished Private MD")
    );

    // A2-6: Unversioned legacy save-draft and DELETE user-drafts return 409 on v2-managed draft.
    let v2_page = h
        .repo
        .create_page(
            &h.admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Guarded V2 Draft"),
                editor: Some("wysiwyg2024"),
                html: Some("<p>Base</p>"),
                ..Default::default()
            },
        )
        .await?;
    let vid = v2_page.entity.key.id;
    h.repo
        .save_draft(
            &h.admin,
            vid,
            &PageInput {
                html: Some("<p>Keep <sub>verbatim</sub></p>"),
                ..Default::default()
            },
        )
        .await?;
    let v2_state = h.repo.load_page_doc_for_edit(&h.admin, vid).await?;
    let next_gen = h
        .repo
        .save_doc_draft_title(
            &h.admin,
            vid,
            "V2 Managed Title",
            v2_state.revision_count,
            v2_state.draft_generation,
        )
        .await?;

    let (save_status, _) = h
        .send(
            Method::PUT,
            &format!("/ajax/page/{vid}/save-draft"),
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("x-csrf-token", CSRF),
            ],
            format!("_token={CSRF}&name=Overwrite&html=%3Cp%3EClobber%3C%2Fp%3E"),
        )
        .await?;
    assert_eq!(
        save_status,
        StatusCode::CONFLICT,
        "unversioned legacy PUT save-draft must return 409 on v2-managed draft"
    );

    let (del_status, _) = h
        .send(
            Method::DELETE,
            &format!("/page-revisions/user-drafts/{vid}"),
            &[("x-csrf-token", CSRF)],
            String::new(),
        )
        .await?;
    assert_eq!(
        del_status,
        StatusCode::CONFLICT,
        "unversioned DELETE user-drafts must return 409 on v2-managed draft"
    );
    let still_intact = h.repo.load_page_doc_for_edit(&h.admin, vid).await?;
    assert!(still_intact.has_draft);
    assert_eq!(still_intact.title, "V2 Managed Title");

    let (del_ok_status, _) = h
        .send(
            Method::DELETE,
            &format!("/page-revisions/user-drafts/{vid}?expected_draft_generation={next_gen}"),
            &[("x-csrf-token", CSRF)],
            String::new(),
        )
        .await?;
    assert!(
        del_ok_status.is_success() || del_ok_status.is_redirection(),
        "versioned DELETE user-drafts must succeed, got {del_ok_status}"
    );
    assert!(!h.repo.load_page_doc_for_edit(&h.admin, vid).await?.has_draft);
    Ok(())
}

/// A2-14 and A2-19: Non-heading element IDs are reserved before assigning heading IDs,
/// and heading wikilinks [[Page#Heading]] resolve to the actual rendered heading anchor.
#[tokio::test]
async fn wikilink_heading_anchors_and_non_heading_id_reservation() -> Result {
    let h = Harness::new(&[]).await?;
    let book = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "Anchor Book",
                ..Default::default()
            },
        )
        .await?;
    let arch = h
        .repo
        .create_page(
            &h.admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Architecture"),
                html: Some(
                    r#"<div id="ox-heading-1">Reserved box</div><h2>Storage</h2><p>Disks</p><h2>Details</h2><p>More</p>"#,
                ),
                ..Default::default()
            },
        )
        .await?;
    let referrer = h
        .repo
        .create_page(
            &h.admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Guide"),
                html: Some("<p>Jump to [[Architecture#Storage]] and [[Architecture#Details]].</p>"),
                ..Default::default()
            },
        )
        .await?;

    let (arch_status, arch_html) = h
        .get(&format!("/books/{}/page/{}", book.entity.slug, arch.entity.slug))
        .await?;
    assert_eq!(arch_status, StatusCode::OK);
    let arch_doc = Document::from(arch_html.as_str());
    let storage_heading_id = arch_doc
        .select("h2")
        .iter()
        .find(|n| n.text().trim() == "Storage")
        .and_then(|n| n.attr("id"))
        .map(|s| s.to_string())
        .ok_or("missing Storage h2 id")?;
    let details_heading_id = arch_doc
        .select("h2")
        .iter()
        .find(|n| n.text().trim() == "Details")
        .and_then(|n| n.attr("id"))
        .map(|s| s.to_string())
        .ok_or("missing Details h2 id")?;
    assert_ne!(
        storage_heading_id, "ox-heading-1",
        "heading ID must not collide with existing non-heading #ox-heading-1"
    );
    assert_eq!(storage_heading_id, "ox-heading-2");
    assert_eq!(details_heading_id, "ox-heading-3");
    assert_eq!(
        arch_doc.select("#ox-heading-1").length(),
        1,
        "non-heading #ox-heading-1 must remain unique"
    );

    let (ref_status, ref_html) = h
        .get(&format!(
            "/books/{}/page/{}",
            book.entity.slug, referrer.entity.slug
        ))
        .await?;
    assert_eq!(ref_status, StatusCode::OK);
    let ref_doc = Document::from(ref_html.as_str());
    let hrefs: Vec<String> = ref_doc
        .select("a.ox-wikilink")
        .iter()
        .filter_map(|a| a.attr("href").map(|s| s.to_string()))
        .collect();
    assert!(
        hrefs
            .iter()
            .any(|href| href.ends_with(&format!("#{storage_heading_id}"))),
        "wikilink [[Architecture#Storage]] must point to actual heading ID #{storage_heading_id}, got {hrefs:?}"
    );
    assert!(
        hrefs
            .iter()
            .any(|href| href.ends_with(&format!("#{details_heading_id}"))),
        "wikilink [[Architecture#Details]] must point to #{details_heading_id}, got {hrefs:?}"
    );
    Ok(())
}

/// A2-16, A2-17, A2-18, A2-20, A2-21:
/// OxWire regressions for comment draft preservation, inherited watch + Ignore override,
/// draft-only subpage navigation tree expansion, structured/long tag filters, and media manager
/// attachment pagination/clamping/form preservation.
#[tokio::test]
async fn wire_comments_menu_nav_library_and_media_regressions() -> Result {
    let h = Harness::new(&[]).await?;
    let book = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "Wire Audit Book",
                ..Default::default()
            },
        )
        .await?;
    let page = h
        .repo
        .create_page(
            &h.admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Wire Audit Page"),
                html: Some("<p>Content</p>"),
                ..Default::default()
            },
        )
        .await?;
    let page_url = format!("/books/{}/page/{}", book.entity.slug, page.entity.slug);

    // Seed 14 comments so ox-page-comments has pagination (>10 per page).
    let comments_repo = CommentRepo::new(&h.repo);
    let mut comment_ids = Vec::new();
    for i in 1..=14usize {
        let c = comments_repo
            .create(
                &h.admin,
                page.entity.key.id,
                &format!("<p>Comment {i}</p>"),
                None,
                "",
            )
            .await?;
        comment_ids.push(c.id);
    }

    // A2-17 setup: watch book (inherited onto page).
    Watches::new(&h.repo)
        .set(&h.admin, book.entity.key, WatchLevel::Updates)
        .await?;

    // A2-18 setup: private draft child page under `page`.
    let draft_child = h
        .repo
        .create_sub_page(
            &h.admin,
            (book.entity.key.id, None),
            page.entity.key.id,
            &PageInput {
                name: Some("Owner Draft Subpage"),
                ..Default::default()
            },
            true,
        )
        .await?;

    // A2-21 setup: 26 attachments on `page` (>25 page limit).
    let storage = MediaStorage::new(&h.config, h.storage_root.path())?;
    let att_svc = AttachmentService::new(&h.repo, &storage);
    let mut attachment_ids = Vec::new();
    for i in 1..=26usize {
        let mut f = tempfile::tempfile()?;
        let data = format!("attachment payload {i}");
        f.write_all(data.as_bytes())?;
        f.rewind()?;
        let a = att_svc
            .upload(
                &h.admin,
                page.entity.key.id,
                AttachmentUpload {
                    name: format!("file-{i:02}.txt"),
                    file: f.into(),
                    len: data.len() as u64,
                },
            )
            .await?;
        attachment_ids.push(a.id);
    }

    let (status, html) = h.get(&page_url).await?;
    assert_eq!(status, StatusCode::OK, "GET {page_url} failed: {html}");

    // --- A2-16: ox-page-comments keeps unsaved draft across pagination & reply/edit switches ---
    let mut comments_snap = snapshot_for(&html, "ox-page-comments")?;
    let (st, res, _) = h
        .wire_call(
            &mut comments_snap,
            "page_comments",
            json!([true]),
            json!({"body": "Unsaved main composer draft"}),
        )
        .await?;
    assert_eq!(st, StatusCode::OK);
    let snap_val: Value = serde_json::from_str(&comments_snap)?;
    assert_eq!(
        snap_val["data"]["body"],
        json!("Unsaved main composer draft"),
        "paginating comments must not wipe unsaved composer draft: {res}"
    );
    // Reply to comment 1 with draft A, switch to comment 2 with draft B, switch back to comment 1 -> draft A restored.
    let (st, _, _) = h
        .wire_call(&mut comments_snap, "reply", json!([comment_ids[0]]), json!({}))
        .await?;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = h
        .wire_call(
            &mut comments_snap,
            "reply",
            json!([comment_ids[1]]),
            json!({"body": "Draft for comment one"}),
        )
        .await?;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = h
        .wire_call(
            &mut comments_snap,
            "reply",
            json!([comment_ids[0]]),
            json!({"body": "Draft for comment two"}),
        )
        .await?;
    assert_eq!(st, StatusCode::OK);
    let snap_back: Value = serde_json::from_str(&comments_snap)?;
    assert_eq!(snap_back["data"]["body"], json!("Draft for comment one"));
    // Archiving an unrelated comment must preserve the active reply draft.
    let (st, _, _) = h
        .wire_call(
            &mut comments_snap,
            "archive",
            json!([comment_ids[2], true]),
            json!({}),
        )
        .await?;
    assert_eq!(st, StatusCode::OK);
    let snap_after_arch: Value = serde_json::from_str(&comments_snap)?;
    assert_eq!(snap_after_arch["data"]["body"], json!("Draft for comment one"));

    // P2-3: Saving a reply must immediately restore the stashed top-level composer draft,
    // and switching to another composer afterward must not erase it.
    let (st, _, _) = h
        .wire_call(&mut comments_snap, "save", json!([]), json!({}))
        .await?;
    assert_eq!(st, StatusCode::OK);
    let snap_after_reply_save: Value = serde_json::from_str(&comments_snap)?;
    assert_eq!(
        snap_after_reply_save["data"]["body"],
        json!("Unsaved main composer draft"),
        "saving a nested reply must immediately restore the stashed top-level composer draft"
    );
    let (st, _, _) = h
        .wire_call(
            &mut comments_snap,
            "begin_edit",
            json!([comment_ids[0]]),
            json!({}),
        )
        .await?;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = h
        .wire_call(&mut comments_snap, "cancel", json!([]), json!({}))
        .await?;
    assert_eq!(st, StatusCode::OK);
    let snap_after_edit_cancel: Value = serde_json::from_str(&comments_snap)?;
    assert_eq!(
        snap_after_edit_cancel["data"]["body"],
        json!("Unsaved main composer draft"),
        "switching to edit after saving a reply must preserve the restored top-level composer draft"
    );

    // --- A2-17: ox-page-menu reflects inherited book watch & persists Ignore on toggle_watch ---
    let mut menu_snap = snapshot_for(&html, "ox-page-menu")?;
    let (st, _, menu_html_after_off) = h
        .wire_call(&mut menu_snap, "toggle_watch", json!([]), json!({}))
        .await?;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        Watches::new(&h.repo).level(&h.admin, page.entity.key).await?,
        WatchLevel::Ignore,
        "stopping an inherited watch via ox-page-menu must persist WatchLevel::Ignore"
    );
    assert_eq!(
        Watches::new(&h.repo)
            .effective_level(&h.admin, &page.entity)
            .await?,
        WatchLevel::Ignore
    );
    assert!(!menu_html_after_off.is_empty());

    // --- A2-18: ox-nav-tree expands parent with only a private draft child for its owner ---
    let mut nav_snap = snapshot_for(&html, "ox-nav-tree")?;
    let (st, _, nav_html) = h
        .wire_call(
            &mut nav_snap,
            "toggle_page",
            json!([page.entity.key.id]),
            json!({}),
        )
        .await?;
    assert_eq!(st, StatusCode::OK);
    assert!(
        nav_html.contains("Owner Draft Subpage") || nav_html.contains(&draft_child.entity.slug),
        "owner expanding draft-only subpage parent must render the draft child: {nav_html}"
    );

    // --- A2-21: ox-media-manager separates summary from dialog pagination, clamps offset, preserves dirty link form ---
    let mut media_snap = snapshot_for(&html, "ox-media-manager")?;
    let (st, tab_res, _) = h
        .wire_call(&mut media_snap, "show_tab", json!([true]), json!({}))
        .await?;
    assert_eq!(st, StatusCode::OK, "ox-media-manager show_tab failed: {tab_res}");
    let (st, media_res, media_p2_html) = h
        .wire_call(
            &mut media_snap,
            "page_attachments",
            json!([true]),
            json!({"attachment_name": "Draft Link Title", "attachment_url": "https://example.test/spec"}),
        )
        .await?;
    assert_eq!(
        st,
        StatusCode::OK,
        "ox-media-manager page_attachments failed: {media_res}"
    );
    let media_snap_p2: Value = serde_json::from_str(&media_snap)?;
    assert_eq!(
        media_snap_p2["data"]["attachment_name"],
        json!("Draft Link Title")
    );
    assert_eq!(media_snap_p2["data"]["attachment_offset"], json!(25));
    assert!(
        media_p2_html.contains("file-01.txt") && media_p2_html.contains("file-26.txt"),
        "summary must retain first-page attachments while dialog displays page 2"
    );
    // Delete the sole attachment on page 2 -> offset must clamp back to 0 and dirty form must remain.
    let (st, del_res, _) = h
        .wire_call(
            &mut media_snap,
            "delete_attachment",
            json!([attachment_ids[25]]),
            json!({}),
        )
        .await?;
    assert_eq!(
        st,
        StatusCode::OK,
        "ox-media-manager delete_attachment failed: {del_res}"
    );
    let media_snap_after_del: Value = serde_json::from_str(&media_snap)?;
    assert_eq!(
        media_snap_after_del["data"]["attachment_offset"],
        json!(0),
        "deleting the last item on page 2 must clamp attachment_offset back to 0"
    );
    assert_eq!(
        media_snap_after_del["data"]["attachment_name"],
        json!("Draft Link Title"),
        "deleting an unrelated attachment must preserve dirty link form"
    );

    // --- A2-20: ox-library preserves structured & >64-char tag identities cleanly ---
    let long_name = "n".repeat(70);
    let long_val_a = "a".repeat(70);
    let long_val_b = "b".repeat(70);
    let book_a = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "LongTag Alpha Book",
                ..Default::default()
            },
        )
        .await?;
    let book_b = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "LongTag Beta Book",
                ..Default::default()
            },
        )
        .await?;
    TagRepo::new(&h.repo)
        .replace(
            &h.admin,
            book_a.entity.key,
            &[
                Tag {
                    name: long_name.clone(),
                    value: long_val_a.clone(),
                },
                Tag {
                    name: "database".into(),
                    value: String::new(),
                },
            ],
        )
        .await?;
    TagRepo::new(&h.repo)
        .replace(
            &h.admin,
            book_b.entity.key,
            &[Tag {
                name: long_name.clone(),
                value: long_val_b.clone(),
            }],
        )
        .await?;

    let (lib_status, lib_html) = h.get("/books").await?;
    assert_eq!(lib_status, StatusCode::OK);
    let lib_doc = Document::from(lib_html.as_str());
    let tag_keys: Vec<String> = lib_doc
        .select("[data-ox-lib-tag]")
        .iter()
        .filter_map(|el| el.attr("data-ox-lib-tag").map(|s| s.to_string()))
        .collect();
    assert!(
        tag_keys.iter().any(|k| k == "database"),
        "simple tag must keep exact data-ox-lib-tag=\"database\": {tag_keys:?}"
    );
    let key_a = tag_keys
        .iter()
        .find(|k| k.contains(&long_val_a))
        .cloned()
        .ok_or("missing full long structured tag key A")?;
    let mut lib_snap = snapshot_for(&lib_html, "ox-library")?;
    let (st, _, filtered_html) = h
        .wire_call(&mut lib_snap, "toggle_tag", json!([key_a]), json!({}))
        .await?;
    assert_eq!(st, StatusCode::OK);
    assert!(
        filtered_html.contains("LongTag Alpha Book") && !filtered_html.contains("LongTag Beta Book"),
        "structured long tag filter must isolate Alpha from Beta"
    );
    Ok(())
}

/// A3-8, A3-12, A3-13, A3-16:
/// OpenAPI 3.1 contract schema accuracy (enum/anyOf/multipart-vs-json/users delete body/
/// error envelopes/206+416/clamped CountParam) and non-zero exit code on digest CLI failure.
#[tokio::test]
async fn openapi_contract_and_digest_cli_regressions() -> Result {
    let h = Harness::new(&[
        ("API_DEFAULT_ITEM_COUNT", "9999"),
        ("MAIL_DRIVER", "smtp"),
        ("MAIL_HOST", "127.0.0.1"),
        ("MAIL_PORT", "1"),
    ])
    .await?;

    let (status, body) = h.get("/api/openapi.json").await?;
    assert_eq!(status, StatusCode::OK);
    let spec: Value = serde_json::from_str(&body)?;

    // A3-16: CountParam default is clamped to <= 500 even when API_DEFAULT_ITEM_COUNT=9999.
    assert_eq!(
        spec["components"]["parameters"]["CountParam"]["schema"]["default"],
        json!(500)
    );

    // A3-12: POST /api/image-gallery is multipart-only and includes enum on `type`.
    let gallery_content = &spec["paths"]["/api/image-gallery"]["post"]["requestBody"]["content"];
    assert!(
        gallery_content.get("multipart/form-data").is_some()
            && gallery_content.get("application/json").is_none(),
        "image-gallery POST must be multipart-only: {gallery_content}"
    );
    assert_eq!(
        gallery_content["multipart/form-data"]["schema"]["properties"]["type"]["enum"],
        json!(["gallery", "drawio"])
    );

    // A3-12: POST /api/attachments separates JSON (no `file`, `link` required) from multipart (`anyOf`).
    let att_content = &spec["paths"]["/api/attachments"]["post"]["requestBody"]["content"];
    let att_json_schema = &att_content["application/json"]["schema"];
    assert!(
        att_json_schema["properties"].get("file").is_none(),
        "JSON attachment schema must not declare binary file field: {att_json_schema}"
    );
    let att_json_req = att_json_schema["required"]
        .as_array()
        .ok_or("missing JSON required array")?;
    assert!(
        att_json_req.iter().any(|v| v == "link"),
        "JSON attachment schema must require link: {att_json_schema}"
    );
    let att_mp_schema = &att_content["multipart/form-data"]["schema"];
    assert!(
        att_mp_schema["properties"]["file"]["format"] == json!("binary")
            && (att_mp_schema["anyOf"].is_array() || att_mp_schema["allOf"][0]["anyOf"].is_array()),
        "multipart attachment schema must declare binary file + anyOf: {att_mp_schema}"
    );

    // A3-12: POST /api/pages includes `allOf` / `anyOf` conditional requirements.
    let pages_schema =
        &spec["paths"]["/api/pages"]["post"]["requestBody"]["content"]["application/json"]["schema"];
    assert!(
        pages_schema.get("allOf").is_some() || pages_schema.get("anyOf").is_some(),
        "POST /api/pages must express required_without constraints: {pages_schema}"
    );

    // A3-13: DELETE /api/users/{id} documents optional migrate_ownership_id JSON body.
    let del_user = &spec["paths"]["/api/users/{id}"]["delete"];
    assert_eq!(del_user["requestBody"]["required"], json!(false));
    assert!(
        del_user["requestBody"]["content"]["application/json"]["schema"]["properties"]
            .get("migrate_ownership_id")
            .is_some()
    );

    // A3-13: Scoped search 422, imports 422/500 StatusErrorEnvelope, exports 403 & zip 206/416.
    assert!(
        spec["paths"]["/api/search"]["get"]["responses"]
            .get("422")
            .is_some()
    );
    let imports_422 = &spec["paths"]["/api/imports"]["post"]["responses"]["422"]["content"]["application/json"]
        ["schema"]["oneOf"];
    assert!(
        imports_422.as_array().is_some_and(|arr| arr
            .iter()
            .any(|v| v["$ref"] == "#/components/schemas/StatusErrorEnvelope")),
        "POST /api/imports 422 must include StatusErrorEnvelope: {imports_422}"
    );
    assert_eq!(
        spec["paths"]["/api/imports/{id}"]["post"]["responses"]["500"]["content"]
            ["application/json"]["schema"]["$ref"]
            .as_str(),
        Some("#/components/schemas/StatusErrorEnvelope")
    );
    let book_zip_resps = &spec["paths"]["/api/books/{id}/export/zip"]["get"]["responses"];
    assert!(book_zip_resps.get("206").is_some() && book_zip_resps.get("416").is_some());
    let export_403 = &book_zip_resps["403"]["content"]["application/json"]["schema"]["oneOf"];
    assert!(
        export_403.as_array().is_some_and(|arr| arr
            .iter()
            .any(|v| v["$ref"] == "#/components/schemas/StatusErrorEnvelope")),
        "export 403 must include StatusErrorEnvelope: {export_403}"
    );

    // A3-8: CLI `notifications:send-digests --json` exits non-zero (1) on delivery failure while emitting valid JSON!
    let book = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "CLI Digest Book",
                ..Default::default()
            },
        )
        .await?;
    let page = h
        .repo
        .create_page(
            &h.admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("CLI Digest Page"),
                html: Some("<p>Body</p>"),
                ..Default::default()
            },
        )
        .await?;
    let role = h
        .repo
        .create_role(
            &h.admin,
            &RoleInput {
                name: "CLI Digest Reader",
                description: "Reads & watches",
                mfa_enforced: false,
                external_auth_id: "",
                permissions: &[
                    Permission::BookViewAll,
                    Permission::PageViewAll,
                    Permission::ReceiveNotifications,
                ],
            },
        )
        .await?;
    let user = h
        .repo
        .create_user(
            &h.admin,
            &UserInput {
                name: "CLI Watcher",
                email: "cli-watcher@example.test",
                password: None,
                role_ids: &[role.id],
            },
        )
        .await?;
    let watcher = h.repo.user_context(user.id).await?;
    Watches::new(&h.repo)
        .set(&watcher, book.entity.key, WatchLevel::Updates)
        .await?;
    SettingsRepo::new(&h.repo)
        .set_user(user.id, "watch-digest-cadence", "daily")
        .await?;
    let digest_table = h
        .prefix
        .quoted_table(DbKind::Sqlite, "oxshelf_watch_digest_events");
    query(AssertSqlSafe(format!(
        "INSERT INTO {digest_table} (recipient_user_id,initiator_user_id,cadence,kind,page_id) VALUES (?,?,?,?,?)"
    )))
    .bind(user.id)
    .bind(1u32)
    .bind("daily")
    .bind("page_update")
    .bind(page.entity.key.id)
    .execute(&h.pool)
    .await?;

    let mut stdin = std::io::Cursor::new(Vec::<u8>::new());
    let mut stdout = Vec::<u8>::new();
    let mut stderr = Vec::<u8>::new();
    let code = cli::run(
        &[
            "notifications:send-digests".into(),
            "--cadence=daily".into(),
            "--json".into(),
        ],
        &h.config,
        h.storage_root.path(),
        Some(&h.pool),
        &mut stdin,
        &mut stdout,
        &mut stderr,
    )
    .await?;
    assert_eq!(
        code,
        1,
        "notifications:send-digests must exit 1 when delivery_failures > 0 (stdout={})",
        String::from_utf8_lossy(&stdout)
    );
    let cli_json: Value = serde_json::from_slice(&stdout)?;
    assert_eq!(cli_json["delivery_failures"], json!(1));
    assert_eq!(cli_json["emails_sent"], json!(0));
    Ok(())
}

/// A4-1, A4-4, and A4-17:
/// - Documented `migrate-db` CLI invocations (omitting empty prefix flags) succeed for copy+verify,
///   verify-only, and abort-cleanup.
/// - Documented BookStack REST search flat-entity visibility vs strict web hierarchy visibility.
/// - `/licenses` renders full embedded OFL-1.1 text and root `NOTICE` matches `crates/oxshelf/NOTICE`.
#[tokio::test]
async fn documented_migrate_db_invocations_licenses_ofl_and_api_search_compatibility() -> Result {
    // A4-1: Exercise exact documented `migrate-db` invocations without empty prefix arguments.
    let tmp = tempfile::tempdir()?;
    let src_url = format!("sqlite://{}/src.sqlite?mode=rwc", tmp.path().display());
    let dst_url = format!("sqlite://{}/dst.sqlite?mode=rwc", tmp.path().display());
    let src_pool = DbPool::connect(DbKind::Sqlite, &src_url, 4).await?;
    schema::migrate_db(&src_pool, &TablePrefix::default()).await?;
    drop(src_pool);

    let mut out = Vec::new();
    let mut err = Vec::new();
    let copy_code = cli::run_migrate_db(
        &[
            format!("--from={src_url}"),
            format!("--to={dst_url}"),
            "--app-url=https://wiki.example.test/kb".into(),
            "--confirm-offline-source".into(),
            "--verify".into(),
        ],
        &mut out,
        &mut err,
    )
    .await?;
    assert_eq!(
        copy_code,
        0,
        "documented copy+verify invocation must exit 0: stderr={}",
        String::from_utf8_lossy(&err)
    );
    let copy_report: Value = serde_json::from_slice(&out)?;
    assert_eq!(copy_report["matched"], json!(true));

    out.clear();
    err.clear();
    let verify_code = cli::run_migrate_db(
        &[
            format!("--from={src_url}"),
            format!("--to={dst_url}"),
            "--app-url=https://wiki.example.test/kb".into(),
            "--verify-only".into(),
        ],
        &mut out,
        &mut err,
    )
    .await?;
    assert_eq!(
        verify_code,
        0,
        "documented verify-only invocation must exit 0: stderr={}",
        String::from_utf8_lossy(&err)
    );

    // Interrupt target by inserting the cutover marker, then verify documented `--abort-cleanup`.
    let dst_pool = DbPool::connect(DbKind::Sqlite, &dst_url, 4).await?;
    dst_pool
        .acquire()
        .await?
        .execute(Sql::new(AssertSqlSafe(
            "CREATE TABLE oxshelf_cutover_in_progress_v1 (cutover_ownership_v1 INTEGER NOT NULL)".to_owned(),
        )))
        .await?;
    drop(dst_pool);

    out.clear();
    err.clear();
    let abort_code = cli::run_migrate_db(
        &[format!("--to={dst_url}"), "--abort-cleanup".into()],
        &mut out,
        &mut err,
    )
    .await?;
    assert_eq!(
        abort_code,
        0,
        "documented abort-cleanup invocation must exit 0: stderr={}",
        String::from_utf8_lossy(&err)
    );
    Ok(())
}

/// A4-4 and A4-17:
/// - `/licenses` renders full embedded OFL-1.1 text and root `NOTICE` matches `crates/oxshelf/NOTICE`.
/// - Documented BookStack REST search flat-entity visibility vs strict web hierarchy visibility.
#[tokio::test]
async fn licenses_ofl_and_api_search_flat_vs_web_hierarchy_compatibility() -> Result {
    // A4-17: `/licenses` embeds full SIL Open Font License 1.1 text and notices stay synchronized.
    let h = Harness::new(&[]).await?;
    let (lic_status, lic_html) = h.get("/licenses").await?;
    assert_eq!(lic_status, StatusCode::OK);
    assert!(
        lic_html.contains("SIL OPEN FONT LICENSE Version 1.1"),
        "/licenses must render full OFL-1.1 text"
    );
    let root_notice = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../NOTICE"))?;
    let crate_notice = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/NOTICE"))?;
    assert_eq!(
        root_notice, crate_notice,
        "root NOTICE and crates/oxshelf/NOTICE must match byte for byte"
    );

    // A4-4: Compatibility fixture proving BookStack REST `/api/search` uses flat entity visibility
    // while web `/search` enforces strict parent-book visibility on a page under a hidden book.
    let hidden_book = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "Restricted Parent Book",
                ..Default::default()
            },
        )
        .await?;
    let child_page = h
        .repo
        .create_page(
            &h.admin,
            hidden_book.entity.key.id,
            None,
            &PageInput {
                name: Some("FlatVisibilitySentinelPage"),
                html: Some("<p>unique_flat_visibility_marker_42</p>"),
                ..Default::default()
            },
        )
        .await?;

    let api_role = h
        .repo
        .create_role(
            &h.admin,
            &RoleInput {
                name: "Flat Search Compatibility Role",
                description: "No book view; explicit page grant only",
                external_auth_id: "",
                mfa_enforced: false,
                permissions: &[Permission::AccessApi],
            },
        )
        .await?;
    let api_user = h
        .repo
        .create_user(
            &h.admin,
            &UserInput {
                name: "Flat Search Reader",
                email: "flat-search@example.test",
                password: Some("fixture-only-pass-12345"),
                role_ids: &[api_role.id],
            },
        )
        .await?;
    // Deny book view, grant explicit page view to `api_role`.
    let updater = PermissionsUpdater::new(&h.repo);
    updater
        .update_entity_permissions(
            &h.admin,
            hidden_book.entity.key,
            &[EntityPermissionRule {
                role_id: api_role.id,
                view: false,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;
    updater
        .update_entity_permissions(
            &h.admin,
            child_page.entity.key,
            &[EntityPermissionRule {
                role_id: api_role.id,
                view: true,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;

    let api_ctx = h.repo.user_context(api_user.id).await?;
    let created_token = ApiTokenRepo::new(&h.repo)
        .create(&api_ctx, api_user.id, "Flat Search Token", None)
        .await?;
    let auth_header = format!("Token {}:{}", created_token.token.token_id, created_token.secret);

    // REST /api/search returns the explicitly granted page (BookStack flat API compatibility).
    let (api_status, api_body) = h
        .send(
            Method::GET,
            "/api/search?query=unique_flat_visibility_marker_42",
            &[("authorization", &auth_header)],
            String::new(),
        )
        .await?;
    assert_eq!(api_status, StatusCode::OK);
    let api_json: Value = serde_json::from_str(&api_body)?;
    assert!(
        api_json["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["id"] == json!(child_page.entity.key.id))),
        "REST /api/search must return explicitly granted page under BookStack flat compatibility: {api_json}"
    );

    // Web /search enforces strict parent-book hierarchy visibility and hides the page.
    h.sign_in(api_user.id).await?;
    let (web_status, web_html) = h.get("/search?term=unique_flat_visibility_marker_42").await?;
    assert_eq!(web_status, StatusCode::OK);
    assert!(
        !web_html.contains("FlatVisibilitySentinelPage"),
        "web /search must hide pages whose parent book is restricted"
    );
    Ok(())
}
