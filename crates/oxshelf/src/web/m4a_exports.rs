use std::io::Read;

use axum::{
    http::{HeaderValue, Method, header},
    response::IntoResponse,
};
use oxshelf_core::{
    auth::UserContext,
    exports::{ExportFormat, ExportFormatter, PdfGenerator},
    models::{EntityKey, EntityType},
    permissions::Permission,
    settings::SettingsRepo,
    theming::CustomHtmlHeadContentProvider,
};
use oxshelf_views::{RenderRequestContext, resolve_public_asset};
use serde_json::{Value, json};

use super::{Failure, Response, Result, WebApp, WebRequest, forbidden, method_not_allowed, missing};

pub(super) async fn dispatch(req: &WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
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
    req: &WebRequest<'_>,
    book: &str,
    child: Option<(EntityType, &str)>,
    format: &str,
) -> Result<Response> {
    let format = ExportFormat::from_path(format).ok_or_else(missing)?;
    if !matches!(req.method, Method::GET | Method::HEAD) {
        return Err(method_not_allowed());
    }
    let actor = req.actor()?;
    require_export(actor)?;
    let app = req.app;
    let formatter = ExportFormatter::new(&app.repo, actor, &app.media_storage, &app.config);
    let key = formatter.key_for_slugs(book, child).await?;
    generate(req.app, actor, key, format, Some(&req.ctx)).await
}

pub(super) fn require_export(actor: &UserContext) -> Result<()> {
    if !actor.has(Permission::ContentExport) {
        return Err(forbidden());
    }
    Ok(())
}

pub(super) async fn generate(
    app: &WebApp,
    actor: &UserContext,
    key: EntityKey,
    format: ExportFormat,
    ctx: Option<&RenderRequestContext>,
) -> Result<Response> {
    let formatter = ExportFormatter::new(&app.repo, actor, &app.media_storage, &app.config);
    let doc = formatter.load(key, format).await?;
    let bytes = match format {
        ExportFormat::Html | ExportFormat::Pdf => {
            let pdf = PdfGenerator::new(&formatter, &app.root);
            let (view, mut data) = formatter.view(&doc).await?;
            let context = export_context(app, actor, ctx).await?;
            data["format"] = json!(format.extension());
            data["engine"] = json!(if format == ExportFormat::Pdf {
                pdf.engine()
            } else {
                ""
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
        ExportFormat::Zip => formatter.zip(&doc).await?,
    };
    download(doc.slug(), format, bytes)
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
        None => {
            let preference = if actor.is_guest() {
                Value::Null
            } else {
                settings.get_user(actor.id(), "language").await?
            };
            oxshelf_lang::LocaleManager::resolve_for_user(
                preference.as_str(),
                app.config.get("APP_LANG").unwrap_or("en"),
            )
            .into()
        }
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

fn download(slug: &str, format: ExportFormat, bytes: Vec<u8>) -> Result<Response> {
    // All six upstream controllers use directly/streamedFileDirectly (attachment).
    // We retain that behavior while sending a format-specific media type.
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
            (header::CONTENT_LENGTH, HeaderValue::from(bytes.len())),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        bytes,
    )
        .into_response())
}
