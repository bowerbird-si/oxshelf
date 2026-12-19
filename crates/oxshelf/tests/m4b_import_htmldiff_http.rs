//! Live portability, import authorization, and visual revision regressions.
use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use oxshelf::{Services, WebApp, web_router};
use oxshelf_core::{
    api_tokens::ApiTokenRepo, auth::UserContext, config::OxShelfConfig, permissions::Permission,
    roles::RoleInput, users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::{
    io::{Cursor, Write},
    path::Path,
};
use tower::ServiceExt;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const APP: &str = "https://example.test/wiki";
const CSRF: &str = "0123456789012345678901234567890123456789";

struct Auth {
    token: String,
    cookie: String,
}

struct App {
    root: tempfile::TempDir,
    config: OxShelfConfig,
    router: Router,
    admin: Auth,
}

impl App {
    async fn new(fixture: &Fixture) -> Result<Self> {
        let root = tempfile::tempdir()?;
        for dir in ["resources/views", "resources/icons", "lang"] {
            copy(&Path::new(ROOT).join(dir), &root.path().join(dir))?;
        }
        let theme = root.path().join("themes/test/exports/parts");
        std::fs::create_dir_all(&theme)?;
        std::fs::write(
            theme.join("meta.blade.html"),
            "<p>Export theme marker {{ trans('entities.import_pending') }}</p>",
        )?;
        let settings = [
            ("APP_URL", APP),
            ("APP_LANG", "fr"),
            ("APP_THEME", "test"),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
            ("STORAGE_TYPE", "local_secure_restricted"),
        ];
        let config = OxShelfConfig::from_pairs(settings)?;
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
        actor: &Auth,
        path: &str,
        method: Method,
        data: Option<(&str, Vec<u8>)>,
    ) -> Result<Response<Body>> {
        let mut builder = Request::builder().method(method).uri(format!("/wiki{path}"));
        builder = if path.starts_with("/api/") {
            builder.header(header::AUTHORIZATION, &actor.token)
        } else {
            builder
                .header(header::COOKIE, &actor.cookie)
                .header("x-csrf-token", CSRF)
        };
        let request = match data {
            Some((mime, data)) => builder
                .header(header::CONTENT_TYPE, mime)
                .body(Body::from(data))?,
            None => builder.body(Body::empty())?,
        };
        Ok(self.router.clone().oneshot(request).await?)
    }

    async fn upload(&self, actor: &Auth, path: &str, data: &[u8]) -> Result<Response<Body>> {
        let mut multipart = b"--portable\r\nContent-Disposition: form-data; name=\"file\"; filename=\"portable.zip\"\r\nContent-Type: application/zip\r\n\r\n".to_vec();
        multipart.extend_from_slice(data);
        multipart.extend_from_slice(b"\r\n--portable--\r\n");
        self.request(
            actor,
            path,
            Method::POST,
            Some(("multipart/form-data; boundary=portable", multipart)),
        )
        .await
    }

    async fn get(&self, actor: &Auth, path: &str, status: StatusCode) -> Result<Vec<u8>> {
        body(self.request(actor, path, Method::GET, None).await?, path, status).await
    }

    async fn run(&self, actor: &Auth, id: u64, parent: Value) -> Result<Value> {
        let path = format!("/api/imports/{id}");
        let result = self
            .request(
                actor,
                &path,
                Method::POST,
                Some(("application/json", serde_json::to_vec(&parent)?)),
            )
            .await?;
        Ok(serde_json::from_slice(
            &body(result, &path, StatusCode::OK).await?,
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
        .create(&admin, id, "Test import", None)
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

fn archive(data: &Value, files: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("data.json", options)?;
    serde_json::to_writer(&mut zip, data)?;
    for (name, bytes) in files {
        zip.start_file(*name, options)?;
        zip.write_all(bytes)?;
    }
    Ok(zip.finish()?.into_inner())
}

fn files_under(path: &Path) -> Result<usize> {
    if !path.exists() {
        return Ok(0);
    }
    let mut count = 0;
    for child in std::fs::read_dir(path)? {
        let child = child?;
        if child.file_type()?.is_dir() {
            count += files_under(&child.path())?;
        } else {
            count += 1;
        }
    }
    Ok(count)
}

async fn staged(app: &App, actor: &Auth, archive: &[u8]) -> Result<Value> {
    Ok(serde_json::from_slice(
        &body(
            app.upload(actor, "/api/imports", archive).await?,
            "stage import",
            StatusCode::OK,
        )
        .await?,
    )?)
}

#[tokio::test]
async fn review_mirrored_import_status_book() -> Result {
    review_mirrored_import_status(false).await
}

#[tokio::test]
async fn review_mirrored_import_status_chapter() -> Result {
    review_mirrored_import_status(true).await
}

async fn review_mirrored_import_status(chapter: bool) -> Result {
    use oxshelf_core::{entities::ContainerInput, mirror::apply, models::EntityType};

    live(move |f| async move {
        let app = App::new(&f).await?;
        let actor = f.repo.user_context(1).await?;
        let book = f
            .repo
            .create_book(
                &actor,
                &ContainerInput {
                    name: "Field guide",
                    ..Default::default()
                },
            )
            .await?;
        let folder = tempfile::tempdir()?;
        std::fs::create_dir(folder.path().join("setup"))?;
        std::fs::write(folder.path().join("setup/README.md"), "# Setup")?;
        apply::run(
            &f.repo,
            &actor,
            &book.entity.slug,
            folder.path(),
            &Default::default(),
        )
        .await?;

        let (kind, parent_id) = if chapter {
            let chapters = f.repo.list_visible_entities(&actor, EntityType::Chapter).await?;
            ("chapter", chapters.first().ok_or("chapter missing")?.key.id)
        } else {
            ("book", book.entity.key.id)
        };
        let bytes = archive(&json!({"page":{"name":"Notes","html":"<p>Text</p>"}}), &[])?;
        let staged = staged(&app, &app.admin, &bytes).await?;
        let id = staged["id"].as_u64().ok_or("missing id")?;

        let web_path = format!("/import/{id}");
        let web = app
            .request(
                &app.admin,
                &web_path,
                Method::POST,
                Some((
                    "application/x-www-form-urlencoded",
                    format!("parent={kind}%3A{parent_id}").into_bytes(),
                )),
            )
            .await?;
        assert_eq!(web.status(), StatusCode::FOUND);
        assert_eq!(web.headers()[header::LOCATION], format!("/wiki{web_path}"));
        let page = app.get(&app.admin, &web_path, StatusCode::OK).await?;
        assert!(String::from_utf8(page)?.contains("read-only"));

        let path = format!("/api/imports/{id}");
        let data = json!({"parent_type":kind,"parent_id":parent_id});
        let reply = app
            .request(
                &app.admin,
                &path,
                Method::POST,
                Some(("application/json", serde_json::to_vec(&data)?)),
            )
            .await?;
        let bytes = body(reply, &path, StatusCode::CONFLICT).await?;
        let error: Value = serde_json::from_slice(&bytes)?;
        assert!(
            error["error"]["message"]
                .as_str()
                .is_some_and(|s| s.contains("read-only"))
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn portable_import_round_trips_book_chapter_and_page() -> Result {
    live(|f| async move {
        let mut app = App::new(&f).await?;
        let data = json!({"book":{"id":1,"name":"Guide", "tags":[{"name":"Book label","value":"on"}],
            "description_html":"<a href='[[bsexport:page:4]]'>Read it</a><div drawio-diagram='991'></div>","cover":"nested/source-cover.png",
            "chapters":[{"id":2,"name":"Start","description_html":"<div drawio-diagram='991'></div>","pages":[
                {"id":3,"name":"Opening","html":"<p><a href='[[bsexport:page:4]]'>Next</a> <a href='[[bsexport:attachment:9]]'>Notes</a><img src='[[bsexport:image:8]]' alt='Diagram'> <a href='[[bsexport:attachment:11]]'>Email</a> <a href='[[bsexport:attachment:12]]'>Manual</a></p><div drawio-diagram='991'><img src='[[bsexport:image:991]]'></div>","images":[{"id":8,"name":"Diagram","type":"gallery","file":"gallery.png"},{"id":991,"name":"Drawing","type":"drawio","file":"drawing.png"}],"tags":[{"name":"Label","value":"ok"}],
                "attachments":[{"id":9,"name":"Notes","file":"notes.txt"},{"id":10,"name":"Web","link":"https://example.org/"},{"id":11,"name":"Email","link":"mailto:fixture@example.test"},{"id":12,"name":"Manual","link":"//example.test/manual.pdf"}]},
                {"id":4,"name":"Next","markdown":"# Bonjour\n\n[Email]([[bsexport:attachment:11]]) [Manual]([[bsexport:attachment:12]])"}
            ]}]}});
        let png = laravel_rust_image::Image::create(16, 16)?.to_png()?.into_bytes();
        let gallery = laravel_rust_image::Image::create(1800, 20)?.to_png()?.into_bytes();
        let seed = archive(&data, &[("files/notes.txt", b"Notes payload"), ("files/nested/source-cover.png", &png), ("files/gallery.png", &gallery), ("files/drawing.png", &png)])?;
        let pending = staged(&app, &app.admin, &seed).await?;
        let upload_path = app.root.path().join("storage").join(pending["path"].as_str().ok_or("zip path")?);
        assert!(upload_path.is_file());
        let id = pending["id"].as_u64().ok_or("pending id")?;
        let record = app.get(&app.admin, &format!("/api/imports/{id}"), StatusCode::OK).await?;
        let record: Value = serde_json::from_slice(&record)?;
        assert_eq!(record["details"]["chapters"][0]["pages"][0]["name"], "Opening");
        assert!(record["details"]["description_html"].is_null());
        let book = app.run(&app.admin, id, json!({})).await?;
        assert!(!upload_path.exists());
        let book_id = book["id"].as_u64().ok_or("book id")?;
        let terms = f.table("search_terms");
        let matches: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {terms} WHERE entity_id=? AND entity_type='book' AND term='guide'")))
            .bind(book_id).fetch_one(&f.pool).await?;
        assert!(matches > 0);
        let refs = f.table("references");
        let entities = f.table("entities");
        let matches: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {refs} r JOIN {entities} e ON e.id=r.to_id AND e.type=r.to_type WHERE e.book_id=? AND e.name='Next'")))
            .bind(book_id).fetch_one(&f.pool).await?;
        assert!(matches > 0, "missing rewritten forward reference");
        let events = f.table("activities");
        let events: Vec<(String, String, i32)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT type,detail,user_id FROM {events} WHERE loggable_id=? AND type LIKE 'import_%' ORDER BY id"
        ))).bind(id).fetch_all(&f.pool).await?;
        assert_eq!(events.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(), ["import_create", "import_delete", "import_run"]);
        assert!(events.iter().all(|row| row.1 == format!("({id}) Guide") && row.2 == 1));

        let html = String::from_utf8(app.get(&app.admin, "/books/guide/page/opening", StatusCode::OK).await?)?;
        assert!(html.contains("/books/guide/page/next") && html.contains("/attachments/"), "{html}");
        assert!(html.contains("href=\"mailto:fixture@example.test\""));
        assert!(html.contains("href=\"https://example.test/manual.pdf\""));
        assert!(html.contains("/scaled-1680-/"), "{html}");
        assert!(!html.contains("drawio-diagram=\"991\""));
        let next = String::from_utf8(app.get(&app.admin, "/books/guide/page/next/export/markdown", StatusCode::OK).await?)?;
        assert!(next.contains("[Email](mailto:fixture@example.test)"));
        assert!(next.contains("[Manual](https://example.test/manual.pdf)"));
        let containers = f.table("entity_container_data");
        let descriptions: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!("SELECT description_html FROM {containers} WHERE entity_type IN ('book','chapter')")))
            .fetch_all(&f.pool).await?;
        assert_eq!(descriptions.iter().filter(|value| value.contains("drawio-diagram=\"991\"")).count(), 2);
        let images = f.table("images");
        let name: String = sqlx::query_scalar(AssertSqlSafe(format!("SELECT name FROM {images} WHERE type='cover_book' AND uploaded_to=?")))
            .bind(book_id).fetch_one(&f.pool).await?;
        assert_eq!(name, "source-cover.png");
        let exported = app.get(&app.admin, "/books/guide/export/zip", StatusCode::OK).await?;
        let staged_web = app.upload(&app.admin, "/import", &exported).await?;
        assert_eq!(staged_web.status(), StatusCode::FOUND);
        let uri = staged_web.headers()[header::LOCATION].to_str()?.trim_start_matches("/wiki").to_owned();
        let preview = String::from_utf8(app.get(&app.admin, &uri, StatusCode::OK).await?)?;
        assert!(preview.contains("Opening") && preview.contains("Guide"), "{preview}");
        let imported_web = app.request(&app.admin, &uri, Method::POST, Some(("application/x-www-form-urlencoded", Vec::new()))).await?;
        assert_eq!(imported_web.status(), StatusCode::FOUND);
        let cloned = imported_web.headers()[header::LOCATION].to_str()?.trim_start_matches("/wiki").to_owned();
        assert_ne!(cloned, "/books/guide");
        let html = String::from_utf8(app.get(&app.admin, &format!("{cloned}/page/opening"), StatusCode::OK).await?)?;
        assert!(html.contains(&format!("{cloned}/page/next")));
        let cloned_zip = app.get(&app.admin, &format!("{cloned}/export/zip"), StatusCode::OK).await?;
        let validated = oxshelf_core::exports::ZipExportReader::validate(&cloned_zip, 50_000_000)?;
        let book = validated.data.book.as_ref().ok_or("cloned book")?;
        assert_eq!(book.tags[0].name, "Book label");
        assert!(validated.file(book.cover.as_deref().ok_or("cover")?).await.is_some());
        let opening = &book.chapters[0].pages[0];
        assert_eq!(opening.tags[0].value.as_deref(), Some("ok"));
        assert!(validated.file(&opening.images[0].file).await.is_some());
        assert_eq!(validated.file(opening.attachments[0].file.as_deref().ok_or("attachment filename")?).await, Some(b"Notes payload".to_vec()));
        assert_eq!(opening.attachments[1].link.as_deref(), Some("https://example.org/"));
        let chapter = app.get(&app.admin, "/books/guide/chapter/start/export/zip", StatusCode::OK).await?;
        let pending = staged(&app, &app.admin, &chapter).await?;
        let clone = app.run(&app.admin, pending["id"].as_u64().ok_or("pending id")?, json!({"parent_type":"book","parent_id":book_id})).await?;
        assert_eq!(clone["name"], "Start");
        let page = app.get(&app.admin, "/books/guide/page/next/export/zip", StatusCode::OK).await?;
        let pending = staged(&app, &app.admin, &page).await?;
        let clone = app.run(&app.admin, pending["id"].as_u64().ok_or("pending id")?, json!({"parent_type":"chapter","parent_id":clone["id"]})).await?;
        assert_eq!(clone["name"], "Next");
        assert_eq!(clone["editor"], "markdown");
        for (format, expected) in [("html", "Export theme marker"), ("markdown", "Bonjour"), ("plaintext", "Bonjour")] {
            let bytes = app.get(&app.admin, &format!("/books/guide/page/next/export/{format}"), StatusCode::OK).await?;
            let text = String::from_utf8(bytes)?;
            assert!(text.contains(expected), "{format}: {text}");
            if format == "html" {
                assert!(text.contains("Importations en attente") && text.contains("lang=\"fr-FR\""), "{text}");
            }
        }
        let pdf = app.get(&app.admin, "/books/guide/page/next/export/pdf", StatusCode::OK).await?;
        assert!(pdf.starts_with(b"%PDF-"));

        // Check the actual HTML supplied to the PDF engine for the localized,
        // themed request independently of the built-in renderer's font encoding.
        use std::os::unix::fs::PermissionsExt;
        let command = app.root.path().join("pdf-fixture");
        let captured = app.root.path().join("pdf-input.html");
        std::fs::write(&command, "#!/bin/sh\nset -eu\ncp \"$1\" \"$3\"\nprintf '%%PDF-1.7\\n' > \"$2\"\n")?;
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700))?;
        let command = format!("{} {{input_html_path}} {{output_pdf_path}} {}", command.display(), captured.display());
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", APP), ("APP_LANG", "fr"), ("APP_THEME", "test"),
            ("MAIL_DRIVER", "array"), ("CACHE_DRIVER", "array"), ("BCRYPT_ROUNDS", "4"),
            ("EXPORT_PDF_COMMAND", &command),
        ])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let services = Services::load(&config, app.root.path()).map_err(|error| error.to_string())?;
        app.router = web_router(WebApp::new(config, repo, services, app.root.path())?);
        app.get(&app.admin, "/books/guide/page/next/export/pdf", StatusCode::OK).await?;
        let pdf_html = std::fs::read_to_string(captured)?;
        assert!(pdf_html.contains("Export theme marker") && pdf_html.contains("Importations en attente"), "{pdf_html}");

        assert!(!page.is_empty());
        Ok(())
    }).await
}

