//! Wave 6 end-to-end upgrade rehearsals and BookStack ZIP export verification:
//! 1. BookStack v26.09.3 MySQL -> `oxshelf migrate-db` -> SQLite & PostgreSQL with `$2y$` passwords,
//!    legacy Laravel `mfa_values` one-way upgrade, `local_secure_restricted` image serving,
//!    `.blade.html` theme override, rollback-safe untouched source, and live v2 feature checks.
//! 2. OxShelf v0.1.1 (`LegacyOxShelf`) -> `migrate-db` -> SQLite & PostgreSQL preserving explicitly
//!    revoked `access-mcp` grants while applying all v2 additive migrations cleanly.
//! 3. Permission-filtered v2 -> BookStack ZIP export fixture omitting restricted chapters,
//!    restricted sub-pages, and symbolic `{{@hidden#sec}}` includes without leaking hidden content.

use std::{
    io::{Cursor, Read as _},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use laravel_rust_google2fa_core::Google2Fa;
use laravel_rust_image::Image;
use oxshelf::{Services, WebApp, cli};
use oxshelf_core::{
    access::mfa::OXSHELF_MFA_V1_PREFIX,
    api_tokens::ApiTokenRepo,
    config::OxShelfConfig,
    db::{
        DbKind, DbPool, Sql,
        cutover::{Mode, cutover},
    },
    entities::ContainerInput,
    permissions::{EntityPermissionRule, JointPermissionBuilder, Permission, PermissionsUpdater},
    references::CrossLinkParser,
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::SearchIndex,
    settings::SettingsRepo,
    users::UserInput,
    webhooks::{WebhookInput, WebhookRepo},
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tower::ServiceExt;
use url::form_urlencoded;
use zip::ZipArchive;

use crate::common::{Fixture, Result, live_bookstack};

const APP_URL: &str = "https://wiki.example.test/kb";
const APP_KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const TOTP_SECRET: &str = "JBSWY3DPEHPK3PXP";
// Real PHP 8.5 Laravel `Crypt::encrypt('JBSWY3DPEHPK3PXP')` under APP_KEY.
const PHP_LEGACY_TOTP: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoidGVWN2xrWGxRWHczXC9hS0dZRnRHazcxOEg2Y0dEWk5LdHpBem1aQjlJZUU9IiwibWFjIjoiOGE3NTc5NGRlNWU0YTRlYTY5YjM5ZDliOWY0M2ZlM2IzMmY1OTk3MmY2ODQ3ZjY4MzViYzk4ZWYzOWNmMmM3NiIsInRhZyI6IiJ9";

fn php_bcrypt(password: &str) -> Result<String> {
    let hash = bcrypt::hash_with_result(password, 4)?.format_for_version(bcrypt::Version::TwoY);
    assert!(hash.starts_with("$2y$"));
    Ok(hash)
}

fn prefix_of(f: &Fixture) -> String {
    f.table("users")
        .trim_matches('`')
        .trim_end_matches("users")
        .to_owned()
}

struct CookieClient<'a> {
    router: &'a Router,
    cookie: Option<String>,
    peer: SocketAddr,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Bytes,
}

impl Reply {
    fn text(&self) -> Result<&str> {
        Ok(std::str::from_utf8(&self.bytes)?)
    }
}

impl<'a> CookieClient<'a> {
    fn new(router: &'a Router) -> Self {
        Self {
            router,
            cookie: None,
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 46001),
        }
    }

    async fn send(&mut self, method: Method, uri: &str, form: Option<&[(&str, &str)]>) -> Result<Reply> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(cookie) = &self.cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        let body = if let Some(pairs) = form {
            builder = builder.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            let mut enc = form_urlencoded::Serializer::new(String::new());
            for (k, v) in pairs {
                enc.append_pair(k, v);
            }
            Body::from(enc.finish())
        } else {
            Body::empty()
        };
        let mut req = builder.body(body)?;
        req.extensions_mut().insert(ConnectInfo(self.peer));
        let resp = self.router.clone().oneshot(req).await?;
        let status = resp.status();
        let headers = resp.headers().clone();
        for value in headers.get_all(header::SET_COOKIE) {
            if let Ok(raw) = value.to_str()
                && let Some(pair) = raw.split(';').next()
                && pair.starts_with("oxshelf_session=")
            {
                self.cookie = Some(pair.to_owned());
            }
        }
        let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await?;
        Ok(Reply {
            status,
            headers,
            bytes,
        })
    }

    async fn get(&mut self, uri: &str) -> Result<Reply> {
        self.send(Method::GET, uri, None).await
    }

    async fn post_form(&mut self, uri: &str, form: &[(&str, &str)]) -> Result<Reply> {
        self.send(Method::POST, uri, Some(form)).await
    }
}

