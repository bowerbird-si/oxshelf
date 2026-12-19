//! Inertia.js v3 server adapter for OxShelf's Vue 3 + Reka UI frontend.

use super::{
    Failure, HeaderValue, Method, Response, Result, SHELL_POLICY_HEADER, StatusCode, WebApp, WebRequest,
    graph, wiki,
};
use axum::{
    Json,
    http::header,
    response::{Html, IntoResponse},
};
use oxshelf_core::{
    auth::UserContext,
    collaboration::{Favourites, TagRepo, WatchLevel, Watches},
    entities::{EntityMeta, ListingSort},
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::atomic::Ordering,
};

/// Resolved Vite entry assets and content hash version loaded from `dist/app/manifest.json`.
#[derive(Clone, Debug)]
pub(super) struct InertiaAssets {
    pub(super) version: String,
    pub(super) entry_js: String,
    pub(super) entry_css: Vec<String>,
}

impl Default for InertiaAssets {
    fn default() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            entry_js: "app/assets/app.js".to_owned(),
            entry_css: vec!["app/assets/app.css".to_owned()],
        }
    }
}

impl InertiaAssets {
    /// Loads the Vite manifest under `<public>/dist/app/manifest.json`.
    pub(super) fn load(public_root: &Path) -> Self {
        let Ok(raw) = std::fs::read(public_root.join("dist/app/manifest.json")) else {
            return Self::default();
        };
        let version = hex::encode(Sha256::digest(&raw))[..16].to_owned();
        let Ok(manifest) = serde_json::from_slice::<Value>(&raw) else {
            return Self {
                version,
                ..Self::default()
            };
        };
        let entry = manifest.get("src/app.ts").or_else(|| {
            manifest.as_object().and_then(|map| {
                map.values()
                    .find(|v| v.get("isEntry").and_then(Value::as_bool) == Some(true))
            })
        });
        let Some(entry) = entry.and_then(Value::as_object) else {
            return Self {
                version,
                ..Self::default()
            };
        };
        let entry_js = entry
            .get("file")
            .and_then(Value::as_str)
            .map(|file| format!("app/{}", file.trim_start_matches('/')))
            .unwrap_or_else(|| "app/assets/app.js".to_owned());
        let mut entry_css = Vec::new();
        if let Some(files) = entry.get("css").and_then(Value::as_array) {
            for item in files {
                if let Some(path) = item.as_str() {
                    entry_css.push(format!("app/{}", path.trim_start_matches('/')));
                }
            }
        }
        Self {
            version,
            entry_js,
            entry_css,
        }
    }
}

/// Screen-specific payload rendered inside the Inertia workspace shell.
#[derive(Clone)]
pub(in crate::web) enum V2Screen {
    /// Workspace home screen (default view).
    Home(Value),
    /// Dense Library screen (`/books` and `/shelves`).
    Library {
        /// Route default tab: `"books"` or `"shelves"`.
        initial_tab: String,
        /// Initial view: `"table"` or `"grid"`.
        initial_view: String,
        /// Whether this Library mount is serving the site homepage.
        is_home: bool,
    },
    /// Shelf overview screen (`/shelves/{slug}`).
    Shelf(Value),
    /// Book overview screen (`/books/{slug}`).
    Book(Value),
    /// Chapter overview screen (`/books/{book}/chapter/{chapter}`).
    Chapter(Value),
    /// Page reading screen (`/books/{book}/page/{page}`).
    Page(Value),
    /// Full-screen mount of the TipTap block / Markdown editor.
    Editor(Value),
    /// CSRF-protected draft bootstrap for a new page.
    CreatePage(Value),
    /// Recently updated pages list (`/pages/recently-updated`).
    RecentlyUpdated(Value),
}

/// Authorized screen data built by `wiki.rs` for one GET/HEAD workspace mount.
#[derive(Clone)]
pub(in crate::web) struct V2ShellData {
    /// Optional page title segment (empty on root `/` so `<title>` shows app name).
    pub page_title: String,
    /// Active top-level sidebar nav key: `"home"`, `"library"`, `"recent"`, `"graph"`, or `""`.
    pub active_nav: &'static str,
    /// Active shelf ID for tree auto-expansion and active highlighting.
    pub active_shelf_id: Option<u64>,
    /// Active book ID for tree auto-expansion and active highlighting.
    pub active_book_id: Option<u64>,
    /// Active chapter ID for tree auto-expansion and active highlighting.
    pub active_chapter_id: Option<u64>,
    /// Active page ID for tree auto-expansion and active highlighting.
    pub active_page_id: Option<u64>,
    /// Top bar breadcrumb entries (`{ label, url, crumb_kind }`).
    pub breadcrumbs: Vec<Value>,
    /// Optional primary create button destination (already mounted).
    pub new_url: Option<String>,
    /// Label for the primary create button.
    pub new_label: String,
    /// Optional primary edit button destination (already mounted).
    pub edit_url: Option<String>,
    /// Headings extracted from the current page for TOC and `Cmd+K`.
    pub page_headings: Vec<Value>,
    /// Optional PDF export link (already mounted) for `Cmd+K` Actions.
    pub export_pdf_url: Option<String>,
    /// Active page ID when viewing a published page.
    pub page_id: Option<u64>,
    /// Screen-specific view data.
    pub screen: V2Screen,
}

