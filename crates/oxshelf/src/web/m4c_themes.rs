use super::{
    Body, HeaderValue, IntoResponse, Json, Method, Response, Result, StatusCode, WebRequest, header, missing,
};
use oxshelf_core::{
    config::OxShelfConfig,
    settings::SettingsRepo,
    theming::{
        CustomHtmlHeadContentProvider, ThemeModule, ThemeModuleManager, ViewBlockManager,
        ViewBlockPreferences, active_theme_path,
    },
};
use oxshelf_lang::Translator;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use tokio_util::io::ReaderStream;

pub(super) struct ActiveTheme {
    name: Option<String>,
    pub root: Option<PathBuf>,
    pub module_roots: Vec<PathBuf>,
    modules: Vec<ThemeModule>,
    public_roots: Vec<PathBuf>,
    has_legacy_views: bool,
}

fn dir_has_blade_overrides(root: &Path, depth: usize) -> bool {
    if depth > 6 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_file() {
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".blade.html") || name == "oxshelf-theme.json")
            {
                return true;
            }
        } else if file_type.is_dir() {
            let name = entry.file_name();
            if name == "public" || name == "lang" || name == "head" || name == "modules" {
                continue;
            }
            if dir_has_blade_overrides(&path, depth + 1) {
                return true;
            }
        }
    }
    false
}

impl ActiveTheme {
    pub fn load(config: &OxShelfConfig, deployment: &Path) -> std::io::Result<Self> {
        let name = config.get("APP_THEME").filter(|name| !name.is_empty());
        let root = active_theme_path(deployment, name)?;
        let modules = root
            .as_deref()
            .map(ThemeModuleManager::load)
            .transpose()
            .map_err(std::io::Error::other)?
            .unwrap_or_default();
        let module_roots: Vec<_> = root
            .iter()
            .flat_map(|theme| {
                modules
                    .iter()
                    .map(|module| theme.join("modules").join(module.folder_name()))
            })
            .collect();
        let public_roots = root
            .iter()
            .chain(&module_roots)
            .map(|p| p.join("public"))
            .collect();
        let has_legacy_views = root
            .iter()
            .chain(&module_roots)
            .any(|dir| dir_has_blade_overrides(dir, 0));
        Ok(Self {
            name: name.map(str::to_owned),
            root,
            module_roots,
            modules,
            public_roots,
            has_legacy_views,
        })
    }

    pub fn has_legacy_view_overrides(&self) -> bool {
        self.has_legacy_views
    }

    pub fn lang_roots(&self) -> Vec<PathBuf> {
        self.module_roots
            .iter()
            .chain(&self.root)
            .map(|p| p.join("lang"))
            .collect()
    }

    pub fn head(&self, custom_head: &str, nonce: &str) -> String {
        CustomHtmlHeadContentProvider::for_web(custom_head, &self.modules, nonce)
    }
}

pub(super) async fn public_asset(theme: &ActiveTheme, request: &str, method: &Method) -> Response {
    let Some((name, path)) = request.split_once('/') else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if theme.name.as_deref() != Some(name) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !matches!(*method, Method::GET | Method::HEAD) {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "GET, HEAD")]).into_response();
    }
    let Ok(asset) = oxshelf_views::resolve_theme_asset(theme.public_roots.iter().map(PathBuf::as_path), path)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = (
        [
            (header::CONTENT_TYPE, asset.content_type),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        Body::from_stream(ReaderStream::new(tokio::fs::File::from_std(asset.file))),
    )
        .into_response();
    if asset.content_type == "image/svg+xml" {
        // Allow SVG artwork as an asset without granting active same-origin document privileges.
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'; style-src 'unsafe-inline'"),
        );
    }
    response
}

pub(super) fn disallowed_method(segments: &[&str], method: &Method) -> Option<&'static str> {
    match segments {
        ["layouts", _] if !matches!(*method, Method::GET | Method::HEAD | Method::PUT) => {
            Some("GET, HEAD, PUT")
        }
        ["layouts", _, "reset"] if *method != Method::PUT => Some("PUT"),
        _ => None,
    }
}

pub(super) fn translate(req: &WebRequest<'_>, key: &str) -> String {
    req.app
        .activity_queue
        .lang
        .translate(key, &[], Some(&req.ctx.locale))
}

