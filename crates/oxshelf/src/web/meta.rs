use super::{
    Failure, HeaderMap, Html, IntoResponse, Json, Response, SettingsRepo, StatusCode, WebApp, header, json,
    token,
};
use oxshelf_lang::{LocaleManager, Translator};
use std::{
    io::{self, Read},
    time::Duration,
};

pub(super) async fn dispatch(app: &WebApp, path: &str, headers: &HeaderMap) -> Option<Response> {
    let result = match path {
        "/status" => return Some(status(app).await),
        "/robots.txt" => robots(app).await,
        "/manifest.json" => manifest(app).await,
        "/opensearch.xml" => opensearch(app, headers).await,
        "/licenses" => return Some(licenses(app)),
        _ => return None,
    };
    Some(result.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()))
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
            json!({
                "src": source, "sizes": format!("{size}x{size}"), "type": "image/png"
            })
        })
        .collect::<Vec<_>>();
    icons.push(json!({"src":url(app, "favicon.ico"), "sizes":"48x48", "type":"image/vnd.microsoft.icon"}));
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
        let _ = writeln!(
            xml,
            "  <Image width=\"{size}\" height=\"{size}\" type=\"image/png\">{}</Image>",
            escape(&source)
        );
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

fn licenses(app: &WebApp) -> Response {
    let mut html = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Licenses</title></head><body><main><h1>Licenses</h1>".to_owned();
    for (title, path) in [
        ("OxShelf MIT License", "LICENSE"),
        ("BookStack MIT License", "NOTICE"),
        ("Lexical", "resources/licenses/lexical.txt"),
        ("TinyMCE", "public/libs/tinymce/license.txt"),
        (
            "BookStack JavaScript Distribution",
            "resources/licenses/bookstack-dist-js.txt",
        ),
        ("Google Material Icons", "resources/licenses/material-icons.txt"),
    ] {
        let mut contents = String::new();
        let limit = 2 * 1024 * 1024;
        let result = oxshelf_views::confined_file(app.services.assets.root(), path)
            .and_then(|file| file.take(limit + 1).read_to_string(&mut contents));
        match result {
            Ok(size) if size as u64 <= limit => {}
            Err(error)
                if path == "public/libs/tinymce/license.txt" && error.kind() == io::ErrorKind::NotFound =>
            {
                continue;
            }
            // The crate's notices are compiled separately from the three asset trees.
            Err(error) if error.kind() == io::ErrorKind::NotFound && path == "LICENSE" => {
                contents = include_str!("../../LICENSE").to_owned();
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && path == "NOTICE" => {
                contents = include_str!("../../NOTICE").to_owned();
            }
            _ => return StatusCode::NOT_FOUND.into_response(),
        }
        html.push_str(&format!(
            "<section><h2>{title}</h2><pre>{}</pre></section>",
            escape(&contents)
        ));
    }
    html.push_str("<p>BookStack® is a UK registered trade mark of Daniel Brown.</p><section><h2>Third-party Rust crate licenses</h2><p>OxShelf incorporates separately licensed Rust crates. See each dependency’s license and copyright notices in the corresponding crate source and the pinned dependency versions in Cargo.lock.</p></section></main></body></html>");
    Html(html).into_response()
}
