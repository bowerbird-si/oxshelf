//! Live portability, import authorization, and visual revision regressions.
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

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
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
async fn portable_import_round_trips_book_chapter_and_page() -> Result {
    live(|f| async move {
        let mut app = App::new(&f).await?;
        let data = json!({"book":{"id":1,"name":"Guide", "tags":[{"name":"Book label","value":"on"}],
            "description_html":"<a href='[[bsexport:page:4]]'>Read it</a>","cover":"cover.png",
            "chapters":[{"id":2,"name":"Start","pages":[
                {"id":3,"name":"Opening","html":"<p><a href='[[bsexport:page:4]]'>Next</a> <a href='[[bsexport:attachment:9]]'>Notes</a><img src='[[bsexport:image:8]]' alt='Diagram'></p>","images":[{"id":8,"name":"Diagram","type":"gallery","file":"gallery.png"}],"tags":[{"name":"Label","value":"ok"}],
                "attachments":[{"id":9,"name":"Notes","file":"notes.txt"},{"id":10,"name":"Web","link":"https://example.org/"}]},
                {"id":4,"name":"Next","markdown":"# Bonjour"}
            ]}]}});
        let png = laravel_rust_image::Image::create(16, 16)?.to_png()?.into_bytes();
        let seed = archive(&data, &[("files/notes.txt", b"Notes payload"), ("files/cover.png", &png), ("files/gallery.png", &png)])?;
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
        let html = String::from_utf8(app.get(&app.admin, "/books/guide/page/opening", StatusCode::OK).await?)?;
        assert!(html.contains("/books/guide/page/next") && html.contains("/attachments/"), "{html}");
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
        assert!(validated.file(book.cover.as_deref().ok_or("cover")?).is_some());
        let opening = &book.chapters[0].pages[0];
        assert_eq!(opening.tags[0].value.as_deref(), Some("ok"));
        assert!(validated.file(&opening.images[0].file).is_some());
        assert_eq!(validated.file(opening.attachments[0].file.as_deref().ok_or("attachment filename")?), Some(b"Notes payload".as_slice()));
        assert_eq!(opening.attachments[1].link.as_deref(), Some("https://example.org/"));
        let chapter = app.get(&app.admin, "/books/guide/chapter/start/export/zip", StatusCode::OK).await?;
        let pending = staged(&app, &app.admin, &chapter).await?;
        let clone = app.run(&app.admin, pending["id"].as_u64().ok_or("pending id")?, json!({"parent_type":"book","parent_id":book_id})).await?;
        assert_eq!(clone["name"], "Start");
        let page = app.get(&app.admin, "/books/guide/page/next/export/zip", StatusCode::OK).await?;
        let pending = staged(&app, &app.admin, &page).await?;
        let clone = app.run(&app.admin, pending["id"].as_u64().ok_or("pending id")?, json!({"parent_type":"chapter","parent_id":clone["id"]})).await?;
        assert_eq!(clone["name"], "Next");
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
            app.get(&readonly, "/api/imports", StatusCode::FORBIDDEN).await?;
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
        assert!(failure.contains("permission"), "{failure}");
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
