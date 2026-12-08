//! Exercises M3a's 37 routes against a real MariaDB-backed mounted router.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, Response, StatusCode, header},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use common::{Fixture, Result, live};
use laravel_rust_image::Image;
use oxshelf::{Services, WebApp, web_router};
use oxshelf_core::{
    api_tokens::ApiTokenRepo,
    config::OxShelfConfig,
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    roles::RoleInput,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::{Value, json};
use std::path::Path;
use tower::ServiceExt;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const APP: &str = "https://example.test/wiki";

struct App {
    router: Router,
    token: String,
    _root: tempfile::TempDir,
}

impl App {
    async fn new(f: &Fixture) -> Result<Self> {
        let root = tempfile::tempdir()?;
        for dir in ["resources/views", "resources/icons", "lang"] {
            copy(&Path::new(ROOT).join(dir), &root.path().join(dir))?;
        }
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", APP),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
            ("BCRYPT_ROUNDS", "4"),
            ("STORAGE_TYPE", "local_secure_restricted"),
        ])?;
        let services = Services::load(&config, root.path()).map_err(|error| error.to_string())?;
        let repo = f.repo.clone().with_auth_options(&config);
        let token = token(f, 1).await?;
        let router = web_router(WebApp::new(config, repo, services, root.path())?);
        Ok(Self {
            router,
            token,
            _root: root,
        })
    }

    async fn request(
        &self,
        token: &str,
        method: Method,
        path: &str,
        payload: Option<(&str, Vec<u8>)>,
    ) -> Result<Response<Body>> {
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/wiki/api/{path}"))
            .header(header::AUTHORIZATION, token);
        let body = if let Some((mime, bytes)) = payload {
            req = req.header(header::CONTENT_TYPE, mime);
            Body::from(bytes)
        } else {
            Body::empty()
        };
        Ok(self.router.clone().oneshot(req.body(body)?).await?)
    }

    async fn image_request(&self, method: Method, path: &str, range: &str) -> Result<Response<Body>> {
        let request = Request::builder()
            .method(method)
            .uri(format!("/wiki/api/{path}"))
            .header(header::AUTHORIZATION, &self.token)
            .header(header::RANGE, range)
            .body(Body::empty())?;
        Ok(self.router.clone().oneshot(request).await?)
    }

    fn image_path(&self, item: &Value) -> Result<std::path::PathBuf> {
        Ok(self
            ._root
            .path()
            .join("storage")
            .join(item["path"].as_str().ok_or("image path")?.trim_start_matches('/')))
    }

    async fn json(&self, method: Method, path: &str, value: Value, status: StatusCode) -> Result<Value> {
        self.as_json(&self.token, method, path, value, status).await
    }

    async fn as_json(
        &self,
        token: &str,
        method: Method,
        path: &str,
        value: Value,
        status: StatusCode,
    ) -> Result<Value> {
        let reply = self
            .request(
                token,
                method,
                path,
                (!value.is_null()).then(|| ("application/json", value.to_string().into_bytes())),
            )
            .await?;
        parse(reply, status, path).await
    }

    async fn upload(&self, path: &str, fields: &[(&str, &str)], part: (&str, &str, &[u8])) -> Result<Value> {
        self.upload_status(path, fields, part, OK).await
    }

    async fn upload_status(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        part: (&str, &str, &[u8]),
        status: StatusCode,
    ) -> Result<Value> {
        let mut data = Vec::new();
        for (name, value) in fields {
            data.extend(
                format!(
                    "--test-boundary\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .bytes(),
            );
        }
        let (name, filename, bytes) = part;
        data.extend(format!("--test-boundary\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n").bytes());
        data.extend(bytes);
        data.extend(b"\r\n--test-boundary--\r\n");
        parse(
            self.request(
                &self.token,
                Method::POST,
                path,
                Some(("multipart/form-data; boundary=test-boundary", data)),
            )
            .await?,
            status,
            path,
        )
        .await
    }
}

fn copy(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for item in std::fs::read_dir(src)? {
        let item = item?;
        let out = dest.join(item.file_name());
        if item.file_type()?.is_dir() {
            copy(&item.path(), &out)?;
        } else {
            std::fs::copy(item.path(), out)?;
        }
    }
    Ok(())
}

async fn token(f: &Fixture, user: u32) -> Result<String> {
    let repo = f.repo.clone().with_auth_options(&OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("BCRYPT_ROUNDS", "4"),
    ])?);
    let admin = repo.user_context(1).await?;
    let token = ApiTokenRepo::new(&repo)
        .create(&admin, user, "M3a test", None)
        .await?;
    Ok(format!("Token {}:{}", token.token.token_id, token.secret))
}

fn image_url_path(url: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("url", url)
        .finish();
    format!("image-gallery/url/data?{query}")
}

async fn parse(reply: Response<Body>, status: StatusCode, path: &str) -> Result<Value> {
    let actual = reply.status();
    let body = to_bytes(reply.into_body(), 1024 * 1024).await?;
    assert_eq!(actual, status, "{path}: {}", String::from_utf8_lossy(&body));
    if status == StatusCode::NO_CONTENT {
        assert!(body.is_empty());
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&body)?)
}

