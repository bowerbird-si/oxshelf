//! Routed M2c media requests, including a signature-validating S3 HTTP peer.

#[path = "../../oxshelf-core/tests/common/mod.rs"]
mod common;

use std::{collections::HashMap, path::Path, sync::Arc};

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use common::{Fixture, Result, live};
use hmac::{Hmac, KeyInit, Mac};
use laravel_rust_image::Image;
use oxshelf::{Services, WebApp, web_router};
use oxshelf_core::{
    config::OxShelfConfig,
    entities::ContainerInput,
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, PermissionsUpdater},
    revisions::PageInput,
    settings::SettingsRepo,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::AssertSqlSafe;
use tokio::sync::Mutex;
use tower::ServiceExt;

const SOURCE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MULTIPART: &str = "multipart/form-data; boundary=oxshelf-m2c";
const APP: &str = "https://example.test/wiki";
const FIXTURE_KEY: &str = "mock-access";
const FIXTURE_SECRET: &str = "mock-signing-fixture";

struct App {
    root: tempfile::TempDir,
    router: Router,
}

struct Reply(StatusCode, HeaderMap, Bytes);

impl Reply {
    fn status(&self, status: StatusCode) {
        assert_eq!(
            self.0,
            status,
            "{}",
            String::from_utf8_lossy(&self.2)
                .chars()
                .take(500)
                .collect::<String>()
        );
    }

    fn json(&self) -> Result<Value> {
        self.status(StatusCode::OK);
        Ok(serde_json::from_slice(&self.2)?)
    }

    fn text(&self) -> Result<&str> {
        Ok(std::str::from_utf8(&self.2)?)
    }
}

fn copy(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    for item in std::fs::read_dir(source)? {
        let item = item?;
        let path = target.join(item.file_name());
        if item.file_type()?.is_dir() {
            copy(&item.path(), &path)?;
        } else {
            std::fs::copy(item.path(), path)?;
        }
    }
    Ok(())
}

impl App {
    async fn new(fixture: &Fixture, options: &[(&str, &str)]) -> Result<Self> {
        let root = tempfile::tempdir()?;
        for dir in ["resources/views", "resources/icons", "lang"] {
            copy(&Path::new(SOURCE).join(dir), &root.path().join(dir))?;
        }
        let config = OxShelfConfig::from_pairs(
            [
                ("APP_URL", APP),
                ("MAIL_DRIVER", "array"),
                ("CACHE_DRIVER", "array"),
            ]
            .into_iter()
            .chain(options.iter().copied()),
        )?;
        let services = Services::load(&config, root.path()).map_err(|error| error.to_string())?;
        let table = fixture.table("users");
        sqlx::query(AssertSqlSafe(format!("UPDATE {table} SET password=? WHERE id=1")))
            .bind(bcrypt::hash("fixture-only password", 4)?)
            .execute(&fixture.pool)
            .await?;
        let admin = fixture
            .repo
            .session_user(1)
            .await?
            .ok_or("missing seeded admin")?;
        services.sessions.write(
            SESSION,
            &serde_json::to_vec(&json!({
                "csrf": TOKEN, "user_id": 1, "fingerprint": admin.session_fingerprint(TOKEN.as_bytes()),
                "flash": {}, "old": {}, "errors": {},
            }))?,
        )?;
        let router = web_router(WebApp::new(config, fixture.repo.clone(), services, root.path())?);
        Ok(Self { root, router })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        member: bool,
        headers: &[(&str, &str)],
        body: Body,
    ) -> Result<Reply> {
        let mut req = Request::builder().method(method).uri(format!("/wiki{path}"));
        if member {
            req = req
                .header(header::COOKIE, format!("oxshelf_session={SESSION}"))
                .header("X-CSRF-TOKEN", TOKEN);
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let (parts, body) = self.router.clone().oneshot(req.body(body)?).await?.into_parts();
        Ok(Reply(
            parts.status,
            parts.headers,
            to_bytes(body, 4 * 1024 * 1024).await?,
        ))
    }

    async fn get(&self, path: &str) -> Result<Reply> {
        self.request(Method::GET, path, true, &[], Body::empty()).await
    }

    async fn json(&self, method: Method, path: &str, data: Value) -> Result<Reply> {
        self.request(
            method,
            path,
            true,
            &[("content-type", "application/json")],
            Body::from(data.to_string()),
        )
        .await
    }

    async fn upload(&self, method: Method, path: &str, page: u64, name: &str, data: &[u8]) -> Result<Reply> {
        let mut body = format!(
            "--oxshelf-m2c\r\nContent-Disposition: form-data; name=\"uploaded_to\"\r\n\r\n{page}\r\n--oxshelf-m2c\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: text/html\r\n\r\n"
        ).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n--oxshelf-m2c--\r\n");
        self.request(
            method,
            path,
            true,
            &[("content-type", MULTIPART)],
            Body::from(body),
        )
        .await
    }
}

async fn page(fixture: &Fixture) -> Result<u64> {
    let admin = fixture.repo.user_context(1).await?;
    let book = fixture
        .repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Book",
                ..Default::default()
            },
        )
        .await?;
    let page = fixture
        .repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Page"),
                ..Default::default()
            },
        )
        .await?;
    Ok(page.entity.key.id)
}

