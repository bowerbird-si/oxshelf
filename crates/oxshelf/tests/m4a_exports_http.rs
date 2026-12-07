//! Exercises BookStack export routes with a real MariaDB-backed mounted router.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use common::{Fixture, Result, live};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_core::{
    api_tokens::ApiTokenRepo,
    attachments::{AttachmentService, AttachmentUpload},
    auth::UserContext,
    config::OxShelfConfig,
    media::{ImageService, MediaStorage, PageImageKind},
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    roles::RoleInput,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::{
    io::{Cursor, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const APP: &str = "https://example.test/wiki";
const CSRF: &str = "0123456789012345678901234567890123456789";
const FORMATS: [(&str, &str, &str); 5] = [
    ("html", "html", "text/html"),
    ("pdf", "pdf", "application/pdf"),
    ("markdown", "md", "text/markdown"),
    ("plaintext", "txt", "text/plain"),
    ("zip", "zip", "application/zip"),
];

struct Auth {
    token: String,
    cookie: String,
}

struct App {
    root: tempfile::TempDir,
    config: OxShelfConfig,
    router: Router,
    admin: Auth,
    capture: Option<PathBuf>,
}

impl App {
    async fn new(fixture: &Fixture, external: Option<bool>) -> Result<Self> {
        let root = tempfile::tempdir()?;
        for dir in ["resources/views", "resources/icons", "lang"] {
            copy(&Path::new(ROOT).join(dir), &root.path().join(dir))?;
        }
        let public = root.path().join("public");
        std::fs::create_dir_all(public.join("dist"))?;
        std::fs::copy(
            Path::new(ROOT).join("public/dist/export-styles.css"),
            public.join("dist/export-styles.css"),
        )?;
        let mut settings = vec![
            ("APP_URL", APP.to_owned()),
            ("MAIL_DRIVER", "array".into()),
            ("CACHE_DRIVER", "array".into()),
            ("BCRYPT_ROUNDS", "4".into()),
            ("STORAGE_TYPE", "local_secure_restricted".into()),
        ];
        let capture = external
            .map(|timeout| -> Result<_> {
                let capture = root.path().join("capture.html");
                let program = root.path().join("pdf-converter");
                let action = if timeout {
                    "printf '%s\n' \"$1\" > \"$3\"\nexec sleep 10\n"
                } else {
                    "cp \"$1\" \"$3\"\nprintf '%%PDF-1.7\\n' > \"$2\"\n"
                };
                std::fs::write(&program, format!("#!/bin/sh\nset -eu\n{action}"))?;
                std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;
                settings.push((
                    "EXPORT_PDF_COMMAND",
                    format!(
                        "{} {{input_html_path}} {{output_pdf_path}} {}",
                        program.display(),
                        capture.display()
                    ),
                ));
                settings.push((
                    "EXPORT_PDF_COMMAND_TIMEOUT",
                    if timeout { "1".into() } else { "5".into() },
                ));
                Ok(capture)
            })
            .transpose()?;
        let config = OxShelfConfig::from_pairs(settings.iter().cloned())?;
        let repo = fixture.repo.clone().with_auth_options(&config);
        let services = Services::load(&config, root.path()).map_err(|error| error.to_string())?;
        let users = fixture.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {users} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture session password", 4)?)
            .execute(&fixture.pool)
            .await?;
        let admin = auth(&repo, services.sessions.as_ref(), 1).await?;
        let router = web_router(WebApp::new(
            OxShelfConfig::from_pairs(settings)?,
            repo,
            services,
            root.path(),
        )?);
        Ok(Self {
            root,
            config,
            router,
            admin,
            capture,
        })
    }

    async fn principal(
        &self,
        fixture: &Fixture,
        name: &str,
        permissions: &[Permission],
    ) -> Result<(Auth, UserContext, u32)> {
        let repo = fixture.repo.clone().with_auth_options(&self.config);
        let admin = repo.user_context(1).await?;
        let role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name,
                    permissions,
                    ..Default::default()
                },
            )
            .await?;
        let user = repo
            .create_user(
                &admin,
                &UserInput {
                    name,
                    email: &format!("{name}@example.test"),
                    password: Some("fixture password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        let services = Services::load(&self.config, self.root.path()).map_err(|error| error.to_string())?;
        Ok((
            auth(&repo, services.sessions.as_ref(), user.id).await?,
            repo.user_context(user.id).await?,
            role.id,
        ))
    }

    async fn request(
        &self,
        auth: &Auth,
        path: &str,
        method: Method,
        data: Option<Value>,
    ) -> Result<Response<Body>> {
        let mut builder = Request::builder().method(method).uri(format!("/wiki{path}"));
        builder = if path.starts_with("/api/") {
            builder.header(header::AUTHORIZATION, &auth.token)
        } else {
            builder.header(header::COOKIE, &auth.cookie)
        };
        let request = if let Some(data) = data {
            builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(data.to_string()))?
        } else {
            builder.body(Body::empty())?
        };
        Ok(self.router.clone().oneshot(request).await?)
    }

    async fn get(&self, auth: &Auth, path: &str, status: StatusCode) -> Result<Vec<u8>> {
        body(self.request(auth, path, Method::GET, None).await?, path, status).await
    }

    async fn create(&self, path: &str, data: Value) -> Result<Value> {
        let reply = self.request(&self.admin, path, Method::POST, Some(data)).await?;
        Ok(serde_json::from_slice(&body(reply, path, StatusCode::OK).await?)?)
    }

    fn captured(&self) -> Result<String> {
        Ok(std::fs::read_to_string(
            self.capture.as_ref().ok_or("capture not configured")?,
        )?)
    }
}

async fn auth(
    repo: &oxshelf_core::repository::Repository,
    sessions: &dyn oxshelf_cache::SessionStore,
    id: u32,
) -> Result<Auth> {
    let admin = repo.user_context(1).await?;
    let user = repo.session_user(id).await?.ok_or("session user is missing")?;
    let token = ApiTokenRepo::new(repo)
        .create(&admin, id, "Test export", None)
        .await?;
    let session = format!("{id:040}");
    sessions.write(
        &session,
        &serde_json::to_vec(&json!({
            "csrf": CSRF, "user_id": id, "fingerprint": user.session_fingerprint(CSRF.as_bytes()),
            "flash": {}, "old": {}, "errors": {},
        }))?,
    )?;
    Ok(Auth {
        token: format!("Token {}:{}", token.token.token_id, token.secret),
        cookie: format!("oxshelf_session={session}"),
    })
}

fn copy(src: &Path, dst: &Path) -> Result {
    std::fs::create_dir_all(dst)?;
    for item in std::fs::read_dir(src)? {
        let item = item?;
        let dest = dst.join(item.file_name());
        if item.file_type()?.is_dir() {
            copy(&item.path(), &dest)?;
        } else {
            std::fs::copy(item.path(), dest)?;
        }
    }
    Ok(())
}

async fn body(reply: Response<Body>, path: &str, status: StatusCode) -> Result<Vec<u8>> {
    let actual = reply.status();
    let data = to_bytes(reply.into_body(), 32 * 1024 * 1024).await?;
    assert_eq!(
        actual,
        status,
        "{path}: {}",
        String::from_utf8_lossy(&data[..data.len().min(2048)])
    );
    Ok(data.to_vec())
}

fn key(row: &Value, kind: EntityType) -> Result<EntityKey> {
    Ok(EntityKey::new(
        row["id"].as_u64().ok_or("missing entity ID")?,
        kind,
    ))
}

fn zip_payload(bytes: &[u8]) -> Result<(Value, zip::ZipArchive<Cursor<&[u8]>>)> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes))?;
    assert!(zip.by_name("files/")?.is_dir());
    let data = serde_json::from_reader(zip.by_name("data.json")?)?;
    Ok((data, zip))
}