#[tokio::test]
async fn import_routes_scope_pending_uploads_and_report_invalid_archives() -> Result {
    live(|f| {
        Box::pin(async move {
            let app = App::new(&f).await?;
            let (owner, _, _) = app
                .principal(&f, "owner", &[Permission::AccessApi, Permission::ContentImport])
                .await?;
            let (other, _, _) = app
                .principal(&f, "other", &[Permission::AccessApi, Permission::ContentImport])
                .await?;
            let (readonly, _, _) = app.principal(&f, "reader", &[Permission::AccessApi]).await?;
            let bytes = archive(&json!({"page":{"name":"Pending"}}), &[])?;
            let item = staged(&app, &owner, &bytes).await?;
            let path = format!("/api/imports/{}", item["id"]);
            for (method, route) in [
                (Method::GET, "/api/imports"),
                (Method::POST, "/api/imports"),
                (Method::GET, path.as_str()),
                (Method::POST, path.as_str()),
                (Method::DELETE, path.as_str()),
            ] {
                for (accept, status) in [
                    ("application/json", StatusCode::FORBIDDEN),
                    ("text/html", StatusCode::FOUND),
                ] {
                    let response = app
                        .router
                        .clone()
                        .oneshot(
                            Request::builder()
                                .method(method.clone())
                                .uri(format!("/wiki{route}"))
                                .header(header::AUTHORIZATION, &readonly.token)
                                .header(header::ACCEPT, accept)
                                .body(Body::empty())?,
                        )
                        .await?;
                    if status == StatusCode::FOUND {
                        assert_eq!(response.headers()[header::LOCATION], "/wiki/");
                    } else {
                        let value: Value = serde_json::from_slice(&body(response, route, status).await?)?;
                        assert!(value["error"].is_string());
                        continue;
                    }
                    assert_eq!(response.status(), status);
                }
            }
            let browser = app
                .router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/wiki/api/imports")
                        .header(header::COOKIE, &readonly.cookie)
                        .header(header::ACCEPT, "text/html")
                        .body(Body::empty())?,
                )
                .await?;
            assert_eq!(browser.status(), StatusCode::FOUND);
            assert_eq!(browser.headers()[header::LOCATION], "/wiki/");
            let home = String::from_utf8(app.get(&readonly, "/", StatusCode::OK).await?)?;
            assert!(home.contains("les droits pour accéder à cette page."), "{home}");

            let missing = app.request(&owner, &path, Method::POST, None).await?;
            let payload: Value =
                serde_json::from_slice(&body(missing, &path, StatusCode::UNPROCESSABLE_ENTITY).await?)?;
            assert!(payload["error"]["validation"]["parent_type"].is_array());
            assert!(payload["error"]["validation"]["parent_id"].is_array());
            assert_eq!(
                payload["error"]["validation"]["parent_type"][0],
                "parent type est un champ requis."
            );
            assert_eq!(
                payload["error"]["validation"]["parent_id"][0],
                "parent id est un champ requis."
            );
            app.get(&other, &path, StatusCode::NOT_FOUND).await?;
            app.get(&app.admin, &path, StatusCode::OK).await?;
            let listed: Value = serde_json::from_slice(
                &app.get(
                    &owner,
                    "/api/imports?count=1&sort=-id&filter[name]=Pending",
                    StatusCode::OK,
                )
                .await?,
            )?;
            assert_eq!(listed["total"], 1);
            assert_eq!(listed["data"][0]["id"], item["id"]);
            let listed: Value =
                serde_json::from_slice(&app.get(&other, "/api/imports", StatusCode::OK).await?)?;
            assert_eq!(listed["total"], 0);
            let web = String::from_utf8(app.get(&owner, "/import", StatusCode::OK).await?)?;
            assert!(web.contains("Pending") && web.contains("multipart/form-data"));
            assert_eq!(
                app.request(&readonly, "/import", Method::GET, None)
                    .await?
                    .status(),
                StatusCode::FOUND
            );
            let actor = f.repo.user_context(1).await?;
            let hidden = f
                .repo
                .create_book(
                    &actor,
                    &oxshelf_core::entities::ContainerInput {
                        name: "Hidden",
                        ..Default::default()
                    },
                )
                .await?;
            let absent = hidden.entity.key.id + 100_000;
            let response = |parent_id| {
                app.request(
                    &owner,
                    &path,
                    Method::POST,
                    Some((
                        "application/json",
                        json!({"parent_type":"book", "parent_id":parent_id})
                            .to_string()
                            .into_bytes(),
                    )),
                )
            };
            let hidden_api = body(
                response(hidden.entity.key.id).await?,
                &path,
                StatusCode::INTERNAL_SERVER_ERROR,
            )
            .await?;
            let missing_api = body(response(absent).await?, &path, StatusCode::INTERNAL_SERVER_ERROR).await?;
            assert_eq!(hidden_api, missing_api);
            let web_path = format!("/import/{}", item["id"]);
            for id in [hidden.entity.key.id, absent] {
                let response = app
                    .request(
                        &owner,
                        &web_path,
                        Method::POST,
                        Some((
                            "application/x-www-form-urlencoded",
                            format!("parent=book%3A{id}").into_bytes(),
                        )),
                    )
                    .await?;
                assert_eq!(response.status(), StatusCode::FOUND);
                let preview = String::from_utf8(app.get(&owner, &web_path, StatusCode::OK).await?)?;
                assert!(preview.contains("Parent book or chapter required for page import."));
            }
            let error = body(
                app.upload(&owner, "/api/imports", b"bad zip").await?,
                "invalid upload",
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await?;
            assert!(String::from_utf8(error)?.contains("[format]"));
            let response = app.upload(&owner, "/import", b"bad zip").await?;
            assert_eq!(response.status(), StatusCode::FOUND);
            assert!(
                String::from_utf8(app.get(&owner, "/import", StatusCode::OK).await?)?.contains("[format]")
            );
            let disk = app
                .root
                .path()
                .join("storage")
                .join(item["path"].as_str().ok_or("path")?);
            assert!(disk.exists());
            let response = app.request(&app.admin, &path, Method::DELETE, None).await?;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            assert!(!disk.exists());
            let response = app.upload(&owner, "/import", &bytes).await?;
            let uri = response.headers()[header::LOCATION]
                .to_str()?
                .trim_start_matches("/wiki")
                .to_owned();
            assert_eq!(
                app.request(&owner, &uri, Method::DELETE, None).await?.status(),
                StatusCode::FOUND
            );
            app.get(&owner, &uri, StatusCode::NOT_FOUND).await?;
            let docs: Value =
                serde_json::from_slice(&app.get(&app.admin, "/api/docs.json", StatusCode::OK).await?)?;
            assert_eq!(docs["imports"].as_array().ok_or("import docs")?.len(), 5);
            Ok(())
        })
    })
    .await
}

