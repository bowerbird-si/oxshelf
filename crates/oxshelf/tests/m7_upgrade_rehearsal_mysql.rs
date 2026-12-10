//! Deterministic CI rehearsal of a sequential BookStack v26.09.3 -> OxShelf upgrade (ADR 0011 / T33).
//!
//! Exercises a prefixed BookStack baseline (41 tables + 103 migrations, before `migrate_oxshelf`)
//! with overlapping numeric entity IDs across `bookshelf`/`book`/`chapter`/`page`, restricted
//! private content, `APP_TIMEZONE=Europe/Amsterdam` API-token expiry boundaries,
//! `local_secure_restricted` images and thumbnails on disk, real PHP 8.5 Laravel AES-256-CBC+HMAC
//! `mfa_values` rows upgrading one-way to `oxshelf-mfa:v1:`, `$2y$` bcrypt credentials,
//! `oxshelf:migrate-from-bookstack` `--dry-run` -> `--apply --rebuild-indexes` -> post-revocation
//! idempotence, search, cross-link references, attachments, REST API, and MCP OAuth discovery.

#![forbid(unsafe_code)]

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use common::{Fixture, Result, live_bookstack};
use jiff::{Span, Timestamp};
use laravel_rust_google2fa_core::Google2Fa;
use laravel_rust_image::Image;
use oxshelf::{Services, WebApp, cli, web_router};
use oxshelf_cache::FileSessions;
use oxshelf_core::{
    access::mfa::OXSHELF_MFA_V1_PREFIX,
    api_tokens::{ApiAuthError, ApiTokenRepo},
    config::OxShelfConfig,
    permissions::Permission,
    settings::SettingsRepo,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tower::ServiceExt;
use url::form_urlencoded;

const SOURCE_ROOT: &str = env!("CARGO_MANIFEST_DIR");
const APP_URL: &str = "http://127.0.0.1:8080";
const APP_KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
const TOTP_SECRET: &str = "JBSWY3DPEHPK3PXP";
// Real PHP 8.5 Laravel encrypt('JBSWY3DPEHPK3PXP') under APP_KEY.
const PHP_LEGACY_TOTP: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoidGVWN2xrWGxRWHczXC9hS0dZRnRHazcxOEg2Y0dEWk5LdHpBem1aQjlJZUU9IiwibWFjIjoiOGE3NTc5NGRlNWU0YTRlYTY5YjM5ZDliOWY0M2ZlM2IzMmY1OTk3MmY2ODQ3ZjY4MzViYzk4ZWYzOWNmMmM3NiIsInRhZyI6IiJ9";
// Real PHP 8.5 Laravel encrypt(json_encode(['abcde-12345','fghij-67890','klmno-abcde','pqrst-54321','uvwxy-09876','zzzzz-11111'])) under APP_KEY.
const PHP_LEGACY_BACKUP_CODES: &str = "eyJpdiI6Ik1ERXlNelExTmpjNE9XRmlZMlJsWmc9PSIsInZhbHVlIjoiQVk1NmRsNVJcL0t4bE9KT2p5ZjErTXBZTEJoUDZZT0lrY0xCQ28zQmZsOUMyaHp5WUQ5M2xDb2hwU1g5cEpHWHRBdnVZa21xMFJPM00rQ0lod1d5S3ExT1JHQkVycmVUSlVYQXdwdUVOUnp2aVBSb3hRZUJWVVZGMnQrbnVYYnY3IiwibWFjIjoiNDIzMGRjMTFhNmRiZTU0OWIwOGI4MWYwZTZiMmI0YjdlYWQ0MmVjMTMzNTNiNGI3NDViZmQ5OTM0NGVlMTIyMiIsInRhZyI6IiJ9";

fn copy_dir(src: &Path, dst: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn prefix_of(f: &Fixture) -> String {
    f.table("users")
        .trim_matches('`')
        .trim_end_matches("users")
        .to_owned()
}

fn rehearsal_config(prefix: &str, tz: &str) -> Result<OxShelfConfig> {
    Ok(OxShelfConfig::from_pairs([
        ("DB_TABLE_PREFIX", prefix),
        ("APP_ENV", "local"),
        ("APP_URL", APP_URL),
        ("APP_KEY", APP_KEY),
        ("APP_TIMEZONE", tz),
        ("STORAGE_TYPE", "local_secure_restricted"),
        ("MCP_ENABLED", "true"),
        ("BCRYPT_ROUNDS", "4"),
        ("MAIL_DRIVER", "array"),
        ("CACHE_DRIVER", "array"),
    ])?)
}

async fn run_cli(
    f: &Fixture,
    config: &OxShelfConfig,
    root: &Path,
    args: &[&str],
) -> Result<(u8, String, String)> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let owned: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let pool = oxshelf_core::db::DbPool::from(f.pool.clone());
    let code = cli::run(
        &owned,
        config,
        root,
        Some(&pool),
        &mut io::empty(),
        &mut out,
        &mut err,
    )
    .await
    .map_err(|error| io::Error::other(error.to_string()))?;
    Ok((code, String::from_utf8(out)?, String::from_utf8(err)?))
}

struct HttpClient<'a> {
    router: &'a Router,
    cookie: Option<String>,
    peer: SocketAddr,
}