async fn chapter(app: &App, book: EntityKey, name: &str) -> Result<EntityKey> {
    key(
        &app.create(
            "/api/chapters",
            json!({
                "book_id": book.id, "name": name, "description_html": "<p>Chapter description</p>",
            }),
        )
        .await?,
        EntityType::Chapter,
    )
}

async fn page(app: &App, parent: EntityKey, name: &str) -> Result<EntityKey> {
    let mut content = json!({"name": name, "html": format!("<p>{name} body</p>")});
    content[if parent.kind == EntityType::Chapter {
        "chapter_id"
    } else {
        "book_id"
    }] = json!(parent.id);
    key(&app.create("/api/pages", content).await?, EntityType::Page)
}

const READ: &[Permission] = &[
    Permission::AccessApi,
    Permission::BookViewAll,
    Permission::ChapterViewAll,
    Permission::PageViewAll,
];
const EXPORT: &[Permission] = &[
    Permission::AccessApi,
    Permission::BookViewAll,
    Permission::ChapterViewAll,
    Permission::PageViewAll,
    Permission::ContentExport,
];

#[tokio::test]
async fn all_thirty_routes_and_download_contracts() -> Result {
    live(|f| async move {
        let app = App::new(&f, None).await?;
        let book = key(
            &app.create(
                "/api/books",
                json!({"name":"Handbook","description_html":"<p>Some description</p>"}),
            )
            .await?,
            EntityType::Book,
        )?;
        let chapter = chapter(&app, book, "Onboarding").await?;
        let page = page(&app, chapter, "Start here").await?;
        let child = key(
            &app.create(
                "/api/pages",
                json!({"name":"Included text","book_id":book.id,"html":"<p>Included sentence</p>"}),
            )
            .await?,
            EntityType::Page,
        )?;
        let pages = f.table("entity_page_data");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {pages} SET html=?,markdown='0' WHERE page_id=?"
        )))
        .bind(format!(
            "<p>Start here body {{{{@{}}}}}. <a href=\"/wiki/link/{}\">Read it</a></p>",
            child.id, child.id
        ))
        .bind(page.id)
        .execute(&f.pool)
        .await?;
        SettingsRepo::new(&f.repo)
            .set(
                "app-custom-head",
                &json!("<meta name=\"export-marker\" content=\"yes\"><script>forbidden_marker()</script>"),
            )
            .await?;
        SettingsRepo::new(&f.repo)
            .set("instance-id", &json!("fixture-instance"))
            .await?;
        SettingsRepo::new(&f.repo).set_user(1, "language", "fr").await?;
        let (reader, _, _) = app.principal(&f, "reader", READ).await?;
        for (root, path, collection, slug, item) in [
            ("book", "/books/handbook", "books", "handbook", book),
            (
                "chapter",
                "/books/handbook/chapter/onboarding",
                "chapters",
                "onboarding",
                chapter,
            ),
            (
                "page",
                "/books/handbook/page/start-here",
                "pages",
                "start-here",
                page,
            ),
        ] {
            for (format, ext, media) in FORMATS {
                for url in [
                    format!("{path}/export/{format}"),
                    format!("/api/{collection}/{}/export/{format}", item.id),
                ] {
                    let reply = app.request(&app.admin, &url, Method::GET, None).await?;
                    assert_eq!(reply.status(), StatusCode::OK, "{url}");
                    assert_eq!(reply.headers()[header::CONTENT_TYPE], media);
                    assert_eq!(
                        reply.headers()[header::CONTENT_DISPOSITION],
                        format!("attachment; filename*=UTF-8''{slug}.{ext}")
                    );
                    assert_eq!(reply.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
                    if url.starts_with("/api/") {
                        assert!(reply.headers().contains_key("x-ratelimit-remaining"));
                    }
                    let data = body(reply, &url, StatusCode::OK).await?;
                    match format {
                        "html" => {
                            let html = String::from_utf8(data)?;
                            for marker in [
                                "Start here body",
                                "Included sentence",
                                "Content-Security-Policy",
                                "export-marker",
                                r#"lang="fr-FR""#,
                                APP,
                            ] {
                                assert!(html.contains(marker), "missing {marker:?} in {url}");
                            }
                            assert!(!html.contains("forbidden_marker"));
                        }
                        "pdf" => assert!(data.starts_with(b"%PDF-1.7")),
                        "markdown" => {
                            assert!(String::from_utf8(data)?.contains("# Start here\n\nStart here body"))
                        }
                        "plaintext" => assert!(String::from_utf8(data)?.contains(if root == "page" {
                            "Start here\n\nStart here body"
                        } else {
                            "Start here\nStart here body"
                        })),
                        "zip" => {
                            let (json, _) = zip_payload(&data)?;
                            assert_eq!(json[root]["id"], item.id);
                            assert_eq!(json["instance"]["id"], "fixture-instance");
                            assert!(json["instance"]["version"].is_string());
                            assert!(
                                json["exported_at"]
                                    .as_str()
                                    .is_some_and(|date| date.len() >= 20 && date.ends_with('Z'))
                            );
                        }
                        _ => unreachable!(),
                    }
                    let denied = app.get(&reader, &url, StatusCode::FORBIDDEN).await?;
                    if url.starts_with("/api/") {
                        assert_eq!(serde_json::from_slice::<Value>(&denied)?["error"]["code"], 403);
                    }
                }
            }
        }
        let docs: Value =
            serde_json::from_slice(&app.get(&app.admin, "/api/docs.json", StatusCode::OK).await?)?;
        for collection in ["books", "chapters", "pages"] {
            let rows = docs[collection].as_array().ok_or("missing docs group")?;
            for (format, _, media) in FORMATS {
                assert!(rows.iter().any(|row| row["uri"]
                    == format!("api/{collection}/{{id}}/export/{format}")
                    && row["method"] == "GET"
                    && row["response_content_type"] == media));
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn drafts_and_hidden_chapters_follow_each_format() -> Result {
    live(|f| async move {
        let app = App::new(&f, Some(false)).await?;
        let (reader, actor, role) = app.principal(&f, "exporter", EXPORT).await?;
        let book = key(
            &app.create("/api/books", json!({"name":"Tree"})).await?,
            EntityType::Book,
        )?;
        let shown = chapter(&app, book, "Shown Chapter").await?;
        let hidden = chapter(&app, book, "Hidden Chapter").await?;
        let published = page(&app, shown, "Visible Published").await?;
        let promoted = page(&app, hidden, "Promoted Child").await?;
        let own = page(&app, shown, "Current Actors Draft").await?;
        let other = page(&app, shown, "Someone Elses Draft").await?;
        let loose = page(&app, book, "Loose Draft").await?;
        let entities = f.table("entities");
        let pages = f.table("entity_page_data");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {entities} SET created_by=?,owned_by=? WHERE id IN (?,?)"
        )))
        .bind(actor.id())
        .bind(actor.id())
        .bind(own.id)
        .bind(loose.id)
        .execute(&f.pool)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {pages} SET draft=1 WHERE page_id IN (?,?,?)"
        )))
        .bind(own.id)
        .bind(other.id)
        .bind(loose.id)
        .execute(&f.pool)
        .await?;
        let admin = f.repo.user_context(1).await?;
        let permissions = PermissionsUpdater::new(&f.repo);
        permissions
            .update_entity_permissions(
                &admin,
                hidden,
                &[EntityPermissionRule {
                    role_id: role,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        permissions
            .update_entity_permissions(
                &admin,
                promoted,
                &[EntityPermissionRule {
                    role_id: role,
                    view: true,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        for (format, _, _) in FORMATS {
            app.get(
                &reader,
                &format!("/api/pages/{}/export/{format}", own.id),
                StatusCode::OK,
            )
            .await?;
            app.get(
                &reader,
                &format!("/books/tree/page/current-actors-draft/export/{format}"),
                StatusCode::OK,
            )
            .await?;
            let denied = app
                .get(
                    &reader,
                    &format!("/api/pages/{}/export/{format}", other.id),
                    StatusCode::NOT_FOUND,
                )
                .await?;
            assert_eq!(serde_json::from_slice::<Value>(&denied)?["error"]["code"], 404);
            app.get(
                &reader,
                &format!("/books/tree/page/someone-elses-draft/export/{format}"),
                StatusCode::NOT_FOUND,
            )
            .await?;
            app.get(
                &reader,
                &format!("/api/chapters/{}/export/{format}", hidden.id),
                StatusCode::NOT_FOUND,
            )
            .await?;

            let bytes = app
                .get(
                    &reader,
                    &format!("/api/chapters/{}/export/{format}", shown.id),
                    StatusCode::OK,
                )
                .await?;
            let bytes_book = if format == "pdf" {
                assert!(app.captured()?.contains("Current Actors Draft"));
                app.get(
                    &reader,
                    &format!("/api/books/{}/export/{format}", book.id),
                    StatusCode::OK,
                )
                .await?
            } else {
                app.get(
                    &reader,
                    &format!("/api/books/{}/export/{format}", book.id),
                    StatusCode::OK,
                )
                .await?
            };
            if format == "zip" {
                let (chapter, _) = zip_payload(&bytes)?;
                let (book, _) = zip_payload(&bytes_book)?;
                assert_eq!(
                    chapter["chapter"]["pages"]
                        .as_array()
                        .ok_or("missing pages")?
                        .len(),
                    1
                );
                assert_eq!(chapter["chapter"]["pages"][0]["id"], published.id);
                assert_eq!(
                    book["book"]["chapters"]
                        .as_array()
                        .ok_or("missing chapters")?
                        .len(),
                    1
                );
                assert_eq!(book["book"]["chapters"][0]["pages"][0]["id"], published.id);
                assert_eq!(book["book"]["pages"], json!([]));
                continue;
            }
            if format != "pdf" {
                let visible = String::from_utf8(bytes)?;
                let draft_index = visible
                    .find("Current Actors Draft")
                    .ok_or("draft not included in chapter")?;
                assert!(
                    draft_index
                        < visible
                            .find("Visible Published")
                            .ok_or("published page not included in chapter")?
                );
                assert!(!visible.contains("Someone Elses Draft"));
            }
            let book_text = if format == "pdf" {
                app.captured()?
            } else {
                String::from_utf8(bytes_book)?
            };
            assert!(
                book_text.contains("Promoted Child"),
                "{format}: hidden chapter child was not promoted"
            );
            for excluded in ["Hidden Chapter", "Someone Elses Draft", "Loose Draft"] {
                assert!(!book_text.contains(excluded), "{format}: {excluded} included");
            }
            assert_eq!(
                book_text.contains("Current Actors Draft"),
                matches!(format, "markdown" | "plaintext"),
                "{format}"
            );
        }
        // The parent slug identifies the route but does not impose an extra View check.
        for (target, view) in [(book, false), (shown, true), (published, true)] {
            permissions
                .update_entity_permissions(
                    &admin,
                    target,
                    &[EntityPermissionRule {
                        role_id: role,
                        view,
                        ..Default::default()
                    }],
                    None,
                )
                .await?;
        }
        app.get(&reader, "/books/tree/export/plaintext", StatusCode::NOT_FOUND)
            .await?;
        app.get(
            &reader,
            "/books/tree/chapter/shown-chapter/export/plaintext",
            StatusCode::OK,
        )
        .await?;
        app.get(
            &reader,
            "/books/tree/page/visible-published/export/plaintext",
            StatusCode::OK,
        )
        .await?;

        Ok(())
    })
    .await
}

#[tokio::test]
async fn secure_images_zip_links_and_offline_command_assets() -> Result {
    live(|f| async move {
        let app = App::new(&f, Some(false)).await?;
        let (reader, _, role) = app.principal(&f, "portable", EXPORT).await?;
        let book = key(&app.create("/api/books", json!({"name":"Portable"})).await?, EntityType::Book)?;
        let chapter = chapter(&app, book, "Notes").await?;
        let shown = page(&app, chapter, "Visible").await?;
        let hidden = page(&app, chapter, "Private").await?;
        let admin = f.repo.user_context(1).await?;
        PermissionsUpdater::new(&f.repo).update_entity_permissions(&admin, hidden, &[EntityPermissionRule {
            role_id: role, ..Default::default()
        }], None).await?;
        let disk = MediaStorage::new(&app.config, app.root.path())?;
        let images = ImageService::new(&f.repo, &disk);
        let public_png = laravel_rust_image::Image::create(8, 8)?.fill(laravel_rust_image::Color::rgb(0, 200, 0)).to_png()?.into_bytes();
        let private_png = laravel_rust_image::Image::create(9, 9)?.fill(laravel_rust_image::Color::rgb(204, 0, 150)).to_png()?.into_bytes();
        let shown_img = images.create(&admin, PageImageKind::Gallery, shown.id, "visible.png", public_png.clone()).await?;
        let hidden_img = images.create(&admin, PageImageKind::Gallery, hidden.id, "private.png", private_png).await?;
        let tmp = tempfile::NamedTempFile::new()?;
        std::fs::write(tmp.path(), b"portable attachment")?;
        let attachment = AttachmentService::new(&f.repo, &disk).api_create(
            &admin, shown.id, "portable.txt", None, Some(AttachmentUpload {
                name: "portable.txt".into(), file: tokio::fs::File::open(tmp.path()).await?, len: 19,
            }),
        ).await?;
        let pages = f.table("entity_page_data");
        let html = format!(
            r#"<p>Visible content</p><img src="{}"><img src="{}"><img src="//remote.invalid/image.png" srcset="https://remote.invalid/source.png 1x"><a href="{APP}/books/portable/chapter/notes">Notes</a><a href="{APP}/attachments/{}">Attachment</a><a href="/wiki/link/{}">Visible</a><details><summary>More</summary></details>"#,
            shown_img.url, hidden_img.url, attachment.id, shown.id,
        );
        sqlx::query(AssertSqlSafe(format!("UPDATE {pages} SET html=?,markdown=? WHERE page_id=?")))
            .bind(&html).bind(format!("[Page]({APP}/link/{})", shown.id)).bind(shown.id).execute(&f.pool).await?;
        let containers = f.table("entity_container_data");
        sqlx::query(AssertSqlSafe(format!("UPDATE {containers} SET description_html=? WHERE entity_type='book' AND entity_id=?")))
            .bind(format!(r#"<a href="{APP}/link/{}">Visible</a><img src="{}">"#, shown.id, shown_img.url))
            .bind(book.id).execute(&f.pool).await?;

        let public = app.root.path().join("public");
        std::fs::create_dir_all(public.join("nested"))?;
        std::fs::write(public.join("pixel.png"), public_png)?;
        std::fs::write(public.join("style.css"), r#"@import "./nested/import.css"; .a{background:url('//remote.invalid/background.png')}"#)?;
        std::fs::write(public.join("nested/import.css"), r#".nested-marker { background-image: url('../pixel.png'); } .blocked { background: u\72l('file:///etc/hidden'); }"#)?;
        std::os::unix::fs::symlink(public.join("pixel.png"), public.join("link.png"))?;
        SettingsRepo::new(&f.repo).set("app-custom-head", &json!(r#"
            <link rel="stylesheet" href="/wiki/style.css"><link rel="stylesheet" href="https://remote.invalid/stylesheet.css">
            <style>@import url('https://remote.invalid/import.css'); .no { background: image-set("https://remote.invalid/other.png" 1x) } .link { background:url('/wiki/link.png') }</style>
        "#)).await?;
        let path = format!("/api/pages/{}/export", shown.id);
        let html = String::from_utf8(app.get(&reader, &format!("{path}/html"), StatusCode::OK).await?)?;
        assert_eq!(html.matches("data:image/png;base64,").count(), 1);
        assert!(html.contains(&hidden_img.url), "contained HTML should retain the inaccessible image URL");
        let output = app.get(&reader, &format!("{path}/pdf"), StatusCode::OK).await?;
        assert!(output.starts_with(b"%PDF-1.7"));
        let capture = app.captured()?;
        assert!(capture.contains("nested-marker"), "nested CSS didn't make it into hook input");
        assert!(capture.contains("open=\"open\""));
        assert_eq!(capture.matches("data:image/png;base64,").count(), 2);
        for removed in [&hidden_img.url[..], "remote.invalid", "file://", "<link", "link.png", "srcset="] {
            assert!(!capture.contains(removed), "{removed} found in converter HTML");
        }
        let built_in_config = OxShelfConfig::from_pairs([
            ("APP_URL", APP),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("STORAGE_TYPE", "local_secure_restricted"),
        ])?;
        let services = Services::load(&built_in_config, app.root.path()).map_err(|error| error.to_string())?;
        let built_in = web_router(WebApp::new(built_in_config, f.repo.clone(), services, app.root.path())?);
        let route = format!("/wiki{path}/pdf");
        let reply = built_in.oneshot(Request::builder().uri(&route).header(header::AUTHORIZATION, &reader.token).body(Body::empty())?).await?;
        let pdf = body(reply, &route, StatusCode::OK).await?;
        assert!(pdf.starts_with(b"%PDF-1.7"));
        // A PNG may add an alpha-mask XObject, and the layout has its own assets.
        // Match the source dimensions rather than counting all PDF image objects.
        let has_marker = |marker: &[u8]| pdf.windows(marker.len()).any(|window| window == marker);
        assert!(has_marker(b"/Width 8"));
        assert!(!has_marker(b"/Width 9"));
        let bytes = app.get(&reader, &format!("/api/books/{}/export/zip", book.id), StatusCode::OK).await?;
        let (data, mut zip) = zip_payload(&bytes)?;
        let row = &data["book"]["chapters"][0]["pages"][0];
        let body = row["html"].as_str().ok_or("missing archive page HTML")?;
        for (kind, id) in [("chapter", chapter.id), ("attachment", u64::from(attachment.id)), ("page", shown.id), ("image", u64::from(shown_img.id))] {
            assert!(body.contains(&format!("[[bsexport:{kind}:{id}]]")), "missing {kind} token: {body}");
        }
        assert_eq!(row["markdown"], format!("[Page]([[bsexport:page:{}]])", shown.id));
        let description = data["book"]["description_html"].as_str().ok_or("description missing")?;
        assert!(description.contains(&format!("[[bsexport:image:{}]]", shown_img.id)));
        assert!(description.contains(&format!("[[bsexport:page:{}]]", shown.id)));
        assert_eq!(row["images"].as_array().ok_or("images missing")?.len(), 1);
        assert_eq!(row["images"][0]["id"], shown_img.id);
        let image = row["images"][0]["file"].as_str().ok_or("image filename missing")?;
        let mut stored = Vec::new();
        zip.by_name(&format!("files/{image}"))?.read_to_end(&mut stored)?;
        assert!(stored.starts_with(b"\x89PNG\r\n\x1a\n"));
        let attachment = row["attachments"][0]["file"].as_str().ok_or("attachment filename missing")?;
        let mut stored = String::new();
        zip.by_name(&format!("files/{attachment}"))?.read_to_string(&mut stored)?;
        assert_eq!(stored, "portable attachment");
        assert_eq!(zip.len(), 4);

        Ok(())
    }).await
}

#[tokio::test]
async fn pdf_timeout_is_a_json_error_and_removes_temp_files() -> Result {
    live(|f| async move {
        let app = App::new(&f, Some(true)).await?;
        let book = key(
            &app.create("/api/books", json!({"name":"Timeout"})).await?,
            EntityType::Book,
        )?;
        let start = std::time::Instant::now();
        let data = app
            .get(
                &app.admin,
                &format!("/api/books/{}/export/pdf", book.id),
                StatusCode::INTERNAL_SERVER_ERROR,
            )
            .await?;
        assert_eq!(serde_json::from_slice::<Value>(&data)?["error"]["code"], 500);
        assert!(start.elapsed() < Duration::from_secs(8));
        let capture = app.captured()?;
        let input = Path::new(capture.trim());
        assert!(!input.exists());
        assert!(input.parent().is_some_and(|dir| !dir.exists()));
        Ok(())
    })
    .await
}