#[tokio::test]
async fn import_permissions_distinguish_cover_from_page_images_and_roll_back() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let (creator, _, _) = app
            .principal(
                &f,
                "creator",
                &[
                    Permission::AccessApi,
                    Permission::ContentImport,
                    Permission::BookCreateAll,
                    Permission::BookViewAll,
                    Permission::PageCreateOwn,
                    Permission::PageViewOwn,
                ],
            )
            .await?;
        let image = laravel_rust_image::Image::create(16, 16)?.to_png()?.into_bytes();
        let cover = archive(
            &json!({"book":{"name":"Only cover","cover":"cover.png"}}),
            &[("files/cover.png", &image)],
        )?;
        let pending = staged(&app, &creator, &cover).await?;
        let book = app
            .run(&creator, pending["id"].as_u64().ok_or("pending id")?, json!({}))
            .await?;
        assert_eq!(book["name"], "Only cover");
        let with_image = archive(
            &json!({"book":{"name":"Needs image permission","pages":[
                {"name":"With image","images":[{"name":"A","type":"gallery","file":"a.png"}]}
            ]}}),
            &[("files/a.png", &image)],
        )?;
        let pending = staged(&app, &creator, &with_image).await?;
        let path = format!("/api/imports/{}", pending["id"]);
        let response = app
            .request(
                &creator,
                &path,
                Method::POST,
                Some(("application/json", b"{}".to_vec())),
            )
            .await?;
        let failure = String::from_utf8(body(response, &path, StatusCode::INTERNAL_SERVER_ERROR).await?)?;
        assert!(failure.contains("images"), "{failure}");
        let entities = f.table("entities");
        let count = sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {entities} WHERE name=?"
        )))
        .bind("Needs image permission")
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(count, 0);
        app.get(&creator, &path, StatusCode::OK).await?;

        // First image is stored before the second fails actual raster decoding.
        let broken_image = &image[..32];
        let broken = archive(
            &json!({"book":{"name":"Broken import","pages":[
                {"name":"With images","images":[
                    {"name":"Valid","type":"gallery","file":"a.png"},
                    {"name":"Broken","type":"gallery","file":"b.png"}
                ]}
            ]}}),
            &[("files/a.png", image.as_slice()), ("files/b.png", broken_image)],
        )?;
        let pending = staged(&app, &app.admin, &broken).await?;
        let path = format!("/api/imports/{}", pending["id"]);
        let images = f.table("images");
        let before = sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!("SELECT COUNT(*) FROM {images}")))
            .fetch_one(&f.pool)
            .await?;
        let response = app
            .request(
                &app.admin,
                &path,
                Method::POST,
                Some(("application/json", b"{}".to_vec())),
            )
            .await?;
        body(response, &path, StatusCode::INTERNAL_SERVER_ERROR).await?;
        let after = sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!("SELECT COUNT(*) FROM {images}")))
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(before, after);
        let count = sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {entities} WHERE name=?"
        )))
        .bind("Broken import")
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(count, 0);
        let audit = f.table("activities");
        let done: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {audit} WHERE loggable_id=? AND type IN ('import_delete','import_run')"
        )))
        .bind(pending["id"].as_u64().ok_or("pending")?)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(done, 0);

        let gallery = app.root.path().join("storage/uploads/images/gallery");
        assert_eq!(files_under(&gallery)?, 0);
        app.get(&app.admin, &path, StatusCode::OK).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn visual_revision_diff_filters_legacy_html() -> Result {
    use oxshelf_core::{entities::ContainerInput, revisions::PageInput};
    live(|f| async move {
        let app = App::new(&f).await?;
        let actor = f.repo.user_context(1).await?;
        let book = f.repo.create_book(&actor, &ContainerInput { name: "Manual", ..Default::default() }).await?;
        let page = f.repo.create_page(&actor, book.entity.key.id, None, &PageInput {
            name: Some("Steps"), html: Some("<p>Some old words.</p>"), ..Default::default()
        }).await?;
        let id = page.entity.key.id;
        f.repo.update_page(&actor, id, &PageInput { html: Some("<p>Some new words.</p>"), ..Default::default() }).await?;
        let revision = f.repo.list_revisions(&actor, id).await?.first().ok_or("revision")?.id;
        let table = f.table("page_revisions");
        sqlx::query(AssertSqlSafe(format!("UPDATE {table} SET html=? WHERE id=?")))
            .bind("<p onclick='legacy_event_handler()'>Some new words.</p><script>legacy_script_body()</script>")
            .bind(revision).execute(&f.pool).await?;
        let diff = String::from_utf8(app.get(&app.admin, &format!("/books/manual/page/steps/revisions/{revision}/changes"), StatusCode::OK).await?)?;
        assert!(diff.contains("<ins class=\"diff") && diff.contains("<del class=\"diff"), "{diff}");
        assert!(!diff.contains("legacy_event_handler") && !diff.contains("legacy_script_body"), "{diff}");
        Ok(())
    }).await
}

