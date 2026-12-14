use std::{
    collections::HashMap,
    io::Read,
    net::IpAddr,
    time::{Duration, Instant, SystemTime},
};

use axum::{
    Json,
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::IntoResponse,
};
use oxshelf_core::{
    attachments::{ByteRange, select_range},
    auth::UserContext,
    exports::{ExportArchive, ExportFormat, ExportFormatter, PdfGenerator},
    media::ObjectMeta,
    models::{EntityKey, EntityType},
    permissions::Permission,
    settings::SettingsRepo,
    theming::CustomHtmlHeadContentProvider,
};
use oxshelf_views::{RenderRequestContext, resolve_public_asset};
use serde_json::{Value, json};

use super::{Failure, Response, Result, WebApp, WebRequest, method_not_allowed, missing};
use oxshelf_lang::Translator;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    let (book, child, format) = match path {
        ["books", book, "export", format] => (*book, None, *format),
        ["books", book, "chapter", slug, "export", format] => {
            (*book, Some((EntityType::Chapter, *slug)), *format)
        }
        ["books", book, "page", slug, "export", format] => (*book, Some((EntityType::Page, *slug)), *format),
        _ => return None,
    };
    Some(web(req, book, child, format).await)
}

async fn web(
    req: &mut WebRequest<'_>,
    book: &str,
    child: Option<(EntityType, &str)>,
    format: &str,
) -> Result<Response> {
    let format = ExportFormat::from_path(format).ok_or_else(missing)?;
    if !matches!(req.method, Method::GET | Method::HEAD) {
        return Err(method_not_allowed());
    }
    let actor = req.actor()?;
    if !actor.has(Permission::ContentExport) {
        if wants_json(req.headers) {
            return Ok(denied(req.app, &req.ctx.locale));
        }
        let message =
            req.app
                .services
                .translations
                .translate("errors.permission", &[], Some(&req.ctx.locale));
        req.flash("error", &message);
        return Ok(req.redirect("/"));
    }
    let app = req.app;
    let (principal, limit) = if actor.is_guest() {
        (WebPrincipal::Guest(req.client_ip), 4)
    } else {
        (WebPrincipal::Member(actor.id()), 10)
    };
    let quota =
        app.export_limits
            .lock()
            .map_err(|_| Failure::Internal)?
            .check(principal, limit, Instant::now());
    if quota.retry_after.is_some() {
        let mut response = StatusCode::TOO_MANY_REQUESTS.into_response();
        quota.add_headers(&mut response);
        return Ok(response);
    }
    let formatter = ExportFormatter::new(&app.repo, actor, &app.media_storage, &app.config);
    let key = formatter.key_for_slugs(book, child).await?;
    let mut response = generate(app, actor, key, format, Some(&req.ctx), req.headers, &req.method).await?;
    quota.add_headers(&mut response);
    Ok(response)
}

#[derive(Hash, PartialEq, Eq)]
enum WebPrincipal {
    Member(u32),
    Guest(Option<IpAddr>),
}

#[derive(Default)]
pub(super) struct WebLimits {
    buckets: HashMap<WebPrincipal, (Instant, u32)>,
    next_prune: Option<Instant>,
}

struct Quota {
    limit: u32,
    remaining: u32,
    retry_after: Option<u64>,
}

impl WebLimits {
    fn check(&mut self, principal: WebPrincipal, limit: u32, now: Instant) -> Quota {
        let window = Duration::from_secs(60);
        if self.next_prune.is_none_or(|next| now >= next) {
            self.buckets.retain(|_, (expiry, _)| *expiry > now);
            self.next_prune = Some(now + window);
        }
        let (expiry, hits) = self.buckets.entry(principal).or_insert((now + window, 0));
        if *expiry <= now {
            *expiry = now + window;
            *hits = 0;
        }
        let retry_after = if *hits >= limit {
            let wait = *expiry - now;
            Some(wait.as_secs() + u64::from(wait.subsec_nanos() != 0))
        } else {
            *hits += 1;
            None
        };
        Quota {
            limit,
            remaining: limit - *hits,
            retry_after,
        }
    }
}