struct HttpReply {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Bytes,
}

impl HttpReply {
    fn text(&self) -> Result<&str> {
        Ok(std::str::from_utf8(&self.bytes)?)
    }

    fn location(&self) -> Result<&str> {
        Ok(self
            .headers
            .get(header::LOCATION)
            .ok_or_else(|| io::Error::other("missing Location header"))?
            .to_str()?)
    }

    fn csrf(&self) -> Result<String> {
        let html = self.text()?;
        let marker = r#"name="_token" value=""#;
        let (_, tail) = html
            .split_once(marker)
            .ok_or_else(|| io::Error::other("missing CSRF token"))?;
        let (token, _) = tail
            .split_once('"')
            .ok_or_else(|| io::Error::other("unterminated CSRF token"))?;
        Ok(token.to_owned())
    }
}

impl<'a> HttpClient<'a> {
    fn new(router: &'a Router, last_octet: u8) -> Self {
        Self {
            router,
            cookie: None,
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, last_octet)), 41000),
        }
    }

    async fn send(
        &mut self,
        method: Method,
        uri: &str,
        form: Option<&[(&str, &str)]>,
        auth_header: Option<&str>,
    ) -> Result<HttpReply> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(cookie) = &self.cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        if let Some(auth) = auth_header {
            builder = builder.header(header::AUTHORIZATION, auth);
        }
        let body = if let Some(pairs) = form {
            builder = builder.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            let mut ser = form_urlencoded::Serializer::new(String::new());
            for (k, v) in pairs {
                ser.append_pair(k, v);
            }
            Body::from(ser.finish())
        } else {
            Body::empty()
        };
        let mut request = builder.body(body)?;
        request.extensions_mut().insert(ConnectInfo(self.peer));
        let response = self.router.clone().oneshot(request).await?;
        let (parts, resp_body) = response.into_parts();
        for value in parts.headers.get_all(header::SET_COOKIE) {
            if let Ok(raw) = value.to_str()
                && let Some(pair) = raw.split(';').next()
                && pair.starts_with("oxshelf_session=")
            {
                self.cookie = Some(pair.to_owned());
            }
        }
        let bytes = to_bytes(resp_body, 4 * 1024 * 1024).await?;
        Ok(HttpReply {
            status: parts.status,
            headers: parts.headers,
            bytes,
        })
    }

    async fn get(&mut self, uri: &str) -> Result<HttpReply> {
        self.send(Method::GET, uri, None, None).await
    }

    async fn post_form(&mut self, uri: &str, form: &[(&str, &str)]) -> Result<HttpReply> {
        self.send(Method::POST, uri, Some(form), None).await
    }
}

fn php_bcrypt(password: &str) -> Result<String> {
    // Emit authentic PHP `$2y$` bcrypt prefix matching BookStack `password_hash()`.
    let hash = bcrypt::hash_with_result(password, 4)?.format_for_version(bcrypt::Version::TwoY);
    assert!(hash.starts_with("$2y$"));
    Ok(hash)
}

