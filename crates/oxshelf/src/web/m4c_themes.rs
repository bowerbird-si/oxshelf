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
        Ok(Self {
            name: name.map(str::to_owned),
            root,
            module_roots,
            modules,
            public_roots,
        })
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
    preferences: &Map<String, Value>,
    location: &str,
) -> std::collections::BTreeMap<String, Vec<String>> {
    preferences
        .get(&ViewBlockPreferences::setting_key(location))
        .map_or_else(Default::default, |value| {
            ViewBlockPreferences::decode(location, value)
        })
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
            ViewBlockManager::resolve(location, &preference(&req.ctx.preferences, location))
                .into_iter()
                .map(|(position, blocks)| {
                    let blocks = blocks.into_iter().map(|id| json!({
                    "id": id, "label": translate(req, ViewBlockManager::label(location, id).unwrap_or(id)),
                })).collect::<Vec<_>>();
                    (position.to_owned(), json!(blocks))
                })
                .collect();
        return req.render("settings.layouts.edit", json!({
            "location":location,"location_name":named.get(location).and_then(Value::as_str).unwrap_or(location),
            "named_locations":named,"blocks":blocks,
            "page_title":translate(req, "preferences.layout_edit"),
        }));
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
        ViewBlockPreferences::store(&settings, user, location, &layout).await?;
        "preferences.layout_update_success"
    };
    req.flash("success", &translate(req, flash_key));
    Ok(req.redirect(&path))
}

/// Reorders the handler's already authorized block projections for the current member.
pub(super) fn apply_layout(preferences: &Map<String, Value>, data: &mut Value) {
    let Some(blocks) = data.get_mut("view_blocks").and_then(Value::as_object_mut) else {
        return;
    };
    let locations = blocks
        .keys()
        .filter_map(|key| key.split_once(':').map(|(loc, _)| loc.to_owned()))
        .collect::<std::collections::BTreeSet<_>>();
    for location in locations {
        let positions: Vec<_> = ViewBlockManager::positions(&location).collect();
        if positions.is_empty() {
            continue;
        }
        let mut by_id = Map::new();
        for position in &positions {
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
        let layout = ViewBlockManager::resolve(&location, &preference(preferences, &location));
        for position in positions.into_iter().filter(|position| *position != "unused") {
            let mut placed = layout[position]
                .iter()
                .filter_map(|id| by_id.remove(*id))
                .collect::<Vec<_>>();
            let key = format!("{location}:{position}");
            if let Some(original) = blocks.remove(&key).and_then(|value| value.as_array().cloned()) {
                placed.extend(original);
            }
            if !placed.is_empty() {
                blocks.insert(key, json!(placed));
            }
        }
    }
}