impl Quota {
    fn add_headers(&self, response: &mut Response) {
        let headers = response.headers_mut();
        headers.insert("x-ratelimit-limit", HeaderValue::from(self.limit));
        headers.insert("x-ratelimit-remaining", HeaderValue::from(self.remaining));
        if let Some(seconds) = self.retry_after {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
    }
}

pub(super) fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .and_then(|accept| {
            accept
                .split(',')
                .filter_map(|item| {
                    let mut fields = item.split(';');
                    let mime = fields.next()?.trim();
                    let q = fields
                        .find_map(|field| field.trim().strip_prefix("q="))
                        .map_or(1.0, |value| value.parse::<f32>().unwrap_or(0.0));
                    (q > 0.0).then_some((mime, q))
                })
                .reduce(|a, b| if b.1 > a.1 { b } else { a })
        })
        .is_some_and(|(mime, _)| {
            let mime = mime.to_ascii_lowercase();
            mime.contains("/json") || mime.contains("+json")
        })
}

pub(super) fn denied(app: &WebApp, locale: &str) -> Response {
    let message = app
        .services
        .translations
        .translate("errors.permissionJson", &[], Some(locale));
    (StatusCode::FORBIDDEN, Json(json!({"error": message}))).into_response()
}

pub(super) async fn actor_locale(app: &WebApp, actor: &UserContext) -> Result<String> {
    let settings = SettingsRepo::new(&app.repo);
    let preference = if actor.is_guest() {
        Value::Null
    } else {
        settings.get_user(actor.id(), "language").await?
    };
    Ok(oxshelf_lang::LocaleManager::resolve_for_user(
        preference.as_str(),
        app.config.get("APP_LANG").unwrap_or("en"),
    )
    .into())
}

pub(super) async fn generate(
    app: &WebApp,
    actor: &UserContext,
    key: EntityKey,
    format: ExportFormat,
    ctx: Option<&RenderRequestContext>,
    headers: &HeaderMap,
    method: &Method,
) -> Result<Response> {
    let formatter = ExportFormatter::new(&app.repo, actor, &app.media_storage, &app.config);
    let doc = formatter.load(key, format).await?;
    let bytes = match format {
        ExportFormat::Html | ExportFormat::Pdf => {
            let pdf = PdfGenerator::new(&formatter, &app.root).with_asset_root(app.services.assets.root());
            let (view, mut data) = formatter.view(&doc).await?;
            let context = export_context(app, actor, ctx).await?;
            data["format"] = json!(format.extension());
            data["engine"] = json!(if format == ExportFormat::Pdf {
                pdf.engine()
            } else {
                "none"
            });
            data["export_styles_css"] = json!(export_styles(app).await);
            data["csp_content"] = json!(csp_meta(app));
            let html = app.views.render(view, data, &context).map_err(|error| {
                eprintln!("OxShelf export view {view}: {error}");
                Failure::Internal
            })?;
            let html = formatter.contain_html(&html).await;
            if format == ExportFormat::Pdf {
                pdf.render(&html).await.map_err(|error| {
                    eprintln!("OxShelf PDF export: {error}");
                    Failure::Internal
                })?
            } else {
                html.into_bytes()
            }
        }
        ExportFormat::Markdown | ExportFormat::Plaintext => formatter.text(&doc).await?.into_bytes(),
        ExportFormat::Zip => {
            return zip_download(doc.slug(), formatter.zip(&doc).await?, headers, method).await;
        }
    };
    let len = bytes.len() as u64;
    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    download(doc.slug(), format, body, len)
}

async fn export_context(
    app: &WebApp,
    actor: &UserContext,
    ctx: Option<&RenderRequestContext>,
) -> Result<RenderRequestContext> {
    // Don't pass session, nonce, or general theme fragments into a downloadable document.
    let settings = SettingsRepo::new(&app.repo);
    let locale = match ctx {
        Some(ctx) => ctx.locale.clone(),
        None => actor_locale(app, actor).await?,
    };
    let base = app.config.url(&[]).map_err(|_| Failure::Internal)?.to_string();
    let mut ctx = RenderRequestContext {
        locale,
        app_url: base.clone(),
        base_url: base,
        ..Default::default()
    };
    for key in ["app-color", "app-link", "app-custom-head", "app-name"] {
        ctx.settings.insert(key.into(), settings.get(key).await?);
    }
    ctx.permissions
        .extend(actor.permission_names().map(|name| (name.into(), true)));
    let head = ctx
        .settings
        .get("app-custom-head")
        .and_then(Value::as_str)
        .unwrap_or_default();
    ctx.theme.insert(
        "export_head".into(),
        CustomHtmlHeadContentProvider::for_export(head),
    );
    Ok(ctx)
}

