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
const MIME: &str = "application/octet-stream";
const PERMISSION_JSON: &str = "You do not have permission to perform the requested action.";
const FORMATS: [(&str, &str, &str); 5] = [
    ("html", "html", MIME),
    ("pdf", "pdf", MIME),
    ("markdown", "md", MIME),
    ("plaintext", "txt", MIME),
    ("zip", "zip", MIME),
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
            ("APP_TIMEZONE", "Asia/Tokyo".into()),
            ("APP_DISPLAY_TIMEZONE", "America/New_York".into()),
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
                    "sleep 10 &\nworker=$!\nprintf '%s\n' \"$1\" \"$$\" \"$worker\" > \"$3\"\nwait \"$worker\"\n"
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
        let entities = f.table("entities");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {entities} SET created_at='2025-01-15 12:00:00' WHERE id=? AND type='page'"
        )))
        .bind(page.id)
        .execute(&f.pool)
        .await?;
        let (second, second_actor, _) = app.principal(&f, "second", EXPORT).await?;
        SettingsRepo::new(&f.repo)
            .set_user(second_actor.id(), "language", "fr")
            .await?;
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
                    let auth = if root == "page" && !url.starts_with("/api/") {
                        &second
                    } else {
                        &app.admin
                    };
                    let reply = app.request(auth, &url, Method::GET, None).await?;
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
                    let content_len: usize = reply.headers()[header::CONTENT_LENGTH].to_str()?.parse()?;
                    let data = body(reply, &url, StatusCode::OK).await?;
                    assert_eq!(content_len, data.len());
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
                            assert!(html.contains("export-engine-none"));
                            if root == "page" {
                                assert!(html.contains("2025-01-15 07:00:00 EST"), "{url}");
                            }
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
                    if url.starts_with("/api/") {
                        let denied = app.get(&reader, &url, StatusCode::FORBIDDEN).await?;
                        assert_eq!(
                            serde_json::from_slice::<Value>(&denied)?,
                            json!({"error": PERMISSION_JSON})
                        );
                    } else {
                        let response = app.request(&reader, &url, Method::GET, None).await?;
                        assert_eq!(response.status(), StatusCode::FOUND);
                        assert_eq!(response.headers()[header::LOCATION], "/wiki/");
                    }
                }
            }
        }
        let docs: Value =
            serde_json::from_slice(&app.get(&app.admin, "/api/docs.json", StatusCode::OK).await?)?;
        // Route and generator metadata from BookStack v26.09.3's routes/api.php
        // and the exact descriptions parsed from the Export API controller docblocks.
        for (collection, entity) in [("books", "Book"), ("chapters", "Chapter"), ("pages", "Page")] {
            let rows = docs[collection].as_array().ok_or("missing docs group")?;
            for (path, method, kebab, label) in [
                ("html", "exportHtml", "export-html", "contained HTML file"),
                ("pdf", "exportPdf", "export-pdf", "PDF file"),
                ("markdown", "exportMarkdown", "export-markdown", "markdown file"),
                (
                    "plaintext",
                    "exportPlainText",
                    "export-plain-text",
                    "plain text file",
                ),
                (
                    "zip",
                    "exportZip",
                    "export-zip",
                    if entity == "Book" {
                        "contained ZIP export file"
                    } else {
                        "contained ZIP file"
                    },
                ),
            ] {
                let uri = format!("api/{collection}/{{id}}/export/{path}");
                let row = rows
                    .iter()
                    .find(|row| row["uri"] == uri)
                    .ok_or("missing export docs row")?;
                let trailing = if matches!(path, "html" | "pdf") { " " } else { "" };
                assert_eq!(*row, json!({
                    "name": format!("{collection}-{kebab}"),
                    "uri": uri,
                    "method": "GET",
                    "controller": format!(r"BookStack\Exports\Controllers\{entity}ExportApiController"),
                    "controller_method": method,
                    "controller_method_kebab": kebab,
                    "base_model": collection,
                    "description": format!("Export a {} as a {label}.{trailing}", entity.to_ascii_lowercase()),
                    "body_params": null,
                    "model_description": null,
                    "example_request": null,
                    "example_response": null,
                }));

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
        let descriptions = f.table("entity_container_data");
        sqlx::query(AssertSqlSafe(format!("UPDATE {descriptions} SET description_html=? WHERE entity_type='book' AND entity_id=?")))
            .bind(r#"<p onclick="legacy_js()">Legacy description</p><script>legacy_script()</script>"#)
            .bind(book.id).execute(&f.pool).await?;
        sqlx::query(AssertSqlSafe(format!("UPDATE {descriptions} SET description_html='<p><br> </p>' WHERE entity_type='chapter' AND entity_id=?")))
            .bind(shown.id).execute(&f.pool).await?;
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
            if format == "html" {
                app.get(
                    &reader,
                    "/books/tree/page/someone-elses-draft/export/html",
                    StatusCode::NOT_FOUND,
                )
                .await?;
            }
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
                assert_eq!(book["book"]["description_html"], "<p>Legacy description</p>");
                assert_eq!(chapter["chapter"]["description_html"], "<p></p>");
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
            if format != "plaintext" {
                assert!(book_text.contains("Legacy description"));
                assert!(!book_text.contains("legacy_js"));
                assert!(!book_text.contains("legacy_script"));
            }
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
        let disks = MediaStorage::new(&app.config, app.root.path())?;
        let service = AttachmentService::new(&f.repo, &disks);
        let tmp = tempfile::NamedTempFile::new()?;
        std::fs::write(tmp.path(), b"hidden parent file")?;
        let file = service
            .api_create(
                &admin,
                published.id,
                "file.txt",
                None,
                Some(AttachmentUpload {
                    name: "file.txt".into(),
                    file: tokio::fs::File::open(tmp.path()).await?,
                    len: 18,
                }),
            )
            .await?;
        let link = service
            .api_create(
                &admin,
                published.id,
                "External link",
                Some("https://example.net/resource"),
                None,
            )
            .await?;
        let images = ImageService::new(&f.repo, &disks);
        let png = laravel_rust_image::Image::create(6, 6)?.to_png()?.into_bytes();
        let image = images
            .create(
                &admin,
                PageImageKind::Gallery,
                published.id,
                "hidden-book.png",
                png.clone(),
            )
            .await?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {entities} SET created_by=1 WHERE id=? AND type='page'"
        )))
        .bind(own.id)
        .execute(&f.pool)
        .await?;
        // Treat the image as previously uploaded, before this page became a draft.
        sqlx::query(AssertSqlSafe(format!("UPDATE {pages} SET draft=0 WHERE page_id=?")))
            .bind(own.id).execute(&f.pool).await?;
        let owned_image = images.create(&admin, PageImageKind::Gallery, own.id, "owned-draft.png", png).await?;
        sqlx::query(AssertSqlSafe(format!("UPDATE {pages} SET draft=1 WHERE page_id=?")))
            .bind(own.id).execute(&f.pool).await?;
        for (target, html) in [
            (published, format!("<img src=\"{}\"><img src=\"{}\">", image.url, owned_image.url)),
            (own, format!("<img src=\"{}\">", owned_image.url)),
        ] {
            sqlx::query(AssertSqlSafe(format!("UPDATE {pages} SET html=? WHERE page_id=?")))
                .bind(html).bind(target.id).execute(&f.pool).await?;
        }
        let admin_html = String::from_utf8(app.get(&app.admin, &format!("/api/pages/{}/export/html", published.id), StatusCode::OK).await?)?;
        assert!(admin_html.contains(&owned_image.url), "draft creator should not embed the new owner's image");
        assert_eq!(admin_html.matches("data:image/png;base64,").count(), 1);
        // The parent slug identifies the route but does not impose an extra View check.
        // Fixture setup only: the app correctly forbids changing another owner's draft restrictions.
        sqlx::query(AssertSqlSafe(format!("UPDATE {pages} SET draft=0 WHERE page_id=?")))
            .bind(own.id).execute(&f.pool).await?;
        for (target, view) in [(book, false), (shown, true), (published, true), (own, true)] {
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
        sqlx::query(AssertSqlSafe(format!("UPDATE {pages} SET draft=1 WHERE page_id=?")))
            .bind(own.id).execute(&f.pool).await?;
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

        let published_path = format!("/api/pages/{}/export", published.id);
        let html = String::from_utf8(
            app.get(&reader, &format!("{published_path}/html"), StatusCode::OK)
                .await?,
        )?;
        assert!(html.contains("data:image/png;base64,"));
        let own_html = String::from_utf8(
            app.get(
                &reader,
                &format!("/api/pages/{}/export/html", own.id),
                StatusCode::OK,
            )
            .await?,
        )?;
        assert!(
            own_html.contains("data:image/png;base64,"),
            "draft media must follow owned_by"
        );
        let archive = app
            .get(&reader, &format!("{published_path}/zip"), StatusCode::OK)
            .await?;
        let (payload, mut archive) = zip_payload(&archive)?;
        assert_eq!(payload["page"]["attachments"][0]["id"], file.id);
        assert_eq!(payload["page"]["attachments"][1]["id"], link.id);
        assert_eq!(
            payload["page"]["attachments"][1]["link"],
            "https://example.net/resource"
        );
        let name = payload["page"]["attachments"][0]["file"]
            .as_str()
            .ok_or("file ref missing")?;
        let mut bytes = String::new();
        archive
            .by_name(&format!("files/{name}"))?
            .read_to_string(&mut bytes)?;
        assert_eq!(bytes, "hidden parent file");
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
        let svg = |stem: &str| format!("uploads/images/gallery/{stem}.svg");
        let images_table = f.table("images");
        let mut svg_urls = Vec::new();
        for (stem, target) in [("visible", shown), ("private", hidden)] {
            let path = svg(stem);
            let url = format!("{APP}/{path}");
            let file = app.root.path().join("storage").join(&path);
            std::fs::create_dir_all(file.parent().ok_or("SVG parent missing")?)?;
            std::fs::write(file, format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" onload="bad()"><rect width="12" height="12"/><script>{stem}_svg_script</script></svg>"#))?;
            sqlx::query(AssertSqlSafe(format!("INSERT INTO {images_table} (name,path,url,type,uploaded_to,created_by,updated_by,created_at,updated_at) VALUES (?,?,?,'gallery',?,1,1,NOW(),NOW())")))
                .bind(stem).bind(format!("/{path}")).bind(&url).bind(target.id).execute(&f.pool).await?;
            svg_urls.push(url);
        }
        let [shown_svg, hidden_svg] = svg_urls.as_slice() else { return Err("SVG fixtures missing".into()) };
        let pages = f.table("entity_page_data");
        let html = format!(
            r#"<p>Visible content 日本語 français</p><img src="{}"><img src="{}"><img src="{shown_svg}"><img src="{hidden_svg}"><img src="//remote.invalid/image.png" srcset="https://remote.invalid/source.png 1x"><a href="{APP}/books/portable/chapter/notes">Notes</a><a href="{APP}/attachments/{}">Attachment</a><a href="/wiki/link/{}">Visible</a><details><summary>More</summary></details>"#,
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
        assert!(html.contains(hidden_svg));
        assert!(!html.contains(shown_svg));
        let embedded = html.split_once("<img src=\"data:image/svg+xml;base64,").ok_or("visible SVG not embedded")?.1
            .split('"').next().ok_or("visible SVG data missing")?;
        let svg = String::from_utf8(base64::Engine::decode(&base64::engine::general_purpose::STANDARD, embedded)?)?;
        assert!(svg.contains("<rect"));
        assert!(!svg.contains("script"));
        assert!(!svg.contains("onload"));
        let output = app.get(&reader, &format!("{path}/pdf"), StatusCode::OK).await?;
        assert!(output.starts_with(b"%PDF-1.7"));
        let capture = app.captured()?;
        assert!(capture.contains("nested-marker"), "nested CSS didn't make it into hook input");
        assert!(capture.contains("open=\"open\""));
        assert!(capture.contains("<head><meta charset=\"utf-8\">"));
        assert!(capture.contains("日本語 français"));
        assert!(capture.contains("<img src=\"data:image/svg+xml;base64,"));
        assert!(!capture.contains(hidden_svg));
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
        assert_eq!(row["images"].as_array().ok_or("images missing")?.len(), 2);
        assert_eq!(row["images"][0]["id"], shown_img.id);
        let image = row["images"][0]["file"].as_str().ok_or("image filename missing")?;
        let mut stored = Vec::new();
        zip.by_name(&format!("files/{image}"))?.read_to_end(&mut stored)?;
        assert!(stored.starts_with(b"\x89PNG\r\n\x1a\n"));
        let attachment = row["attachments"][0]["file"].as_str().ok_or("attachment filename missing")?;
        let mut stored = String::new();
        zip.by_name(&format!("files/{attachment}"))?.read_to_string(&mut stored)?;
        assert_eq!(stored, "portable attachment");
        assert_eq!(zip.len(), 5);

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
        let mut fields = capture.lines();
        let input = Path::new(fields.next().ok_or("input path missing")?);
        let wrapper: u32 = fields.next().ok_or("wrapper pid missing")?.parse()?;
        let worker: u32 = fields.next().ok_or("worker pid missing")?.parse()?;
        assert_ne!(wrapper, worker);
        for pid in [wrapper, worker] {
            let exited = || {
                std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| {
                    s.rsplit_once(") ")
                        .is_some_and(|(_, fields)| fields.starts_with("Z "))
                })
            };
            tokio::time::timeout(Duration::from_secs(2), async {
                while !exited() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await?;
        }
        assert!(!input.exists());
        assert!(input.parent().is_some_and(|dir| !dir.exists()));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn web_permissions_ranges_and_shared_limits() -> Result {
    live(|f| async move {
        let app = App::new(&f, Some(false)).await?;
        let book = key(
            &app.create("/api/books", json!({"name":"Limits"})).await?,
            EntityType::Book,
        )?;
        let ch = chapter(&app, book, "Chapter").await?;
        let page = page(&app, ch, "Page").await?;
        let (reader, _, _) = app.principal(&f, "reader", READ).await?;
        let path = "/books/limits/export/html";
        let api = format!("/api/pages/{}/export/zip", page.id);
        let web = "/books/limits/page/page/export/zip";
        let request = |path: &str, method| Request::builder().method(method).uri(format!("/wiki{path}"));
        let headers = |path: &str, method| {
            let builder = request(path, method);
            if path.starts_with("/api/") {
                builder.header(header::AUTHORIZATION, &app.admin.token)
            } else {
                builder.header(header::COOKIE, &app.admin.cookie)
            }
        };
        for accept in [
            "application/json",
            "application/json-seq",
            "application/json-patch+json",
        ] {
            let denied = app
                .router
                .clone()
                .oneshot(
                    request(path, Method::GET)
                        .header(header::COOKIE, &reader.cookie)
                        .header(header::ACCEPT, accept)
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(
                serde_json::from_slice::<Value>(&body(denied, path, StatusCode::FORBIDDEN).await?)?,
                json!({"error": PERMISSION_JSON}),
                "{accept}"
            );
        }
        let cookie_head = app
            .router
            .clone()
            .oneshot(
                request(&api, Method::HEAD)
                    .header(header::COOKIE, &app.admin.cookie)
                    .header(header::AUTHORIZATION, &app.admin.token)
                    .body(Body::empty())?,
            )
            .await?;
        assert!(
            body(cookie_head, &api, StatusCode::UNAUTHORIZED)
                .await?
                .is_empty()
        );
        let denied = app
            .router
            .clone()
            .oneshot(request(&api, Method::GET).body(Body::empty())?)
            .await?;
        body(denied, &api, StatusCode::UNAUTHORIZED).await?;
        let redirect = app.request(&reader, path, Method::GET, None).await?;
        assert_eq!(redirect.status(), StatusCode::FOUND);
        assert_eq!(redirect.headers()[header::LOCATION], "/wiki/");
        let flashed = app.get(&reader, "/", StatusCode::OK).await?;
        assert!(
            String::from_utf8(flashed)?.contains("You do not have permission to access the requested page.")
        );

        for zip_path in [&api[..], web] {
            let get = app
                .router
                .clone()
                .oneshot(headers(zip_path, Method::GET).body(Body::empty())?)
                .await?;
            assert_eq!(get.headers()[header::ACCEPT_RANGES], "bytes");
            let data = body(get, zip_path, StatusCode::OK).await?;
            assert!(data.starts_with(b"PK"));
            let partial = app
                .router
                .clone()
                .oneshot(
                    headers(zip_path, Method::GET)
                        .header(header::RANGE, "bytes=0-3")
                        .body(Body::empty())?,
                )
                .await?;
            assert!(
                partial.headers()[header::CONTENT_RANGE]
                    .to_str()?
                    .starts_with("bytes 0-3/")
            );
            assert_eq!(partial.headers()[header::CONTENT_LENGTH], "4");
            assert_eq!(
                body(partial, zip_path, StatusCode::PARTIAL_CONTENT).await?,
                &data[..4]
            );
            for range in ["bytes=10000000-", "bytes=8-4"] {
                let invalid = app
                    .router
                    .clone()
                    .oneshot(
                        headers(zip_path, Method::GET)
                            .header(header::RANGE, range)
                            .body(Body::empty())?,
                    )
                    .await?;
                let content_range = invalid.headers()[header::CONTENT_RANGE].to_str()?;
                assert!(
                    content_range
                        .strip_prefix("bytes */")
                        .and_then(|len| len.parse::<u64>().ok())
                        .is_some_and(|len| len > 8),
                    "{range}: {content_range}"
                );
                assert!(
                    body(invalid, zip_path, StatusCode::RANGE_NOT_SATISFIABLE)
                        .await?
                        .is_empty()
                );
            }
            let head = app
                .router
                .clone()
                .oneshot(
                    headers(zip_path, Method::HEAD)
                        .header(header::RANGE, "bytes=0-1")
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(head.headers()[header::ACCEPT_RANGES], "bytes");
            assert!(head.headers()[header::CONTENT_LENGTH].to_str()?.parse::<u64>()? > 4);
            assert!(body(head, zip_path, StatusCode::OK).await?.is_empty());
        }

        // Five ZIP requests above consumed the same signed-in budget as other web formats.
        let routes = [
            "/books/limits/export/html",
            "/books/limits/chapter/chapter/export/plaintext",
            "/books/limits/page/page/export/pdf",
            "/books/limits/export/markdown",
            "/books/limits/export/zip",
        ];
        for i in 0..5 {
            app.get(&app.admin, routes[i % routes.len()], StatusCode::OK)
                .await?;
        }
        let throttled = app
            .request(&app.admin, "/books/missing/export/markdown", Method::GET, None)
            .await?;
        assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(throttled.headers().contains_key(header::RETRY_AFTER));
        app.get(&app.admin, &api, StatusCode::OK).await?;

        let admin = f.repo.user_context(1).await?;
        let guest = f.repo.public_user().await?;
        let public_role = *guest.role_ids().first().ok_or("missing public role")?;
        f.repo
            .update_role(
                &admin,
                public_role,
                &RoleInput {
                    name: "Public",
                    permissions: EXPORT,
                    ..Default::default()
                },
            )
            .await?;
        SettingsRepo::new(&f.repo).set("app-public", &json!(true)).await?;
        for route in &routes[..4] {
            let mut req = request(route, Method::GET).body(Body::empty())?;
            req.extensions_mut().insert(axum::extract::ConnectInfo(
                "203.0.113.1:1234".parse::<std::net::SocketAddr>()?,
            ));
            body(app.router.clone().oneshot(req).await?, route, StatusCode::OK).await?;
        }
        for (ip, status) in [
            ("203.0.113.1:1234", StatusCode::TOO_MANY_REQUESTS),
            ("203.0.113.2:1234", StatusCode::OK),
        ] {
            let mut req = request(routes[4], Method::GET).body(Body::empty())?;
            req.extensions_mut()
                .insert(axum::extract::ConnectInfo(ip.parse::<std::net::SocketAddr>()?));
            body(app.router.clone().oneshot(req).await?, routes[4], status).await?;
        }
        Ok(())
    })
    .await
}