pub(super) fn named_locations(req: &WebRequest<'_>) -> Map<String, Value> {
    let homepage_type = req
        .ctx
        .settings
        .get("app-homepage-type")
        .and_then(Value::as_str)
        .unwrap_or("default");
    ViewBlockManager::get_named_locations(homepage_type)
        .map(|(name, key)| (name.to_owned(), json!(translate(req, key))))
        .collect()
}

fn preference(
    manager: &ViewBlockManager,
    preferences: &Map<String, Value>,
    location: &str,
) -> std::collections::BTreeMap<String, Vec<String>> {
    preferences
        .get(&ViewBlockPreferences::setting_key(location))
        .map_or_else(Default::default, |value| {
            ViewBlockPreferences::decode(manager, location, value)
        })
}

pub(super) fn resolved_layout(
    req: &WebRequest<'_>,
    location: &str,
) -> std::collections::BTreeMap<&'static str, Vec<String>> {
    let manager = req.app.views.view_blocks();
    manager.resolve(location, &preference(manager, &req.ctx.preferences, location))
}

pub(super) async fn layout(req: &mut WebRequest<'_>, segments: &[&str]) -> Result<Response> {
    let user = req.member()?.id();
    let (location, reset) = match segments {
        [location] => (*location, false),
        [location, "reset"] => (*location, true),
        _ => return Err(missing()),
    };
    if location.is_empty()
        || location.len() > 96
        || !location
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(missing());
    }
    let path = format!("/layouts/{location}");
    if matches!(req.method, Method::GET | Method::HEAD) {
        let named = named_locations(req);
        let blocks: Map<String, Value> =
            resolved_layout(req, location)
                .into_iter()
                .map(|(position, blocks)| {
                    let blocks = blocks.into_iter().map(|id| json!({
                    "id": id, "label": translate(req, req.app.views.view_blocks().label(location, &id).unwrap_or(&id)),
                })).collect::<Vec<_>>();
                    (position.to_owned(), json!(blocks))
                })
                .collect();
        return req.render("settings.layouts.edit", json!({
            "location":location,"location_name":named.get(location).and_then(Value::as_str).unwrap_or(location),
            "named_locations":named,"blocks":blocks,
            "page_title":translate(req, "preferences.layout_edit"),
        })).await;
    }
    let settings = SettingsRepo::new(&req.app.repo);
    let flash_key = if reset {
        ViewBlockPreferences::clear(&settings, user, location).await?;
        "preferences.layout_reset_success"
    } else {
        let field = match &req.json_body {
            Some(input) => input.get("layout").and_then(Value::as_str),
            None => req.form.get("layout"),
        };
        let Some(layout) = field.and_then(|value| serde_json::from_str::<Value>(value).ok()) else {
            let message = "The layout field must be a JSON string.";
            return if req
                .headers
                .get(header::ACCEPT)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("application/json"))
            {
                Ok((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({
                        "message":message,"errors":{"layout":[message]},
                    })),
                )
                    .into_response())
            } else {
                Ok(req.validation(&path, "layout", message, &[]))
            };
        };
        ViewBlockPreferences::store(req.app.views.view_blocks(), &settings, user, location, &layout).await?;
        "preferences.layout_update_success"
    };
    req.flash("success", &translate(req, flash_key));
    Ok(req.redirect(&path))
}

