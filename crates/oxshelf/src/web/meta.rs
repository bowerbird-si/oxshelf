use super::{
    Body, Failure, HeaderMap, Html, IntoResponse, Json, RenderRequestContext, Response, Session,
    SettingsRepo, StatusCode, Value, WebApp, coerce, default_value, header, json, session_actor,
    session_cookies, token, valid_token,
};
use oxshelf_core::media::ImageService;
use oxshelf_lang::{LocaleManager, Translator};
use std::{
    io::{self, Read},
    time::Duration,
};
use tokio_util::io::ReaderStream;

pub(super) async fn dispatch(app: &WebApp, path: &str, headers: &HeaderMap, nonce: &str) -> Option<Response> {
    let result = match path {
        "/status" => return Some(status(app).await),
        "/favicon.ico" => return favicon(app).await,
        "/robots.txt" => robots(app).await,
        "/manifest.json" => manifest(app).await,
        "/opensearch.xml" => opensearch(app, headers).await,
        "/licenses" => return Some(licenses(app, headers, nonce).await),
        _ => return None,
    };
    Some(result.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()))
}

/// Returns `raw`'s path relative to `base` (without a leading `/`) when `raw` is an
/// `http`/`https` URL matching `base`'s parsed origin and mount-path boundary.
pub(super) fn local_url_relative_path(raw: &str, base: &url::Url) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.origin() != base.origin() {
        return None;
    }
    let base_path = base.path().trim_end_matches('/');
    let path = parsed.path();
    let rel = if base_path.is_empty() {
        path.trim_start_matches('/')
    } else if path == base_path {
        ""
    } else {
        path.strip_prefix(base_path)?.strip_prefix('/')?
    };
    Some(rel.to_owned())
}

enum FaviconTarget {
    LocalSystem(String),
    ExternalRedirect(String),
    BundledIco,
}

fn decode_local_system_path(rel_path: &str) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(rel_path)
        .decode_utf8()
        .ok()?;
    let decoded = decoded.trim_start_matches('/');
    if !decoded.starts_with("uploads/images/system/")
        || decoded.contains(['%', '\\', '?', '#'])
        || decoded.chars().any(char::is_control)
        || decoded
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    Some(decoded.to_owned())
}

async fn resolve_favicon_target(app: &WebApp) -> FaviconTarget {
    let Ok(setting) = SettingsRepo::new(&app.repo).get("app-icon-32").await else {
        return FaviconTarget::BundledIco;
    };
    let Some(value) = setting
        .as_str()
        .filter(|v| !v.is_empty() && *v != "0" && *v != "none")
    else {
        return FaviconTarget::BundledIco;
    };
    if let Ok(parsed) = url::Url::parse(value)
        && matches!(parsed.scheme(), "http" | "https")
    {
        if let Ok(base) = app.config.url(&[])
            && let Some(rel) = local_url_relative_path(value, &base)
            && let Some(decoded) = decode_local_system_path(&rel)
        {
            return FaviconTarget::LocalSystem(decoded);
        }
        return FaviconTarget::ExternalRedirect(parsed.into());
    }
    let path_only = value.split(['?', '#']).next().unwrap_or(value);
    let mount = app.mount();
    let stripped = if !mount.is_empty() {
        path_only
            .strip_prefix(mount)
            .filter(|tail| tail.starts_with('/'))
            .unwrap_or(path_only)
    } else {
        path_only
    };
    match decode_local_system_path(stripped.trim_start_matches('/')) {
        Some(decoded) => FaviconTarget::LocalSystem(decoded),
        None => FaviconTarget::BundledIco,
    }
}

async fn favicon(app: &WebApp) -> Option<Response> {
    match resolve_favicon_target(app).await {
        FaviconTarget::LocalSystem(decoded) => serve_system_favicon(app, &decoded).await,
        FaviconTarget::ExternalRedirect(location) => Response::builder()
            .status(StatusCode::FOUND)
            .header(header::LOCATION, location)
            .header(header::CACHE_CONTROL, "no-cache")
            .body(Body::empty())
            .ok(),
        FaviconTarget::BundledIco => None,
    }
}