#[tokio::test]
async fn secure_images_drawio_and_attachment_http_contract() -> Result {
    live(|f| async move {
        let page = page(&f).await?;
        let app = App::new(&f, &[("STORAGE_TYPE", "local_secure")]).await?;
        let png = Image::create(46, 22)?.to_png()?.into_bytes();
        let gallery = app.upload(Method::POST, "/images/gallery", page, "Photo.png", &png).await?.json()?;
        let image_id = gallery["id"].as_u64().ok_or("image id")?;
        let original = gallery["path"].as_str().ok_or("image path")?;
        assert!(app.root.path().join("storage").join(original.trim_start_matches('/')).is_file());
        assert!(!app.root.path().join("public").join(original.trim_start_matches('/')).exists());
        app.request(Method::GET, original, false, &[], Body::empty()).await?.status(StatusCode::FORBIDDEN);
        let image = app.get(original).await?;
        image.status(StatusCode::OK);
        assert_eq!(image.1[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(image.1[header::CONTENT_TYPE], "image/png");
        assert_eq!(&image.2[..], png);
        app.upload(Method::POST, "/images/gallery", page, "fake.png", b"<svg/>").await?.status(StatusCode::UNPROCESSABLE_ENTITY);
        app.upload(Method::POST, "/images/gallery", page, "fake.png", b"<!doctype html>").await?.status(StatusCode::UNPROCESSABLE_ENTITY);
        let list = app.get(&format!("/images/gallery?uploaded_to={page}&filter_type=page")).await?;
        list.status(StatusCode::OK);
        assert!(list.text()?.contains("Photo.png"));
        let page_data = f.table("entity_page_data");
        sqlx::query(AssertSqlSafe(format!("UPDATE {page_data} SET html=? WHERE page_id=?")))
            .bind(format!("<img src=\"{}\">", gallery["url"].as_str().ok_or("image URL")?))
            .bind(page).execute(&f.pool).await?;
        let edit = app.get(&format!("/images/edit/{image_id}?delete")).await?;
        edit.status(StatusCode::OK);
        assert!(edit.text()?.contains("image-manager-form-image-data"));
        assert!(edit.text()?.contains(&format!("/wiki/link/{page}")));
        app.json(Method::PUT, &format!("/images/{image_id}"), json!({"name":"Renamed photo"})).await?.status(StatusCode::OK);
        let replacement = Image::create(60, 35)?.to_png()?.into_bytes();
        app.upload(Method::PUT, &format!("/images/{image_id}/file"), page, "Replacement.png", &replacement).await?.status(StatusCode::OK);
        assert_eq!(&app.get(original).await?.2[..], replacement);
        let thumb = gallery["thumbs"]["gallery"].as_str().ok_or("gallery thumbnail")?.strip_prefix(APP).ok_or("thumbnail mount")?;
        std::fs::remove_file(app.root.path().join("storage").join(thumb.trim_start_matches('/')))?;
        app.json(Method::PUT, &format!("/images/{image_id}/rebuild-thumbnails"), json!({})).await?.status(StatusCode::OK);
        let rebuilt = app.get(thumb).await?;
        assert_eq!(Image::read(&rebuilt.2)?.dimensions(), (150, 150));
        app.json(Method::DELETE, &format!("/images/{image_id}"), json!({})).await?.status(StatusCode::OK);
        app.get(original).await?.status(StatusCode::NOT_FOUND);
        app.get(thumb).await?.status(StatusCode::NOT_FOUND);

        let drawing = app.json(Method::POST, "/images/drawio", json!({
            "image": format!("data:image/png;base64,{}", STANDARD.encode(&png)), "uploaded_to": page,
        })).await?.json()?;
        let drawing = format!("/images/drawio/base64/{}", drawing["id"].as_u64().ok_or("drawing id")?);
        assert_eq!(app.get(&drawing).await?.json()?["content"], STANDARD.encode(&png));
        let bad = app.json(Method::POST, "/images/drawio", json!({
            "image": "data:image/png;base64,PHN2Zy8+", "uploaded_to": page,
        })).await?;
        bad.status(StatusCode::UNPROCESSABLE_ENTITY);

        let mut file = b"<!doctype html>".to_vec();
        file.resize(8500, b'A');
        file.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let uploaded = app.upload(Method::POST, "/attachments/upload", page, "Café.html", &file).await?.json()?;
        let id = uploaded["id"].as_u64().ok_or("attachment id")?;
        let uri = format!("/attachments/{id}?open=true");
        let reply = app.request(Method::GET, &uri, true, &[("range", "bytes=8500-")], Body::empty()).await?;
        reply.status(StatusCode::PARTIAL_CONTENT);
        assert_eq!(&reply.2[..], &file[8500..]);
        assert_eq!(reply.1[header::CONTENT_TYPE], "application/octet-stream");
        assert_eq!(reply.1[header::CONTENT_DISPOSITION], "attachment; filename=\"Caf_.html\"; filename*=UTF-8''Caf%C3%A9.html");
        assert_eq!(reply.1[header::CONTENT_RANGE], "bytes 8500-8507/8508");
        assert_eq!(reply.1[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(reply.1[header::ACCEPT_RANGES], "bytes");
        let etag = reply.1[header::ETAG].to_str()?;
        let modified = reply.1[header::LAST_MODIFIED].to_str()?;
        for condition in [etag, modified] {
            let suffix = app.request(Method::GET, &uri, true, &[("range", "bytes=-4"), ("if-range", condition)], Body::empty()).await?;
            suffix.status(StatusCode::PARTIAL_CONTENT);
            assert_eq!(suffix.1[header::CONTENT_LENGTH], "4");
            assert_eq!(&suffix.2[..], &file[file.len() - 4..]);
        }
        let stale = app.request(Method::GET, &uri, true, &[("range", "bytes=5-10"), ("if-range", "\"other\"")], Body::empty()).await?;
        stale.status(StatusCode::OK);
        assert_eq!(&stale.2[..], &file);
        let out = app.request(Method::GET, &uri, true, &[("range", "bytes=9000-")], Body::empty()).await?;
        out.status(StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(out.1[header::CONTENT_RANGE], "bytes */8508");
        let head = app.request(Method::HEAD, &uri, true, &[("range", "bytes=5-8")], Body::empty()).await?;
        head.status(StatusCode::OK);
        assert_eq!(head.1[header::ETAG], etag);
        assert_eq!(head.1[header::CONTENT_LENGTH], "8508");
        assert!(head.2.is_empty());
        for url in ["javascript:alert(1)", "java\tscript:bad", "file:///etc/hosts", "data:text/html,test"] {
            app.json(Method::POST, "/attachments/link", json!({"uploaded_to":page,"name":"Bad","url":url})).await?
                .status(StatusCode::UNPROCESSABLE_ENTITY);
        }
        app.json(Method::POST, "/attachments/link", json!({
            "attachment_link_uploaded_to": page, "attachment_link_name": "External", "attachment_link_url": "https://example.test/docs",
        })).await?.status(StatusCode::OK);
        let table = f.table("attachments");
        let link: u32 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT id FROM {table} WHERE external=1"))).fetch_one(&f.pool).await?;
        assert_eq!(app.get(&format!("/attachments/{link}")).await?.1[header::LOCATION], "https://example.test/docs");
        app.get(&format!("/attachments/edit/{link}")).await?.status(StatusCode::OK);
        app.json(Method::PUT, &format!("/attachments/{link}"), json!({
            "attachment_edit_name": "Updated external", "attachment_edit_url": "https://example.test/new",
        })).await?.status(StatusCode::OK);
        app.json(Method::PUT, &format!("/attachments/sort/page/{page}"), json!({"order":[link,id]})).await?.status(StatusCode::OK);
        let list = app.get(&format!("/attachments/get/page/{page}")).await?;
        list.status(StatusCode::OK);
        assert!(list.text()?.find("Updated external").ok_or("link missing")? < list.text()?.find("Café.html").ok_or("file missing")?);
        app.upload(Method::POST, &format!("/attachments/upload/{id}"), page, "Picture.png", &png).await?.status(StatusCode::OK);
        let new = app.get(&uri).await?;
        assert!(new.1[header::CONTENT_DISPOSITION].to_str()?.starts_with("inline;"));

        let admin = f.repo.user_context(1).await?;
        PermissionsUpdater::new(&f.repo).update_entity_permissions(
            &admin, EntityKey::new(page, EntityType::Page),
            &[EntityPermissionRule { role_id: 4, ..Default::default() }], None,
        ).await?;
        SettingsRepo::new(&f.repo).set("app-public", &json!(true)).await?;
        app.request(Method::GET, &drawing, false, &[], Body::empty()).await?.status(StatusCode::NOT_FOUND);
        app.request(Method::GET, &uri, false, &[], Body::empty()).await?.status(StatusCode::NOT_FOUND);
        app.request(Method::GET, &format!("/attachments/get/page/{page}"), false, &[], Body::empty()).await?.status(StatusCode::NOT_FOUND);
        // Local secure gates on app-public, not on visibility of the owning page.
        let draw_path: String = sqlx::query_scalar(AssertSqlSafe(format!("SELECT path FROM {} WHERE type='drawio'", f.table("images"))))
            .fetch_one(&f.pool).await?;
        app.request(Method::GET, &draw_path, false, &[], Body::empty()).await?.status(StatusCode::OK);
        app.json(Method::DELETE, &format!("/attachments/{id}"), json!({})).await?.status(StatusCode::OK);
        app.get(&uri).await?.status(StatusCode::NOT_FOUND);
        Ok(())
    }).await
}

#[derive(Default)]
struct S3 {
    objects: HashMap<String, Bytes>,
    operations: Vec<(Method, String, String)>,
}

fn signature(method: &Method, uri: &str, host: &str, date: &str, digest: &str) -> Result<String> {
    fn hmac(key: &[u8], data: &str) -> Result<Vec<u8>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key)?;
        mac.update(data.as_bytes());
        Ok(mac.finalize().into_bytes().to_vec())
    }
    let day = date.get(..8).ok_or("short signing timestamp")?;
    let scope = format!("{day}/test-region/s3/aws4_request");
    let headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical = [
        method.as_str(),
        uri,
        "",
        &format!("host:{host}"),
        &format!("x-amz-content-sha256:{digest}"),
        &format!("x-amz-date:{date}"),
        "",
        headers,
        digest,
    ]
    .join("\n");
    let signed = format!(
        "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical.as_bytes()))
    );
    let mut key = format!("AWS4{FIXTURE_SECRET}").into_bytes();
    for field in [day, "test-region", "s3", "aws4_request"] {
        key = hmac(&key, field)?;
    }
    let signature = hmac(&key, &signed)?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    Ok(format!(
        "AWS4-HMAC-SHA256 Credential={FIXTURE_KEY}/{scope}, SignedHeaders={headers}, Signature={signature}"
    ))
}

async fn mock(State(s3): State<Arc<Mutex<S3>>>, req: Request) -> Response {
    async fn respond(s3: Arc<Mutex<S3>>, req: Request) -> Result<Response> {
        let (parts, body) = req.into_parts();
        let bytes = to_bytes(body, 1024 * 1024).await?;
        let uri = parts.uri.path();
        let h = |key| {
            parts
                .headers
                .get(key)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
        };
        let date = h("x-amz-date");
        let digest = h("x-amz-content-sha256");
        let auth = h("authorization");
        if date.len() != 16
            || !date.ends_with('Z')
            || digest != hex::encode(Sha256::digest(&bytes))
            || auth != signature(&parts.method, uri, h("host"), date, digest)?
        {
            return Ok(StatusCode::FORBIDDEN.into_response());
        }
        let mut s3 = s3.lock().await;
        s3.operations
            .push((parts.method.clone(), uri.into(), h("range").into()));
        let mut response = Response::builder();
        let body = match parts.method {
            Method::PUT => {
                s3.objects.insert(uri.into(), bytes);
                Body::empty()
            }
            Method::DELETE => {
                s3.objects.remove(uri);
                response = response.status(StatusCode::NO_CONTENT);
                Body::empty()
            }
            Method::GET | Method::HEAD => {
                let Some(bytes) = s3.objects.get(uri) else {
                    return Ok(StatusCode::NOT_FOUND.into_response());
                };
                let tag = format!("\"{}\"", hex::encode(Sha256::digest(bytes)));
                if !h("if-match").is_empty() && h("if-match") != tag {
                    return Ok(StatusCode::PRECONDITION_FAILED.into_response());
                }
                response = response
                    .header(header::ETAG, tag)
                    .header(header::LAST_MODIFIED, "Sun, 06 Nov 1994 08:49:37 GMT");
                if let Some((start, end)) = h("range").strip_prefix("bytes=").and_then(|s| s.split_once('-'))
                {
                    let start: usize = start.parse()?;
                    let end: usize = end.parse()?;
                    let data = bytes.get(start..=end).ok_or("invalid mock range")?;
                    response = response
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{}", bytes.len()),
                        )
                        .header(header::CONTENT_LENGTH, data.len());
                    Body::from(Bytes::copy_from_slice(data))
                } else {
                    response = response.header(header::CONTENT_LENGTH, bytes.len());
                    if parts.method == Method::HEAD {
                        Body::empty()
                    } else {
                        Body::from(bytes.clone())
                    }
                }
            }
            _ => return Ok(StatusCode::METHOD_NOT_ALLOWED.into_response()),
        };
        Ok(response.body(body)?)
    }
    respond(s3, req)
        .await
        .unwrap_or_else(|_| StatusCode::BAD_REQUEST.into_response())
}

#[tokio::test]
async fn s3_objects_are_signed_and_attachment_ranges_are_forwarded() -> Result {
    live(|f| async move {
        let page = page(&f).await?;
        let state = Arc::new(Mutex::new(S3::default()));
        let server = Router::new().fallback(mock).with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/s3", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, server).await });
        let app = App::new(
            &f,
            &[
                ("STORAGE_TYPE", "s3"),
                ("STORAGE_S3_ENDPOINT", &endpoint),
                ("STORAGE_S3_BUCKET", "mock-bucket"),
                ("STORAGE_S3_REGION", "test-region"),
                ("STORAGE_S3_KEY", FIXTURE_KEY),
                ("STORAGE_S3_SECRET", FIXTURE_SECRET),
                ("STORAGE_URL", "https://cdn.example.test/wiki"),
            ],
        )
        .await?;
        let png = Image::create(30, 30)?.to_png()?.into_bytes();
        let img = app
            .upload(Method::POST, "/images/gallery", page, "Object.png", &png)
            .await?
            .json()?;
        let image_path = img["path"].as_str().ok_or("image path")?;
        assert_eq!(img["url"], format!("https://cdn.example.test/wiki{image_path}"));
        assert_eq!(&app.get(image_path).await?.2[..], png);
        let image_key = format!("/s3/mock-bucket{image_path}");
        let stem = image_key.rsplit_once('/').ok_or("missing S3 image folder")?.0;
        assert!(image_key.starts_with("/s3/mock-bucket/uploads/images/gallery/"));
        assert!(image_key.ends_with("/object.png"));
        {
            let s3 = state.lock().await;
            assert_eq!(&s3.objects[&image_key][..], png);
            for variant in ["thumbs-150-150", "scaled-1680-"] {
                assert!(s3.objects.contains_key(&format!("{stem}/{variant}/object.png")));
            }
        }
        let data = b"GIF89atest attachment payload";
        let upload = app
            .upload(Method::POST, "/attachments/upload", page, "archive.gif", data)
            .await?
            .json()?;
        let id = upload["id"].as_u64().ok_or("attachment id")?;
        let path: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT path FROM {} WHERE id=?",
            f.table("attachments")
        )))
        .bind(id)
        .fetch_one(&f.pool)
        .await?;
        assert!(
            path.starts_with("uploads/files/") && path.ends_with("-gif"),
            "{path}"
        );
        let (folder, name) = path.rsplit_once('/').ok_or("missing S3 file folder")?;
        assert_eq!(folder.rsplit('/').next().ok_or("missing month")?.len(), 11);
        assert_eq!(name.strip_suffix("-gif").ok_or("suffix")?.len(), 16);
        let key = format!("/s3/mock-bucket/{path}");
        let uri = format!("/attachments/{id}?open=true");
        let range = app
            .request(Method::GET, &uri, true, &[("range", "bytes=7-12")], Body::empty())
            .await?;
        range.status(StatusCode::PARTIAL_CONTENT);
        assert_eq!(range.1[header::CONTENT_TYPE], "image/gif");
        assert_eq!(&range.2[..], &data[7..=12]);
        let head = app.request(Method::HEAD, &uri, true, &[], Body::empty()).await?;
        head.status(StatusCode::OK);
        assert!(head.2.is_empty());
        assert_eq!(head.1[header::CONTENT_LENGTH], data.len().to_string());
        assert_eq!(&app.get(&uri).await?.2[..], data);
        app.json(Method::DELETE, &uri, json!({}))
            .await?
            .status(StatusCode::OK);
        app.json(Method::DELETE, &format!("/images/{}", img["id"]), json!({}))
            .await?
            .status(StatusCode::OK);
        let s3 = state.lock().await;
        assert!(s3.objects.is_empty());
        let sniff_range = format!("bytes=0-{}", data.len() - 1);
        for (method, range) in [
            (Method::PUT, ""),
            (Method::HEAD, ""),
            (Method::GET, "bytes=7-12"),
            (Method::GET, &sniff_range),
            (Method::GET, ""),
            (Method::DELETE, ""),
        ] {
            assert!(
                s3.operations
                    .contains(&(method.clone(), key.clone(), range.into())),
                "{method} {range}"
            );
        }
        server.abort();
        Ok(())
    })
    .await
}
