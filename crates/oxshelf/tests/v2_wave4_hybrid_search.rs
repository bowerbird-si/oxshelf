//! Wave 4 end-to-end HTTP, OxWire (`Cmd+K`), MCP (`search_wiki`), Duplicates UI, and CLI
//! integration tests under a mounted subdirectory URL (`/kb`).

use std::{path::Path, sync::Arc, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use dom_query::Document;
use oxshelf::{Services, WebApp, cli};
use oxshelf_cache::{FileSessions, SessionStore};
use oxshelf_core::{
    auth::UserContext,
    config::OxShelfConfig,
    db::{DbKind, DbPool, Sql},
    entities::ContainerInput,
    mcp::{
        McpClientVerdict,
        store::{
            Approval, Authorization, ClientMetadata, CodeExchange, CodeProof, Digest, GrantIdentity,
            PendingAction, TokenPair,
        },
    },
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::{EmbedFuture, EmbeddingIndexHook, EmbeddingProvider, SearchIndex},
    users::UserInput,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tower::ServiceExt;

use crate::common::Result;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const CSRF: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

fn page_input<'a>(name: &'a str, html: &'a str) -> PageInput<'a> {
    PageInput {
        name: Some(name),
        html: Some(html),
        ..Default::default()
    }
}

struct DeterministicProvider;

impl DeterministicProvider {
    fn vector_for(text: &str) -> Vec<f32> {
        let lower = text.to_ascii_lowercase();
        if lower.contains("adversarial_clone") || lower.contains("dup_cluster_alpha") {
            return vec![1.0, 0.0, 0.0, 0.0];
        }
        if lower.contains("hybrid_boost") {
            return vec![0.8, 0.6, 0.0, 0.0];
        }
        if lower.contains("failover")
            || lower.contains("disaster recovery")
            || lower.contains("quantum_query")
        {
            return vec![1.0, 0.0, 0.0, 0.0];
        }
        vec![0.0, 0.0, 0.0, 1.0]
    }
}

impl EmbeddingProvider for DeterministicProvider {
    fn model(&self) -> &str {
        "wave4-http-embed"
    }

    fn configured_dimensions(&self) -> Option<usize> {
        Some(4)
    }

    fn min_similarity(&self) -> f64 {
        0.25
    }

    fn embed_batch<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a> {
        Box::pin(async move { Ok(inputs.iter().map(|s| Self::vector_for(s)).collect()) })
    }
}

struct AppHarness {
    app: Arc<WebApp>,
    router: Router,
    repo: Repository,
    admin: UserContext,
    cookie_name: String,
    sessions: FileSessions,
    _tmp: tempfile::TempDir,
}

impl AppHarness {
    async fn sqlite(with_provider: bool) -> Result<(Self, DbPool, TablePrefix)> {
        let tmp = tempfile::tempdir()?;
        let db_url = format!("sqlite://{}/wave4.sqlite?mode=rwc", tmp.path().display());
        let pool = DbPool::connect(DbKind::Sqlite, &db_url, 4).await?;
        let prefix = TablePrefix::new("w4_")?;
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

        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("APP_URL", "https://wiki.example.test/kb"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
        ])?;
        let root = Path::new(ROOT);
        let sessions = FileSessions::new(tmp.path(), Duration::from_secs(3600));
        let mut services = Services::load(&config, root).map_err(|e| e.to_string())?;
        services.sessions = Box::new(FileSessions::new(tmp.path(), Duration::from_secs(3600)));

        let embeddings_flag = Arc::new(std::sync::atomic::AtomicBool::new(with_provider));
        let repo = Repository::new(pool.clone(), prefix.clone())
            .with_auth_options(&config)
            .with_domain_hook(SearchIndex)
            .with_domain_hook(EmbeddingIndexHook::shared(Arc::clone(&embeddings_flag)));
        let admin = repo.user_context(1).await?;
        let cookie_name = config.session_cookie_name().to_owned();

        let mut web = WebApp::new(config, repo.clone(), services, root)?;
        if with_provider {
            web = web.with_embedding_provider(Arc::new(DeterministicProvider));
        }
        let app = Arc::new(web);
        let router = app.manual_queue_router();
        let harness = Self {
            app,
            router,
            repo,
            admin,
            cookie_name,
            sessions,
            _tmp: tmp,
        };
        harness.sign_in(1).await?;
        Ok((harness, pool, prefix))
    }

    async fn sign_in(&self, user: u32) -> Result {
        let actor = self
            .repo
            .session_user(user)
            .await?
            .ok_or("missing session user")?;
        self.sessions.write(
            SESSION,
            &serde_json::to_vec(&json!({
                "csrf": CSRF,
                "user_id": user,
                "fingerprint": actor.session_fingerprint(CSRF.as_bytes()),
                "flash": {},
                "old": {},
                "errors": {},
            }))?,
        )?;
        Ok(())
    }

    async fn request(&self, req: Request<Body>) -> Result<Response<Body>> {
        Ok(self.router.clone().oneshot(req).await?)
    }

    async fn get(&self, path: &str) -> Result<(StatusCode, String)> {
        let req = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::COOKIE, format!("{}={SESSION}", self.cookie_name))
            .body(Body::empty())?;
        let resp = self.request(req).await?;
        let status = resp.status();
        let body = String::from_utf8(to_bytes(resp.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
        Ok((status, body))
    }

    async fn post_form(&self, path: &str, pairs: &[(&str, &str)]) -> Result<(StatusCode, String)> {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        ser.append_pair("_token", CSRF);
        for &(k, v) in pairs {
            ser.append_pair(k, v);
        }
        let req = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(header::COOKIE, format!("{}={SESSION}", self.cookie_name))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(ser.finish()))?;
        let resp = self.request(req).await?;
        let status = resp.status();
        let body = String::from_utf8(to_bytes(resp.into_body(), 4 * 1024 * 1024).await?.to_vec())?;
        Ok((status, body))
    }

    async fn wire_update(&self, components: Value) -> Result<(StatusCode, Value)> {
        let payload = serde_json::to_vec(&json!({
            "_token": CSRF,
            "components": components,
        }))?;
        let req = Request::builder()
            .method(Method::POST)
            .uri("/kb/wire/update")
            .header(header::COOKIE, format!("{}={SESSION}", self.cookie_name))
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-Livewire", "true")
            .header("X-CSRF-TOKEN", CSRF)
            .body(Body::from(payload))?;
        let resp = self.request(req).await?;
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await?;
        let val: Value = serde_json::from_slice(&bytes)?;
        Ok((status, val))
    }

    async fn mint_mcp_token(&self, user_id: u32, label: &str) -> Result<String> {
        let now = OffsetDateTime::now_utc();
        let store = self.repo.mcp_oauth();
        let client_id = format!("wave4-client-{label}");
        let callback = "http://127.0.0.1:41234/cb";
        let verifier = "wave4-pkce-verifier-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let challenge = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            Sha256::digest(verifier.as_bytes()),
        );
        let client_pk = store
            .insert_dcr_client(
                &ClientMetadata {
                    client_id: client_id.clone(),
                    name: Some("Wave4 MCP Test".into()),
                    client_uri: None,
                    logo_uri: None,
                    redirect_uris: vec![callback.into()],
                    family: "other".into(),
                },
                now,
            )
            .await?;
        let pending = store
            .insert_pending(
                &client_pk,
                &Authorization {
                    redirect_uri: callback.into(),
                    code_challenge: challenge,
                    resource: Some("https://wiki.example.test/kb/mcp".into()),
                    scopes: vec!["mcp:read".into()],
                },
                Some("state"),
                now + time::Duration::minutes(10),
                now,
            )
            .await?;
        let raw_code = format!("code-{label}");
        let _ = store
            .decide_pending(&pending, now, |_, _, _| {
                Ok(PendingAction::<()>::Approve {
                    approval: Approval {
                        user_id,
                        security_epoch: 0,
                        mfa_verified: false,
                        identity: GrantIdentity {
                            client_name: "Wave4 MCP Test".into(),
                            client_host: "localhost".into(),
                            client_verdict: McpClientVerdict::LocalProgram,
                        },
                        family: "other".into(),
                        code_hash: Digest::of(&raw_code),
                        expires_at: now + time::Duration::minutes(5),
                    },
                    redisplay: None,
                })
            })
            .await?;
        let raw_access = format!("oxmcp_wave4_{label}");
        let exchanged = store
            .exchange_code(
                &Digest::of(&raw_code),
                CodeProof {
                    client_id: &client_id,
                    redirect_uri: callback,
                    verifier,
                },
                now,
                |_, _, _| {
                    Some(TokenPair {
                        scopes: None,
                        access_hash: Digest::of(&raw_access),
                        access_expires_at: now + time::Duration::hours(1),
                        refresh: None,
                    })
                },
            )
            .await?;
        assert!(
            matches!(exchanged, CodeExchange::Issued(_)),
            "expected OAuth code exchange to succeed"
        );
        Ok(raw_access)
    }

    async fn mcp_search_wiki(&self, token: &str, query: &str) -> Result<Value> {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/kb/mcp")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "search_wiki",
                    "arguments": { "query": query, "limit": 10 }
                }
            }))?))?;
        let resp = self.request(req).await?;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await?;
        let value: Value = serde_json::from_slice(&bytes)?;
        Ok(value["result"]["structuredContent"].clone())
    }
}