async fn serve_system_favicon(app: &WebApp, decoded_rel_path: &str) -> Option<Response> {
    let service = ImageService::new(&app.repo, &app.media_storage);
    let image = service.serve(None, decoded_rel_path).await.ok()?;
    let len = image.object.metadata().len;
    let reader = image.object.reader(None).await.ok()?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, image.mime)
        .header(header::CONTENT_LENGTH, len)
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from_stream(ReaderStream::new(reader)))
        .ok()
}

async fn status(app: &WebApp) -> Response {
    let database = app.repo.has_migration_ledger().await;
    let id = token();
    let payload = id.as_bytes();
    const NAMESPACE: &str = "status_probe";
    const MAX_PROBES: usize = 1024;
    let cache_store = &app.services.cache;
    let cache = cache_store
        .put_bounded(
            NAMESPACE,
            &id,
            payload,
            Duration::from_secs(60),
            MAX_PROBES,
            MAX_PROBES * 40,
        )
        .is_ok_and(|stored| stored)
        && cache_store
            .pull_bounded(NAMESPACE, &id)
            .is_ok_and(|value| value.as_deref() == Some(payload));
    let _guard = app.session_io.read().await;
    let sessions = &app.services.sessions;
    let checked = sessions.write(&id, payload).is_ok()
        && sessions
            .read(&id)
            .is_ok_and(|value| value.as_deref() == Some(payload));
    let cleaned = sessions.destroy(&id).is_ok();
    let session = checked && cleaned;
    (
        if database && cache && session {
            StatusCode::OK
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        },
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"database": database, "cache": cache, "session": session})),
    )
        .into_response()
}

async fn robots(app: &WebApp) -> Result<Response, Failure> {
    let allow = match app.config.allow_robots() {
        Some(allow) => allow,
        None => SettingsRepo::new(&app.repo)
            .get("app-public")
            .await?
            .as_bool()
            .unwrap_or(false),
    };
    let body = if allow {
        "User-agent: *\nDisallow:\n"
    } else {
        "User-agent: *\nDisallow: /\n"
    };
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response())
}

fn url(app: &WebApp, segment: &str) -> String {
    app.config
        .url(&[segment])
        .map_or_else(|_| app.location(&format!("/{segment}")), |url| url.to_string())
}

async fn icons(app: &WebApp) -> Result<Vec<(u16, String)>, Failure> {
    let settings = SettingsRepo::new(&app.repo);
    let mut result = Vec::new();
    for (size, key, file) in [
        (32, "app-icon-32", "icon-32.png"),
        (64, "app-icon-64", "icon-64.png"),
        (128, "app-icon-128", "icon-128.png"),
        (180, "app-icon-180", "icon-180.png"),
        (256, "app-icon", "icon.png"),
    ] {
        let setting = settings.get(key).await?;
        let source = match setting
            .as_str()
            .filter(|value| !value.is_empty() && *value != "0")
        {
            Some(path)
                if path.starts_with('/')
                    && !path.starts_with("//")
                    && !app.mount().is_empty()
                    && path != app.mount()
                    && !path
                        .strip_prefix(app.mount())
                        .is_some_and(|tail| tail.starts_with('/')) =>
            {
                app.location(path)
            }
            Some(path) => path.to_owned(),
            None => url(app, file),
        };
        result.push((size, source));
    }
    Ok(result)
}

fn icon_mime(source: &str) -> Option<&'static str> {
    let path = url::Url::parse(source)
        .ok()
        .map(|u| u.path().to_owned())
        .unwrap_or_else(|| source.split(['?', '#']).next().unwrap_or(source).to_owned());
    let ext = path.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("webp") => Some("image/webp"),
        Some("gif") => Some("image/gif"),
        Some("svg") => Some("image/svg+xml"),
        Some("ico") => Some("image/vnd.microsoft.icon"),
        Some("avif") => Some("image/avif"),
        _ => None,
    }
}

