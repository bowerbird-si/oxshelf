//! Routed M2c media requests, including a signature-validating S3 HTTP peer.

use std::{collections::HashMap, path::Path, sync::Arc};

use crate::common::{Fixture, Result, live};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use laravel_rust_image::Image;
use oxshelf::{Services, WebApp, web_router};
use oxshelf_core::{
    config::OxShelfConfig,
    entities::ContainerInput,
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    revisions::PageInput,
    roles::RoleInput,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::AssertSqlSafe;
use tokio::sync::Mutex;
use tower::ServiceExt;

const SOURCE: &str = env!("CARGO_MANIFEST_DIR");
const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SESSION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const READER_SESSION: &str = "cccccccccccccccccccccccccccccccccccccccc";
const MULTIPART: &str = "multipart/form-data; boundary=oxshelf-m2c";
const APP: &str = "https://example.test/wiki";
const FIXTURE_KEY: &str = "mock-access";
const FIXTURE_SECRET: &str = "mock-signing-fixture";

struct App {
    root: tempfile::TempDir,
    router: Router,
    session: &'static str,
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
        Self::new_with_user(fixture, options, None).await
    }

    async fn new_with_user(fixture: &Fixture, options: &[(&str, &str)], reader: Option<u32>) -> Result<Self> {
        Self::new_with_repo(fixture, fixture.repo.clone(), options, reader).await
    }

    async fn new_with_repo(
        fixture: &Fixture,
        repo: oxshelf_core::repository::Repository,
        options: &[(&str, &str)],
        reader: Option<u32>,
    ) -> Result<Self> {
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
        for (session, id) in [(SESSION, Some(1)), (READER_SESSION, reader)] {
            let Some(id) = id else { continue };
            let user = repo.session_user(id).await?.ok_or("missing seeded member")?;
            services.sessions.write(
                session,
                &serde_json::to_vec(&json!({
                    "csrf": TOKEN, "user_id": id, "fingerprint": user.session_fingerprint(TOKEN.as_bytes()),
                    "flash": {}, "old": {}, "errors": {},
                }))?,
            )?;
        }
        let router = web_router(WebApp::new(config, repo, services, root.path())?);
        Ok(Self {
            root,
            router,
            session: SESSION,
        })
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
                .header(header::COOKIE, format!("oxshelf_session={}", self.session))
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
        assert!(uploaded.get("path").is_none());
        let id = uploaded["id"].as_u64().ok_or("attachment id")?;
        let path: String = sqlx::query_scalar(AssertSqlSafe(format!("SELECT path FROM {} WHERE id=?", f.table("attachments"))))
            .bind(id).fetch_one(&f.pool).await?;
        let file_path = app.root.path().join("storage").join(path);
        let object = std::fs::File::options().write(true).open(file_path)?;
        object.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(2))?;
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
        let date = httpdate::parse_http_date(reply.1[header::DATE].to_str()?)?;
        assert!(date.duration_since(httpdate::parse_http_date(modified)?)?.as_secs() >= 2);
        // Retry only when the wall clock rolls over between setting mtime and building the reply.
        let mut same_second = None;
        for _ in 0..10 {
            let now = std::time::SystemTime::now();
            object.set_modified(now)?;
            let modified = httpdate::fmt_http_date(now);
            let reply = app.request(Method::GET, &uri, true, &[("range", "bytes=-4"), ("if-range", &modified)], Body::empty()).await?;
            if reply.1[header::DATE] == modified {
                same_second = Some(reply);
                break;
            }
        }
        let full = same_second.ok_or("could not exercise same-second If-Range")?;
        full.status(StatusCode::OK);
        assert_eq!(&full.2[..], &file);
        let etag = app.get(&uri).await?.1[header::ETAG].to_str()?.to_owned();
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
        let replaced = app.upload(Method::POST, &format!("/attachments/upload/{id}"), page, "Picture.png", &png).await?.json()?;
        assert!(replaced.get("path").is_none());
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
    fail_put: Option<String>,
}