/// Reorders the handler's already authorized block projections for the current member.
pub(super) fn apply_layout(req: &WebRequest<'_>, view: &str, data: &mut Value) {
    let location = match view {
        "home.default" => "home-default",
        "home.books" | "home.shelves" | "home.specific-page" => "home-non-default",
        "shelves.index" => "shelves-index",
        "shelves.show" => "shelves-show",
        "books.index" => "books-index",
        "books.show" => "books-show",
        "chapters.show" => "chapters-show",
        "pages.show" => "pages-show",
        _ => return,
    };
    if let Some(fields) = data.as_object_mut() {
        fields.entry("view_blocks").or_insert_with(|| json!({}));
    }
    let Some(blocks) = data.get_mut("view_blocks").and_then(Value::as_object_mut) else {
        return;
    };
    let mut by_id = Map::new();
    for position in ViewBlockManager::positions(location) {
        let key = format!("{location}:{position}");
        if let Some(entries) = blocks.get_mut(&key).and_then(Value::as_array_mut) {
            entries.retain_mut(|block| {
                let Some(id) = block.get("id").and_then(Value::as_str) else {
                    return true;
                };
                by_id.insert(id.to_owned(), std::mem::take(block));
                false
            });
        }
    }
    for block in req.app.views.view_blocks().custom(location) {
        by_id.insert(block.id.clone(), json!({"view":block.template}));
    }
    for (position, ids) in resolved_layout(req, location) {
        if position == "unused" {
            continue;
        }
        let mut placed = ids
            .into_iter()
            .filter_map(|id| by_id.remove(&id))
            .collect::<Vec<_>>();
        let key = format!("{location}:{position}");
        if let Some(Value::Array(original)) = blocks.remove(&key) {
            placed.extend(original);
        }
        if !placed.is_empty() {
            blocks.insert(key, json!(placed));
        }
    }
}

pub(super) fn scripts_filtered(config: &OxShelfConfig) -> bool {
    config.get("APP_CONTENT_FILTERING").map_or_else(
        || {
            !config
                .get("ALLOW_CONTENT_SCRIPTS")
                .is_some_and(|value| matches!(value, "true" | "(true)" | "1"))
        },
        |value| value.to_ascii_lowercase().contains('j'),
    )
}

pub(super) fn content_security_policy(config: &OxShelfConfig, nonce: &str) -> (String, bool) {
    use oxshelf_core::config::csp_sources;
    let tokens = |key| {
        config
            .get(key)
            .filter(|value| !matches!(*value, "null" | "(null)"))
    };
    let ancestors = csp_sources(tokens("ALLOWED_IFRAME_HOSTS").unwrap_or_default(), &[]);
    let allow_external_frames = !ancestors.is_empty();
    let mut frames = Vec::new();
    if let Some(drawio) = config.drawio() {
        frames.push(drawio.origin().ascii_serialization());
    }
    frames.extend_from_slice(config.iframe_sources());
    let style_tokens = tokens("ALLOWED_STYLE_SOURCES");
    let mut styles = csp_sources(
        style_tokens.unwrap_or("unsafe-inline http: https:"),
        &["*", "unsafe-inline", "'unsafe-inline'"],
    );
    for style in &mut styles {
        if style == "unsafe-inline" {
            *style = "'unsafe-inline'".into();
        }
    }
    if !styles.iter().any(|source| source == "'unsafe-inline'") {
        styles.push(format!("'nonce-{nonce}'"));
    }
    let images = csp_sources(
        tokens("ALLOWED_IMAGE_SOURCES").unwrap_or("http: https:"),
        &["*", "blob:", "data:"],
    );
    let mut rules = vec![
        directive("frame-ancestors", &["'self'"], ancestors),
        directive("frame-src", &["'self'", "about:"], frames),
        directive("style-src", &["'self'"], styles),
        directive("img-src", &["'self'", "data:", "blob:"], images),
        "base-uri 'self'".into(),
    ];
    // BookStack leaves default-src unset. Accept an explicit fallback without limiting
    // directives that have their own source lists.
    if let Some(sources) = tokens("ALLOWED_DEFAULT_SOURCES") {
        let sources = csp_sources(sources, &["'self'", "'none'", "data:", "blob:"]);
        rules.push(directive(
            "default-src",
            if sources.is_empty() { &["'none'"] } else { &[] },
            sources,
        ));
    }
    if scripts_filtered(config) {
        rules.push(format!(
            "script-src http: https: 'nonce-{nonce}' 'strict-dynamic'"
        ));
        rules.push("object-src 'self'".into());
    }
    (rules.join("; "), allow_external_frames)
}

fn directive(name: &str, defaults: &[&str], sources: Vec<String>) -> String {
    let mut seen = std::collections::HashSet::new();
    let sources = defaults
        .iter()
        .copied()
        .chain(sources.iter().map(String::as_str))
        .filter(|source| seen.insert(*source))
        .collect::<Vec<_>>()
        .join(" ");
    format!("{name} {sources}")
}