async fn manifest(app: &WebApp) -> Result<Response, Failure> {
    let settings = SettingsRepo::new(&app.repo);
    let name = settings.get("app-name").await?;
    let dark = app.config.default_dark_mode();
    let color = settings
        .get(if dark { "app-color-dark" } else { "app-color" })
        .await?;
    let mut icons = icons(app)
        .await?
        .into_iter()
        .map(|(size, source)| {
            let mut entry = json!({
                "src": source, "sizes": format!("{size}x{size}")
            });
            if let Some(mime) = icon_mime(&source) {
                entry["type"] = json!(mime);
            }
            entry
        })
        .collect::<Vec<_>>();
    let bundled_mime = super::bundled_favicon_asset(app).map_or("image/vnd.microsoft.icon", |(mime, _)| mime);
    let favicon_entry = match resolve_favicon_target(app).await {
        FaviconTarget::LocalSystem(decoded) => {
            let service = ImageService::new(&app.repo, &app.media_storage);
            if let Ok(image) = service.serve(None, &decoded).await {
                json!({
                    "src": url(app, "favicon.ico"),
                    "sizes": "32x32",
                    "type": image.mime,
                })
            } else {
                json!({
                    "src": url(app, "favicon.ico"),
                    "sizes": "48x48",
                    "type": bundled_mime,
                })
            }
        }
        FaviconTarget::ExternalRedirect(target) => {
            let mut entry = json!({"src": url(app, "favicon.ico")});
            if let Some(mime) = icon_mime(&target) {
                entry["type"] = json!(mime);
            }
            entry
        }
        FaviconTarget::BundledIco => json!({
            "src": url(app, "favicon.ico"),
            "sizes": "48x48",
            "type": bundled_mime,
        }),
    };
    icons.push(favicon_entry);
    Ok(Json(json!({
        "name": name, "short_name": name, "start_url": "./", "scope": app.location("/"),
        "display": "standalone", "background_color": if dark { "#111111" } else { "#F2F2F2" },
        "description": name, "theme_color": color, "launch_handler": {"client_mode": "focus-existing"},
        "orientation": "any", "icons": icons,
    }))
    .into_response())
}

fn escape(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\t'
            | '\r'
            | '\n'
            | '\u{20}'..='\u{d7ff}'
            | '\u{e000}'..='\u{fffd}'
            | '\u{10000}'..='\u{10ffff}' => out.push(ch),
            _ => out.push('\u{fffd}'),
        }
    }
    out
}

async fn opensearch(app: &WebApp, headers: &HeaderMap) -> Result<Response, Failure> {
    use std::fmt::Write as _;
    let name = SettingsRepo::new(&app.repo).get("app-name").await?;
    let name = name.as_str().unwrap_or("BookStack");
    // mb_strimwidth counts individual code points rather than grapheme clusters.
    use unicode_width::UnicodeWidthChar as _;
    let mut width = 0;
    let short: String = name
        .chars()
        .take_while(|ch| {
            width += ch.width().unwrap_or(1).max(1);
            width <= 16
        })
        .collect();
    let accepted = headers
        .get(header::ACCEPT_LANGUAGE)
        .and_then(|value| value.to_str().ok());
    let locale = LocaleManager::resolve_for_guest_with_session(
        accepted,
        app.config.auto_lang_public(),
        None,
        app.config.get("APP_LANG").unwrap_or("en"),
    );
    let description = app.activity_queue.lang.translate(
        "common.opensearch_description",
        &[("appName", name)],
        Some(locale),
    );
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<OpenSearchDescription xmlns=\"http://a9.com/-/spec/opensearch/1.1/\">\n  <ShortName>{}</ShortName>\n  <Description>{}</Description>\n",
        escape(&short),
        escape(&description),
    );
    for (size, source) in icons(app).await?.into_iter().rev() {
        if let Some(mime) = icon_mime(&source) {
            let _ = writeln!(
                xml,
                "  <Image width=\"{size}\" height=\"{size}\" type=\"{mime}\">{}</Image>",
                escape(&source)
            );
        } else {
            let _ = writeln!(
                xml,
                "  <Image width=\"{size}\" height=\"{size}\">{}</Image>",
                escape(&source)
            );
        }
    }
    let _ = writeln!(
        xml,
        "  <Url type=\"text/html\" rel=\"results\" template=\"{}?term={{searchTerms}}\"/>\n  <Url type=\"application/opensearchdescription+xml\" rel=\"self\" template=\"{}\"/>\n</OpenSearchDescription>",
        escape(&url(app, "search")),
        escape(&url(app, "opensearch.xml")),
    );
    Ok((
        [(
            header::CONTENT_TYPE,
            "application/opensearchdescription+xml; charset=utf-8",
        )],
        xml,
    )
        .into_response())
}