fn id(value: &Value) -> Result<u64> {
    value["id"].as_u64().ok_or_else(|| "missing id".into())
}

const BAD_REQUEST: StatusCode = StatusCode::BAD_REQUEST;
const FORBIDDEN: StatusCode = StatusCode::FORBIDDEN;
const INTERNAL_SERVER_ERROR: StatusCode = StatusCode::INTERNAL_SERVER_ERROR;
const METHOD_NOT_ALLOWED: StatusCode = StatusCode::METHOD_NOT_ALLOWED;
const NO_CONTENT: StatusCode = StatusCode::NO_CONTENT;
const NOT_FOUND: StatusCode = StatusCode::NOT_FOUND;
const OK: StatusCode = StatusCode::OK;
const UNPROCESSABLE_ENTITY: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;

#[tokio::test]
async fn shelf_book_chapter_and_page_routes() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let png = Image::create(1024, 512)?.to_png()?.into_bytes();
        let book = app
            .json(
                Method::POST,
                "books",
                json!({"name":"API book","description":"An API description"}),
                OK,
            )
            .await?;
        let book_id = id(&book)?;
        let other_id = id(&app
            .json(Method::POST, "books", json!({"name":"Destination book"}), OK)
            .await?)?;
        let book_path = format!("books/{book_id}");
        let shelf = app
            .upload(
                "shelves",
                &[
                    ("name", "An API shelf"),
                    ("books[]", &book_id.to_string()),
                    ("books[]", "99999999"),
                    ("tags[0][name]", "Topic"),
                    ("tags[0][value]", "API"),
                ],
                ("image", "cover.png", &png),
            )
            .await?;
        let shelf_path = format!("shelves/{}", id(&shelf)?);
        assert!(
            shelf["cover"]["url"]
                .as_str()
                .is_some_and(|url| url.starts_with(APP))
        );
        let chapter = app
            .json(
                Method::POST,
                "chapters",
                json!({"name":"API chapter","book_id":book_id,"priority":8}),
                OK,
            )
            .await?;
        let chapter_id = id(&chapter)?;
        let chapter_path = format!("chapters/{chapter_id}");
        assert_eq!(chapter["priority"], 8);
        let page = app
            .json(
                Method::POST,
                "pages",
                json!({
                    "chapter_id":chapter_id,"name":"API page","markdown":"# API heading","priority":13,
                    "changelog":"First revision","tags":[{"name":"Audience","value":"Developers"}],
                }),
                OK,
            )
            .await?;
        let page_id = id(&page)?;
        let page_path = format!("pages/{page_id}");
        assert_eq!(page["priority"], 13);
        assert_eq!(page["draft"], false);
        assert_eq!(page["revision_count"], 1);
        assert_eq!(page["editor"], "markdown");
        assert!(
            page["raw_html"]
                .as_str()
                .is_some_and(|html| html.contains("API heading"))
        );
        assert_eq!(page["owned_by"]["id"], 1);
        assert!(
            page["created_at"]
                .as_str()
                .is_some_and(|s| s.contains('T') && s.ends_with('Z'))
        );
        let direct = app
            .json(
                Method::POST,
                "pages",
                json!({"book_id":book_id,"name":"Direct page","html":"<p>Direct content</p>","priority":4}),
                OK,
            )
            .await?;
        for (path, identifier) in [
            ("shelves", id(&shelf)?),
            ("books", book_id),
            ("chapters", chapter_id),
            ("pages", page_id),
        ] {
            let listing = app
                .json(
                    Method::GET,
                    &format!("{path}?count=1&filter%5Bid%5D={identifier}&sort=-name"),
                    Value::Null,
                    OK,
                )
                .await?;
            assert_eq!(listing["total"], 1);
            assert_eq!(listing["data"][0]["id"], identifier);
            assert_eq!(listing["data"][0]["created_by"], 1);
            let paged = app
                .json(
                    Method::GET,
                    &format!("{path}?offset=1&filter%5Bid%5D={identifier}"),
                    Value::Null,
                    OK,
                )
                .await?;
            assert_eq!(paged, json!({"data":[],"total":1}));
        }
        let stored_cover = std::fs::read(app.image_path(&shelf["cover"])?)?;
        assert_eq!(u32::from_be_bytes(stored_cover[16..20].try_into()?), 512);
        assert_eq!(u32::from_be_bytes(stored_cover[20..24].try_into()?), 256);
        let shelf = app.json(Method::GET, &shelf_path, Value::Null, OK).await?;
        let original_book = &shelf["books"][0];
        assert_eq!(
            original_book,
            &json!({
                "id":book_id,"name":"API book","slug":"api-book","type":"book","description":"An API description",
                "image_id":Value::Null,"default_template_id":Value::Null,"sort_rule_id":Value::Null,
                "created_at":book["created_at"],"updated_at":book["updated_at"],
                "created_by":1,"updated_by":1,"owned_by":1
            })
        );
        assert_eq!(shelf["tags"][0]["name"], "Topic");
        let chapter = app.json(Method::GET, &chapter_path, Value::Null, OK).await?;
        assert_eq!(chapter["pages"][0]["id"], page_id);
        assert_eq!(chapter["created_by"]["id"], 1);
        let book = app.json(Method::GET, &book_path, Value::Null, OK).await?;
        assert_eq!(book["contents"][0]["id"], id(&direct)?);
        assert_eq!(book["contents"][0].get("chapter_id"), Some(&Value::Null));
        let direct_path = format!("pages/{}", id(&direct)?);
        let direct_read = app.json(Method::GET, &direct_path, Value::Null, OK).await?;
        assert_eq!(direct_read.get("chapter_id"), Some(&Value::Null));
        let direct_list = app
            .json(
                Method::GET,
                &format!("pages?filter%5Bid%5D={}", id(&direct)?),
                Value::Null,
                OK,
            )
            .await?;
        assert_eq!(direct_list["data"][0].get("chapter_id"), Some(&Value::Null));
        assert_eq!(book["contents"][1]["pages"][0]["id"], page_id);
        assert_eq!(book["shelves"][0]["name"], "An API shelf");
        let page = app.json(Method::GET, &page_path, Value::Null, OK).await?;
        assert_eq!(page["comments"], json!({"active":[],"archived":[]}));
        assert_eq!(page["tags"][0]["value"], "Developers");
        let direct_id = id(&direct)?;
        let pages = f.table("entity_page_data");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {pages} SET template=1 WHERE page_id=?"
        )))
        .bind(direct_id)
        .execute(&f.pool)
        .await?;
        let source = format!("<p>{{{{@{direct_id}}}}}</p>");
        let expanded = app
            .json(Method::PUT, &page_path, json!({"html":source}), OK)
            .await?;
        assert_eq!(expanded["raw_html"], source);
        assert!(
            expanded["html"]
                .as_str()
                .is_some_and(|html| html.contains("Direct content"))
        );
        let templated = app
            .json(
                Method::PUT,
                &book_path,
                json!({"default_template_id":direct_id}),
                OK,
            )
            .await?;
        assert_eq!(templated["default_template_id"], direct_id);

        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {pages} SET template=0 WHERE page_id=?"
        )))
        .bind(direct_id)
        .execute(&f.pool)
        .await?;
        let unchanged = app
            .json(
                Method::PUT,
                &book_path,
                json!({"default_template_id":direct_id}),
                OK,
            )
            .await?;
        assert_eq!(unchanged["default_template_id"], direct_id);
        let updated = app
            .upload(
                &book_path,
                &[("_method", "PUT"), ("name", "Renamed book")],
                ("image", "cover.png", &png),
            )
            .await?;
        assert!(updated["cover"].is_object());
        let updated = app
            .json(Method::PUT, &book_path, json!({"image":null}), OK)
            .await?;
        assert!(updated["cover"].is_null());
        let invalid = app
            .json(
                Method::PUT,
                &book_path,
                json!({"default_template_id":page_id,"description":"Still saved"}),
                OK,
            )
            .await?;
        assert!(invalid["default_template_id"].is_null());
        assert_eq!(invalid["description"], "Still saved");
        let shelf = app
            .json(Method::PUT, &shelf_path, json!({"books":[],"image":null}), OK)
            .await?;
        assert!(shelf["cover"].is_null());
        assert_eq!(
            app.json(Method::GET, &shelf_path, Value::Null, OK).await?["books"],
            json!([])
        );
        let chapter = app
            .json(Method::PUT, &chapter_path, json!({"book_id":other_id}), OK)
            .await?;
        assert_eq!(chapter["book_id"], other_id);
        assert_eq!(chapter["priority"], 8);
        let page = app
            .json(
                Method::PUT,
                &page_path,
                json!({"book_id":book_id,"priority":30,"html":"<p>Updated</p>"}),
                OK,
            )
            .await?;
        assert_eq!(page["book_id"], book_id);
        assert_eq!(page.get("chapter_id"), Some(&Value::Null));
        assert_eq!(page["editor"], "wysiwyg");
        assert_eq!(page["priority"], 30);
        assert_eq!(page["markdown"], "");

        let settings = SettingsRepo::new(&f.repo);
        settings.set("app-homepage-type", &json!("page")).await?;
        settings
            .set("app-homepage", &json!(format!("{page_id}:api-page")))
            .await?;
        app.json(Method::DELETE, &page_path, Value::Null, INTERNAL_SERVER_ERROR)
            .await?;
        settings.set("app-homepage-type", &json!("default")).await?;
        for path in [&page_path, &chapter_path, &book_path, &shelf_path] {
            app.json(Method::DELETE, path, Value::Null, NO_CONTENT).await?;
            app.json(Method::GET, path, Value::Null, NOT_FOUND).await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn media_and_comment_routes() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let book = id(&app
            .json(Method::POST, "books", json!({"name":"Media book"}), OK)
            .await?)?;
        let make_page = |name| json!({"book_id":book,"name":name,"html":"<p>Media</p>"});
        let page = id(&app
            .json(Method::POST, "pages", make_page("Media page"), OK)
            .await?)?;
        let other = id(&app
            .json(Method::POST, "pages", make_page("Other media page"), OK)
            .await?)?;
        let attach = app
            .json(
                Method::POST,
                "attachments",
                json!({"name":"API Link","uploaded_to":page,"link":"https://example.test"}),
                OK,
            )
            .await?;
        let attach_id = id(&attach)?;
        let path = format!("attachments/{attach_id}");
        let read = app.json(Method::GET, &path, Value::Null, OK).await?;
        assert_eq!(read["content"], "https://example.test");
        assert_eq!(read["created_by"]["id"], 1);
        assert_eq!(
            read["links"]["markdown"],
            format!("[API Link]({APP}/attachments/{attach_id})")
        );
        let file = (0..35_821).map(|n| (n % 251) as u8).collect::<Vec<_>>();
        let updated = app
            .upload(
                &path,
                &[("_method", "PUT"), ("uploaded_to", &other.to_string())],
                ("file", "new.txt", &file),
            )
            .await?;
        assert_eq!(updated["uploaded_to"], other);
        assert_eq!(updated["name"], "new.txt");
        let read = app.json(Method::GET, &path, Value::Null, OK).await?;
        assert_eq!(
            STANDARD.decode(read["content"].as_str().ok_or("file data")?)?,
            file
        );
        let attachments = f.table("attachments");
        let stored_path: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT path FROM {attachments} WHERE id=?")))
            .bind(attach_id).fetch_one(&f.pool).await?;
        let streaming = app.request(&app.token, Method::GET, &path, None).await?;
        let disk_path = app._root.path().join("storage").join(stored_path);
        std::fs::OpenOptions::new().write(true).open(disk_path)?.set_len(13_000)?;
        assert!(to_bytes(streaming.into_body(), 1024 * 1024).await.is_err());
        let rows = app
            .json(
                Method::GET,
                &format!("attachments?filter%5Buploaded_to%5D={other}"),
                Value::Null,
                OK,
            )
            .await?;
        assert_eq!(rows["total"], 1);
        assert_eq!(rows["data"][0]["created_by"], 1);
        app.json(Method::DELETE, &path, Value::Null, NO_CONTENT).await?;

        let png = Image::create(30, 18)?.to_png()?.into_bytes();
        let gallery = app.upload("image-gallery", &[
            ("type", "gallery"), ("uploaded_to", &page.to_string()), ("name", "Diag[ram] & print"),
        ], ("image", "diagram.png", &png)).await?;
        let drawio = app.upload("image-gallery", &[
            ("type", "drawio"), ("uploaded_to", &page.to_string()),
        ], ("image", "diagram.png", &png)).await?;
        app.upload_status(
            "image-gallery",
            &[("type", "drawio"), ("uploaded_to", &page.to_string())],
            ("image", "drawing.jpg", &png),
            UNPROCESSABLE_ENTITY,
        ).await?;
        for (uploaded, kind) in [(&gallery, "gallery"), (&drawio, "drawio")] {
            let image = id(uploaded)?;
            let path = format!("image-gallery/{image}");
            let read = app.json(Method::GET, &path, Value::Null, OK).await?;
            assert_eq!(uploaded, &read);
            assert_eq!(read["type"], kind);
            assert_eq!(read["created_by"]["id"], 1);
            let timestamp = read["created_at"].as_str().ok_or("timestamp")?;
            assert_eq!(timestamp.len(), 27);
            assert!(timestamp.ends_with(".000000Z"));
            let url = read["url"].as_str().ok_or("image URL")?;
            let display = read["thumbs"]["display"].as_str().ok_or("display thumbnail URL")?;
            let thumb = read["thumbs"]["gallery"].as_str().ok_or("gallery thumbnail URL")?;
            assert!(display.contains("/scaled-1680-/"));
            assert!(thumb.contains("/thumbs-150-150/"));
            let content = if kind == "drawio" {
                assert_eq!(read["name"], "diagram.png");
                let html = format!(r#"<div drawio-diagram="{image}"><img src="{url}"></div>"#);
                json!({"html":html,"markdown":html})
            } else {
                json!({
                    "html":format!(r#"<a href="{url}" target="_blank"><img src="{display}" alt="Diag[ram] &amp; print"></a>"#),
                    "markdown":format!("![Diagram & print]({display})")
                })
            };
            assert_eq!(read["content"], content);

            let raw_path = format!("{path}/data");
            let url_path = image_url_path(url);
            for route in [&raw_path, &url_path] {
                let raw = app.request(&app.token, Method::GET, route, None).await?;
                assert_eq!(raw.status(), OK);
                assert_eq!(raw.headers()[header::CONTENT_TYPE], "image/png");
                assert_eq!(raw.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
                assert_eq!(raw.headers()[header::ACCEPT_RANGES], "bytes");
                assert_eq!(to_bytes(raw.into_body(), 1024 * 1024).await?.as_ref(), png);

                let raw = app.image_request(Method::GET, route, "bytes=1-7").await?;
                assert_eq!(raw.status(), StatusCode::PARTIAL_CONTENT);
                assert_eq!(raw.headers()[header::CONTENT_RANGE], format!("bytes 1-7/{}", png.len()));
                assert_eq!(to_bytes(raw.into_body(), 1024).await?.as_ref(), &png[1..8]);

                let raw = app.image_request(Method::GET, route, "bytes=999999-").await?;
                assert_eq!(raw.status(), StatusCode::RANGE_NOT_SATISFIABLE);
                assert_eq!(raw.headers()[header::CONTENT_RANGE], format!("bytes */{}", png.len()));
                assert!(to_bytes(raw.into_body(), 1024).await?.is_empty());

                let raw = app.image_request(Method::HEAD, route, "bytes=1-7").await?;
                assert_eq!(raw.status(), OK);
                assert_eq!(raw.headers()[header::CONTENT_LENGTH], png.len().to_string());
                assert!(to_bytes(raw.into_body(), 1024).await?.is_empty());
            }
            let thumb_route = image_url_path(thumb);
            let raw = app.image_request(Method::GET, &thumb_route, "bytes=-8").await?;
            assert_eq!(raw.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(raw.headers()[header::CONTENT_LENGTH], "8");

            // Reading metadata must still work when the original is gone.
            let file = app.image_path(&read)?;
            std::fs::remove_file(&file)?;
            assert_eq!(app.json(Method::GET, &path, Value::Null, OK).await?, read);
            std::fs::write(&file, b"not an image")?;
            let error = app.json(Method::GET, &raw_path, Value::Null, StatusCode::UNSUPPORTED_MEDIA_TYPE).await?;
            assert_eq!(error["error"]["message"], "Invalid non-image file type when streaming from storage.");
            let changed = Image::create(21, 16)?.to_png()?.into_bytes();
            let edited = app.upload(&path, &[("_method", "PUT"), ("name", "Renamed diagram")],
                ("image", "replacement.png", &changed)).await?;
            assert_eq!(edited["name"], "Renamed diagram");
            assert_eq!(edited["url"], url);
            assert_eq!(edited["thumbs"], read["thumbs"]);
            assert!(edited["content"]["html"].is_string());
            assert!(edited["content"]["markdown"].is_string());
            assert_eq!(std::fs::read(&file)?, changed);
        }
        // A failed PUT on a later rendition must roll earlier representations back.
        let original = app.image_path(&gallery)?;
        let folder = original.parent().ok_or("image directory")?;
        let filename = original.file_name().ok_or("image filename")?;
        let thumb = folder.join("thumbs-150-150").join(filename);
        let scaled = folder.join("scaled-1680-").join(filename);
        let original_bytes = std::fs::read(&original)?;
        let thumbnail_bytes = std::fs::read(&thumb)?;
        let scaled_bytes = std::fs::read(&scaled)?;
        std::fs::remove_file(&scaled)?;
        std::fs::create_dir(&scaled)?;
        let path = format!("image-gallery/{}", id(&gallery)?);
        app.upload_status(&path, &[("_method", "PUT"), ("name", "Must roll back")], ("image", "new.png", &png), NOT_FOUND).await?;
        assert_eq!(std::fs::read(&original)?, original_bytes);
        assert_eq!(std::fs::read(&thumb)?, thumbnail_bytes);
        assert_eq!(app.json(Method::GET, &path, Value::Null, OK).await?["name"], "Renamed diagram");
        std::fs::remove_dir(&scaled)?;
        std::fs::write(&scaled, scaled_bytes)?;

        let list = app.json(Method::GET, &format!("image-gallery?filter%5Buploaded_to%5D={page}"), Value::Null, OK).await?;
        assert_eq!(list["total"], 2);
        assert_eq!(list["data"][0]["type"], "gallery");
        assert_eq!(list["data"][1]["type"], "drawio");
        assert!(list["data"][0].get("thumbs").is_none());
        for item in [&gallery, &drawio] {
            let path = format!("image-gallery/{}", id(item)?);
            app.json(Method::DELETE, &path, Value::Null, NO_CONTENT).await?;
            let url_path = image_url_path(item["url"].as_str().ok_or("image URL")?);
            app.json(Method::GET, &url_path, Value::Null, NOT_FOUND).await?;
        }

        let root = app
            .json(
                Method::POST,
                "comments",
                json!({"page_id":page,"html":"<p>Root</p>"}),
                OK,
            )
            .await?;
        let root_path = format!("comments/{}", id(&root)?);
        let reply = app
            .json(
                Method::POST,
                "comments",
                json!({"page_id":page,"html":"<p>Reply</p>","reply_to":root["local_id"]}),
                OK,
            )
            .await?;
        let reply_path = format!("comments/{}", id(&reply)?);
        let list = app
            .json(
                Method::GET,
                &format!("comments?filter%5Bcommentable_id%5D={page}"),
                Value::Null,
                OK,
            )
            .await?;
        assert_eq!(list["total"], 2);
        assert!(list["data"][0].get("archived").is_none());
        let data = app.json(Method::GET, &root_path, Value::Null, OK).await?;
        assert_eq!(data["replies"][0]["html"], "<p>Reply</p>");
        assert_eq!(data["created_by"]["id"], 1);
        let data = app
            .json(
                Method::PUT,
                &root_path,
                json!({"html":"<p>Edited</p>","archived":true}),
                OK,
            )
            .await?;
        assert_eq!(data["archived"], true);
        app.json(
            Method::PUT,
            &reply_path,
            json!({"archived":true,"html":"Changed"}),
            BAD_REQUEST,
        )
        .await?;
        let read = app
            .json(Method::GET, &format!("pages/{page}"), Value::Null, OK)
            .await?;
        assert_eq!(
            read["comments"]["archived"][0]["comment"]["html"],
            "<p>Edited</p>"
        );
        assert_eq!(
            read["comments"]["archived"][0]["children"][0]["comment"]["html"],
            "<p>Reply</p>"
        );
        let unarchive = app.json(Method::PUT, &reply_path, json!({"archived":false}), BAD_REQUEST).await?;
        assert_eq!(unarchive["error"]["message"], "Only top-level comments can be un-archived.");
        SettingsRepo::new(&f.repo).set("app-disable-comments", &json!(true)).await?;
        let new = app.json(Method::POST, "comments", json!({"page_id":page,"html":"Still allowed"}), OK).await?;
        app.json(Method::PUT, &format!("comments/{}", id(&new)?), json!({"html":"Edited"}), OK).await?;
        app.json(Method::DELETE, &root_path, Value::Null, NO_CONTENT).await?;
        let reply = app.json(Method::GET, &reply_path, Value::Null, OK).await?;
        assert_eq!(reply["parent_id"], root["local_id"]);
        app.json(Method::DELETE, &reply_path, Value::Null, NO_CONTENT).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn permissions_validation_wrong_methods_and_drafts() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let empty = app
            .json(Method::POST, "pages", json!({}), UNPROCESSABLE_ENTITY)
            .await?;
        assert_eq!(
            empty["error"]["validation"]["book_id"][0],
            "The book id field is required when chapter id is not present."
        );
        assert_eq!(
            empty["error"]["validation"]["name"][0],
            "The name field is required."
        );
        let invalid = app
            .json(
                Method::POST,
                "attachments",
                json!({"name":"File","uploaded_to":1}),
                UNPROCESSABLE_ENTITY,
            )
            .await?;
        assert!(invalid["error"]["validation"]["link"].is_array());
        assert!(invalid["error"]["validation"]["file"].is_array());

        let admin = f.repo.user_context(1).await?;
        let role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "API View Only",
                    permissions: &[
                        Permission::AccessApi,
                        Permission::PageViewAll,
                        Permission::BookViewAll,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let user = f
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "API Viewer",
                    email: "api-viewer@example.test",
                    password: Some("test password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        let viewer = token(&f, user.id).await?;
        let book = id(&app
            .json(Method::POST, "books", json!({"name":"Draft book"}), OK)
            .await?)?;
        let draft = f.repo.create_draft_page(&admin, book, None).await?.entity.key.id;
        let page = id(&app
            .json(
                Method::POST,
                "pages",
                json!({"book_id":book,"name":"Published","html":"<p>Published</p>"}),
                OK,
            )
            .await?)?;
        let path = format!("pages/{page}");
        let listings = format!("pages?filter%5Bbook_id%5D={book}");
        let view = app.json(Method::GET, &listings, Value::Null, OK).await?;
        assert_eq!(view["total"], 2);
        let view = app
            .as_json(&viewer, Method::GET, &listings, Value::Null, OK)
            .await?;
        assert_eq!(view["total"], 1);
        app.as_json(
            &viewer,
            Method::GET,
            &format!("pages/{draft}"),
            Value::Null,
            NOT_FOUND,
        )
        .await?;
        app.as_json(
            &viewer,
            Method::PUT,
            &path,
            json!({"name":"Forbidden"}),
            FORBIDDEN,
        )
        .await?;
        app.as_json(&viewer, Method::POST, "image-gallery", json!({}), FORBIDDEN)
            .await?;
        app.as_json(
            &viewer,
            Method::POST,
            "comments",
            json!({"page_id":page,"html":"Forbidden"}),
            FORBIDDEN,
        )
        .await?;
        PermissionsUpdater::new(&f.repo)
            .update_entity_permissions(
                &admin,
                EntityKey::new(page, EntityType::Page),
                &[EntityPermissionRule {
                    role_id: role.id,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        app.as_json(&viewer, Method::GET, &path, Value::Null, NOT_FOUND)
            .await?;
        let hidden = app
            .as_json(&viewer, Method::GET, &listings, Value::Null, OK)
            .await?;
        assert_eq!(hidden["total"], 0);
        let wrong = app.request(&app.token, Method::PATCH, &path, None).await?;
        assert_eq!(wrong.headers()[header::ALLOW], "GET, HEAD, PUT, DELETE");
        let error = parse(wrong, METHOD_NOT_ALLOWED, &path).await?;
        assert_eq!(error["error"]["code"], 405);
        app.json(
            Method::GET,
            &format!("{path}/export/unknown"),
            Value::Null,
            NOT_FOUND,
        )
        .await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn child_access_without_book_access_and_move_prechecks() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Explicit child editor",
                    permissions: &[
                        Permission::AccessApi,
                        Permission::AttachmentCreateAll,
                        Permission::BookViewAll,
                        Permission::BookshelfViewAll,
                        Permission::BookshelfUpdateAll,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let user = f
            .repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Child editor",
                    email: "child-editor@example.test",
                    password: Some("test password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        let editor = token(&f, user.id).await?;
        let book = id(&app
            .json(Method::POST, "books", json!({"name":"Hidden parent"}), OK)
            .await?)?;
        let chapter = id(&app
            .json(
                Method::POST,
                "chapters",
                json!({"name":"Visible chapter","book_id":book}),
                OK,
            )
            .await?)?;
        let page = id(&app
            .json(
                Method::POST,
                "pages",
                json!({"name":"Visible page","chapter_id":chapter,"html":"<p>Text</p>"}),
                OK,
            )
            .await?)?;
        let other = id(&app
            .json(Method::POST, "books", json!({"name":"Other book"}), OK)
            .await?)?;
        let shelf = id(&app
            .json(
                Method::POST,
                "shelves",
                json!({"name":"Mixed shelf","books":[book,other]}),
                OK,
            )
            .await?)?;
        let perms = PermissionsUpdater::new(&f.repo);
        perms
            .update_entity_permissions(
                &admin,
                EntityKey::new(book, EntityType::Book),
                &[EntityPermissionRule {
                    role_id: role.id,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        for (kind, id) in [(EntityType::Chapter, chapter), (EntityType::Page, page)] {
            perms
                .update_entity_permissions(
                    &admin,
                    EntityKey::new(id, kind),
                    &[EntityPermissionRule {
                        role_id: role.id,
                        view: true,
                        create: kind == EntityType::Chapter,
                        update: true,
                        ..Default::default()
                    }],
                    None,
                )
                .await?;
        }
        app.as_json(
            &editor,
            Method::GET,
            &format!("books/{book}"),
            Value::Null,
            NOT_FOUND,
        )
        .await?;
        app.as_json(
            &editor,
            Method::PUT,
            &format!("shelves/{shelf}"),
            json!({"books":[other]}),
            OK,
        )
        .await?;
        let shelf = app
            .json(Method::GET, &format!("shelves/{shelf}"), Value::Null, OK)
            .await?;
        assert_eq!(shelf["books"][0]["id"], other);
        assert_eq!(shelf["books"][1]["id"], book);
        assert_eq!(shelf["books"][0]["type"], "book");
        assert!(shelf["books"][0].get("image_id").is_some());
        assert!(shelf["books"][0].get("default_template_id").is_some());
        assert!(shelf["books"][0].get("sort_rule_id").is_some());
        let editor_ctx = f.repo.user_context(user.id).await?;
        let hidden_draft = f
            .repo
            .create_draft_page(&editor_ctx, book, Some(chapter))
            .await?
            .entity
            .key
            .id;
        let hidden_attach = id(&app
            .as_json(
                &editor,
                Method::POST,
                "attachments",
                json!({"name":"Hidden book draft link","uploaded_to":hidden_draft,"link":"https://example.test/hidden"}),
                OK,
            )
            .await?)?;
        let attach_list = app
            .as_json(
                &editor,
                Method::GET,
                &format!("attachments?filter%5Bid%5D={hidden_attach}"),
                Value::Null,
                OK,
            )
            .await?;
        assert_eq!(attach_list["total"], 1);
        assert_eq!(attach_list["data"][0]["id"], hidden_attach);
        let attach_read = app
            .as_json(
                &editor,
                Method::GET,
                &format!("attachments/{hidden_attach}"),
                Value::Null,
                OK,
            )
            .await?;
        assert_eq!(attach_read["content"], "https://example.test/hidden");
        for (resource, id) in [("chapters", chapter), ("pages", page)] {
            let list = app
                .as_json(
                    &editor,
                    Method::GET,
                    &format!("{resource}?filter%5Bid%5D={id}"),
                    Value::Null,
                    OK,
                )
                .await?;
            assert_eq!(list["total"], 1);
            assert_eq!(list["data"][0]["book_slug"], "hidden-parent");
            let path = format!("{resource}/{id}");
            let read = app.as_json(&editor, Method::GET, &path, Value::Null, OK).await?;
            assert_eq!(read["book_slug"], "hidden-parent");
            let update = app
                .as_json(&editor, Method::PUT, &path, json!({"name":"Renamed child"}), OK)
                .await?;
            assert_eq!(update["name"], "Renamed child");
            assert_eq!(update["book_slug"], "hidden-parent");
            app.as_json(&editor, Method::PUT, &path, json!({"book_id":9999999}), FORBIDDEN)
                .await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn draft_editor_attachment_and_immediate_retention() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let book = id(&app
            .json(Method::POST, "books", json!({"name":"Drafts"}), OK)
            .await?)?;
        let draft = f.repo.create_draft_page(&admin, book, None).await?.entity.key.id;
        let pages = f.table("entity_page_data");
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {pages} SET editor='wysiwyg2024' WHERE page_id=?"
        )))
        .bind(draft)
        .execute(&f.pool)
        .await?;
        let content = app
            .json(Method::GET, &format!("books/{book}"), Value::Null, OK)
            .await?;
        assert_eq!(content["contents"][0]["id"], draft);
        assert_eq!(content["contents"][0]["draft"], true);
        let path = format!("pages/{draft}");
        let updated = app
            .json(
                Method::PUT,
                &path,
                json!({"name":"Editable draft","html":"<p>Draft content</p>"}),
                OK,
            )
            .await?;
        assert_eq!(updated["editor"], "wysiwyg2024");
        assert_eq!(updated["draft"], true);
        assert_eq!(updated["html"], "<p>Draft content</p>");
        for link in [
            "/books/drafts",
            "//example.test/manual.pdf",
            "mailto:docs@example.test",
            "sftp://example.test/a",
        ] {
            let attach = app
                .json(
                    Method::POST,
                    "attachments",
                    json!({"name":"Draft link","uploaded_to":draft,"link":link}),
                    OK,
                )
                .await?;
            let read = app
                .json(
                    Method::GET,
                    &format!("attachments/{}", id(&attach)?),
                    Value::Null,
                    OK,
                )
                .await?;
            assert_eq!(read["content"], link);
        }
        for link in [
            "javascript:alert(1)",
            "vbscript:bad",
            "file:///etc/hosts",
            "data:text/html,test",
            "///example.test/manual.pdf",
        ] {
            app.json(
                Method::POST,
                "attachments",
                json!({"name":"Invalid link","uploaded_to":draft,"link":link}),
                UNPROCESSABLE_ENTITY,
            )
            .await?;
        }
        let list = app
            .json(
                Method::GET,
                &format!("attachments?filter%5Buploaded_to%5D={draft}"),
                Value::Null,
                OK,
            )
            .await?;
        assert_eq!(list["total"], 4);

        SettingsRepo::new(&f.repo)
            .set("recycle-bin-lifetime", &json!(0))
            .await?;
        app.json(Method::DELETE, &path, Value::Null, NO_CONTENT).await?;
        let entities = f.table("entities");
        let remaining: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {entities} WHERE type='page' AND id=?"
        )))
        .bind(draft)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(remaining, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn large_page_read_and_deep_comment_tree() -> Result {
    live(|f| async move {
        let app = App::new(&f).await?;
        let book = id(&app.json(Method::POST, "books", json!({"name":"Import"}), OK).await?)?;
        let page = id(&app.json(Method::POST, "pages", json!({"name":"Imported page","book_id":book,"html":"<p>Initial</p>"}), OK).await?)?;
        let pages = f.table("entity_page_data");
        let large = format!("<p>Start</p><p>{}</p><script>forbidden()</script><p>End</p>", "a".repeat(1_100_000));
        sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE {pages} SET html=? WHERE page_id=?")))
            .bind(&large).bind(page).execute(&f.pool).await?;
        let path = format!("pages/{page}");
        let read = app.request(&app.token, Method::GET, &path, None).await?;
        assert_eq!(read.status(), OK);
        let read: Value = serde_json::from_slice(&to_bytes(read.into_body(), 4 * 1024 * 1024).await?)?;
        assert_eq!(read["raw_html"], large);
        let rendered = read["html"].as_str().ok_or("rendered HTML")?;
        assert!(rendered.starts_with("<p>Start</p>"));
        assert!(rendered.ends_with("<p>End</p>"));
        assert!(!rendered.contains("<script>"));

        let comments = f.table("comments");
        for local in 1_u32..=80 {
            sqlx::query(sqlx::AssertSqlSafe(format!("INSERT INTO {comments} (commentable_type,commentable_id,html,parent_id,local_id,created_by,updated_by,content_ref,archived,created_at,updated_at) VALUES ('page',?,'<p>Reply</p>',?,?,1,1,'',0,NOW(),NOW())")))
                .bind(page).bind((local > 1).then_some(local - 1)).bind(local).execute(&f.pool).await?;
        }
        let read = app.request(&app.token, Method::GET, &path, None).await?;
        assert_eq!(read.status(), OK);
        let bytes = to_bytes(read.into_body(), 4 * 1024 * 1024).await?;
        let text = std::str::from_utf8(&bytes)?;
        assert_eq!(text.matches("\"depth\":").count(), 80);
        assert!(text.contains("\"depth\":79"));
        Ok(())
    }).await
}