fn extract_csrf(html: &str) -> Result<String> {
    let needle = r#"name="_token" value=""#;
    let start = html
        .find(needle)
        .ok_or("missing hidden CSRF _token input in HTML")?
        + needle.len();
    let end = html[start..].find('"').ok_or("unterminated CSRF _token value")?;
    Ok(html[start..start + end].to_owned())
}

fn rehearsal_config_for_target(
    conn: &str,
    db_database: &str,
    prefix: &str,
    theme: &str,
) -> Result<OxShelfConfig> {
    Ok(OxShelfConfig::from_pairs([
        ("APP_ENV", "local"),
        ("APP_URL", APP_URL),
        ("APP_KEY", APP_KEY),
        ("APP_THEME", theme),
        ("APP_TIMEZONE", "UTC"),
        ("DB_CONNECTION", conn),
        ("DB_DATABASE", db_database),
        ("DB_TABLE_PREFIX", prefix),
        ("STORAGE_TYPE", "local_secure_restricted"),
        ("MCP_ENABLED", "true"),
        ("BCRYPT_ROUNDS", "4"),
        ("MAIL_DRIVER", "array"),
        ("CACHE_DRIVER", "array"),
        ("ALLOWED_SSR_HOSTS", "http://127.0.0.1:*"),
        ("OXSHELF_ALLOW_INTERNAL_SSR", "true"),
    ])?)
}

struct TargetFixture<'a> {
    conn: &'a str,
    db_database: &'a str,
    restricted_image_rel_path: &'a str,
    png_bytes: &'a [u8],
    page_id: u64,
    book_id: u64,
}