/// Returns true when the incoming request carries `X-Inertia: true`.
pub(super) fn is_inertia_request(req: &WebRequest<'_>) -> bool {
    req.headers
        .get("x-inertia")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

/// Returns the Inertia error bag header if present and safe.
pub(super) fn error_bag_name<'a>(req: &'a WebRequest<'_>) -> &'a str {
    req.headers
        .get("x-inertia-error-bag")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
        .unwrap_or("default")
}

/// Builds a `303 See Other` redirect for Inertia requests, or `302 Found` for classic HTTP clients.
pub(super) fn redirect_response(req: &WebRequest<'_>, full_location: &str) -> Response {
    let status = if is_inertia_request(req) {
        StatusCode::SEE_OTHER
    } else {
        StatusCode::FOUND
    };
    match HeaderValue::from_str(full_location) {
        Ok(location) => (
            status,
            [
                (header::LOCATION, location),
                (header::VARY, HeaderValue::from_static("X-Inertia")),
            ],
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Builds a `409 Conflict` with `X-Inertia-Location` for full-page external visits from Inertia,
/// or a standard `302 Found` redirect for non-Inertia requests.
pub(super) fn external_location(req: &WebRequest<'_>, url: &str) -> Response {
    if is_inertia_request(req) {
        match HeaderValue::from_str(url) {
            Ok(location) => (
                StatusCode::CONFLICT,
                [
                    (header::HeaderName::from_static("x-inertia-location"), location),
                    (header::VARY, HeaderValue::from_static("X-Inertia")),
                ],
            )
                .into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        super::redirect(url)
    }
}

/// Extracts uppercase 1–2 character initials from a display name.
pub(in crate::web) fn initials(name: &str) -> String {
    let mut chars = String::new();
    for word in name.split_whitespace() {
        if let Some(ch) = word.chars().next() {
            chars.extend(ch.to_uppercase());
            if chars.chars().count() >= 2 {
                break;
            }
        }
    }
    if chars.is_empty() { "U".to_owned() } else { chars }
}

/// Deterministic avatar/cover hue index `0..6`.
pub(in crate::web) fn hue_index(seed: u64) -> u64 {
    seed % 6
}

/// Deterministic CSS class picking one of six avatar/cover hue tokens without inline styles.
pub(in crate::web) fn hue_class(seed: u64) -> &'static str {
    match seed % 6 {
        0 => "ox-avatar-hue-0",
        1 => "ox-avatar-hue-1",
        2 => "ox-avatar-hue-2",
        3 => "ox-avatar-hue-3",
        4 => "ox-avatar-hue-4",
        _ => "ox-avatar-hue-5",
    }
}

/// Validates and normalizes a local path or HTTP(S) URL for image `src` attributes.
pub(in crate::web) fn safe_image_url(app: &WebApp, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'\\') {
        return None;
    }
    if trimmed.starts_with("//") {
        return None;
    }
    if trimmed.starts_with('/') {
        let mount = app.mount();
        if !mount.is_empty() && (trimmed == mount || trimmed.starts_with(&format!("{mount}/"))) {
            return Some(trimmed.to_owned());
        }
        return Some(app.location(trimmed));
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    (matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()).then(|| parsed.into())
}

fn safe_hex_color(value: Option<&Value>) -> Option<String> {
    let raw = value.and_then(Value::as_str)?.trim();
    let hex = raw.strip_prefix('#')?;
    let valid = matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    valid.then(|| format!("#{hex}"))
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Escapes serialized JSON so it can never prematurely terminate `<script type="application/json">`
/// or contain raw HTML tags inside the initial page payload.
fn escape_json_for_script(raw: &str) -> String {
    raw.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn html_lang_for_locale(locale: &str) -> String {
    let key = if locale.is_empty() { "en" } else { locale };
    oxshelf_lang::LocaleManager::locale_map()
        .iter()
        .find(|&&(code, _)| code == key)
        .map_or_else(|| key.replace('_', "-"), |&(_, mapped)| mapped.replace('_', "-"))
}

/// Loads all visible entities of `kind` in deterministic paginated chunks.
pub(super) async fn all_visible_entities(
    repo: &Repository,
    actor: &UserContext,
    kind: EntityType,
    sort: (ListingSort, bool),
) -> Result<Vec<EntityMeta>> {
    const CHUNK: u32 = 1000;
    let mut out = Vec::new();
    let mut offset = 0u64;
    loop {
        let batch = repo
            .visible_entities_page(actor, kind, sort, CHUNK, offset)
            .await?;
        let count = batch.len();
        out.extend(batch);
        if count < CHUNK as usize {
            break;
        }
        offset = offset.saturating_add(u64::from(CHUNK));
    }
    Ok(out)
}

async fn load_sidebar_nav(req: &WebRequest<'_>) -> Result<Value> {
    let Some(actor) = req.actor.as_ref() else {
        return Ok(json!({ "shelves": [], "books": [] }));
    };
    let repo = &req.app.repo;
    let shelves = all_visible_entities(repo, actor, EntityType::Shelf, (ListingSort::Name, false)).await?;
    let books = all_visible_entities(repo, actor, EntityType::Book, (ListingSort::Name, false)).await?;
    let shelf_ids: Vec<u64> = shelves.iter().map(|s| s.entity.key.id).collect();
    let mut shelved_map = repo.visible_shelf_book_links(actor, &shelf_ids).await?;

    let shelf_items: Vec<Value> = shelves
        .iter()
        .map(|meta| {
            let id = meta.entity.key.id;
            let book_ids = shelved_map.remove(&id).unwrap_or_default();
            json!({
                "id": id,
                "name": meta.entity.name,
                "slug": meta.entity.slug,
                "url": req.app.location(&format!("/shelves/{}", meta.entity.slug)),
                "book_ids": book_ids,
                "hue": hue_index(id),
            })
        })
        .collect();
    let book_items: Vec<Value> = books
        .iter()
        .map(|meta| {
            let id = meta.entity.key.id;
            json!({
                "id": id,
                "name": meta.entity.name,
                "slug": meta.entity.slug,
                "url": req.app.location(&format!("/books/{}", meta.entity.slug)),
                "hue": hue_index(id),
            })
        })
        .collect();
    Ok(json!({
        "shelves": shelf_items,
        "books": book_items,
    }))
}

fn flatten_errors(errors: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for (bag_name, bag_val) in errors {
        let Some(fields) = bag_val.as_object() else {
            continue;
        };
        if bag_name == "default" {
            for (field, msgs) in fields {
                if let Some(first) = msgs
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(Value::as_str)
                    .or_else(|| msgs.as_str())
                {
                    out.insert(field.clone(), json!(first));
                }
            }
        } else {
            let mut sub = Map::new();
            for (field, msgs) in fields {
                if let Some(first) = msgs
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(Value::as_str)
                    .or_else(|| msgs.as_str())
                {
                    sub.insert(field.clone(), json!(first));
                }
            }
            if !sub.is_empty() {
                out.insert(bag_name.clone(), Value::Object(sub));
            }
        }
    }
    Value::Object(out)
}

async fn shared_props(req: &WebRequest<'_>, include_nav: bool) -> Result<Map<String, Value>> {
    let dark_mode = req
        .ctx
        .preferences
        .get("dark-mode-enabled")
        .or_else(|| req.ctx.settings.get("app-dark-mode"))
        .or_else(|| req.ctx.settings.get("dark-mode-enabled"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| req.app.config.default_dark_mode());
    let app_name = req
        .ctx
        .settings
        .get("app-name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("OxShelf");
    let logo = req
        .ctx
        .settings
        .get("app-logo")
        .and_then(Value::as_str)
        .and_then(|raw| safe_image_url(req.app, raw));
    let footer_links: Vec<Value> = req
        .ctx
        .settings
        .get("app-footer-links")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    let label = obj.get("label").and_then(Value::as_str)?.trim();
                    let url_raw = obj.get("url").and_then(Value::as_str)?.trim();
                    if label.is_empty() || url_raw.is_empty() {
                        return None;
                    }
                    let url = safe_image_url(req.app, url_raw)?;
                    Some(json!({ "label": label, "url": url }))
                })
                .collect()
        })
        .unwrap_or_default();

    let logout_path = match req.app.config.auth_method() {
        oxshelf_core::config::AuthMethod::Saml2 => "/saml2/logout",
        oxshelf_core::config::AuthMethod::Oidc => "/oidc/logout",
        _ => "/logout",
    };

    let user = req.actor.as_ref().and_then(|actor| {
        if actor.is_guest() {
            return None;
        }
        let u = actor.user();
        let avatar_url = req
            .ctx
            .user
            .as_ref()
            .and_then(|m| m.get("avatar_url"))
            .and_then(Value::as_str)
            .filter(|p| p.trim() != "/user_avatar.png")
            .and_then(|raw| safe_image_url(req.app, raw));
        let settings_url = if actor.has(Permission::SettingsManage) {
            Some(req.app.location("/settings"))
        } else if actor.has(Permission::UsersManage) {
            Some(req.app.location("/settings/users"))
        } else if actor.has(Permission::UserRolesManage) {
            Some(req.app.location("/settings/roles"))
        } else {
            None
        };
        Some(json!({
            "id": u.id,
            "name": u.name,
            "slug": u.slug,
            "email": u.email,
            "initials": initials(&u.name),
            "hue": hue_index(u64::from(u.id)),
            "avatar_url": avatar_url,
            "profile_url": req.app.location(&format!("/user/{}", u.slug)),
            "can_settings": settings_url.is_some(),
            "settings_url": settings_url,
            "can_api": actor.has(Permission::AccessApi),
            "can_import": actor.has(Permission::ContentImport),
        }))
    });

    let mut flash = Map::new();
    for key in ["success", "error", "warning", "info"] {
        if let Some(msg) = req.ctx.session.get(key).and_then(Value::as_str)
            && !msg.is_empty()
        {
            flash.insert(key.into(), json!(msg));
        }
    }

    let mut props = Map::new();
    props.insert(
        "app".into(),
        json!({
            "name": app_name,
            "mount": req.app.mount(),
            "url": req.ctx.base_url,
            "logo": logo,
            "nameInHeader": req.ctx.settings.get("app-name-header").and_then(Value::as_bool).unwrap_or(true),
            "publicAccess": req.ctx.settings.get("app-public").and_then(Value::as_bool).unwrap_or(false),
            "darkMode": dark_mode,
            "locale": req.ctx.locale,
            "version": crate::version(),
            "authMethod": req.app.config.auth_method().as_str(),
            "githubOnly": req.app.config.social().github_login_only(),
            "oidcName": req.app.config.oidc().name,
            "saml2Name": req.app.config.saml2().name,
            "logoutUrl": req.app.location(logout_path),
            "registrationEnabled": !req.app.config.social().github_login_only()
                && req.ctx.settings.get("registration-enabled").and_then(Value::as_bool).unwrap_or(false),
            "drawioEnabled": req.app.config.drawio().is_some(),
            "embeddingsEnabled": req.app.embedding_provider().is_some(),
            "mcpEnabled": req.app.config.mcp().enabled,
            "footerLinks": footer_links,
            "colors": {
                "primary": safe_hex_color(req.ctx.settings.get("app-color")),
                "primaryDark": safe_hex_color(req.ctx.settings.get("app-color-dark")),
                "shelf": safe_hex_color(req.ctx.settings.get("bookshelf-color")),
                "book": safe_hex_color(req.ctx.settings.get("book-color")),
                "chapter": safe_hex_color(req.ctx.settings.get("chapter-color")),
                "page": safe_hex_color(req.ctx.settings.get("page-color")),
            },
        }),
    );
    props.insert(
        "auth".into(),
        json!({
            "user": user,
            "isGuest": req.actor.as_ref().is_none_or(UserContext::is_guest),
            "permissions": req.ctx.permissions,
            "preferences": {
                "darkMode": dark_mode,
                "booksView": req.ctx.preferences.get("books_view_type").and_then(Value::as_str).unwrap_or("grid"),
                "shelfView": req.ctx.preferences.get("bookshelf_view_type").and_then(Value::as_str).unwrap_or("grid"),
                "shelvesView": req.ctx.preferences.get("bookshelves_view_type").and_then(Value::as_str).unwrap_or("grid"),
                "shortcutsEnabled": req.ctx.preferences.get("ui-shortcuts-enabled").and_then(Value::as_bool).unwrap_or(true),
                "shortcutMap": req.ctx.preferences.get("shortcut-key-map").cloned().unwrap_or_else(|| json!({})),
            },
        }),
    );
    props.insert("flash".into(), Value::Object(flash));
    props.insert("errors".into(), flatten_errors(&req.ctx.errors));
    props.insert("old".into(), Value::Object(req.ctx.old_input.as_map().clone()));
    props.insert("csrfToken".into(), json!(req.ctx.csrf_token));
    if include_nav {
        props.insert("nav".into(), load_sidebar_nav(req).await?);
    }
    Ok(props)
}

/// Computes the effective Inertia asset version and `X-OxShelf-Shell-Policy` token.
///
/// Binds the Vite asset manifest hash together with the active CSP policy and authenticated actor
/// boundary so that CSP changes or account/session switches automatically trigger an Inertia
/// `409 Conflict` + `X-Inertia-Location` hard browser reload instead of SPA-swapping across
/// security contexts.
fn effective_version_and_policy(req: &WebRequest<'_>, asset_version: &str) -> (String, String) {
    let cfg = &req.app.config;
    let strict = super::m4c_themes::scripts_filtered(cfg);
    let (csp_template, _) = super::m4c_themes::content_security_policy(cfg, "policy-fingerprint");
    let mut hasher = Sha256::new();
    hasher.update(if strict { b"strict\0" as &[u8] } else { b"full\0" });
    hasher.update(csp_template.as_bytes());
    hasher.update(b"\0");
    match req.actor.as_ref() {
        Some(actor) if !actor.is_guest() => {
            hasher.update(format!("user:{}", actor.id()).as_bytes());
        }
        Some(_) => hasher.update(b"guest"),
        None => hasher.update(b"anon"),
    }
    if let Some(sid) = req.session_id.as_deref() {
        hasher.update(b"\0");
        hasher.update(sid.as_bytes());
    }
    if !req.session.csrf.is_empty() {
        hasher.update(b"\0");
        hasher.update(req.session.csrf.as_bytes());
    }
    let digest = hex::encode(hasher.finalize());
    let mode = if strict { "strict" } else { "full" };
    let policy = format!("inertia-{mode}-{}", &digest[..12]);
    let version = format!("{asset_version}:{policy}");
    (version, policy)
}

/// Returns `true` when an Inertia GET/HEAD request carries a stale `X-Inertia-Version` that will
/// trigger a `409 Conflict` + `X-Inertia-Location` hard reload rather than rendering props.
pub(super) fn is_version_mismatch(req: &WebRequest<'_>) -> bool {
    if !is_inertia_request(req) || !matches!(req.method, Method::GET | Method::HEAD) {
        return false;
    }
    let Some(client_ver) = req
        .headers
        .get("x-inertia-version")
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    if client_ver.is_empty() {
        return false;
    }
    let (version, _) = effective_version_and_policy(req, &req.app.inertia_assets.version);
    client_ver != version
}

/// Renders an Inertia page response (JSON on `X-Inertia: true`, strict-CSP HTML5 root otherwise).
pub(super) async fn render(
    req: &WebRequest<'_>,
    component: &str,
    page_props: Value,
    status: StatusCode,
    include_nav: bool,
) -> Result<Response> {
    let assets = &req.app.inertia_assets;
    let (version, policy_tag) = effective_version_and_policy(req, &assets.version);
    let is_inertia = is_inertia_request(req);
    let current_url = &req.ctx.current_url;

    // Asset/policy/session version mismatch on GET/HEAD triggers a full browser reload via 409 + X-Inertia-Location.
    if is_version_mismatch(req) {
        return Ok(external_location(req, current_url));
    }

    let partial_match = is_inertia
        && req
            .headers
            .get("x-inertia-partial-component")
            .and_then(|value| value.to_str().ok())
            == Some(component);
    let only: Option<BTreeSet<String>> = partial_match
        .then(|| {
            req.headers
                .get("x-inertia-partial-data")
                .and_then(|v| v.to_str().ok())
                .map(|raw| {
                    raw.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
        })
        .flatten();
    let except: Option<BTreeSet<String>> = partial_match
        .then(|| {
            req.headers
                .get("x-inertia-partial-except")
                .and_then(|v| v.to_str().ok())
                .map(|raw| {
                    raw.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
        })
        .flatten();

    let need_nav = include_nav
        && only.as_ref().is_none_or(|keys| keys.contains("nav"))
        && except.as_ref().is_none_or(|keys| !keys.contains("nav"));
    let mut merged = shared_props(req, need_nav).await?;
    if let Value::Object(map) = page_props {
        for (k, v) in map {
            if !matches!(
                k.as_str(),
                "app" | "auth" | "flash" | "errors" | "old" | "csrfToken" | "nav"
            ) {
                merged.insert(k, v);
            }
        }
    }

    if let Some(only_keys) = only {
        merged.retain(|k, _| {
            only_keys.contains(k) || matches!(k.as_str(), "errors" | "flash" | "csrfToken" | "auth")
        });
    }
    if let Some(except_keys) = except {
        merged.retain(|k, _| {
            !except_keys.contains(k) || matches!(k.as_str(), "errors" | "flash" | "csrfToken")
        });
    }

    if req.method != Method::HEAD {
        req.rendered.store(true, Ordering::Relaxed);
    }

    let page_object = json!({
        "component": component,
        "props": Value::Object(merged),
        "url": current_url,
        "version": version,
        "clearHistory": false,
        "encryptHistory": false,
    });

    if is_inertia {
        let mut response = (status, Json(page_object)).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::HeaderName::from_static("x-inertia"),
            HeaderValue::from_static("true"),
        );
        headers.insert(header::VARY, HeaderValue::from_static("X-Inertia"));
        if let Ok(val) = HeaderValue::from_str(&policy_tag) {
            headers.insert(header::HeaderName::from_static(SHELL_POLICY_HEADER), val);
        }
        return Ok(response);
    }

    let serialized = serde_json::to_string(&page_object).map_err(|_| Failure::Internal)?;
    let safe_json = escape_json_for_script(&serialized);
    let dark_class = if req
        .ctx
        .preferences
        .get("dark-mode-enabled")
        .or_else(|| req.ctx.settings.get("app-dark-mode"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| req.app.config.default_dark_mode())
    {
        " class=\"dark\""
    } else {
        ""
    };
    let app_name = req
        .ctx
        .settings
        .get("app-name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("OxShelf");
    let title = page_object["props"]
        .get("pageTitle")
        .or_else(|| page_object["props"].get("page_title"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map_or_else(|| app_name.to_owned(), |t| format!("{t} — {app_name}"));
    let mount = req.app.mount();
    let css_links: String = assets
        .entry_css
        .iter()
        .map(|css| {
            format!(
                "<link rel=\"stylesheet\" href=\"{}/dist/{}\">",
                escape_html(mount),
                escape_html(css)
            )
        })
        .collect::<Vec<_>>()
        .join("\n    ");
    let custom_head = req.ctx.theme.get("head").map(String::as_str).unwrap_or_default();
    let lang = html_lang_for_locale(&req.ctx.locale);
    let dir = if oxshelf_lang::LocaleManager::is_rtl(&req.ctx.locale) {
        "rtl"
    } else {
        "ltr"
    };

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="{lang}" dir="{dir}"{dark_class}>
<head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <meta name="csrf-token" content="{csrf}">
    <meta name="application-name" content="{app_name_attr}">
    <meta name="oxshelf-mount" content="{mount_attr}">
    <meta property="csp-nonce" content="{nonce}">
    <title>{title}</title>
    <link rel="icon" href="{mount_attr}/favicon.ico">
    {css_links}
    {custom_head}
</head>
<body class="min-h-screen bg-background text-foreground antialiased selection:bg-primary/15 selection:text-foreground">
    <script id="app-page" data-page="app" type="application/json">{safe_json}</script>
    <div id="app"></div>
    <script type="module" nonce="{nonce}" src="{mount_attr}/dist/{entry_js}"></script>
</body>
</html>"#,
        lang = escape_html(&lang),
        dir = dir,
        dark_class = dark_class,
        csrf = escape_html(&req.ctx.csrf_token),
        app_name_attr = escape_html(app_name),
        mount_attr = escape_html(mount),
        nonce = escape_html(&req.ctx.csp_nonce),
        title = escape_html(&title),
        css_links = css_links,
        custom_head = custom_head,
        safe_json = safe_json,
        entry_js = escape_html(&assets.entry_js),
    );

    let mut response = (status, Html(html)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::VARY, HeaderValue::from_static("X-Inertia"));
    if let Ok(val) = HeaderValue::from_str(&policy_tag) {
        headers.insert(header::HeaderName::from_static(SHELL_POLICY_HEADER), val);
    }
    Ok(response)
}

/// Builds the full authorized Library catalog (`books`, `shelves`, facets, permissions) for `Wiki/Library`.
async fn build_library_data(
    req: &WebRequest<'_>,
    initial_tab: &str,
    initial_view: &str,
    is_home: bool,
) -> Result<Value> {
    let actor = req.actor()?;
    let repo = &req.app.repo;
    let now = jiff::ZonedDateTime::now();
    let locale = if req.ctx.locale.is_empty() {
        "en"
    } else {
        req.ctx.locale.as_str()
    };
    let perm = PermissionApplicator::new(repo, actor);

    let map_sort = |field: &str| match field {
        "created_at" => ListingSort::Created,
        "updated_at" => ListingSort::Updated,
        _ => ListingSort::Name,
    };
    let (shelf_field, shelf_desc) = wiki::preferred_sort(req, "bookshelves", "name", false);
    let (book_field, book_desc) = wiki::preferred_sort(req, "books", "name", false);
    let shelf_rows = all_visible_entities(
        repo,
        actor,
        EntityType::Shelf,
        (map_sort(shelf_field), shelf_desc),
    )
    .await?;
    let book_rows =
        all_visible_entities(repo, actor, EntityType::Book, (map_sort(book_field), book_desc)).await?;

    let mut owner_ids: BTreeSet<u32> = BTreeSet::new();
    for b in &book_rows {
        if let Some(id) = b.entity.owned_by.or(b.entity.created_by) {
            owner_ids.insert(id);
        }
    }
    for s in &shelf_rows {
        if let Some(id) = s.entity.owned_by.or(s.entity.created_by) {
            owner_ids.insert(id);
        }
    }
    let owner_id_vec: Vec<u32> = owner_ids.into_iter().collect();
    let profiles = repo.user_profiles_by_ids(&owner_id_vec).await?;

    let shelf_ids: Vec<u64> = shelf_rows.iter().map(|s| s.entity.key.id).collect();
    let shelf_members = repo.visible_shelf_book_links(actor, &shelf_ids).await?;
    let mut book_primary_shelf: HashMap<u64, (u64, String)> = HashMap::new();
    for s in &shelf_rows {
        let sid = s.entity.key.id;
        if let Some(ids) = shelf_members.get(&sid) {
            for &bid in ids {
                book_primary_shelf
                    .entry(bid)
                    .or_insert_with(|| (sid, s.entity.name.clone()));
            }
        }
    }

    let book_ids: Vec<u64> = book_rows.iter().map(|b| b.entity.key.id).collect();
    let book_page_counts = repo.visible_book_published_page_counts(actor, &book_ids).await?;
    let mut workflow_counts = repo.book_workflow_counts(actor).await?;
    let mut tags_by_book = TagRepo::new(repo)
        .for_entities(actor, EntityType::Book, &book_ids)
        .await?;
    let book_keys: Vec<EntityKey> = book_rows.iter().map(|b| b.entity.key).collect();
    let covers = repo.entity_cover_paths(&book_keys).await?;
    let book_entities: Vec<Entity> = book_rows.iter().map(|b| b.entity.clone()).collect();
    let book_perms = perm
        .check_ownable_user_access_batch(
            &book_entities,
            &[
                Permission::BookUpdate,
                Permission::BookDelete,
                Permission::RestrictionsManage,
            ],
        )
        .await?;
    let can_export = actor.has(Permission::ContentExport);

    let mut books = Vec::with_capacity(book_rows.len());
    let mut tag_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut owner_map: BTreeMap<u32, (String, usize)> = BTreeMap::new();
    let mut total_pages = 0usize;

    for b in &book_rows {
        let bid = b.entity.key.id;
        let page_count = book_page_counts.get(&bid).copied().unwrap_or(0);
        total_pages += page_count;

        let entity_tags = tags_by_book.remove(&bid).unwrap_or_default();
        let mut tag_labels = Vec::new();
        for t in entity_tags {
            let label = if t.value.is_empty() {
                t.name.clone()
            } else {
                format!("{}: {}", t.name, t.value)
            };
            *tag_counts.entry(label.clone()).or_insert(0) += 1;
            tag_labels.push(label);
        }

        let owner_id = b.entity.owned_by.or(b.entity.created_by).unwrap_or(0);
        let (owner_name, owner_avatar) = profiles.get(&owner_id).map_or_else(
            || ("Unknown".to_owned(), String::new()),
            |info| {
                let avatar = info
                    .avatar_path
                    .as_deref()
                    .filter(|p| p.trim() != "/user_avatar.png")
                    .and_then(|p| safe_image_url(req.app, p))
                    .unwrap_or_default();
                (info.name.clone(), avatar)
            },
        );
        if owner_id != 0 {
            owner_map
                .entry(owner_id)
                .and_modify(|(_, c)| *c += 1)
                .or_insert_with(|| (owner_name.clone(), 1));
        }

        let (shelf_id, shelf_name) = book_primary_shelf
            .get(&bid)
            .cloned()
            .unwrap_or((0, "Unshelved".to_owned()));
        let updated_ts = b
            .entity
            .updated_at
            .or(b.entity.created_at)
            .map_or(0, |t| t.unix_timestamp());
        let created_ts = b.entity.created_at.map_or(0, |t| t.unix_timestamp());
        let updated_relative = b
            .entity
            .updated_at
            .or(b.entity.created_at)
            .and_then(|t| wiki::relative_activity_time(t, &now, locale))
            .unwrap_or_else(|| "recently".to_owned());
        let base = req.app.location(&format!("/books/{}", b.entity.slug));
        let flags = book_perms.get(&b.entity.key).map(Vec::as_slice).unwrap_or(&[]);
        let cover_url = covers
            .get(&b.entity.key)
            .and_then(|path| safe_image_url(req.app, path))
            .unwrap_or_default();
        let wf_rows = workflow_counts.remove(&bid).unwrap_or_default();
        let (mut wf_verified, mut wf_in_review, mut wf_outdated, mut wf_draft) = (0i64, 0i64, 0i64, 0i64);
        for (st, count) in wf_rows {
            match st {
                oxshelf_core::knowledge_graph::WorkflowStatus::Verified => wf_verified += count,
                oxshelf_core::knowledge_graph::WorkflowStatus::InReview => wf_in_review += count,
                oxshelf_core::knowledge_graph::WorkflowStatus::Outdated => wf_outdated += count,
                oxshelf_core::knowledge_graph::WorkflowStatus::Draft => wf_draft += count,
            }
        }
        let mut statuses = Vec::new();
        if wf_verified > 0 {
            statuses.push("verified");
        }
        if wf_in_review > 0 {
            statuses.push("in_review");
        }
        if wf_outdated > 0 {
            statuses.push("outdated");
        }
        if wf_draft > 0 {
            statuses.push("draft");
        }

        books.push(json!({
            "id": bid,
            "name": b.entity.name,
            "slug": b.entity.slug,
            "monogram": initials(&b.entity.name),
            "description": b.excerpt,
            "url": base,
            "edit_url": format!("{base}/edit"),
            "permissions_url": format!("{base}/permissions"),
            "export_pdf_url": format!("{base}/export/pdf"),
            "delete_url": format!("{base}/delete"),
            "cover_url": cover_url,
            "shelf_id": shelf_id,
            "shelf_name": shelf_name,
            "hue": hue_index(if shelf_id != 0 { shelf_id } else { bid }),
            "tags": tag_labels,
            "page_count": page_count,
            "statuses": statuses,
            "workflow": {
                "verified": wf_verified,
                "in_review": wf_in_review,
                "outdated": wf_outdated,
                "draft": wf_draft,
            },
            "owner_id": owner_id,
            "owner_name": owner_name,
            "owner_initials": initials(&owner_name),
            "owner_hue": hue_index(u64::from(owner_id)),
            "owner_avatar": owner_avatar,
            "updated_ts": updated_ts,
            "created_ts": created_ts,
            "updated_relative": updated_relative,
            "can_update": flags.first().copied().unwrap_or(false),
            "can_delete": flags.get(1).copied().unwrap_or(false),
            "can_permissions": flags.get(2).copied().unwrap_or(false),
            "can_export": can_export,
        }));
    }

    let shelf_entities: Vec<Entity> = shelf_rows.iter().map(|s| s.entity.clone()).collect();
    let shelf_perms = perm
        .check_ownable_user_access_batch(
            &shelf_entities,
            &[Permission::BookshelfUpdate, Permission::BookshelfDelete],
        )
        .await?;
    let shelf_keys: Vec<EntityKey> = shelf_rows.iter().map(|s| s.entity.key).collect();
    let shelf_covers = repo.entity_cover_paths(&shelf_keys).await?;

    let mut shelves = Vec::with_capacity(shelf_rows.len());
    let mut writable_shelves = Vec::new();
    for s in &shelf_rows {
        let sid = s.entity.key.id;
        let member_ids = shelf_members.get(&sid).map(Vec::as_slice).unwrap_or(&[]);
        let page_count: usize = member_ids
            .iter()
            .map(|bid| book_page_counts.get(bid).copied().unwrap_or(0))
            .sum();
        let owner_id = s.entity.owned_by.or(s.entity.created_by).unwrap_or(0);
        let (owner_name, owner_avatar) = profiles.get(&owner_id).map_or_else(
            || ("Unknown".to_owned(), String::new()),
            |info| {
                let avatar = info
                    .avatar_path
                    .as_deref()
                    .filter(|p| p.trim() != "/user_avatar.png")
                    .and_then(|p| safe_image_url(req.app, p))
                    .unwrap_or_default();
                (info.name.clone(), avatar)
            },
        );
        let updated_relative = s
            .entity
            .updated_at
            .or(s.entity.created_at)
            .and_then(|t| wiki::relative_activity_time(t, &now, locale))
            .unwrap_or_else(|| "recently".to_owned());
        let flags = shelf_perms.get(&s.entity.key).map(Vec::as_slice).unwrap_or(&[]);
        let can_update = flags.first().copied().unwrap_or(false);
        let can_delete = flags.get(1).copied().unwrap_or(false);
        let base = req.app.location(&format!("/shelves/{}", s.entity.slug));
        let cover_url = shelf_covers
            .get(&s.entity.key)
            .and_then(|path| safe_image_url(req.app, path))
            .unwrap_or_default();
        if can_update {
            writable_shelves.push(json!({ "id": sid, "name": s.entity.name }));
        }
        shelves.push(json!({
            "id": sid,
            "name": s.entity.name,
            "slug": s.entity.slug,
            "monogram": initials(&s.entity.name),
            "description": s.excerpt,
            "url": base,
            "edit_url": format!("{base}/edit"),
            "delete_url": format!("{base}/delete"),
            "cover_url": cover_url,
            "hue": hue_index(sid),
            "book_count": member_ids.len(),
            "page_count": page_count,
            "owner_id": owner_id,
            "owner_name": owner_name,
            "owner_initials": initials(&owner_name),
            "owner_hue": hue_index(u64::from(owner_id)),
            "owner_avatar": owner_avatar,
            "updated_relative": updated_relative,
            "can_update": can_update,
            "can_delete": can_delete,
        }));
    }

    let tag_facets: Vec<Value> = tag_counts
        .into_iter()
        .take(32)
        .map(|(label, count)| json!({ "label": label, "count": count }))
        .collect();
    let owner_facets: Vec<Value> = owner_map
        .into_iter()
        .take(32)
        .map(|(id, (name, count))| json!({ "id": id, "name": name, "count": count }))
        .collect();
    let status_facets: Vec<Value> = graph::status_choices()
        .map(|st| json!({ "key": st.as_str(), "label": graph::status_label(st) }))
        .collect();

    Ok(json!({
        "initialTab": initial_tab,
        "initialView": initial_view,
        "isHome": is_home,
        "totalPages": total_pages,
        "books": books,
        "shelves": shelves,
        "writableShelves": writable_shelves,
        "tagFacets": tag_facets,
        "ownerFacets": owner_facets,
        "statusFacets": status_facets,
        "canCreateBook": actor.has(Permission::BookCreateAll) || actor.has(Permission::BookCreateOwn),
        "canCreateShelf": actor.has(Permission::BookshelfCreateAll) || actor.has(Permission::BookshelfCreateOwn),
        "createBookUrl": req.app.location("/create-book"),
        "createShelfUrl": req.app.location("/create-shelf"),
    }))
}

/// Loads page actions (favourite, watch, workflow status, permissions, export URLs) for `Wiki/PageShow`.
async fn build_page_meta(req: &WebRequest<'_>, page_id: u64) -> Result<(Value, Value)> {
    let actor = req.actor()?;
    let repo = &req.app.repo;
    let Some(link) = repo
        .resolve_link(actor, page_id)
        .await?
        .filter(|link| !link.page.draft)
    else {
        return Ok((Value::Null, Value::Null));
    };
    let page = link.page;
    let mirrored = repo
        .visible_mirror_source(actor, page.entity.key)
        .await?
        .is_some();
    let perm = PermissionApplicator::new(repo, actor);
    let can_edit = !mirrored
        && perm
            .check_ownable_user_access(&page.entity, Permission::PageUpdate)
            .await?;
    let can_delete = !mirrored
        && perm
            .check_ownable_user_access(&page.entity, Permission::PageDelete)
            .await?;
    let can_copy =
        !mirrored && (actor.has(Permission::PageCreateAll) || actor.has(Permission::PageCreateOwn));
    let can_move = can_edit && can_delete;
    let can_permissions = perm
        .check_ownable_user_access(&page.entity, Permission::RestrictionsManage)
        .await?;
    let can_export = actor.has(Permission::ContentExport);
    let can_revisions = actor.has(Permission::RevisionViewAll);
    let can_watch = !actor.is_guest() && actor.has(Permission::ReceiveNotifications);

    let is_favourite = if actor.is_guest() {
        false
    } else {
        Favourites::new(repo).contains(actor, page.entity.key).await?
    };
    let (watch_level, watch_effective) = if can_watch {
        let watches = Watches::new(repo);
        let eff = watches.effective_level(actor, &page.entity).await?;
        let own = watches
            .level(actor, page.entity.key)
            .await
            .unwrap_or(WatchLevel::Default);
        (own.as_str().to_owned(), eff.as_str().to_owned())
    } else {
        ("default".to_owned(), "default".to_owned())
    };
    let base_path = wiki::url(&page.entity, &link.book_slug, false);
    let base = req.app.location(&base_path);

    let page_menu = json!({
        "is_member": !actor.is_guest(),
        "is_favourite": is_favourite,
        "can_watch": can_watch,
        "watch_level": watch_level,
        "watch_effective": watch_effective,
        "is_watching": matches!(watch_effective.as_str(), "new" | "updates" | "comments"),
        "can_revisions": can_revisions,
        "revision_count": if can_revisions { page.revision_count } else { 0 },
        "can_edit": can_edit,
        "can_copy": can_copy,
        "can_move": can_move,
        "can_permissions": can_permissions,
        "can_export": can_export,
        "can_delete": can_delete,
        "edit_url": format!("{base}/edit"),
        "revisions_url": if can_revisions { format!("{base}/revisions") } else { String::new() },
        "copy_url": format!("{base}/copy"),
        "move_url": format!("{base}/move"),
        "permissions_url": format!("{base}/permissions"),
        "export_pdf_url": format!("{base}/export/pdf"),
        "export_md_url": format!("{base}/export/markdown"),
        "export_html_url": format!("{base}/export/html"),
        "export_txt_url": format!("{base}/export/plaintext"),
        "export_zip_url": format!("{base}/export/zip"),
        "delete_url": format!("{base}/delete"),
    });

    let current = repo
        .page_extension(page_id)
        .await?
        .and_then(|e| e.workflow_status);
    let options: Vec<Value> = graph::status_choices()
        .map(|status| {
            json!({
                "key": status.as_str(),
                "label": graph::status_label(status),
            })
        })
        .collect();
    let workflow = json!({
        "can_edit": can_edit,
        "status": current.map(|s| s.as_str()).unwrap_or_default(),
        "label": current.map(graph::status_label).unwrap_or("No status"),
        "options": options,
    });

    Ok((page_menu, workflow))
}

/// Renders one of the main wiki workspace screens through Inertia.
pub(in crate::web) async fn render_shell(
    req: &mut WebRequest<'_>,
    _path: &str,
    shell: V2ShellData,
) -> Result<Response> {
    let shell_meta = json!({
        "activeNav": shell.active_nav,
        "activeShelfId": shell.active_shelf_id,
        "activeBookId": shell.active_book_id,
        "activeChapterId": shell.active_chapter_id,
        "activePageId": shell.active_page_id,
        "breadcrumbs": shell.breadcrumbs,
        "newUrl": shell.new_url,
        "newLabel": shell.new_label,
        "editUrl": shell.edit_url,
        "pageHeadings": shell.page_headings,
        "exportPdfUrl": shell.export_pdf_url,
        "pageId": shell.page_id,
    });

    let (component, screen_props) = match shell.screen {
        V2Screen::Home(data) => ("Wiki/Home", data),
        V2Screen::Library {
            initial_tab,
            initial_view,
            is_home,
        } => {
            let catalog = build_library_data(req, &initial_tab, &initial_view, is_home).await?;
            ("Wiki/Library", catalog)
        }
        V2Screen::Shelf(data) => ("Wiki/ShelfShow", data),
        V2Screen::Book(data) => ("Wiki/BookShow", data),
        V2Screen::Chapter(data) => ("Wiki/ChapterShow", data),
        V2Screen::Page(mut data) => {
            if let Some(page_id) = shell.page_id {
                let (page_menu, workflow) = build_page_meta(req, page_id).await?;
                if let Some(obj) = data.as_object_mut() {
                    obj.insert("page_menu".into(), page_menu);
                    obj.insert("workflow".into(), workflow);
                }
            }
            ("Wiki/PageShow", data)
        }
        V2Screen::Editor(data) => ("Wiki/PageEdit", data),
        V2Screen::CreatePage(data) => ("Wiki/PageCreate", data),
        V2Screen::RecentlyUpdated(data) => ("Wiki/RecentlyUpdated", data),
    };

    let props = json!({
        "pageTitle": shell.page_title,
        "activeNav": shell.active_nav,
        "activeShelfId": shell.active_shelf_id,
        "activeBookId": shell.active_book_id,
        "activeChapterId": shell.active_chapter_id,
        "activePageId": shell.active_page_id,
        "breadcrumbs": shell.breadcrumbs,
        "shell": shell_meta,
        "screen": screen_props,
    });
    render(req, component, props, StatusCode::OK, true).await
}

type ViewMapping = (&'static str, bool, Option<(&'static str, &'static str)>);

/// Maps a legacy full-page view name to an Inertia Vue component + whether to include sidebar nav + extra tag.
fn map_view(view: &str) -> Option<ViewMapping> {
    Some(match view {
        // Authentication & MFA
        "auth.login" => ("Auth/Login", false, Some(("mode", "standard"))),
        "auth.sign-in-code" => ("Auth/SignInCode", false, None),
        "auth.login-initiate" => ("Auth/Login", false, Some(("mode", "initiate"))),
        "auth.register" => ("Auth/Register", false, None),
        "auth.register-confirm" => ("Auth/RegisterConfirm", false, Some(("stage", "sent"))),
        "auth.register-confirm-awaiting" => ("Auth/RegisterConfirm", false, Some(("stage", "awaiting"))),
        "auth.register-confirm-accept" => ("Auth/RegisterConfirm", false, Some(("stage", "accept"))),
        "auth.passwords.email" => ("Auth/ForgotPassword", false, None),
        "auth.passwords.reset" => ("Auth/ResetPassword", false, Some(("mode", "reset"))),
        "auth.invite-set-password" => ("Auth/ResetPassword", false, Some(("mode", "invite"))),
        "mfa.verify" => ("Auth/MfaVerify", false, None),
        "mfa.setup" => ("Auth/MfaSetup", false, Some(("step", "overview"))),
        "mfa.totp-generate" => ("Auth/MfaSetup", false, Some(("step", "totp"))),
        "mfa.backup-codes-generate" => ("Auth/MfaSetup", false, Some(("step", "backup-codes"))),

        // MCP OAuth Consent
        "mcp.approve" => ("Mcp/Approve", false, None),
        "mcp.problem" => ("Mcp/Problem", false, None),

        // Errors
        "errors.403" => ("Error", false, Some(("statusCode", "403"))),
        "errors.404" => ("Error", false, Some(("statusCode", "404"))),
        "errors.500" => ("Error", false, Some(("statusCode", "500"))),

        // Search, Tags, Favourites, Imports, API Docs, Profiles
        "search.all" => ("Search/Index", true, None),
        "tags.index" => ("Tags/Index", true, None),
        "common.detailed-listing-with-more" => ("Favourites/Index", true, None),
        "common.detailed-listing-paginated" => ("Wiki/RecentlyUpdated", true, None),
        "exports.import" => ("Imports/Index", true, Some(("mode", "index"))),
        "exports.import-show" => ("Imports/Index", true, Some(("mode", "show"))),
        "api-docs.index" => ("ApiDocs/Index", true, None),
        "users.profile" => ("Users/Profile", true, None),

        // Account Settings
        "users.account.profile" => ("Account/Profile", true, None),
        "users.account.auth" => ("Account/Auth", true, None),
        "users.account.interface" => ("Account/Interface", true, None),
        "users.account.notifications" => ("Account/Notifications", true, None),
        "users.account.shortcuts" => ("Account/Shortcuts", true, None),
        "users.account.delete" => ("Account/Delete", true, None),
        "users.api-tokens.create" => ("Account/ApiTokens", true, Some(("action", "create"))),
        "users.api-tokens.edit" => ("Account/ApiTokens", true, Some(("action", "edit"))),
        "users.api-tokens.delete" => ("Account/ApiTokens", true, Some(("action", "delete"))),

        // Admin Settings
        "settings.categories.features" => ("Settings/Features", true, None),
        "settings.categories.customization" => ("Settings/Customization", true, None),
        "settings.categories.registration" => ("Settings/Registration", true, None),
        "settings.categories.sorting" => ("Settings/Sorting", true, Some(("action", "index"))),
        "settings.sort-rules.create" => ("Settings/Sorting", true, Some(("action", "create"))),
        "settings.sort-rules.edit" => ("Settings/Sorting", true, Some(("action", "edit"))),
        "settings.layouts.edit" => ("Settings/LayoutEdit", true, None),
        "settings.users.index" => ("Settings/UsersIndex", true, None),
        "users.create" => ("Settings/UserForm", true, Some(("action", "create"))),
        "users.edit" => ("Settings/UserForm", true, Some(("action", "edit"))),
        "users.delete" => ("Settings/UserForm", true, Some(("action", "delete"))),
        "settings.roles.index" => ("Settings/RolesIndex", true, None),
        "settings.roles.create" => ("Settings/RoleForm", true, Some(("action", "create"))),
        "settings.roles.edit" => ("Settings/RoleForm", true, Some(("action", "edit"))),
        "settings.roles.delete" => ("Settings/RoleForm", true, Some(("action", "delete"))),
        "settings.audit" => ("Settings/AuditIndex", true, None),
        "settings.webhooks.index" => ("Settings/WebhooksIndex", true, None),
        "settings.webhooks.create" => ("Settings/WebhookForm", true, Some(("action", "create"))),
        "settings.webhooks.edit" => ("Settings/WebhookForm", true, Some(("action", "edit"))),
        "settings.webhooks.delete" => ("Settings/WebhookForm", true, Some(("action", "delete"))),
        "settings.maintenance" => ("Settings/Maintenance", true, None),
        "settings.duplicates" => ("Settings/Duplicates", true, None),
        "settings.recycle-bin.index" => ("RecycleBin/Index", true, Some(("action", "index"))),
        "settings.recycle-bin.restore" => ("RecycleBin/Index", true, Some(("action", "restore"))),
        "settings.recycle-bin.destroy" => ("RecycleBin/Index", true, Some(("action", "destroy"))),

        // Wiki Forms & Secondary Entity Views
        "shelves.create" => ("Wiki/ShelfForm", true, Some(("action", "create"))),
        "shelves.edit" => ("Wiki/ShelfForm", true, Some(("action", "edit"))),
        "books.create" => ("Wiki/BookForm", true, Some(("action", "create"))),
        "books.edit" => ("Wiki/BookForm", true, Some(("action", "edit"))),
        "books.sort" => ("Wiki/BookSort", true, None),
        "chapters.create" => ("Wiki/ChapterForm", true, Some(("action", "create"))),
        "chapters.edit" => ("Wiki/ChapterForm", true, Some(("action", "edit"))),
        "chapters.move" => ("Wiki/ChapterMove", true, None),
        "pages.guest-create" => ("Wiki/PageCreate", true, Some(("guest", "true"))),
        "pages.edit" => ("Wiki/PageEdit", true, Some(("guest", "true"))),
        "pages.revisions" => ("Wiki/PageRevisions", true, None),
        "pages.revision" => ("Wiki/PageRevisionShow", true, None),
        "pages.move" => ("Wiki/PageMove", true, None),
        "shelves.copy" => ("Wiki/EntityCopy", true, Some(("entityKind", "shelf"))),
        "books.copy" => ("Wiki/EntityCopy", true, Some(("entityKind", "book"))),
        "chapters.copy" => ("Wiki/EntityCopy", true, Some(("entityKind", "chapter"))),
        "pages.copy" => ("Wiki/EntityCopy", true, Some(("entityKind", "page"))),
        "shelves.delete" => ("Wiki/EntityDelete", true, Some(("entityKind", "shelf"))),
        "books.delete" => ("Wiki/EntityDelete", true, Some(("entityKind", "book"))),
        "chapters.delete" => ("Wiki/EntityDelete", true, Some(("entityKind", "chapter"))),
        "pages.delete" => ("Wiki/EntityDelete", true, Some(("entityKind", "page"))),
        "shelves.permissions" => ("Wiki/EntityPermissions", true, Some(("entityKind", "shelf"))),
        "books.permissions" => ("Wiki/EntityPermissions", true, Some(("entityKind", "book"))),
        "chapters.permissions" => ("Wiki/EntityPermissions", true, Some(("entityKind", "chapter"))),
        "pages.permissions" => ("Wiki/EntityPermissions", true, Some(("entityKind", "page"))),
        "shelves.references" => ("Wiki/EntityReferences", true, Some(("entityKind", "shelf"))),
        "books.references" => ("Wiki/EntityReferences", true, Some(("entityKind", "book"))),
        "chapters.references" => ("Wiki/EntityReferences", true, Some(("entityKind", "chapter"))),
        "pages.references" => ("Wiki/EntityReferences", true, Some(("entityKind", "page"))),

        _ => return None,
    })
}

/// Renders a named view via Inertia if it maps to a full-page Vue component,
/// or returns `Ok(None)` for legacy HTML AJAX fragments and Scalar standalone docs.
pub(super) async fn render_view(req: &WebRequest<'_>, view: &str, data: &Value) -> Result<Option<Response>> {
    let Some((component, include_nav, tag)) = map_view(view) else {
        return Ok(None);
    };
    let mut props = data.as_object().cloned().unwrap_or_default();
    if view.starts_with("settings.categories.") {
        props.insert("settings".to_owned(), Value::Object(req.ctx.settings.clone()));
    }
    if view == "auth.login" {
        let request_email = req
            .ctx
            .session
            .get("request-email")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        props.insert("request_email".to_owned(), json!(request_email));
    }
    if view == "mcp.approve"
        && let Some(mcp_client) = props.remove("app")
    {
        props.insert("mcpApp".to_owned(), mcp_client);
    }
    if let Some((k, v)) = tag {
        props.insert(k.to_owned(), json!(v));
    }
    if !props.contains_key("pageTitle")
        && let Some(title) = props.get("page_title").cloned()
    {
        props.insert("pageTitle".to_owned(), title);
    }
    let status = match view {
        "errors.403" => StatusCode::FORBIDDEN,
        "errors.404" => StatusCode::NOT_FOUND,
        "errors.500" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::OK,
    };
    let resp = render(req, component, Value::Object(props), status, include_nav).await?;
    Ok(Some(resp))
}