fn csp_meta(app: &WebApp) -> String {
    let mut frame_sources = String::from("'self'");
    if let Some(url) = app.config.drawio() {
        frame_sources.push(' ');
        frame_sources.push_str(&url.origin().ascii_serialization());
    }
    for source in app.config.iframe_sources() {
        frame_sources.push(' ');
        frame_sources.push_str(source);
    }
    format!(
        "frame-src {frame_sources}; script-src 'none'; style-src 'self' 'unsafe-inline' http: https:; img-src 'self' data: blob: http: https:; object-src 'none'; base-uri 'none'"
    )
}

async fn export_styles(app: &WebApp) -> String {
    let root = app.public.clone();
    tokio::task::spawn_blocking(move || {
        let asset = resolve_public_asset(&root, "dist/export-styles.css").ok()?;
        let mut css = String::new();
        asset.file.take(1024 * 1024 + 1).read_to_string(&mut css).ok()?;
        (css.len() <= 1024 * 1024).then_some(css)
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_default()
}

async fn zip_download(
    slug: &str,
    archive: ExportArchive,
    headers: &HeaderMap,
    method: &Method,
) -> Result<Response> {
    let len = archive.len;
    let (file, etag) = tokio::task::spawn_blocking(move || -> std::io::Result<(std::fs::File, String)> {
        use sha2::{Digest, Sha256};
        use std::io::{Seek, SeekFrom};
        let mut file = archive.file;
        file.seek(SeekFrom::Start(0))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 32 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        file.seek(SeekFrom::Start(0))?;
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        Ok((file, format!("\"sha256-{hex}\"")))
    })
    .await
    .map_err(|_| Failure::Internal)?
    .map_err(|_| Failure::Internal)?;
    let range = if *method == Method::GET {
        let get = |key| headers.get(key).and_then(|value| value.to_str().ok());
        select_range(
            &ObjectMeta {
                len,
                etag: Some(etag.clone()),
                last_modified: None,
            },
            get(header::RANGE),
            get(header::IF_RANGE),
            SystemTime::now(),
        )
    } else {
        ByteRange::Full
    };
    let (status, start, count, content_range) = match range {
        ByteRange::Full => (StatusCode::OK, 0, len, None),
        ByteRange::Partial(start, end) => (
            StatusCode::PARTIAL_CONTENT,
            start,
            end - start + 1,
            Some(format!("bytes {start}-{end}/{len}")),
        ),
        ByteRange::Unsatisfiable => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            0,
            0,
            Some(format!("bytes */{len}")),
        ),
    };
    let body = if *method == Method::HEAD || count == 0 {
        Body::empty()
    } else {
        let mut file = tokio::fs::File::from_std(file);
        if start != 0 {
            file.seek(std::io::SeekFrom::Start(start))
                .await
                .map_err(|_| Failure::Internal)?;
        }
        Body::from_stream(tokio_util::io::ReaderStream::new(file.take(count)))
    };
    let mut response = download(slug, ExportFormat::Zip, body, count)?;
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    if let Some(range) = content_range {
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&range).map_err(|_| Failure::Internal)?,
        );
    }
    Ok(response)
}

fn download(slug: &str, format: ExportFormat, body: Body, len: u64) -> Result<Response> {
    // All six upstream controllers use directly/streamedFileDirectly (attachment).
    let mut encoded = String::new();
    use std::fmt::Write as _;
    for byte in slug.bytes() {
        match byte {
            b'"' | b'/' | b'\\' | b'$' | 0..=31 | 127 => {}
            b if b.is_ascii_alphanumeric() || b"-._~".contains(&b) => encoded.push(char::from(b)),
            b => write!(encoded, "%{b:02X}").map_err(|_| Failure::Internal)?,
        }
    }
    if encoded.is_empty() {
        encoded.push_str("export");
    }
    let filename = format!("attachment; filename*=UTF-8''{encoded}.{}", format.extension());
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(format.content_type()),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&filename).map_err(|_| Failure::Internal)?,
            ),
            (header::CONTENT_LENGTH, HeaderValue::from(len)),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        body,
    )
        .into_response())
}