async fn verify_v2_target_runtime(pool: DbPool, prefix: TablePrefix, fixture: TargetFixture<'_>) -> Result {
    let TargetFixture {
        conn,
        db_database,
        restricted_image_rel_path,
        png_bytes,
        page_id,
        book_id,
    } = fixture;
    let root = tempfile::tempdir()?;
    // Stage restricted image bytes on target storage disk.
    let img_path = root
        .path()
        .join("storage/uploads/images")
        .join(restricted_image_rel_path.trim_start_matches('/'));
    if let Some(parent) = img_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&img_path, png_bytes)?;

    // Stage a valid v2 `.blade.html` Visual Theme override in `themes/rehearsal-v2`.
    let theme_dir = root.path().join("themes/rehearsal-v2/layouts/parts");
    std::fs::create_dir_all(&theme_dir)?;
    std::fs::write(
        root.path().join("themes/rehearsal-v2/oxshelf-theme.json"),
        json!({
            "render_after": [
                { "target_view": "layouts.parts.header-links", "local_view": "rehearsal-marker" }
            ]
        })
        .to_string(),
    )?;
    std::fs::write(
        root.path()
            .join("themes/rehearsal-v2/rehearsal-marker.blade.html"),
        r#"<span data-w6-theme="active"></span>"#,
    )?;

    let config = rehearsal_config_for_target(conn, db_database, prefix.as_str(), "rehearsal-v2")?;
    let key_config = rehearsal_config_for_target(conn, db_database, prefix.as_str(), "rehearsal-v2")?;
    let services = Services::load(&config, root.path()).map_err(|e| e.to_string())?;
    let repo = Repository::new(pool.clone(), prefix.clone())
        .with_auth_options(&config)
        .with_domain_hook(SearchIndex);
    let app = Arc::new(WebApp::new(config, repo.clone(), services, root.path())?);
    let router = app.manual_queue_router();

    // 1. Sign in with original PHP `$2y$` password + legacy Laravel TOTP envelope -> upgrades one-way.
    let mut client = CookieClient::new(&router);
    let login_page = client.get("/kb/login").await?;
    assert_eq!(login_page.status, StatusCode::OK);
    let login_csrf = extract_csrf(login_page.text()?)?;
    let login_post = client
        .post_form(
            "/kb/login",
            &[
                ("_token", &login_csrf),
                ("email", "admin@rehearsal.test"),
                ("password", "rehearsal-admin-pass"),
            ],
        )
        .await?;
    assert_eq!(login_post.status, StatusCode::FOUND);
    let mfa_loc = login_post
        .headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        mfa_loc.contains("/kb/mfa/verify"),
        "expected redirect to MFA verify, got {mfa_loc}"
    );
    let mfa_page = client.get("/kb/mfa/verify").await?;
    assert_eq!(mfa_page.status, StatusCode::OK);
    let mfa_csrf = extract_csrf(mfa_page.text()?)?;
    let totp_code = Google2Fa::default()
        .get_current_otp(TOTP_SECRET)
        .map_err(|e| e.to_string())?;
    let mfa_verify = client
        .post_form(
            "/kb/mfa/totp/verify",
            &[("_token", &mfa_csrf), ("code", &totp_code)],
        )
        .await?;
    assert_eq!(
        mfa_verify.status,
        StatusCode::FOUND,
        "legacy Laravel TOTP envelope must verify on cut-over {conn} DB"
    );

    // Confirm one-way upgrade from legacy Laravel ciphertext to `oxshelf-mfa:v1:`.
    let mfa_tbl = prefix.quoted_table(pool.kind(), "mfa_values");
    let upgraded_value: String = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
        "SELECT value FROM {mfa_tbl} WHERE user_id=1 AND method='totp'"
    )))
    .fetch_one(&pool)
    .await?;
    assert!(
        upgraded_value.starts_with(OXSHELF_MFA_V1_PREFIX),
        "expected one-way MFA upgrade to oxshelf-mfa:v1:, got {upgraded_value}"
    );

    // 2. Authorized user sees the restricted image (200); guest gets 404 (not leaked).
    let img_uri = format!(
        "/kb/uploads/images/{}",
        restricted_image_rel_path.trim_start_matches('/')
    );
    let authed_img = client.get(&img_uri).await?;
    assert_eq!(authed_img.status, StatusCode::OK);
    assert_eq!(authed_img.bytes.as_ref(), png_bytes);
    let mut guest = CookieClient::new(&router);
    let guest_img = guest.get(&img_uri).await?;
    assert!(
        matches!(
            guest_img.status,
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::FOUND
        ),
        "guest must not receive restricted image bytes, got {}",
        guest_img.status
    );
    assert!(
        !guest_img.bytes.starts_with(b"\x89PNG"),
        "guest response must not contain PNG image bytes"
    );

    // 3. Custom `.blade.html` theme override + OpenAPI 3.1 + strict-CSP Scalar reference work.
    let books_reply = client.get("/kb/books").await?;
    assert_eq!(books_reply.status, StatusCode::OK);
    assert!(
        books_reply.text()?.contains(r#"data-w6-theme="active""#),
        "custom .blade.html Visual Theme override must render on cut-over {conn} DB"
    );
    let spec_reply = client.get("/kb/api/openapi.json").await?;
    assert_eq!(spec_reply.status, StatusCode::OK);
    let spec_json: Value = serde_json::from_slice(&spec_reply.bytes)?;
    assert_eq!(spec_json["openapi"], "3.1.0");
    let scalar_reply = client.get("/kb/api/reference").await?;
    assert_eq!(scalar_reply.status, StatusCode::OK);
    let csp = scalar_reply
        .headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(csp.contains("default-src 'none'"), "strict CSP missing: {csp}");
    assert!(csp.contains("connect-src 'self'"), "connect-src missing: {csp}");

    // 4. Exercise v2 authoring & knowledge graph on the cut-over database:
    //    create a nested sub-page with a `[[Legacy Page]]` wikilink, plus signed webhook secret!
    let admin = repo.user_context(1).await?;
    let subpage = repo
        .create_page(
            &admin,
            book_id,
            None,
            &PageInput {
                name: Some("Wave 6 Cutover Child"),
                markdown: Some("Links back to [[Legacy Rehearsal Page]]."),
                ..Default::default()
            },
        )
        .await?;
    repo.move_page_under(&admin, subpage.entity.key.id, page_id)
        .await?;
    assert_eq!(subpage.entity.book_id, Some(book_id));
    let sub_page_reply = client.get(&format!("/kb/link/{}", subpage.entity.key.id)).await?;
    assert_eq!(sub_page_reply.status, StatusCode::FOUND);

    let webhooks = WebhookRepo::new(&repo);
    let hook_id = webhooks
        .save(
            &admin,
            None,
            WebhookInput {
                name: "Cutover Signed Hook",
                endpoint: "http://127.0.0.1:9/unused",
                events: &["page_update"],
                active: true,
                timeout: 5,
            },
        )
        .await?;
    let app_key = key_config.app_key().ok_or("missing APP_KEY")?;
    let secret = webhooks.generate_secret(&admin, hook_id, app_key).await?;
    assert!(secret.starts_with("oxwhsec_"));
    assert!(
        webhooks
            .matches_primary_secret(&admin, hook_id, app_key, secret.as_str())
            .await?
    );

    Ok(())
}