fn signature(
    parts: &axum::http::request::Parts,
    signed_headers: &str,
    date: &str,
    digest: &str,
) -> Result<String> {
    fn hmac(key: &[u8], data: &str) -> Result<Vec<u8>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key)?;
        mac.update(data.as_bytes());
        Ok(mac.finalize().into_bytes().to_vec())
    }
    let day = date.get(..8).ok_or("short signing timestamp")?;
    let scope = format!("{day}/test-region/s3/aws4_request");
    let mut canonical_headers = String::new();
    for name in signed_headers.split(';') {
        let values = parts
            .headers
            .get_all(name)
            .iter()
            .map(|value| {
                Ok(value
                    .to_str()?
                    .split_ascii_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "))
            })
            .collect::<Result<Vec<_>>>()?;
        if values.is_empty() {
            return Err("signed header missing".into());
        }
        canonical_headers.push_str(&format!("{name}:{}\n", values.join(",")));
    }
    let canonical = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{digest}",
        parts.method,
        parts.uri.path(),
        parts.uri.query().unwrap_or_default()
    );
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
        "AWS4-HMAC-SHA256 Credential={FIXTURE_KEY}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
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
        let signed = auth
            .split_once(", SignedHeaders=")
            .and_then(|(_, tail)| tail.split_once(','))
            .map_or("", |(headers, _)| headers);
        let names = signed.split(';').collect::<Vec<_>>();
        let required = |name| names.contains(&name);
        if names.windows(2).any(|pair| pair[0] >= pair[1])
            || !["host", "x-amz-date", "x-amz-content-sha256"]
                .into_iter()
                .all(required)
            || parts.headers.keys().any(|name| {
                let name = name.as_str();
                (name.starts_with("x-amz-")
                    || matches!(name, "content-type" | "range" | "if-match" | "if-none-match"))
                    && !required(name)
            })
            || date.len() != 16
            || !date.ends_with('Z')
            || digest != hex::encode(Sha256::digest(&bytes))
            || auth != signature(&parts, signed, date, digest)?
        {
            return Ok(StatusCode::FORBIDDEN.into_response());
        }
        let mut s3 = s3.lock().await;
        s3.operations
            .push((parts.method.clone(), uri.into(), h("range").into()));
        let mut response = Response::builder();
        let body = match parts.method {
            Method::PUT => {
                if s3.fail_put.as_deref() == Some(uri) {
                    return Ok(StatusCode::SERVICE_UNAVAILABLE.into_response());
                }
                if h("if-none-match") == "*" && s3.objects.contains_key(uri) {
                    return Ok(StatusCode::PRECONDITION_FAILED.into_response());
                }
                s3.objects.insert(uri.into(), bytes);
                Body::empty()
            }
            Method::DELETE => {
                s3.objects.remove(uri);
                response = response.status(StatusCode::NO_CONTENT);
                Body::empty()
            }
            Method::GET if parts.uri.query().is_some() => {
                let query: HashMap<_, _> =
                    url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes()).collect();
                if query.get("list-type").map(AsRef::as_ref) != Some("2")
                    || query.get("encoding-type").map(AsRef::as_ref) != Some("url")
                {
                    return Ok(StatusCode::BAD_REQUEST.into_response());
                }
                let prefix = format!("{uri}{}", query.get("prefix").ok_or("missing prefix")?);
                let mut keys = s3
                    .objects
                    .keys()
                    .filter(|key| key.starts_with(&prefix))
                    .collect::<Vec<_>>();
                keys.sort_unstable();
                let offset = query.get("continuation-token").map_or(Ok(0usize), |value| {
                    value
                        .strip_suffix("+token")
                        .ok_or("invalid token")?
                        .parse()
                        .map_err(|_| "invalid offset")
                })?;
                let count = 2;
                let truncated = keys.len() > offset + count;
                let mut xml = format!(
                    "<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><IsTruncated>{truncated}</IsTruncated>"
                );
                if truncated {
                    xml.push_str(&format!(
                        "<NextContinuationToken>{}+token</NextContinuationToken>",
                        offset + count
                    ));
                }
                for key in keys.into_iter().skip(offset).take(count) {
                    let key = key.strip_prefix(uri).ok_or("missing bucket")?;
                    let key = percent_encoding::utf8_percent_encode(key, percent_encoding::NON_ALPHANUMERIC);
                    xml.push_str(&format!("<Contents><Key>{key}</Key></Contents>"));
                }
                xml.push_str("</ListBucketResult>");
                Body::from(xml)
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
        let (stem, basename) = image_key.rsplit_once('/').ok_or("missing S3 image folder")?;
        assert!(image_key.starts_with("/s3/mock-bucket/uploads/images/gallery/"));
        assert!(image_key.ends_with("-object.png"));
        {
            let s3 = state.lock().await;
            assert_eq!(&s3.objects[&image_key][..], png);
            for variant in ["thumbs-150-150", "scaled-1680-"] {
                assert!(s3.objects.contains_key(&format!("{stem}/{variant}/{basename}")));
            }
        }
        let thumbnail = format!("{stem}/thumbs-150-150/{basename}");
        let (before, first_op) = {
            let mut s3 = state.lock().await;
            for dir in ["thumbs-300-200", "scaled-500-"] {
                s3.objects
                    .insert(format!("{stem}/{dir}/{basename}"), Bytes::from(png.clone()));
            }
            s3.fail_put = Some(image_key.clone());
            (s3.objects[&thumbnail].clone(), s3.operations.len())
        };
        let replacement = Image::create(7, 11)?.to_png()?.into_bytes();
        let edit = format!("/images/{}/file", img["id"]);
        assert!(
            app.upload(Method::PUT, &edit, page, "New.png", &replacement)
                .await?
                .0
                .is_server_error()
        );
        {
            let mut s3 = state.lock().await;
            assert_eq!(s3.objects[&thumbnail], before);
            assert_eq!(&s3.objects[&image_key][..], png);
            assert_eq!(
                &s3.operations[first_op..],
                &[
                    (Method::HEAD, image_key.clone(), String::new()),
                    (Method::GET, image_key.clone(), "bytes=0-31".into()),
                    (Method::GET, image_key.clone(), String::new()),
                    (Method::PUT, image_key.clone(), String::new()),
                    (Method::PUT, image_key.clone(), String::new()),
                ]
            );
            s3.fail_put = None;
        }
        app.upload(Method::PUT, &edit, page, "New.png", &replacement)
            .await?
            .status(StatusCode::OK);
        assert_eq!(&app.get(image_path).await?.2[..], replacement);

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

#[tokio::test]
async fn restricted_image_downloads_follow_page_view_in_hidden_books() -> Result {
    live(|f| async move {
        let visible = page(&f).await?;
        let hidden = page(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let hidden_page = f.repo.visible_entity(&admin, EntityKey::new(hidden, EntityType::Page))
            .await?.ok_or("missing hidden fixture page")?;
        let book = EntityKey::new(hidden_page.book_id.ok_or("missing parent book")?, EntityType::Book);
        let role = f.repo.create_role(&admin, &RoleInput {
            name: "Attachment editor",
            permissions: &[Permission::PageViewAll, Permission::BookViewAll, Permission::PageUpdateAll, Permission::AttachmentUpdateAll],
            ..Default::default()
        }).await?;
        let user = f.repo.create_user(&admin, &UserInput {
            name: "Attachment editor",
            email: "attachment-editor@example.test",
            password: Some("example-password"),
            role_ids: &[role.id],
        }).await?;
        let mut app = App::new_with_user(&f, &[("STORAGE_TYPE", "local_secure_restricted")], Some(user.id)).await?;
        let png = Image::create(46, 22)?.to_png()?.into_bytes();
        let gallery = app.upload(Method::POST, "/images/gallery", visible, "Visible image.png", &png).await?.json()?;
        let restricted = app.upload(Method::POST, "/images/gallery", hidden, "Hidden image.png", &png).await?.json()?;
        let drawing = app.json(Method::POST, "/images/drawio", json!({
            "image": format!("data:image/png;base64,{}", STANDARD.encode(&png)), "uploaded_to": hidden,
        })).await?.json()?;
        let file = app.upload(Method::POST, "/attachments/upload", visible, "Visible.txt", b"before").await?.json()?;
        let hidden_file = app.upload(Method::POST, "/attachments/upload", hidden, "Hidden.txt", b"hidden").await?.json()?;

        let visible_thumb = gallery["thumbs"]["gallery"].as_str().ok_or("visible thumbnail")?.strip_prefix(APP).ok_or("thumb mount")?;
        let hidden_thumb = restricted["thumbs"]["gallery"].as_str().ok_or("hidden thumbnail")?.strip_prefix(APP).ok_or("thumb mount")?;
        let draw_thumb = drawing["thumbs"]["gallery"].as_str().ok_or("drawing thumbnail")?.strip_prefix(APP).ok_or("thumb mount")?;
        let gallery_path = gallery["path"].as_str().ok_or("original")?;
        let draw_path = drawing["path"].as_str().ok_or("drawing original")?;
        let hidden_path = restricted["path"].as_str().ok_or("hidden original")?;
        let usage = format!("/images/edit/{}?delete", gallery["id"]);
        let base64 = format!("/images/drawio/base64/{}", drawing["id"]);
        let hidden_download = format!("/attachments/{}", hidden_file["id"]);
        let hidden_edit = format!("/attachments/edit/{}", hidden_file["id"]);
        let hidden_list = format!("/attachments/get/page/{hidden}");
        let page_data = f.table("entity_page_data");
        sqlx::query(AssertSqlSafe(format!("UPDATE {page_data} SET html=? WHERE page_id IN (?,?)")))
            .bind(format!("<img src=\"{}\">", gallery["url"].as_str().ok_or("gallery URL")?))
            .bind(visible).bind(hidden).execute(&f.pool).await?;

        let paths = [hidden_path, hidden_thumb, draw_path, draw_thumb, &base64, &hidden_download, &hidden_edit, &hidden_list];
        for path in paths {
            app.get(path).await?.status(StatusCode::OK);
        }
        let admin_usage = app.get(&usage).await?;
        assert!(admin_usage.text()?.contains(&format!("/wiki/link/{hidden}")));
        PermissionsUpdater::new(&f.repo).update_entity_permissions(&admin, book,
            &[EntityPermissionRule {role_id: role.id, ..Default::default()}], None).await?;
        PermissionsUpdater::new(&f.repo).update_entity_permissions(&admin, hidden_page.key,
            &[EntityPermissionRule {role_id: role.id, view: true, update: true, ..Default::default()}], None).await?;
        let images = f.table("images");
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {images} (type,uploaded_to,path,url,name) VALUES ('gallery',?,?,?,'Independent original')")))
            .bind(hidden).bind(visible_thumb).bind(visible_thumb).execute(&f.pool).await?;
        let independent = Image::create(13, 17)?.to_png()?.into_bytes();
        std::fs::write(app.root.path().join("storage").join(visible_thumb.trim_start_matches('/')), &independent)?;
        let exact = app.get(visible_thumb).await?;
        exact.status(StatusCode::OK);
        assert_eq!(&exact.2[..], independent);

        app.session = READER_SESSION;
        for path in [hidden_path, hidden_thumb, draw_path, draw_thumb] {
            app.get(path).await?.status(StatusCode::OK);
        }
        let exact = app.get(visible_thumb).await?;
        exact.status(StatusCode::OK);
        assert_eq!(&exact.2[..], independent);
        for path in [&base64, &hidden_download, &hidden_edit, &hidden_list] {
            app.get(path).await?.status(StatusCode::NOT_FOUND);
        }
        app.get(gallery_path).await?.status(StatusCode::OK);
        let list = app.get("/images/gallery").await?;
        list.status(StatusCode::OK);
        assert!(list.text()?.contains("Visible image.png"));
        assert!(!list.text()?.contains("Hidden image.png"));
        assert!(!list.text()?.contains("Independent original"));
        let draw_list = app.get("/images/drawio").await?;
        draw_list.status(StatusCode::OK);
        let drawing_name = drawing["name"].as_str().ok_or("drawing name")?;
        assert!(!draw_list.text()?.contains(drawing_name));
        let list = app.get(&format!("/images/gallery?uploaded_to={hidden}&filter_type=page")).await?;
        list.status(StatusCode::NOT_FOUND);
        let usage = app.get(&usage).await?;
        usage.status(StatusCode::OK);
        assert!(usage.text()?.contains(&format!("/wiki/link/{visible}")));
        assert!(!usage.text()?.contains(&format!("/wiki/link/{hidden}")));

        app.upload(Method::POST, "/attachments/upload", visible, "Create.txt", b"new").await?
            .status(StatusCode::FORBIDDEN);
        let replaced = app.upload(Method::POST, &format!("/attachments/upload/{}", file["id"]), visible, "Replaced.txt", b"after").await?.json()?;
        assert_eq!(replaced["id"], file["id"]);
        assert!(replaced.get("path").is_none());
        assert_eq!(&app.get(&format!("/attachments/{}", file["id"])).await?.2[..], b"after");
        Ok(())
    }).await
}

#[tokio::test]
async fn drawio_post_uses_the_configured_file_limit_not_the_scalar_limit() -> Result {
    live(|f| async move {
        let page = page(&f).await?;
        let app = App::new(&f, &[("FILE_UPLOAD_SIZE_LIMIT", "4")]).await?;
        let base = Image::create(22, 18)?.to_png()?.into_bytes();
        let drawing = |len| -> Result<_> {
            // Add a valid PNG ancillary chunk before IEND, like diagrams embedded in PNG metadata.
            let mut chunk = b"tEXtdiagram\0".to_vec();
            chunk.resize(len, b'x');
            let mut png = base[..base.len() - 12].to_vec();
            png.extend_from_slice(&u32::try_from(chunk.len() - 4)?.to_be_bytes());
            png.extend_from_slice(&chunk);
            png.extend_from_slice(&crc32fast::hash(&chunk).to_be_bytes());
            png.extend_from_slice(&base[base.len() - 12..]);
            Ok(format!("data:image/png;base64,{}", STANDARD.encode(png)))
        };
        let within = drawing(3 * 1024 * 1024 + 128)?;
        assert!(within.len() > 4 * 1024 * 1024);
        app.json(Method::POST, "/images/drawio", json!({"uploaded_to": page, "image": &within})).await?.json()?;

        let multipart = format!(
            "--oxshelf-m2c\r\nContent-Disposition: form-data; name=\"uploaded_to\"\r\n\r\n{page}\r\n--oxshelf-m2c\r\nContent-Disposition: form-data; name=\"image\"\r\n\r\n{within}\r\n--oxshelf-m2c--\r\n"
        );
        app.request(Method::POST, "/images/drawio", true, &[("content-type", MULTIPART)], Body::from(multipart)).await?.json()?;
        let form = url::form_urlencoded::Serializer::new(String::new()).append_pair("uploaded_to", &page.to_string()).append_pair("image", &within).finish();
        app.request(Method::POST, "/images/drawio", true, &[("content-type", "application/x-www-form-urlencoded")], Body::from(form)).await?.json()?;
        // One decoded byte over the limit still fits within the rounded-up base64 field limit.
        let oversized = drawing(4 * 1024 * 1024 + 1 - base.len() - 8)?;
        app.json(Method::POST, "/images/drawio", json!({"uploaded_to":page,"image":oversized})).await?.status(StatusCode::PAYLOAD_TOO_LARGE);
        app.json(Method::POST, "/images/drawio", json!({"uploaded_to":page,"image": &within, "other": "x".repeat(1024 * 1024 + 1)})).await?.status(StatusCode::PAYLOAD_TOO_LARGE);
        app.json(Method::POST, "/attachments/link", json!({"uploaded_to":page,"image": "x".repeat(1024 * 1024 + 1)})).await?.status(StatusCode::PAYLOAD_TOO_LARGE);
        Ok(())
    }).await
}

#[tokio::test]
async fn web_image_editor_waits_for_domain_lock_and_rechecks_ancestors() -> Result {
    use oxshelf_core::{db::DbPool, schema::TablePrefix};
    use std::time::Duration;
    live(|f| async move {
        let child = page(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let book = f
            .repo
            .page(child)
            .await?
            .ok_or("missing child")?
            .entity
            .book_id
            .ok_or("missing book")?;
        let parent = f
            .repo
            .create_page(
                &admin,
                book,
                None,
                &PageInput {
                    name: Some("Restricted ancestor"),
                    ..Default::default()
                },
            )
            .await?
            .entity;
        f.repo.set_page_parent(&admin, child, Some(parent.key.id)).await?;
        let role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Image editor",
                    permissions: &[
                        Permission::BookViewAll,
                        Permission::PageViewAll,
                        Permission::ImageUpdateAll,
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
                    name: "Jane Van Placeholder",
                    email: "image-editor@example.test",
                    password: Some("fixture-only password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        let mut app = App::new_with_user(&f, &[], Some(user.id)).await?;
        let png = Image::create(46, 22)?.to_png()?.into_bytes();
        let image = app
            .upload(Method::POST, "/images/gallery", child, "Original.png", &png)
            .await?
            .json()?;
        let route = format!("/images/{}", image["id"]);
        let file = format!("{route}/file");
        let replacement = Image::create(13, 17)?.to_png()?.into_bytes();
        PermissionsUpdater::new(&f.repo)
            .update_entity_permissions(
                &admin,
                parent.key,
                &[EntityPermissionRule {
                    role_id: role.id,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        app.session = READER_SESSION;
        let roles = f.table("roles");
        let prefix = TablePrefix::new(
            roles
                .trim_matches('`')
                .strip_suffix("roles")
                .ok_or("missing test prefix")?,
        )?;
        let pool: DbPool = f.pool.clone().into();
        let rename = || {
            app.request(
                Method::PUT,
                &route,
                true,
                &[("content-type", "application/x-www-form-urlencoded")],
                Body::from("name=Renamed"),
            )
        };
        let lock = pool.begin_domain(&prefix).await?;
        let mut request = Box::pin(rename());
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut request)
                .await
                .is_err()
        );
        lock.commit().await?;
        request.await?.status(StatusCode::NOT_FOUND);

        let lock = pool.begin_domain(&prefix).await?;
        let mut request = Box::pin(app.upload(Method::PUT, &file, child, "Replacement.png", &replacement));
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut request)
                .await
                .is_err()
        );
        lock.commit().await?;
        request.await?.status(StatusCode::NOT_FOUND);
        let table = f.table("images");
        let name: String = sqlx::query_scalar(AssertSqlSafe(format!("SELECT name FROM {table} WHERE id=?")))
            .bind(image["id"].as_u64().ok_or("missing image ID")?)
            .fetch_one(&f.pool)
            .await?;
        assert_eq!(name, image["name"].as_str().ok_or("missing image name")?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn web_image_editor_reloads_revoked_grants_under_domain_lock() -> Result {
    use oxshelf_core::{
        db::DbPool,
        media::{ImageService, PageImageKind},
        schema::TablePrefix,
    };
    use std::time::Duration;
    live(|f| async move {
        let target_page = page(&f).await?;
        let admin = f.repo.user_context(1).await?;
        let role = f
            .repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Revocable image editor",
                    permissions: &[
                        Permission::BookViewAll,
                        Permission::PageViewAll,
                        Permission::PageUpdateAll,
                        Permission::ImageCreateAll,
                        Permission::ImageUpdateAll,
                        Permission::ImageDeleteAll,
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
                    name: "Jane Van Placeholder",
                    email: "revocable-image-editor@example.test",
                    password: Some("fixture-only password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        let roles = f.table("roles");
        let permission_role = f.table("permission_role");
        let role_permissions = f.table("role_permissions");
        let prefix = TablePrefix::new(
            roles
                .trim_matches('`')
                .strip_suffix("roles")
                .ok_or("missing test prefix")?,
        )?;
        let app_pool = sqlx::mysql::MySqlPoolOptions::new()
            .max_connections(1)
            .connect_with((*f.pool.connect_options()).clone())
            .await?;
        let app_repo = oxshelf_core::repository::Repository::new(app_pool.clone(), prefix.clone());
        let stale_actor = f.repo.user_context(user.id).await?;
        let mut app = App::new_with_repo(&f, app_repo, &[], Some(user.id)).await?;
        let png = Image::create(46, 22)?.to_png()?.into_bytes();
        let image = app
            .upload(Method::POST, "/images/gallery", target_page, "KeepMe.png", &png)
            .await?
            .json()?;
        let image_id = u32::try_from(image["id"].as_u64().ok_or("missing image ID")?)?;
        let route = format!("/images/{image_id}");
        let file = format!("{route}/file");
        let replacement = Image::create(13, 17)?.to_png()?.into_bytes();
        app.session = READER_SESSION;
        let pool: DbPool = f.pool.clone().into();
        // Capture the exact connection ID that `rename_req` will reuse on its
        // 1-connection pool so the lock-wait check does not depend on how
        // MySQL vs MariaDB formats bound prepared statements in processlist.INFO.
        let worker_conn_id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()")
            .fetch_one(&app_pool)
            .await?;

        // Hold the domain lock, wait until the authenticated PUT has loaded its
        // pre-revocation UserContext and is blocked in GET_LOCK wait, then
        // revoke the image grants before releasing the lock.
        let mut lock = pool.begin_domain(&prefix).await?;
        let mut rename_req = Box::pin(app.request(
            Method::PUT,
            &route,
            true,
            &[("content-type", "application/x-www-form-urlencoded")],
            Body::from("name=StaleRename"),
        ));
        let mut waited_on_lock = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            let waiting: i64 = oxshelf_core::db::query_scalar(AssertSqlSafe(
                "SELECT COUNT(*) FROM information_schema.processlist \
                 WHERE ID = ? AND STATE = 'User lock'",
            ))
            .bind(worker_conn_id)
            .fetch_one(&mut *lock)
            .await?;
            if waiting > 0 {
                waited_on_lock = true;
                break;
            }
            tokio::select! {
                reply = &mut rename_req => {
                    let reply = reply?;
                    return Err(format!("rename completed before lock wait: {}", reply.0).into());
                }
                () = tokio::time::sleep(Duration::from_millis(15)) => {}
            }
        }
        assert!(waited_on_lock, "rename request did not reach the domain-lock wait");
        oxshelf_core::db::query(AssertSqlSafe(format!(
            "DELETE FROM {permission_role} WHERE role_id=? AND permission_id IN (\
             SELECT id FROM {role_permissions} WHERE name IN ('image-create-all','image-update-all','image-delete-all'))"
        )))
        .bind(role.id)
        .execute(&mut *lock)
        .await?;
        lock.commit().await?;
        rename_req.await?.status(StatusCode::FORBIDDEN);

        app.upload(Method::PUT, &file, target_page, "Replacement.png", &replacement)
            .await?
            .status(StatusCode::FORBIDDEN);

        // Direct service calls with a stale UserContext must also reject under the lock.
        let storage_config = OxShelfConfig::from_pairs([("APP_URL", APP)])?;
        let storage = oxshelf_core::media::MediaStorage::new(&storage_config, app.root.path())?;
        let images = ImageService::new(&f.repo, &storage);
        assert!(matches!(
            images.rename(&stale_actor, image_id, "StaleDirect").await,
            Err(oxshelf_core::DomainError::Forbidden)
        ));
        assert!(matches!(
            images
                .replace(&stale_actor, image_id, "Replacement.png", replacement.clone())
                .await,
            Err(oxshelf_core::DomainError::Forbidden)
        ));
        assert!(matches!(
            images.rebuild(&stale_actor, image_id).await,
            Err(oxshelf_core::DomainError::Forbidden)
        ));
        assert!(matches!(
            images.delete(&stale_actor, image_id).await,
            Err(oxshelf_core::DomainError::Forbidden)
        ));
        assert!(matches!(
            images
                .create_named(
                    &stale_actor,
                    PageImageKind::Gallery,
                    target_page,
                    "StaleUpload.png",
                    replacement,
                    None,
                )
                .await,
            Err(oxshelf_core::DomainError::Forbidden)
        ));

        let table = f.table("images");
        let name: String =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT name FROM {table} WHERE id=?")))
                .bind(image_id)
                .fetch_one(&f.pool)
                .await?;
        assert_eq!(name, image["name"].as_str().ok_or("missing image name")?);
        Ok(())
    })
    .await
}