#[tokio::test]
async fn invalid_zip_members_are_rejected_on_the_upload_route() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let page = json!({"page":{"name":"A"}});
        let traversal = archive(&page, &[("files/../../escape", b"no")])?;
        let multiple = archive(&json!({"page":{"name":"A"},"chapter":{"name":"B"}}), &[])?;
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("data.json", zip::write::SimpleFileOptions::default())?;
        serde_json::to_writer(&mut zip, &page)?;
        zip.add_symlink(
            "files/link",
            "data.json",
            zip::write::SimpleFileOptions::default(),
        )?;
        let symlink = zip.finish()?.into_inner();
        for bytes in [traversal, multiple, symlink] {
            body(
                app.upload(&app.admin, "/api/imports", &bytes).await?,
                "invalid ZIP",
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn delete_commit_failure_retains_the_archive_and_pending_row() -> Result {
    use oxshelf_core::{
        activity::{ActivityDispatcher, ActivityEvent, DispatchFuture},
        exports::ImportRepo,
        media::MediaStorage,
        repository::Repository,
    };
    struct KillDelete(sqlx::MySqlPool);
    impl ActivityDispatcher for KillDelete {
        fn enqueue<'a>(
            &'a self,
            _: &'a Repository,
            db: &'a mut oxshelf_core::db::DbConn,
            event: &'a ActivityEvent,
        ) -> DispatchFuture<'a> {
            Box::pin(async move {
                if event.record.event.as_str() == "import_delete" {
                    let connection: u64 = oxshelf_core::db::query_scalar("SELECT CONNECTION_ID()")
                        .fetch_one(db)
                        .await?;
                    sqlx::query(AssertSqlSafe(format!("KILL CONNECTION {connection}")))
                        .execute(&self.0)
                        .await?;
                }
                Ok(())
            })
        }
    }
    live(|f| async move {
        let root = tempfile::tempdir()?;
        let config = OxShelfConfig::from_pairs([("APP_URL", APP)])?;
        let storage = MediaStorage::new(&config, root.path())?;
        let actor = f.repo.user_context(1).await?;
        let repo = f
            .repo
            .clone()
            .with_activity_dispatcher(KillDelete(f.pool.clone()));
        let imports = ImportRepo::new(&repo, &storage, 1_000_000);
        let pending = imports
            .store(&actor, archive(&json!({"book":{"name":"Held"}}), &[])?)
            .await?;
        let file = root.path().join("storage").join(&pending.path);
        assert!(imports.delete(&actor, pending.id).await.is_err());
        assert!(file.is_file());
        assert_eq!(imports.find(&actor, pending.id).await?.name, "Held");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn configured_zip_budget_accepts_large_data_json() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let pages: Vec<_> = (0..12).map(|id| json!({"name":format!("Page {id}"),"html":"<p>Text</p>","unused_metadata":"x".repeat(750_000)})).collect();
        let data = json!({"book":{"name":"Large model","pages":pages}});
        assert!(serde_json::to_vec(&data)?.len() > 8_000_000);
        let bytes = archive(&data, &[])?;
        let pending = staged(&app, &app.admin, &bytes).await?;
        let book = app.run(&app.admin, pending["id"].as_u64().ok_or("pending")?, json!({})).await?;
        assert_eq!(book["name"], "Large model");
        Ok(())
    }).await
}