#[tokio::test]
async fn v2_bookstack_mysql_cutover_to_sqlite_and_postgres_rehearsal() -> Result {
    live_bookstack(|f| async move {
        let src_prefix = prefix_of(&f);
        let src_url = std::env::var("TEST_MYSQL_URL")?;

        // Seed realistic BookStack v26.09.3 source data (41 baseline tables ONLY).
        SettingsRepo::new(&f.repo)
            .set("app-name", &json!("Wave 6 Rehearsal Wiki"))
            .await?;
        let users_tbl = f.table("users");
        let admin_hash = php_bcrypt("rehearsal-admin-pass")?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users_tbl} SET name='Jane Van Placeholder', email='admin@rehearsal.test', slug='rehearsal-admin', password=?, email_confirmed=1 WHERE id=1"
        )))
        .bind(&admin_hash)
        .execute(&f.pool)
        .await?;
        let mfa_tbl = f.table("mfa_values");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {mfa_tbl} (user_id, method, value) VALUES (1, 'totp', ?)"
        )))
        .bind(PHP_LEGACY_TOTP)
        .execute(&f.pool)
        .await?;

        // Seed a book, legacy page (pure 41-table BookStack schema), and a restricted gallery image.
        let entities_tbl = f.table("entities");
        let containers_tbl = f.table("entity_container_data");
        let pages_tbl = f.table("entity_page_data");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {entities_tbl} (id, type, name, slug, book_id, chapter_id, priority, created_by, updated_by, owned_by)
             VALUES (1, 'book', 'Legacy Rehearsal Book', 'legacy-rehearsal-book', NULL, NULL, 0, 1, 1, 1),
                    (1, 'page', 'Legacy Rehearsal Page', 'legacy-rehearsal-page', 1, 0, 1, 1, 1, 1)"
        )))
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {containers_tbl} (entity_id, entity_type, description, description_html, image_id)
             VALUES (1, 'book', 'Seeded BookStack book', '<p>Seeded BookStack book</p>', NULL)"
        )))
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {pages_tbl} (page_id, draft, template, revision_count, editor, html, text, markdown)
             VALUES (1, 0, 0, 1, 'wysiwyg', '<h2 id=\"bkmrk-intro\">Intro</h2><p>Seeded in BookStack v26.09.3.</p>', 'Intro Seeded in BookStack v26.09.3.', '')"
        )))
        .execute(&f.pool)
        .await?;

        let png_bytes = Image::create(16, 16)?.to_png()?.into_bytes();
        let rel_path = "gallery/2026-12/rehearsal-restricted.png";
        let images_tbl = f.table("images");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {images_tbl} (name,url,path,type,uploaded_to,created_by,updated_by,created_at,updated_at) VALUES ('rehearsal-restricted.png',?,?,'gallery',1,1,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        )))
        .bind(format!("{APP_URL}/uploads/images/{rel_path}"))
        .bind(format!("/uploads/images/{rel_path}"))
        .execute(&f.pool)
        .await?;

        // Populate BookStack's baseline derived indexes so offline `--verify` compares consistent state.
        JointPermissionBuilder::new(&f.repo).rebuild_for_all().await?;
        SearchIndex::backfill(&f.repo).await?;
        let book_id = 1u64;
        let page_id = 1u64;

        // 1. Cut over directly from raw BookStack MySQL -> SQLite via `oxshelf migrate-db` CLI!
        let sqlite_dir = tempfile::tempdir()?;
        let sqlite_file = sqlite_dir.path().join("rehearsal-v2.sqlite");
        let sqlite_url = format!("sqlite://{}?mode=rwc", sqlite_file.display());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = cli::run_migrate_db(
            &[
                format!("--from={src_url}"),
                format!("--to={sqlite_url}"),
                format!("--from-prefix={src_prefix}"),
                "--to-prefix=w6s_".into(),
                format!("--app-url={APP_URL}"),
                "--confirm-offline-source".into(),
                "--verify".into(),
            ],
            &mut out,
            &mut err,
        )
        .await?;
        assert_eq!(
            code,
            0,
            "migrate-db MySQL->SQLite failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(&err)
        );
        let report: Value = serde_json::from_slice(&out)?;
        assert_eq!(report["matched"], true, "SQLite cutover report: {report}");

        // Verify rollback safety: source MySQL BookStack database was NOT mutated (no oxshelf_migrations).
        let src_tables: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA=DATABASE() AND TABLE_NAME='{src_prefix}oxshelf_migrations'"
        )))
        .fetch_all(&f.pool)
        .await?;
        assert!(
            src_tables.is_empty(),
            "migrate-db must leave source BookStack MySQL untouched for instant rollback"
        );

        // Boot live v2 WebApp on the cut-over SQLite target and exercise all migrated + v2 features!
        let sqlite_pool = DbPool::connect(DbKind::Sqlite, &sqlite_url, 4).await?;
        let sqlite_db_path = sqlite_file.display().to_string();
        verify_v2_target_runtime(
            sqlite_pool.clone(),
            TablePrefix::new("w6s_")?,
            TargetFixture {
                conn: "sqlite",
                db_database: &sqlite_db_path,
                restricted_image_rel_path: rel_path,
                png_bytes: &png_bytes,
                page_id,
                book_id,
            },
        )
        .await?;
        drop(sqlite_pool);

        // 2. When TEST_POSTGRES_URL is configured, ALSO verify MySQL -> PostgreSQL cutover!
        if let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL")
            && !pg_url.trim().is_empty()
        {
            let suffix: u32 = rand::random();
            let pg_prefix = format!("w6p{:06x}_", suffix & 0x00ff_ffff);
            let mut pg_out = Vec::new();
            let mut pg_err = Vec::new();
            let pg_code = cli::run_migrate_db(
                &[
                    format!("--from={src_url}"),
                    format!("--to={pg_url}"),
                    format!("--from-prefix={src_prefix}"),
                    format!("--to-prefix={pg_prefix}"),
                    format!("--app-url={APP_URL}"),
                    "--confirm-offline-source".into(),
                    "--verify".into(),
                ],
                &mut pg_out,
                &mut pg_err,
            )
            .await?;
            assert_eq!(
                pg_code,
                0,
                "migrate-db MySQL->Postgres failed: stdout={} stderr={}",
                String::from_utf8_lossy(&pg_out),
                String::from_utf8_lossy(&pg_err)
            );
            let pg_report: Value = serde_json::from_slice(&pg_out)?;
            assert_eq!(pg_report["matched"], true, "Postgres cutover report: {pg_report}");

            let pg_pool = DbPool::connect(DbKind::Postgres, &pg_url, 4).await?;
            let pg_verify = verify_v2_target_runtime(
                pg_pool.clone(),
                TablePrefix::new(&pg_prefix)?,
                TargetFixture {
                    conn: "pgsql",
                    db_database: "unused",
                    restricted_image_rel_path: rel_path,
                    png_bytes: &png_bytes,
                    page_id,
                    book_id,
                },
            )
            .await;
            // Clean up isolated Postgres rehearsal tables regardless of verification outcome.
            let drop_tables: Vec<String> = oxshelf_core::db::query_scalar(AssertSqlSafe(
                "SELECT table_name FROM information_schema.tables WHERE table_schema=current_schema() AND table_name LIKE ?",
            ))
            .bind(format!("{pg_prefix}%"))
            .fetch_all(&pg_pool)
            .await?;
            for table in drop_tables {
                let _ = pg_pool
                    .acquire()
                    .await?
                    .execute(Sql::new(AssertSqlSafe(format!(
                        r#"DROP TABLE IF EXISTS "{table}" CASCADE"#
                    ))))
                    .await;
            }
            drop(pg_pool);
            pg_verify?;
        }

        Ok(())
    })
    .await
}