fn snapshot_for(html: &str, component_name: &str) -> Result<String> {
    let doc = Document::from(html);
    for el in doc.select("[wire\\:snapshot]").iter() {
        if let Some(raw) = el.attr("wire:snapshot")
            && let Ok(parsed) = serde_json::from_str::<Value>(&raw)
            && parsed["memo"]["name"].as_str() == Some(component_name)
        {
            return Ok(raw.to_string());
        }
    }
    Err(format!("missing wire:snapshot for {component_name}").into())
}

#[tokio::test]
async fn disabled_embeddings_default_shows_clean_ui_and_refuses_cli_reindex() -> Result {
    let (h, pool, _prefix) = AppHarness::sqlite(false).await?;

    let (status, html) = h.get("/kb/settings/duplicates").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains(r#"data-embeddings-status="disabled""#));
    assert!(html.contains("EMBEDDINGS_PROVIDER=none"));

    let (status, _body) = h.post_form("/kb/settings/duplicates/reindex", &[]).await?;
    assert_eq!(status, StatusCode::FOUND);

    // CLI refuses cleanly when EMBEDDINGS_PROVIDER=none (zero network calls).
    let cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let err_msg = cli::run(
        &["search:reindex-embeddings".into()],
        &cfg,
        Path::new(ROOT),
        Some(&pool),
        &mut &b""[..],
        &mut out,
        &mut err,
    )
    .await
    .err()
    .ok_or("reindex-embeddings must fail cleanly when EMBEDDINGS_PROVIDER=none")?
    .to_string();
    assert!(err_msg.contains("EMBEDDINGS_PROVIDER"));
    Ok(())
}

#[tokio::test]
async fn hybrid_search_surfaces_and_duplicates_enforce_zero_delta_and_cli_reindex() -> Result {
    let (h, pool, prefix) = AppHarness::sqlite(true).await?;

    let reader_role = h
        .repo
        .create_role(
            &h.admin,
            &RoleInput {
                name: "Wave4 Web Reader",
                permissions: &[
                    Permission::BookshelfViewAll,
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                    Permission::AccessApi,
                    Permission::AccessMcp,
                ],
                ..Default::default()
            },
        )
        .await?;
    let manager_role = h
        .repo
        .create_role(
            &h.admin,
            &RoleInput {
                name: "Scoped Settings Manager",
                permissions: &[
                    Permission::BookshelfViewAll,
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                    Permission::SettingsManage,
                ],
                ..Default::default()
            },
        )
        .await?;

    let jane = h
        .repo
        .create_user(
            &h.admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "jane-w4-http@example.test",
                password: Some("fixture-only password"),
                role_ids: &[reader_role.id],
            },
        )
        .await?;
    let scoped_mgr = h
        .repo
        .create_user(
            &h.admin,
            &UserInput {
                name: "Scoped Ops Manager",
                email: "mgr-w4-http@example.test",
                password: Some("fixture-only password"),
                role_ids: &[manager_role.id],
            },
        )
        .await?;

    let public_book = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "Platform Guides",
                ..Default::default()
            },
        )
        .await?;
    let public_book_id = public_book.entity.key.id;
    let public_book_slug = public_book.entity.slug.clone();

    let page_semantic = h
        .repo
        .create_page(
            &h.admin,
            public_book_id,
            None,
            &page_input(
                "Cluster Maintenance",
                r#"<h2 id="bkmrk-intro">Intro</h2><p>Routine setup.</p><h2 id="bkmrk-rollback">Disaster Recovery</h2><p>Automatic failover procedures.</p>"#,
            ),
        )
        .await?;
    let page_both = h
        .repo
        .create_page(
            &h.admin,
            public_book_id,
            None,
            &page_input(
                "Quantum Rollout",
                r#"<h2 id="bkmrk-plan">Plan</h2><p>quantum_query hybrid_boost playbook.</p>"#,
            ),
        )
        .await?;
    let page_dup_a = h
        .repo
        .create_page(
            &h.admin,
            public_book_id,
            None,
            &page_input("Backup Runbook A", "<p>dup_cluster_alpha primary runbook.</p>"),
        )
        .await?;
    let page_dup_b = h
        .repo
        .create_page(
            &h.admin,
            public_book_id,
            None,
            &page_input("Backup Runbook B", "<p>dup_cluster_alpha duplicate copy.</p>"),
        )
        .await?;

    // Trigger reindex via POST /kb/settings/duplicates/reindex as admin and drain worker!
    h.sign_in(1).await?;
    let (status, _) = h.post_form("/kb/settings/duplicates/reindex", &[]).await?;
    assert_eq!(status, StatusCode::FOUND);
    let ran = h.app.drain_jobs().await?;
    assert!(ran >= 4);

    let jane_token = h.mint_mcp_token(jane.id, "jane").await?;

    // === BASELINE CAPTURES BEFORE ADVERSARIAL HIDDEN 1.0-SIMILARITY PAGES ===
    h.sign_in(jane.id).await?;

    // 1. /kb/search
    let (status, base_search_html) = h.get("/kb/search?term=quantum_query").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(base_search_html.contains("Cluster Maintenance"));
    assert!(base_search_html.contains("Quantum Rollout"));
    assert!(
        base_search_html.contains("#bkmrk-rollback"),
        "web search hit must deep-link to matched heading anchor"
    );
    assert!(base_search_html.contains("Disaster Recovery"));
    let base_search_hrefs: Vec<String> = Document::from(base_search_html.as_str())
        .select("a.page.entity-list-item")
        .iter()
        .filter_map(|el| el.attr("href").map(|s| s.to_string()))
        .collect();
    assert!(
        base_search_hrefs
            .iter()
            .any(|href| href.ends_with("#bkmrk-rollback")),
        "expected #bkmrk-rollback in search result hrefs: {base_search_hrefs:?}"
    );

    // 2. Cmd+K (ox-cmd-palette)
    let page_url = format!("/kb/books/{public_book_slug}/page/{}", page_both.entity.slug);
    let (status, page_html) = h.get(&page_url).await?;
    assert_eq!(status, StatusCode::OK);
    let pal_snap = snapshot_for(&page_html, "ox-cmd-palette")?;
    let (status, pal_res) = h
        .wire_update(json!([{
            "snapshot": pal_snap,
            "updates": {},
            "calls": [{"method": "set_query_seq", "params": ["quantum_query", 1]}]
        }]))
        .await?;
    assert_eq!(status, StatusCode::OK);
    let base_pal_html = pal_res["components"][0]["effects"]["html"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(base_pal_html.contains("Cluster Maintenance"));
    assert!(
        base_pal_html.contains("#bkmrk-rollback"),
        "Cmd+K palette must link to #bkmrk-rollback: {base_pal_html}"
    );
    assert!(base_pal_html.contains("Disaster Recovery"));

    // 3. MCP search_wiki
    let base_mcp = h.mcp_search_wiki(&jane_token, "quantum_query").await?;
    let mcp_items = base_mcp["items"].as_array().ok_or("missing mcp items")?;
    let mcp_sem = mcp_items
        .iter()
        .find(|item| item["id"].as_u64() == Some(page_semantic.entity.key.id))
        .ok_or("missing semantic page in MCP search_wiki")?;
    assert_eq!(mcp_sem["matched_anchor"].as_str(), Some("bkmrk-rollback"));
    assert_eq!(mcp_sem["matched_heading"].as_str(), Some("Disaster Recovery"));
    assert!(mcp_sem["score"].as_f64().is_some());

    // 4. Jane lacks SettingsManage -> 403 on /kb/settings/duplicates
    let (status, _) = h.get("/kb/settings/duplicates").await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 5. Scoped Manager views /kb/settings/duplicates baseline
    h.sign_in(scoped_mgr.id).await?;
    let (status, base_dup_html) = h.get("/kb/settings/duplicates?threshold=0.90").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(base_dup_html.contains(r#"data-embeddings-status="enabled""#));
    assert!(base_dup_html.contains("Backup Runbook A"));
    assert!(base_dup_html.contains("Backup Runbook B"));
    assert!(base_dup_html.contains(&format!(
        "/kb/books/{public_book_slug}/page/{}",
        page_dup_a.entity.slug
    )));
    assert!(base_dup_html.contains(&format!(
        "/kb/books/{public_book_slug}/page/{}",
        page_dup_b.entity.slug
    )));
    let extract_pairs = |html: &str| -> Vec<(String, String)> {
        Document::from(html)
            .select("tr[data-duplicate-pair]")
            .iter()
            .map(|row| {
                (
                    row.attr("data-duplicate-pair").unwrap_or_default().to_string(),
                    row.attr("data-similarity").unwrap_or_default().to_string(),
                )
            })
            .collect()
    };
    let base_dup_pairs = extract_pairs(&base_dup_html);
    assert!(!base_dup_pairs.is_empty());

    // Scoped Manager triggering reindex receives a generic flash without disclosing workspace counts.
    let (status, _) = h.post_form("/kb/settings/duplicates/reindex", &[]).await?;
    assert_eq!(status, StatusCode::FOUND);
    let (status, base_reindex_html) = h.get("/kb/settings/duplicates?threshold=0.90").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(
        base_reindex_html.contains("Queued a background embedding reindex for published pages."),
        "expected generic reindex confirmation flash"
    );
    assert!(!base_reindex_html.contains("published page(s)"));
    h.app.drain_jobs().await?;

    // === INSERT ADVERSARIAL HIDDEN 1.0-SIMILARITY PAGES ===
    let hidden_book = h
        .repo
        .create_book(
            &h.admin,
            &ContainerInput {
                name: "Executive Vault",
                ..Default::default()
            },
        )
        .await?;
    PermissionsUpdater::new(&h.repo)
        .update_entity_permissions(
            &h.admin,
            hidden_book.entity.key,
            &[
                EntityPermissionRule {
                    role_id: reader_role.id,
                    view: false,
                    create: false,
                    update: false,
                    delete: false,
                },
                EntityPermissionRule {
                    role_id: manager_role.id,
                    view: false,
                    create: false,
                    update: false,
                    delete: false,
                },
            ],
            None,
        )
        .await?;
    let _hidden_vault_page = h
        .repo
        .create_page(
            &h.admin,
            hidden_book.entity.key.id,
            None,
            &page_input("Vault Secret Clone", "<p>quantum_query adversarial_clone</p>"),
        )
        .await?;
    let hidden_inline = h
        .repo
        .create_page(
            &h.admin,
            public_book_id,
            None,
            &page_input("Inline Secret Clone", "<p>quantum_query adversarial_clone</p>"),
        )
        .await?;
    PermissionsUpdater::new(&h.repo)
        .update_entity_permissions(
            &h.admin,
            hidden_inline.entity.key,
            &[
                EntityPermissionRule {
                    role_id: reader_role.id,
                    view: false,
                    create: false,
                    update: false,
                    delete: false,
                },
                EntityPermissionRule {
                    role_id: manager_role.id,
                    view: false,
                    create: false,
                    update: false,
                    delete: false,
                },
            ],
            None,
        )
        .await?;
    let _admin_draft = h.repo.create_draft_page(&h.admin, public_book_id, None).await?;
    h.app.drain_jobs().await?;

    // === VERIFY ZERO LEAK & ZERO DELTA ACROSS ALL SURFACES ===
    h.sign_in(jane.id).await?;
    let (status, after_search_html) = h.get("/kb/search?term=quantum_query").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!after_search_html.contains("Vault Secret Clone"));
    assert!(!after_search_html.contains("Inline Secret Clone"));
    let after_search_hrefs: Vec<String> = Document::from(after_search_html.as_str())
        .select("a.page.entity-list-item")
        .iter()
        .filter_map(|el| el.attr("href").map(|s| s.to_string()))
        .collect();
    assert_eq!(after_search_hrefs, base_search_hrefs);

    let (status, page_html_2) = h.get(&page_url).await?;
    assert_eq!(status, StatusCode::OK);
    let pal_snap_2 = snapshot_for(&page_html_2, "ox-cmd-palette")?;
    let (status, pal_res_2) = h
        .wire_update(json!([{
            "snapshot": pal_snap_2,
            "updates": {},
            "calls": [{"method": "set_query_seq", "params": ["quantum_query", 1]}]
        }]))
        .await?;
    assert_eq!(status, StatusCode::OK);
    let after_pal_html = pal_res_2["components"][0]["effects"]["html"]
        .as_str()
        .unwrap_or_default();
    assert!(!after_pal_html.contains("Vault Secret Clone"));
    assert!(!after_pal_html.contains("Inline Secret Clone"));
    let menu_html = |html: &str| {
        Document::from(html)
            .select("#ox-cmdk-dialog-menu")
            .html()
            .to_string()
    };
    assert_eq!(menu_html(after_pal_html), menu_html(&base_pal_html));

    let after_mcp = h.mcp_search_wiki(&jane_token, "quantum_query").await?;
    assert_eq!(after_mcp, base_mcp, "MCP search_wiki must have zero delta");

    // Scoped Manager (with SettingsManage!) sees zero hidden pages and zero delta in /settings/duplicates!
    h.sign_in(scoped_mgr.id).await?;
    let (status, after_dup_html) = h.get("/kb/settings/duplicates?threshold=0.90").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!after_dup_html.contains("Executive Vault"));
    assert!(!after_dup_html.contains("Vault Secret Clone"));
    assert!(!after_dup_html.contains("Inline Secret Clone"));
    assert_eq!(extract_pairs(&after_dup_html), base_dup_pairs);
    let (status, _) = h.post_form("/kb/settings/duplicates/reindex", &[]).await?;
    assert_eq!(status, StatusCode::FOUND);
    let (status, after_reindex_html) = h.get("/kb/settings/duplicates?threshold=0.90").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(after_reindex_html.contains("Queued a background embedding reindex for published pages."));
    assert!(!after_reindex_html.contains("published page(s)"));
    assert!(!after_reindex_html.contains("Executive Vault"));
    let (status, hidden_book_dup_html) = h
        .get(&format!(
            "/kb/settings/duplicates?book={}",
            hidden_book.entity.key.id
        ))
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(extract_pairs(&hidden_book_dup_html).is_empty());
    assert!(!hidden_book_dup_html.contains("Vault Secret Clone"));

    // === LIVE CLI `search:reindex-embeddings --json` AGAINST MOCK OLLAMA SERVER ===
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let mock_server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = vec![0u8; 65_536];
            let mut total = 0usize;
            loop {
                let n = stream.read(&mut buf[total..]).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                total += n;
                let text = String::from_utf8_lossy(&buf[..total]);
                if let Some(split) = text.find("\r\n\r\n") {
                    let cl = text[..split]
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if total >= split + 4 + cl {
                        break;
                    }
                }
                if total == buf.len() {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&buf[..total]);
            let body_str = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
            let parsed: Value = serde_json::from_str(body_str).unwrap_or(json!({"input": []}));
            let count = parsed["input"].as_array().map_or(0, Vec::len);
            let embeddings: Vec<Vec<f32>> = (0..count).map(|_| vec![1.0, 0.0, 0.0, 0.0]).collect();
            let resp_body = serde_json::to_vec(&json!({ "embeddings": embeddings })).unwrap_or_default();
            let resp_hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                resp_body.len()
            );
            let _ = stream.write_all(resp_hdr.as_bytes()).await;
            let _ = stream.write_all(&resp_body).await;
            let _ = stream.shutdown().await;
        }
    });

    let cli_cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("DB_TABLE_PREFIX", prefix.as_str()),
        ("EMBEDDINGS_PROVIDER", "ollama"),
        (
            "EMBEDDINGS_ENDPOINT",
            &format!("http://127.0.0.1:{port}/api/embed"),
        ),
        ("EMBEDDINGS_MODEL", "cli-test-embed"),
        ("EMBEDDINGS_DIMENSIONS", "4"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "true"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "true"),
    ])?;

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = cli::run(
        &["search:reindex-embeddings".into(), "--json".into()],
        &cli_cfg,
        Path::new(ROOT),
        Some(&pool),
        &mut &b""[..],
        &mut out,
        &mut err,
    )
    .await
    .map_err(|e| e.to_string())?;
    assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
    let summary_1: Value = serde_json::from_slice(&out)?;
    assert!(summary_1["pages_scanned"].as_u64().unwrap_or(0) >= 6);
    assert!(summary_1["pages_embedded"].as_u64().unwrap_or(0) >= 6);
    assert!(summary_1["chunks_written"].as_u64().unwrap_or(0) >= 6);
    assert_eq!(summary_1["orphans_pruned"].as_u64(), Some(0));

    let mut out2 = Vec::new();
    let mut err2 = Vec::new();
    let code2 = cli::run(
        &["search:reindex-embeddings".into(), "--json".into()],
        &cli_cfg,
        Path::new(ROOT),
        Some(&pool),
        &mut &b""[..],
        &mut out2,
        &mut err2,
    )
    .await
    .map_err(|e| e.to_string())?;
    assert_eq!(code2, 0);
    let summary_2: Value = serde_json::from_slice(&out2)?;
    assert_eq!(summary_2["pages_embedded"].as_u64(), Some(0));
    assert_eq!(summary_2["pages_skipped"], summary_2["pages_scanned"]);

    mock_server.abort();
    Ok(())
}