#[tokio::test]
async fn sequential_bookstack_to_oxshelf_upgrade_rehearsal() -> Result {
    live_bookstack(|f| async move {
        let prefix = prefix_of(&f);
        let root = tempfile::tempdir()?;
        for dir in ["resources/views", "resources/icons", "lang"] {
            copy_dir(&Path::new(SOURCE_ROOT).join(dir), &root.path().join(dir))?;
        }
        std::fs::copy(Path::new(SOURCE_ROOT).join("LICENSE"), root.path().join("LICENSE"))?;
        std::fs::copy(Path::new(SOURCE_ROOT).join("NOTICE"), root.path().join("NOTICE"))?;

        // Phase 1: Seed realistic pre-upgrade BookStack v26.09.3 database + storage/ tree.
        // Note: `live_bookstack()` has installed ONLY the 41 BookStack baseline tables + 103 migrations.
        let settings = SettingsRepo::new(&f.repo);
        settings.set("app-public", &json!(true)).await?;
        settings.set("app-name", &json!("CI Rehearsal Wiki")).await?;

        let users_tbl = f.table("users");
        let roles_tbl = f.table("roles");
        let role_user_tbl = f.table("role_user");
        let perms_tbl = f.table("role_permissions");
        let pivot_tbl = f.table("permission_role");

        // Update Admin (id=1) with $2y$ password.
        let admin_hash = php_bcrypt("rehearsal-admin-pass")?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users_tbl} SET name='Rehearsal Admin', email='admin@rehearsal.test',
             slug='rehearsal-admin', password=?, email_confirmed=1 WHERE id=1"
        )))
        .bind(&admin_hash)
        .execute(&f.pool)
        .await?;

        let admin_role_id: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {roles_tbl} WHERE system_name='admin'"
        )))
        .fetch_one(&f.pool)
        .await?;
        let public_role_id: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {roles_tbl} WHERE system_name='public'"
        )))
        .fetch_one(&f.pool)
        .await?;
        let viewer_role_id: u32 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {roles_tbl} WHERE display_name='Viewer'"
        )))
        .fetch_one(&f.pool)
        .await?;

        // Ensure Admin holds `access-api` and Public holds public view permissions.
        sqlx::query(AssertSqlSafe(format!(
            "INSERT IGNORE INTO {pivot_tbl} (role_id, permission_id)
             SELECT ?, id FROM {perms_tbl} WHERE name='access-api'"
        )))
        .bind(admin_role_id)
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT IGNORE INTO {pivot_tbl} (role_id, permission_id)
             SELECT ?, id FROM {perms_tbl}
             WHERE name IN ('bookshelf-view-all','book-view-all','chapter-view-all','page-view-all')"
        )))
        .bind(public_role_id)
        .execute(&f.pool)
        .await?;

        // Create custom Rehearsal Editor role with `access-api` + view/edit perms.
        let editor_role_id = u32::try_from(
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {roles_tbl} (display_name, description, system_name, external_auth_id, mfa_enforced)
                 VALUES ('Rehearsal Editor', 'Custom API editor role', '', '', 0)"
            )))
            .execute(&f.pool)
            .await?
            .last_insert_id(),
        )?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT IGNORE INTO {pivot_tbl} (role_id, permission_id)
             SELECT ?, id FROM {perms_tbl}
             WHERE name IN ('access-api','bookshelf-view-all','book-view-all','chapter-view-all','page-view-all','page-create-all','page-update-all','comment-create-all')"
        )))
        .bind(editor_role_id)
        .execute(&f.pool)
        .await?;

        // Create Member (Editor role, backup codes MFA) and Restricted Viewer (Viewer role, no API).
        let member_hash = php_bcrypt("rehearsal-member-pass")?;
        let member_id = u32::try_from(
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {users_tbl} (name, email, slug, password, email_confirmed, external_auth_id)
                 VALUES ('Rehearsal Member', 'member@rehearsal.test', 'rehearsal-member', ?, 1, '')"
            )))
            .bind(&member_hash)
            .execute(&f.pool)
            .await?
            .last_insert_id(),
        )?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {role_user_tbl} (user_id, role_id) VALUES (?, ?)"
        )))
        .bind(member_id)
        .bind(editor_role_id)
        .execute(&f.pool)
        .await?;

        let viewer_hash = php_bcrypt("rehearsal-viewer-pass")?;
        let viewer_id = u32::try_from(
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {users_tbl} (name, email, slug, password, email_confirmed, external_auth_id)
                 VALUES ('Restricted Viewer', 'viewer@rehearsal.test', 'restricted-viewer', ?, 1, '')"
            )))
            .bind(&viewer_hash)
            .execute(&f.pool)
            .await?
            .last_insert_id(),
        )?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {role_user_tbl} (user_id, role_id) VALUES (?, ?)"
        )))
        .bind(viewer_id)
        .bind(viewer_role_id)
        .execute(&f.pool)
        .await?;

        // Seed real PHP Laravel-encrypted MFA values (TOTP for Admin, backup codes for Member).
        let mfa_tbl = f.table("mfa_values");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {mfa_tbl} (user_id, method, value) VALUES (1, 'totp', ?), (?, 'backup_codes', ?)"
        )))
        .bind(PHP_LEGACY_TOTP)
        .bind(member_id)
        .bind(PHP_LEGACY_BACKUP_CODES)
        .execute(&f.pool)
        .await?;

        // Seed legacy API tokens testing Europe/Amsterdam expiry boundaries.
        let amsterdam = jiff::tz::TimeZone::get("Europe/Amsterdam")?;
        let today_amsterdam = Timestamp::now().to_zoned_datetime(amsterdam).date();
        let tomorrow_amsterdam = today_amsterdam.checked_add(Span::new().days(1))?;
        let tokens_tbl = f.table("api_tokens");
        let active_token_id = "cirehearsaltokenactive0000000001";
        let active_token_secret = "cirehearsalsecretactive000000001";
        let expired_token_id = "cirehearsaltokenexpired000000002";
        let expired_token_secret = "cirehearsalsecretexpired00000002";
        let boundary_token_id = "cirehearsaltokenbound00000000003";
        let boundary_token_secret = "cirehearsalsecretbound0000000003";

        for (name, tid, secret, exp) in [
            ("Active Amsterdam Token", active_token_id, active_token_secret, tomorrow_amsterdam.to_string()),
            ("Today Expired Amsterdam Token", expired_token_id, expired_token_secret, today_amsterdam.to_string()),
            ("Midnight Boundary Token", boundary_token_id, boundary_token_secret, "2026-12-09".to_owned()),
        ] {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {tokens_tbl} (name, token_id, secret, user_id, expires_at) VALUES (?, ?, ?, ?, ?)"
            )))
            .bind(name)
            .bind(tid)
            .bind(php_bcrypt(secret)?)
            .bind(member_id)
            .bind(exp)
            .execute(&f.pool)
            .await?;
        }

        // Seed local_secure_restricted PNG images + thumbnails + attachment on disk.
        let png_public = Image::create(24, 24)?.to_png()?.into_bytes();
        let png_private = Image::create(16, 16)?.to_png()?.into_bytes();
        let gallery_dir = root.path().join("storage/uploads/images/gallery/2026-12");
        let thumb_dir = gallery_dir.join("thumbs-150-150");
        let cover_dir = root.path().join("storage/uploads/images/cover_book/2026-12");
        let attach_dir = root.path().join("storage/uploads/files/2026-12");
        for dir in [&gallery_dir, &thumb_dir, &cover_dir, &attach_dir] {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(gallery_dir.join("public-diagram.png"), &png_public)?;
        std::fs::write(thumb_dir.join("public-diagram.png"), &png_public)?;
        std::fs::write(gallery_dir.join("private-diagram.png"), &png_private)?;
        std::fs::write(thumb_dir.join("private-diagram.png"), &png_private)?;
        std::fs::write(cover_dir.join("private-cover.png"), &png_private)?;
        std::fs::write(attach_dir.join("ci-spec.txt"), b"CI rehearsal attachment payload\n")?;

        let public_img_path = "/uploads/images/gallery/2026-12/public-diagram.png";
        let public_thumb_path = "/uploads/images/gallery/2026-12/thumbs-150-150/public-diagram.png";
        let private_img_path = "/uploads/images/gallery/2026-12/private-diagram.png";
        let private_thumb_path = "/uploads/images/gallery/2026-12/thumbs-150-150/private-diagram.png";
        let private_cover_path = "/uploads/images/cover_book/2026-12/private-cover.png";

        let images_tbl = f.table("images");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {images_tbl} (name, url, path, type, uploaded_to, created_by, updated_by)
             VALUES ('public-diagram.png', ?, ?, 'gallery', 1, 1, 1),
                    ('private-diagram.png', ?, ?, 'gallery', 2, 1, 1)"
        )))
        .bind(format!("{APP_URL}{public_img_path}"))
        .bind(public_img_path)
        .bind(format!("{APP_URL}{private_img_path}"))
        .bind(private_img_path)
        .execute(&f.pool)
        .await?;
        let private_cover_id = u32::try_from(
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {images_tbl} (name, url, path, type, uploaded_to, created_by, updated_by)
                 VALUES ('private-cover.png', ?, ?, 'cover_book', 2, 1, 1)"
            )))
            .bind(format!("{APP_URL}{private_cover_path}"))
            .bind(private_cover_path)
            .execute(&f.pool)
            .await?
            .last_insert_id(),
        )?;

        // Seed overlapping numeric entity IDs: bookshelf 1, book 1, chapter 1, page 1 + private book/page 2.
        let entities_tbl = f.table("entities");
        let containers_tbl = f.table("entity_container_data");
        let pages_tbl = f.table("entity_page_data");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {entities_tbl} (id, type, name, slug, book_id, chapter_id, priority, created_by, updated_by, owned_by)
             VALUES (1, 'bookshelf', 'CI Rehearsal Shelf 1', 'shared-shelf', NULL, NULL, 0, 1, 1, 1),
                    (1, 'book', 'CI Rehearsal Book 1', 'shared-book', NULL, NULL, 0, 1, 1, 1),
                    (1, 'chapter', 'CI Rehearsal Chapter 1', 'shared-chapter', 1, NULL, 1, 1, 1, 1),
                    (1, 'page', 'CI Rehearsal Page 1', 'shared-page', 1, 1, 1, 1, 1, 1),
                    (2, 'book', 'CI Private Vault 2', 'private-vault', NULL, NULL, 0, 1, 1, 1),
                    (2, 'page', 'CI Secret Blueprint 2', 'secret-blueprint', 2, 0, 1, 1, 1, 1)"
        )))
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {containers_tbl} (entity_id, entity_type, description, description_html, image_id)
             VALUES (1, 'bookshelf', 'Shelf one', '<p>Shelf one</p>', NULL),
                    (1, 'book', 'Book one', '<p>Book one</p>', NULL),
                    (1, 'chapter', 'Chapter one', '<p>Chapter one</p>', NULL),
                    (2, 'book', 'Private vault', '<p>Private vault</p>', ?)"
        )))
        .bind(private_cover_id)
        .execute(&f.pool)
        .await?;

        let public_html = format!(
            r#"<h1 id="bkmrk-ci">CI Rehearsal Page One</h1><p>Beacon: CiRehearsalBeaconAlpha</p><p><a href="{APP_URL}/books/shared-book/chapter/shared-chapter">Chapter link</a></p><p><img src="{APP_URL}{public_img_path}"></p>"#
        );
        let private_html = format!(
            r#"<h1 id="bkmrk-secret">CI Secret Blueprint Two</h1><p>Secret: CiVaultSecretOmega</p><p><img src="{APP_URL}{private_img_path}"></p>"#
        );
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {pages_tbl} (page_id, draft, template, revision_count, editor, html, text, markdown)
             VALUES (1, 0, 0, 1, 'wysiwyg', ?, 'CI Rehearsal Page One CiRehearsalBeaconAlpha', ''),
                    (2, 0, 0, 1, 'wysiwyg', ?, 'CI Secret Blueprint Two CiVaultSecretOmega', '')"
        )))
        .bind(&public_html)
        .bind(&private_html)
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {} (bookshelf_id, book_id, `order`) VALUES (1, 1, 0)",
            f.table("bookshelves_books")
        )))
        .execute(&f.pool)
        .await?;

        // Restrict private book 2 to Admin only (fallback deny).
        let ep_tbl = f.table("entity_permissions");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {ep_tbl} (entity_id, entity_type, role_id, `view`, `create`, `update`, `delete`)
             VALUES (2, 'book', 0, 0, 0, 0, 0),
                    (2, 'book', ?, 1, 1, 1, 1)"
        )))
        .bind(admin_role_id)
        .execute(&f.pool)
        .await?;

        // Comment, tags, revision, attachment on public page 1.
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {} (commentable_id, commentable_type, html, local_id, created_by, updated_by, content_ref, archived)
             VALUES (1, 'page', '<p>CI rehearsal comment</p>', 1, ?, ?, '', 0)",
            f.table("comments")
        )))
        .bind(member_id)
        .bind(member_id)
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {} (entity_id, entity_type, name, value, `order`)
             VALUES (1, 'book', 'stage', 'ci-rehearsal', 0), (1, 'page', 'owner', 'ops', 0)",
            f.table("tags")
        )))
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {} (page_id, name, html, text, slug, book_slug, created_by, type, markdown, summary, revision_number)
             VALUES (1, 'CI Rehearsal Page 1', ?, 'CI Rehearsal Page One', 'shared-page', 'shared-book', 1, 'version', '', 'Initial revision', 1)",
            f.table("page_revisions")
        )))
        .bind(&public_html)
        .execute(&f.pool)
        .await?;
        let attachment_id = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {} (name, path, extension, uploaded_to, external, `order`, created_by, updated_by)
             VALUES ('CI Spec', 'uploads/files/2026-12/ci-spec.txt', 'txt', 1, 0, 1, 1, 1)",
            f.table("attachments")
        )))
        .execute(&f.pool)
        .await?
        .last_insert_id();

        let cfg = rehearsal_config(&prefix, "Europe/Amsterdam")?;

        // Phase 2: Read-only dry-run audit BEFORE any OxShelf migration writes.
        let (code, dry_out, dry_err) = run_cli(
            &f,
            &cfg,
            root.path(),
            &["oxshelf:migrate-from-bookstack", "--dry-run", "--json"],
        )
        .await?;
        assert_eq!(code, 0, "dry-run failed: {dry_err}");
        let dry: Value = serde_json::from_str(&dry_out)?;
        assert_eq!(dry["mode"], "dry-run");
        assert_eq!(dry["table_prefix"], prefix);
        assert_eq!(dry["baseline"]["compatible"], true);
        assert_eq!(dry["baseline"]["table_count"], 41);
        assert_eq!(dry["baseline"]["migration_count"], 103);
        assert_eq!(dry["baseline"]["external_auth_id_utf8mb4_bin"], true);
        assert_eq!(dry["mfa_values"]["legacy_rows"], 2);
        assert_eq!(dry["mfa_values"]["v1_rows"], 0);
        assert_eq!(dry["mfa_values"]["unreadable_rows"], 0);
        assert_eq!(dry["mfa_values"]["all_legacy_decryptable"], true);
        assert_eq!(dry["oxshelf_migrations"]["ledger_present"], false);
        assert_eq!(dry["storage"]["images"], "local_secure_restricted");
        assert_eq!(dry["storage"]["restricted_directory_ready"], true);
        assert_eq!(dry["storage"]["restricted_image_rows"], 3);
        let seed_role_ids: Vec<u64> = dry["oxshelf_migrations"]["access_mcp_seed_roles"]
            .as_array()
            .ok_or_else(|| io::Error::other("missing access_mcp_seed_roles"))?
            .iter()
            .filter_map(|entry| entry["id"].as_u64())
            .collect();
        assert!(seed_role_ids.contains(&u64::from(admin_role_id)));
        assert!(seed_role_ids.contains(&u64::from(editor_role_id)));
        // Confirm zero writes happened during dry-run.
        let ledger_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.tables
             WHERE table_schema=DATABASE() AND table_name=?)",
        )
        .bind(format!("{prefix}oxshelf_migrations"))
        .fetch_one(&f.pool)
        .await?;
        assert!(!ledger_exists, "dry-run must not create oxshelf_migrations");

        // Phase 3: One-way apply + rebuild indexes.
        let (code, apply_out, apply_err) = run_cli(
            &f,
            &cfg,
            root.path(),
            &["oxshelf:migrate-from-bookstack", "--apply", "--rebuild-indexes", "--json"],
        )
        .await?;
        assert_eq!(code, 0, "apply failed: {apply_err}");
        let applied: Value = serde_json::from_str(&apply_out)?;
        assert_eq!(applied["mode"], "apply");
        assert_eq!(applied["oxshelf_migrations"]["ledger_present"], true);
        assert_eq!(applied["oxshelf_migrations"]["pending"], json!([]));
        assert!(f.repo.user_context(1).await?.has(Permission::AccessMcp));
        assert!(f.repo.user_context(member_id).await?.has(Permission::AccessMcp));
        assert!(!f.repo.user_context(viewer_id).await?.has(Permission::AccessMcp));

        // Phase 4: Deterministic Europe/Amsterdam vs UTC midnight boundary check for API tokens.
        // At 2026-12-08T23:30:00Z, UTC date is 2026-12-08 (token expires 2026-12-09 -> VALID),
        // while Europe/Amsterdam (CET, UTC+1) date is ALREADY 2026-12-09 (<= expires_at -> EXPIRED).
        let boundary_instant: Timestamp = "2026-12-08T23:30:00Z".parse()?;
        let boundary_hdr = format!("Token {boundary_token_id}:{boundary_token_secret}");
        let amsterdam_repo = f.repo.clone().with_auth_options(&cfg);
        let utc_cfg = rehearsal_config(&prefix, "UTC")?;
        let utc_repo = f.repo.clone().with_auth_options(&utc_cfg);
        assert!(matches!(
            ApiTokenRepo::new(&amsterdam_repo)
                .authenticate_header_at(Some(&boundary_hdr), boundary_instant)
                .await,
            Err(ApiAuthError::Expired)
        ));
        let utc_actor = ApiTokenRepo::new(&utc_repo)
            .authenticate_header_at(Some(&boundary_hdr), boundary_instant)
            .await?;
        assert_eq!(utc_actor.id(), member_id);

        // Phase 5: Boot WebApp router against upgraded DB + storage/ tree and verify live HTTP flows.
        let mut services = Services::load(&cfg, root.path()).map_err(|e| io::Error::other(e.to_string()))?;
        services.sessions = Box::new(FileSessions::new(
            root.path().join("storage/framework/sessions"),
            Duration::from_secs(3600),
        ));
        let router = web_router(WebApp::new(
            rehearsal_config(&prefix, "Europe/Amsterdam")?,
            f.repo.clone(),
            services,
            root.path(),
        )?);

        // 5a. GET /status
        let mut guest = HttpClient::new(&router, 10);
        let status = guest.get("/status").await?;
        assert_eq!(status.status, StatusCode::OK);
        assert!(status.headers.get(header::SET_COOKIE).is_none());
        assert_eq!(
            serde_json::from_slice::<Value>(&status.bytes)?,
            json!({"database": true, "cache": true, "session": true})
        );

        // 5b. Admin logs in with legacy $2y$ password + verifies real-time TOTP -> rewrites to v1
        let mut admin = HttpClient::new(&router, 11);
        let login_page = admin.get("/login").await?;
        assert_eq!(login_page.status, StatusCode::OK);
        let csrf = login_page.csrf()?;
        let login_res = admin
            .post_form(
                "/login",
                &[
                    ("_token", &csrf),
                    ("email", "admin@rehearsal.test"),
                    ("password", "rehearsal-admin-pass"),
                ],
            )
            .await?;
        assert_eq!(login_res.status, StatusCode::FOUND);
        assert_eq!(login_res.location()?, "/mfa/verify");

        let verify_page = admin.get("/mfa/verify").await?;
        assert_eq!(verify_page.status, StatusCode::OK);
        let csrf = verify_page.csrf()?;
        let totp_code = Google2Fa::new()
            .with_enforce_google_authenticator_compatibility(false)
            .get_current_otp(TOTP_SECRET)?;
        let verify_res = admin
            .post_form("/mfa/totp/verify", &[("_token", &csrf), ("code", &totp_code)])
            .await?;
        assert_eq!(verify_res.status, StatusCode::FOUND);
        assert_eq!(verify_res.location()?, "/");

        let stored_admin_mfa: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {mfa_tbl} WHERE user_id=1 AND method='totp'"
        )))
        .fetch_one(&f.pool)
        .await?;
        assert!(
            stored_admin_mfa.starts_with(OXSHELF_MFA_V1_PREFIX),
            "admin TOTP should have upgraded one-way to v1"
        );

        // 5c. Member logs in with legacy $2y$ password + spends legacy backup code -> rewrites to v1
        let mut member = HttpClient::new(&router, 12);
        let csrf = member.get("/login").await?.csrf()?;
        let login_res = member
            .post_form(
                "/login",
                &[
                    ("_token", &csrf),
                    ("email", "member@rehearsal.test"),
                    ("password", "rehearsal-member-pass"),
                ],
            )
            .await?;
        assert_eq!(login_res.status, StatusCode::FOUND);
        assert_eq!(login_res.location()?, "/mfa/verify");

        let csrf = member.get("/mfa/verify?method=backup_codes").await?.csrf()?;
        let verify_res = member
            .post_form(
                "/mfa/backup_codes/verify",
                &[("_token", &csrf), ("code", "abcde-12345")],
            )
            .await?;
        assert_eq!(verify_res.status, StatusCode::FOUND);
        assert_eq!(verify_res.location()?, "/");

        let stored_member_mfa: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {mfa_tbl} WHERE user_id=? AND method='backup_codes'"
        )))
        .bind(member_id)
        .fetch_one(&f.pool)
        .await?;
        assert!(
            stored_member_mfa.starts_with(OXSHELF_MFA_V1_PREFIX),
            "member backup codes should have upgraded one-way to v1"
        );

        // Confirm spent backup code cannot be replayed.
        let mut replay = HttpClient::new(&router, 13);
        let csrf = replay.get("/login").await?.csrf()?;
        let _ = replay
            .post_form(
                "/login",
                &[
                    ("_token", &csrf),
                    ("email", "member@rehearsal.test"),
                    ("password", "rehearsal-member-pass"),
                ],
            )
            .await?;
        let csrf = replay.get("/mfa/verify?method=backup_codes").await?.csrf()?;
        let replay_res = replay
            .post_form(
                "/mfa/backup_codes/verify",
                &[("_token", &csrf), ("code", "abcde-12345")],
            )
            .await?;
        assert_eq!(replay_res.status, StatusCode::FOUND);
        assert!(replay_res.location()?.starts_with("/mfa/verify"));

        // 5d. Restricted Viewer signs in with legacy $2y$ password (no MFA).
        let mut viewer = HttpClient::new(&router, 14);
        let csrf = viewer.get("/login").await?.csrf()?;
        let viewer_login = viewer
            .post_form(
                "/login",
                &[
                    ("_token", &csrf),
                    ("email", "viewer@rehearsal.test"),
                    ("password", "rehearsal-viewer-pass"),
                ],
            )
            .await?;
        assert_eq!(viewer_login.status, StatusCode::FOUND);
        assert_eq!(viewer_login.location()?, "/");

        // 5e. local_secure_restricted image & thumbnail authorization matrix
        for restricted_path in [private_img_path, private_thumb_path, private_cover_path] {
            let ok = admin.get(restricted_path).await?;
            assert_eq!(ok.status, StatusCode::OK, "admin {restricted_path}");
            assert_eq!(ok.headers[header::CONTENT_TYPE], "image/png");
            assert_eq!(
                viewer.get(restricted_path).await?.status,
                StatusCode::NOT_FOUND,
                "viewer {restricted_path}"
            );
            assert_eq!(
                guest.get(restricted_path).await?.status,
                StatusCode::NOT_FOUND,
                "guest {restricted_path}"
            );
        }
        for public_path in [public_img_path, public_thumb_path] {
            assert_eq!(admin.get(public_path).await?.status, StatusCode::OK);
            assert_eq!(viewer.get(public_path).await?.status, StatusCode::OK);
            assert_eq!(guest.get(public_path).await?.status, StatusCode::OK);
        }

        // 5f. Overlapping numeric IDs (shelf 1, book 1, chapter 1, page 1) + private book/page 2
        for (path, needle) in [
            ("/shelves/shared-shelf", "CI Rehearsal Shelf 1"),
            ("/books/shared-book", "CI Rehearsal Book 1"),
            ("/books/shared-book/chapter/shared-chapter", "CI Rehearsal Chapter 1"),
            ("/books/shared-book/page/shared-page", "CI Rehearsal Page One"),
            ("/books/shared-book/page/shared-page", "CI rehearsal comment"),
            ("/books/shared-book/chapter/shared-chapter/references", "CI Rehearsal Page 1"),
        ] {
            let rep = viewer.get(path).await?;
            assert_eq!(rep.status, StatusCode::OK, "{path}");
            assert!(rep.text()?.contains(needle), "{path} missing {needle}");
        }
        let att = viewer.get(&format!("/attachments/{attachment_id}")).await?;
        assert_eq!(att.status, StatusCode::OK);
        assert!(att.text()?.contains("CI rehearsal attachment payload"));

        for private_entity in ["/books/private-vault", "/books/private-vault/page/secret-blueprint"] {
            assert_eq!(admin.get(private_entity).await?.status, StatusCode::OK);
            assert_eq!(viewer.get(private_entity).await?.status, StatusCode::NOT_FOUND);
            assert_eq!(guest.get(private_entity).await?.status, StatusCode::NOT_FOUND);
        }

        // 5g. Search respects visibility
        assert!(
            viewer
                .get("/search?term=CiRehearsalBeaconAlpha")
                .await?
                .text()?
                .contains("CI Rehearsal Page 1")
        );
        assert!(
            !viewer
                .get("/search?term=CiVaultSecretOmega")
                .await?
                .text()?
                .contains("CI Secret Blueprint 2")
        );
        assert!(
            admin
                .get("/search?term=CiVaultSecretOmega")
                .await?
                .text()?
                .contains("CI Secret Blueprint 2")
        );

        // 5h. REST API with legacy API tokens respecting Europe/Amsterdam expiry
        let mut api = HttpClient::new(&router, 15);
        let api_ok = api
            .send(
                Method::GET,
                "/api/books",
                None,
                Some(&format!("Token {active_token_id}:{active_token_secret}")),
            )
            .await?;
        assert_eq!(api_ok.status, StatusCode::OK);
        let books_json: Value = serde_json::from_slice(&api_ok.bytes)?;
        let slugs: Vec<&str> = books_json["data"]
            .as_array()
            .ok_or_else(|| io::Error::other("missing data array"))?
            .iter()
            .filter_map(|b| b["slug"].as_str())
            .collect();
        assert!(slugs.contains(&"shared-book"));
        assert!(!slugs.contains(&"private-vault"));

        let api_exp = api
            .send(
                Method::GET,
                "/api/books",
                None,
                Some(&format!("Token {expired_token_id}:{expired_token_secret}")),
            )
            .await?;
        assert_eq!(api_exp.status, StatusCode::FORBIDDEN);

        // 5i. MCP OAuth discovery
        let prm = guest.get("/.well-known/oauth-protected-resource/mcp").await?;
        assert_eq!(prm.status, StatusCode::OK);
        let prm_json: Value = serde_json::from_slice(&prm.bytes)?;
        assert_eq!(prm_json["resource"], format!("{APP_URL}/mcp"));
        assert_eq!(
            guest.get("/.well-known/oauth-authorization-server").await?.status,
            StatusCode::OK
        );

        // Phase 6: Revoke access-mcp from Editor role, re-run --apply AND post-upgrade --dry-run.
        sqlx::query(AssertSqlSafe(format!(
            "DELETE pr FROM {pivot_tbl} pr
             JOIN {perms_tbl} rp ON rp.id = pr.permission_id
             WHERE pr.role_id = ? AND rp.name = 'access-mcp'"
        )))
        .bind(editor_role_id)
        .execute(&f.pool)
        .await?;

        let (code, reapply_out, reapply_err) = run_cli(
            &f,
            &cfg,
            root.path(),
            &["oxshelf:migrate-from-bookstack", "--apply", "--json"],
        )
        .await?;
        assert_eq!(code, 0, "reapply failed: {reapply_err}");
        let reapply: Value = serde_json::from_str(&reapply_out)?;
        assert_eq!(reapply["mfa_values"]["v1_rows"], 2);
        assert_eq!(reapply["mfa_values"]["legacy_rows"], 0);
        assert_eq!(reapply["mfa_values"]["unreadable_rows"], 0);
        assert_eq!(reapply["oxshelf_migrations"]["pending"], json!([]));

        let (code, post_dry_out, post_dry_err) = run_cli(
            &f,
            &cfg,
            root.path(),
            &["oxshelf:migrate-from-bookstack", "--dry-run", "--json"],
        )
        .await?;
        assert_eq!(code, 0, "post-upgrade dry-run failed: {post_dry_err}");
        let post_dry: Value = serde_json::from_str(&post_dry_out)?;
        assert_eq!(post_dry["mfa_values"]["v1_rows"], 2);
        assert_eq!(post_dry["mfa_values"]["legacy_rows"], 0);
        assert_eq!(post_dry["oxshelf_migrations"]["ledger_present"], true);
        assert_eq!(post_dry["oxshelf_migrations"]["pending"], json!([]));

        assert!(!f.repo.user_context(member_id).await?.has(Permission::AccessMcp));
        assert!(f.repo.user_context(1).await?.has(Permission::AccessMcp));
        let mig_count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {}",
            f.table("migrations")
        )))
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(mig_count, 103);
        Ok(())
    })
    .await
}