#[tokio::test]
async fn v2_oxshelf_v011_cutover_preserves_revoked_access_mcp() -> Result {
    let tmp = tempfile::tempdir()?;
    let src_url = format!("sqlite://{}/v011-src.sqlite?mode=rwc", tmp.path().display());
    let dst_url = format!("sqlite://{}/v2-dst.sqlite?mode=rwc", tmp.path().display());
    let src_prefix = TablePrefix::new("v1_")?;
    let dst_prefix = TablePrefix::new("v2_")?;

    let src_pool = DbPool::connect(DbKind::Sqlite, &src_url, 4).await?;
    schema::migrate_db(&src_pool, &src_prefix).await?;
    let src_repo = Repository::new(src_pool.clone(), src_prefix.clone()).with_domain_hook(SearchIndex);
    let admin = src_repo.user_context(1).await?;

    // Create a role that holds `access-api` ONLY (explicitly WITHOUT `access-mcp`!).
    let api_only_role = src_repo
        .create_role(
            &admin,
            &RoleInput {
                name: "API Without MCP",
                description: "Explicitly revoked access-mcp before v2 cutover",
                permissions: &[
                    Permission::AccessApi,
                    Permission::BookViewAll,
                    Permission::PageViewAll,
                ],
                ..Default::default()
            },
        )
        .await?;

    // Emulate an OxShelf v0.1.1 (`LegacyOxShelf`) database by dropping all v2 additive tables
    // and removing v2 entries from `oxshelf_migrations` (leaving only the v0.1.1 MCP batches).
    for table in [
        "oxshelf_watch_digest_events",
        "oxshelf_webhook_deliveries",
        "oxshelf_webhook_secrets",
        "oxshelf_page_embeddings",
        "oxshelf_draft_generations",
        "oxshelf_revision_docs",
        "oxshelf_wikilinks",
        "oxshelf_page_ancestors",
        "oxshelf_page_extensions",
    ] {
        let quoted = src_prefix.quoted_table(DbKind::Sqlite, table);
        src_pool
            .acquire()
            .await?
            .execute(Sql::new(AssertSqlSafe(format!("DROP TABLE {quoted}"))))
            .await?;
    }
    let ledger = src_prefix.quoted_table(DbKind::Sqlite, "oxshelf_migrations");
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "DELETE FROM {ledger} WHERE migration IN (
            '2026_12_10_000001_create_knowledge_graph_tables',
            '2026_12_10_000002_add_page_extension_status_audit',
            '2026_12_10_000003_add_block_editor_docs',
            '2026_12_11_000001_create_page_embeddings_table',
            '2026_12_11_000002_add_signed_webhooks_and_digests'
        )"
    )))
    .execute(&src_pool)
    .await?;
    drop(src_pool);

    let parser = CrossLinkParser::from_config(&OxShelfConfig::from_pairs([
        ("APP_ENV", "local"),
        ("APP_URL", APP_URL),
    ])?);
    let report = cutover(
        Some((src_url.as_str(), &src_prefix)),
        (dst_url.as_str(), &dst_prefix),
        Mode::Copy {
            confirm_offline_source: true,
            verify: true,
        },
        &parser,
    )
    .await?;
    assert_eq!(report["matched"], true, "v0.1.1 -> v2 cutover report: {report}");
    assert_eq!(report["source"], "oxshelf");

    // Verify target has ALL v2 additive migrations AND `api_only_role` still lacks `access-mcp`.
    let dst_pool = DbPool::connect(DbKind::Sqlite, &dst_url, 4).await?;
    let dst_perms = dst_prefix.quoted_table(DbKind::Sqlite, "role_permissions");
    let dst_pivot = dst_prefix.quoted_table(DbKind::Sqlite, "permission_role");
    let has_api: i64 = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {dst_pivot} pr JOIN {dst_perms} p ON p.id=pr.permission_id WHERE pr.role_id=? AND p.name='access-api'"
    )))
    .bind(api_only_role.id)
    .fetch_one(&dst_pool)
    .await?;
    let has_mcp: i64 = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {dst_pivot} pr JOIN {dst_perms} p ON p.id=pr.permission_id WHERE pr.role_id=? AND p.name='access-mcp'"
    )))
    .bind(api_only_role.id)
    .fetch_one(&dst_pool)
    .await?;
    assert_eq!(has_api, 1, "access-api grant must be preserved");
    assert_eq!(
        has_mcp, 0,
        "revoked access-mcp grant must NEVER be re-seeded during v0.1.1 -> v2 cutover"
    );
    drop(dst_pool);
    Ok(())
}