async fn licenses(app: &WebApp, headers: &HeaderMap, nonce: &str) -> Response {
    let mut sections = Vec::new();
    for (title, path) in [
        ("OxShelf MIT License", "LICENSE"),
        ("BookStack MIT License", "NOTICE"),
        ("SIL Open Font License 1.1 (Geist Fonts)", "LICENSES/OFL-1.1.txt"),
        (
            "OxShelf Editor JavaScript",
            "resources/licenses/editor-dist-js.txt",
        ),
        ("Lucide and Feather Icons", "resources/licenses/lucide.txt"),
        ("Livewire CSS", "resources/licenses/livewire-css.txt"),
        ("Google Material Icons", "resources/licenses/material-icons.txt"),
    ] {
        let mut contents = String::new();
        let limit = 2 * 1024 * 1024;
        let result = oxshelf_views::confined_file(app.services.assets.root(), path)
            .and_then(|file| file.take(limit + 1).read_to_string(&mut contents));
        match result {
            Ok(size) if size as u64 <= limit => {}
            // The crate's notices and standalone licenses are compiled separately from asset trees.
            Err(error) if error.kind() == io::ErrorKind::NotFound && path == "LICENSE" => {
                contents = include_str!("../../LICENSE").to_owned();
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && path == "NOTICE" => {
                contents = include_str!("../../NOTICE").to_owned();
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && path == "LICENSES/OFL-1.1.txt" => {
                contents = include_str!("../../LICENSES/OFL-1.1.txt").to_owned();
            }
            _ => return StatusCode::NOT_FOUND.into_response(),
        }
        sections.push(json!({"title": title, "contents": contents}));
    }
    let mut ctx = RenderRequestContext {
        csp_nonce: nonce.to_owned(),
        app_url: app.mount().into(),
        base_url: app.config.url(&[]).map_or_else(
            |_| String::new(),
            |url| url.as_str().trim_end_matches('/').to_owned(),
        ),
        current_url: app.location("/licenses"),
        ..Default::default()
    };
    let settings = SettingsRepo::new(&app.repo);
    if let Ok(rows) = settings.list(None).await {
        ctx.settings = rows
            .into_iter()
            .map(|s| (s.setting_key, coerce(&s.value, &s.value_type, Value::Null)))
            .collect();
    }
    ctx.settings.entry("app-name").or_insert(json!("OxShelf"));
    ctx.settings.entry("app-name-header").or_insert(json!(true));
    ctx.settings.entry("app-footer-links").or_insert(json!([]));
    for key in [
        "app-color",
        "app-color-light",
        "link-color",
        "bookshelf-color",
        "book-color",
        "chapter-color",
        "page-color",
        "page-draft-color",
        "app-color-dark",
        "app-color-light-dark",
        "link-color-dark",
        "bookshelf-color-dark",
        "book-color-dark",
        "chapter-color-dark",
        "page-color-dark",
        "page-draft-color-dark",
    ] {
        ctx.settings.entry(key).or_insert_with(|| default_value(key));
    }
    let accepted = headers
        .get_all(header::ACCEPT_LANGUAGE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect::<Vec<_>>()
        .join(",");
    let default_locale = app.config.get("APP_LANG").unwrap_or("en");
    ctx.locale = LocaleManager::resolve_for_guest_with_session(
        Some(&accepted),
        app.config.auto_lang_public(),
        None,
        default_locale,
    )
    .to_owned();
    ctx.preferences
        .insert("dark-mode-enabled".into(), json!(app.config.default_dark_mode()));
    // Read-only session inspection: never creates, rotates, or writes a session for stateless probes.
    let mut cookies = session_cookies(headers, app.cookie_name());
    if let Some(id) = cookies.next()
        && cookies.next().is_none()
        && valid_token(id)
    {
        let existing = {
            let _guard = app.session_io.read().await;
            app.services.sessions.read(id).ok().flatten()
        };
        if let Some(bytes) = existing
            && let Ok(session) = serde_json::from_slice::<Session>(&bytes)
            && valid_token(&session.csrf)
            && let Ok(Some(actor)) = session_actor(&app.repo, &session).await
        {
            ctx.csrf_token = session.csrf;
            let user = actor.user();
            let mut user_json = super::admin::user_view(user, &[]);
            if let Ok(profiles) = app.repo.user_profiles_by_ids(&[user.id]).await
                && let Some(info) = profiles.get(&user.id)
                && let Some(map) = user_json.as_object_mut()
            {
                super::admin::apply_profile_info(map, info, &jiff::ZonedDateTime::now(), &ctx.locale);
            }
            ctx.user = user_json.as_object().cloned();
            for name in actor.permission_names() {
                ctx.permissions.insert(name.into(), true);
            }
            if !actor.is_guest() {
                if let Ok(dark) = settings.get_user(actor.id(), "dark-mode-enabled").await {
                    ctx.preferences.insert("dark-mode-enabled".into(), dark);
                }
                if let Ok(Value::String(lang)) = settings.get_user(actor.id(), "language").await {
                    ctx.locale = LocaleManager::resolve_for_user(Some(&lang), default_locale).to_owned();
                }
            }
        }
    }
    match app.views.render(
        "help.licenses",
        json!({"page_title": "Licenses", "sections": sections}),
        &ctx,
    ) {
        Ok(html) => Html(html).into_response(),
        Err(error) => {
            eprintln!("OxShelf view help.licenses: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::local_url_relative_path;

    #[test]
    fn local_url_relative_path_enforces_origin_and_mount_boundaries() {
        let root = url::Url::parse("https://example.test").unwrap();
        assert_eq!(
            local_url_relative_path("https://example.test/uploads/images/system/a.png", &root).as_deref(),
            Some("uploads/images/system/a.png")
        );
        assert_eq!(
            local_url_relative_path(
                "https://example.test.cdn.example/uploads/images/system/a.png",
                &root
            ),
            None
        );
        assert_eq!(
            local_url_relative_path("https://example.test:8443/uploads/images/system/a.png", &root),
            None
        );
        assert_eq!(
            local_url_relative_path("http://example.test/uploads/images/system/a.png", &root),
            None
        );
        assert_eq!(local_url_relative_path("javascript:alert(1)", &root), None);

        let mounted = url::Url::parse("https://example.test/wiki").unwrap();
        assert_eq!(
            local_url_relative_path("https://example.test/wiki/uploads/images/system/a.png", &mounted)
                .as_deref(),
            Some("uploads/images/system/a.png")
        );
        assert_eq!(
            local_url_relative_path("https://example.test/wiki-assets/a.png", &mounted),
            None
        );
        assert_eq!(
            local_url_relative_path("https://example.test/other/a.png", &mounted),
            None
        );
    }
}