#[tokio::test]
async fn migrated_s3_imports_run_and_delete_with_durable_cleanup_retry() -> Result {
    use axum::{extract::State, response::IntoResponse};
    use oxshelf_core::{exports::ImportRepo, jobs::JobWorker, media::MediaStorage, ssr::SsrUrlValidator};
    use std::{
        collections::HashMap,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    type Objects = Arc<tokio::sync::Mutex<HashMap<String, Vec<u8>>>>;
    type Remote = (Objects, Arc<AtomicBool>);
    async fn remote(State((objects, fail)): State<Remote>, req: Request<Body>) -> Response<Body> {
        let path = req.uri().path().to_owned();
        let mut objects = objects.lock().await;
        match *req.method() {
            Method::HEAD | Method::GET => {
                let Some(bytes) = objects.get(&path) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                (
                    [
                        (header::ETAG, "\"fixture\""),
                        (header::CONTENT_LENGTH, &bytes.len().to_string()),
                    ],
                    if req.method() == Method::HEAD {
                        Vec::new()
                    } else {
                        bytes.clone()
                    },
                )
                    .into_response()
            }
            Method::DELETE if fail.load(Ordering::Relaxed) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            Method::DELETE => {
                objects.remove(&path);
                StatusCode::NO_CONTENT.into_response()
            }
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
    }
    live(|f| async move {
        let root = tempfile::tempdir()?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/s3", listener.local_addr()?);
        let objects = Objects::default();
        let fail = Arc::new(AtomicBool::new(true));
        let router = Router::new().fallback(remote).with_state((objects.clone(), fail.clone()));
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", APP), ("STORAGE_ATTACHMENT_TYPE", "s3"), ("MAIL_DRIVER", "array"),
            ("STORAGE_S3_ENDPOINT", &endpoint), ("STORAGE_S3_BUCKET", "mock-bucket"),
            ("STORAGE_S3_REGION", "test-region"), ("STORAGE_S3_KEY", "fixture-key"),
            ("STORAGE_S3_SECRET", "fixture-secret"),
        ])?;
        let disks = MediaStorage::new(&config, root.path())?;
        let imports = ImportRepo::new(&f.repo, &disks, 1_000_000);
        let actor = f.repo.user_context(1).await?;
        let table = f.table("imports");
        let jobs = f.table("jobs");
        for (index, run) in [(1, true), (2, false)] {
            let path = format!("uploads/files/imports/migrated-{index}.zip");
            let remote_path = format!("/s3/mock-bucket/{path}");
            let bytes = archive(&json!({"book":{"name":"Migrated"}}), &[])?;
            let len = bytes.len() as i32;
            objects.lock().await.insert(remote_path.clone(), bytes);
            let id = sqlx::query(AssertSqlSafe(format!("INSERT INTO {table} (name,type,size,path,metadata,created_by) VALUES ('Migrated','book',?,?,'{{}}',1)")))
                .bind(len).bind(&path).execute(&f.pool).await?.last_insert_id() as u32;
            if run {
                let created = imports.run(&actor, id, None, &config).await?;
                assert_eq!(created.attributes["name"], "Migrated");
                assert!(objects.lock().await.contains_key(&remote_path));
                let queued: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {jobs} WHERE payload LIKE '%import_cleanup%'")))
                    .fetch_one(&f.pool).await?;
                assert_eq!(queued, 1);
                fail.store(false, Ordering::Relaxed);
                let services = Services::load(&config, root.path()).map_err(|error| error.to_string())?;
                let validator = SsrUrlValidator::new("", false);
                let worker = JobWorker::new(&f.repo, &validator, services.mail.as_ref()).with_import_storage(&disks);
                assert!(worker.run_next().await?);
            } else {
                imports.delete(&actor, id).await?;
            }
            assert!(!objects.lock().await.contains_key(&remote_path));
            assert!(imports.find(&actor, id).await.is_err());
        }
        server.abort();
        Ok(())
    }).await
}