#[tokio::test]
async fn v2_permission_filtered_bookstack_zip_export_fixture() -> Result {
    let tmp = tempfile::tempdir()?;
    let db_url = format!("sqlite://{}/export.sqlite?mode=rwc", tmp.path().display());
    let pool = DbPool::connect(DbKind::Sqlite, &db_url, 4).await?;
    let prefix = TablePrefix::new("w6e_")?;
    schema::migrate_db(&pool, &prefix).await?;

    let config = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("APP_URL", APP_URL),
        ("APP_KEY", APP_KEY),
        ("DB_TABLE_PREFIX", "w6e_"),
        ("MAIL_DRIVER", "array"),
        ("CACHE_DRIVER", "array"),
        ("BCRYPT_ROUNDS", "4"),
    ])?;
    let services = Services::load(&config, tmp.path()).map_err(|e| e.to_string())?;
    let repo = Repository::new(pool.clone(), prefix.clone())
        .with_auth_options(&config)
        .with_domain_hook(SearchIndex);
    let admin = repo.user_context(1).await?;

    // Build a v2 book with visible nested sub-pages, a restricted chapter/page, and a symbolic
    // `{{@restricted_page#secret-heading}}` include inside the visible parent page.
    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Exportable V2 Book",
                ..Default::default()
            },
        )
        .await?;
    let secret_chapter = repo
        .create_chapter(
            &admin,
            book.entity.key.id,
            &ContainerInput {
                name: "Top Secret Chapter",
                ..Default::default()
            },
        )
        .await?;
    let secret_page = repo
        .create_page(
            &admin,
            book.entity.key.id,
            Some(secret_chapter.entity.key.id),
            &PageInput {
                name: Some("Top Secret Page"),
                html: Some("<h2 id=\"secret-heading\">Classified</h2><p>TOP_SECRET_INCLUDE_BODY_999</p>"),
                ..Default::default()
            },
        )
        .await?;
    let visible_parent = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Visible Parent Guide"),
                html: Some(&format!(
                    "<p>Public guide linking [[Visible Nested Child]] and symbolic include {{{{@{}#secret-heading}}}}.</p>",
                    secret_page.entity.key.id
                )),
                ..Default::default()
            },
        )
        .await?;
    let visible_child = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Visible Nested Child"),
                html: Some("<p>Visible nested sub-page content.</p>"),
                ..Default::default()
            },
        )
        .await?;
    repo.move_page_under(&admin, visible_child.entity.key.id, visible_parent.entity.key.id)
        .await?;
    let secret_child = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Restricted Sibling Subpage"),
                html: Some("<p>RESTRICTED_SUBPAGE_SECRET_777</p>"),
                ..Default::default()
            },
        )
        .await?;
    repo.move_page_under(&admin, secret_child.entity.key.id, visible_parent.entity.key.id)
        .await?;

    // Create a restricted exporter role and deny it view access on secret_chapter, secret_page, and secret_child.
    let exporter_role = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Scoped Exporter",
                description: "Can export visible pages only",
                permissions: &[
                    Permission::AccessApi,
                    Permission::ContentExport,
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                ],
                ..Default::default()
            },
        )
        .await?;
    let exporter = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "exporter@rehearsal.test",
                password: Some("fixture-only-pass-12345"),
                role_ids: &[exporter_role.id],
            },
        )
        .await?;
    let deny_rule = [EntityPermissionRule {
        role_id: exporter_role.id,
        view: false,
        create: false,
        update: false,
        delete: false,
    }];
    for restricted in [
        secret_chapter.entity.key,
        secret_page.entity.key,
        secret_child.entity.key,
    ] {
        PermissionsUpdater::new(&repo)
            .update_entity_permissions(&admin, restricted, &deny_rule, None)
            .await?;
    }

    let created_token = ApiTokenRepo::new(&repo)
        .create(&admin, exporter.id, "Exporter Token", None)
        .await?;
    let auth_header = format!("Token {}:{}", created_token.token.token_id, created_token.secret);

    let app = Arc::new(WebApp::new(config, repo, services, tmp.path())?);
    let router = app.manual_queue_router();

    let resp = router
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/kb/api/books/{}/export/zip", book.entity.key.id))
                .header(header::AUTHORIZATION, &auth_header)
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    let disposition = resp
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        disposition.contains("attachment;") && disposition.contains(".zip"),
        "unexpected Content-Disposition: {disposition}"
    );
    let zip_bytes = to_bytes(resp.into_body(), 8 * 1024 * 1024).await?;
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))?;
    let mut data_json_raw = String::new();
    archive.by_name("data.json")?.read_to_string(&mut data_json_raw)?;

    // Visible parent & visible nested sub-page must be exported.
    assert!(data_json_raw.contains("Exportable V2 Book"));
    assert!(data_json_raw.contains("Visible Parent Guide"));
    assert!(data_json_raw.contains("Visible Nested Child"));
    assert!(data_json_raw.contains("Visible nested sub-page content."));

    // Restricted chapter, restricted page, restricted sub-page, and hidden include target must NOT leak!
    for forbidden in [
        "Top Secret Chapter",
        "Top Secret Page",
        "TOP_SECRET_INCLUDE_BODY_999",
        "Restricted Sibling Subpage",
        "RESTRICTED_SUBPAGE_SECRET_777",
    ] {
        assert!(
            !data_json_raw.contains(forbidden),
            "restricted content {forbidden:?} leaked into BookStack ZIP export: {data_json_raw}"
        );
    }

    let _ = visible_child;
    drop(pool);
    Ok(())
}