#[tokio::test]
async fn importing_a_loose_page_runs_the_destination_sort_rule() -> Result {
    use oxshelf_core::{entities::ContainerInput, revisions::PageInput, sorting::SortRules};
    live(|f| async move {
        let app = App::new(&f).await?;
        let actor = f.repo.user_context(1).await?;
        let rule = SortRules::new(&f.repo)
            .save(&actor, None, "Alphabetical", "name_asc")
            .await?;
        let book = f
            .repo
            .create_book(
                &actor,
                &ContainerInput {
                    name: "Sorted guide",
                    sort_rule_id: Some(rule),
                    ..Default::default()
                },
            )
            .await?;
        let id = book.entity.key.id;
        f.repo
            .create_page(
                &actor,
                id,
                None,
                &PageInput {
                    name: Some("Zulu"),
                    ..Default::default()
                },
            )
            .await?;
        let bytes = archive(&json!({"page":{"name":"Alpha","markdown":"Markdown body"}}), &[])?;
        let pending = staged(&app, &app.admin, &bytes).await?;
        let page = app
            .run(
                &app.admin,
                pending["id"].as_u64().ok_or("pending")?,
                json!({"parent_type":"book","parent_id":id}),
            )
            .await?;
        assert_eq!(page["editor"], "markdown");
        assert_eq!(page["priority"], 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn localized_zip_validation_reports_both_overlong_display_names() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let png = laravel_rust_image::Image::create(6, 6)?.to_png()?.into_bytes();
        let data = json!({"page":{"name":"Page","id":"bad","tags":"not an array",
            "attachments":[{"name":format!("{} ", "a".repeat(191)),"link":"https://example.test/"}],
            "images":[{"name":format!(" {} ", "é".repeat(190)),"type":"gallery","file":"photo.png"}]}});
        let bytes = archive(&data, &[("files/photo.png", &png)])?;
        let response = app.upload(&app.admin, "/api/imports", &bytes).await?;
        let payload: Value =
            serde_json::from_slice(&body(response, "validation", StatusCode::UNPROCESSABLE_ENTITY).await?)?;
        let message = payload["message"].as_str().ok_or("message")?;
        for key in [
            "[page.attachments.0.name]",
            "[page.images.0.name]",
            "[page.id]",
            "[page.tags]",
        ] {
            assert!(message.contains(key), "{message}");
        }
        assert!(
            message.contains("191 caractères") && message.contains("entier") && message.contains("tableau"),
            "{message}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn preview_preserves_bookstack_tie_order_and_long_cover_name_imports() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let basename = "é".repeat(190);
        let path = format!("files/nested/{basename}");
        let png = laravel_rust_image::Image::create(6, 6)?.to_png()?.into_bytes();
        let data = json!({"book":{"name":"Ordering fixture","cover":format!("nested/{basename}"),
        "pages":[{"name":"Loose first"}],
        "chapters":[{"name":"Chapter second","priority":0,"pages":[
            {"name":"Chapter archive first","priority":10},
            {"name":"Chapter archive second","priority":1}
        ]}]}});
        let bytes = archive(&data, &[(&path, &png)])?;
        let pending = staged(&app, &app.admin, &bytes).await?;
        let id = pending["id"].as_u64().ok_or("pending")?;
        let preview = String::from_utf8(
            app.get(&app.admin, &format!("/import/{id}"), StatusCode::OK)
                .await?,
        )?;
        let positions = [
            "Loose first",
            "Chapter second",
            "Chapter archive first",
            "Chapter archive second",
        ]
        .map(|name| preview.find(name).ok_or("missing preview item"));
        let [loose, chapter, first, second] = positions;
        assert!(loose? < chapter? && first? < second?);
        let book = app.run(&app.admin, id, json!({})).await?;
        let images = f.table("images");
        let name: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT name FROM {images} WHERE type='cover_book' AND uploaded_to=?"
        )))
        .bind(book["id"].as_u64().ok_or("book")?)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(name, format!("{}.png", "é".repeat(187)));
        assert_eq!(name.chars().count(), 191);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn public_guest_session_api_import_denial_flashes_error() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let settings = f.table("settings");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {settings} (setting_key, value, type) VALUES ('app-public', 'true', 'string') \
             ON DUPLICATE KEY UPDATE value = 'true', type = 'string'"
        )))
        .execute(&f.pool)
        .await?;
        let roles = f.table("roles");
        let perms = f.table("role_permissions");
        let joins = f.table("permission_role");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT IGNORE INTO {joins} (permission_id, role_id) \
             SELECT p.id, r.id FROM {perms} p CROSS JOIN {roles} r \
             WHERE p.name = 'access-api' AND r.system_name = 'public'"
        )))
        .execute(&f.pool)
        .await?;
        let landing = app
            .router
            .clone()
            .oneshot(Request::builder().uri("/wiki/").body(Body::empty())?)
            .await?;
        assert_eq!(landing.status(), StatusCode::OK);
        let guest_cookie = landing
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find_map(|raw| {
                raw.split(';')
                    .next()
                    .filter(|pair| pair.starts_with("oxshelf_session="))
            })
            .ok_or("missing guest session cookie")?
            .to_owned();
        let denied = app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/wiki/api/imports")
                    .header(header::COOKIE, &guest_cookie)
                    .header(header::ACCEPT, "text/html")
                    .header(header::ACCEPT_LANGUAGE, "fr")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(denied.status(), StatusCode::FOUND);
        assert_eq!(denied.headers()[header::LOCATION], "/wiki/");
        let redirected = app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/wiki/")
                    .header(header::COOKIE, &guest_cookie)
                    .header(header::ACCEPT_LANGUAGE, "fr")
                    .body(Body::empty())?,
            )
            .await?;
        let html = String::from_utf8(body(redirected, "guest-home", StatusCode::OK).await?)?;
        assert!(html.contains("les droits pour accéder à cette page."), "{html}");
        Ok(())
    })
    .await
}
