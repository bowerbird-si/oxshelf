//! Shared v2 shell payload, host view rendering, and UI metadata helpers.

use super::{WireHost, forward, framework_error};
use crate::web::{
    Body, Failure, HeaderValue, Method, Response, Result, SHELL_POLICY_HEADER, StatusCode, WebApp,
    WebRequest, json,
};
use axum::http::header;
use oxshelf_core::{
    auth::UserContext,
    entities::{EntityMeta, ListingSort},
    models::EntityType,
    permissions::Permission,
    repository::Repository,
};
use serde_json::Value;

/// Loads all authorized entities of `kind` in deterministic paginated chunks so v2 UI views
/// never silently truncate catalogs before filtering, sorting, or counting.
pub(super) async fn all_visible_entities(
    repo: &Repository,
    actor: &UserContext,
    kind: EntityType,
    sort: (ListingSort, bool),
) -> oxwire::Result<Vec<EntityMeta>> {
    const CHUNK: u32 = 1000;
    let mut out = Vec::new();
    let mut offset = 0u64;
    loop {
        let batch = repo
            .visible_entities_page(actor, kind, sort, CHUNK, offset)
            .await
            .map_err(|err| framework_error(err.into()))?;
        let count = batch.len();
        out.extend(batch);
        if count < CHUNK as usize {
            break;
        }
        offset = offset.saturating_add(u64::from(CHUNK));
    }
    Ok(out)
}

/// Screen-specific payload rendered inside `oxshelf-wire::v2-layout`.
#[derive(Clone)]
pub(in crate::web) enum V2Screen {
    /// Workspace home screen (default view).
    Home(Value),
    /// Dense Library screen (`ox-library` for `/books` and `/shelves`).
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
    /// Recently updated pages list (`/pages/recently-updated`).
    RecentlyUpdated(Value),
}

/// Authorized screen data built by `wiki.rs` for one GET/HEAD v2 shell mount.
#[derive(Clone)]
pub(in crate::web) struct V2ShellData {
    /// Optional page title segment (empty on root `/` so `<title>` shows app name).
    pub page_title: String,
    /// Active top-level sidebar nav key: `"home"`, `"library"`, `"recent"`, or `""`.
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
    /// Active page ID when viewing a published page (used by `ox-page-menu`).
    pub page_id: Option<u64>,
    /// Active page base URL (unmounted path, e.g. `/books/guide/page/intro`).
    pub page_base_path: Option<String>,
    /// Screen-specific view data.
    pub screen: V2Screen,
}

/// Extracts uppercase 1-2 character initials from a display name.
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

/// Returns the first settings destination the actor is authorized to open.
pub(super) fn settings_destination(actor: &UserContext) -> Option<&'static str> {
    if actor.is_guest() {
        return None;
    }
    if actor.has(Permission::SettingsManage) {
        Some("/settings")
    } else if actor.has(Permission::UsersManage) {
        Some("/settings/users")
    } else if actor.has(Permission::UserRolesManage) {
        Some("/settings/roles")
    } else {
        None
    }
}

/// Validates and normalizes a local path or HTTP(S) URL for image `src` attributes.
/// Rejects unsafe schemes (`javascript:`, `data:`, etc.), protocol-relative URLs (`//`),
/// backslashes, and control characters, including on imported BookStack settings.
pub(in crate::web) fn safe_image_url(app: &WebApp, raw: &str) -> Option<String> {
    safe_web_url(Some(app), raw)
}

fn safe_link_url(raw: &str) -> Option<String> {
    safe_web_url(None, raw)
}

fn safe_web_url(app: Option<&WebApp>, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return None;
    }
    if trimmed.starts_with('/') {
        if trimmed.starts_with("//") {
            return None;
        }
        if let Some(app) = app {
            let mount = app.mount();
            if !mount.is_empty() && (trimmed == mount || trimmed.starts_with(&format!("{mount}/"))) {
                return Some(trimmed.to_owned());
            }
            return Some(app.location(trimmed));
        }
        return Some(trimmed.to_owned());
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some() {
        Some(parsed.to_string())
    } else {
        None
    }
}

fn valid_hex_color(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    let hex = trimmed.strip_prefix('#')?;
    let valid_len = matches!(hex.len(), 3 | 6);
    (valid_len && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(trimmed)
}

fn custom_brand_css(settings: &serde_json::Map<String, Value>) -> Option<String> {
    let light = settings
        .get("app-color")
        .and_then(Value::as_str)
        .and_then(valid_hex_color);
    let dark = settings
        .get("app-color-dark")
        .and_then(Value::as_str)
        .and_then(valid_hex_color);
    let light_alpha = settings
        .get("app-color-light")
        .and_then(Value::as_str)
        .filter(|val| {
            val.starts_with("rgba(")
                && val.ends_with(')')
                && val
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'(' | b')' | b',' | b'.' | b' '))
        });
    // Only emit an override when the operator customized app-color away from BookStack's stock default.
    let customized_light = light.filter(|c| !c.eq_ignore_ascii_case("#206ea7"));
    let customized_dark = dark.filter(|c| !c.eq_ignore_ascii_case("#195785"));
    if customized_light.is_none() && customized_dark.is_none() {
        return None;
    }
    let mut css = String::new();
    if let Some(color) = customized_light {
        css.push_str(":root{--brand:");
        css.push_str(color);
        css.push_str(";--primary:");
        css.push_str(color);
        if let Some(alpha) = light_alpha {
            css.push_str(";--color-primary-light:");
            css.push_str(alpha);
        }
        css.push('}');
    }
    if let Some(color) = customized_dark {
        css.push_str(".dark{--brand:");
        css.push_str(color);
        css.push_str(";--primary:");
        css.push_str(color);
        css.push('}');
    }
    Some(css)
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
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

fn render_comment_branches_html(screen: &Value, key: &str) -> String {
    let Some(branches) = screen.get(key).and_then(Value::as_array) else {
        return String::new();
    };
    let mut out = String::new();
    for branch in branches {
        let Some(nodes) = branch.as_array() else {
            continue;
        };
        let mut depth = 0usize;
        for node in nodes {
            if let Some(c) = node.get("comment") {
                let local_id = c.get("local_id").and_then(Value::as_u64).unwrap_or(0);
                let author = escape_html(
                    c.get("created_by")
                        .and_then(|u| u.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("User"),
                );
                let created = escape_html(
                    c.get("created_at_relative")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("recently"),
                );
                let safe_html = c.get("safe_html").and_then(Value::as_str).unwrap_or_default();
                out.push_str(&format!(
                    "<div class=\"comment-branch\" id=\"comment-{local_id}\" option:page-comment:comment-local-id=\"{local_id}\"><article class=\"ox-comment\"><div class=\"ox-comment-head\"><b>{author}</b><span>{created}</span></div><div class=\"ox-comment-body\">{safe_html}</div></article><div class=\"comment-branch-children flex\">"
                ));
                depth += 1;
            } else if depth > 0 {
                out.push_str("</div></div>");
                depth -= 1;
            }
        }
        for _ in 0..depth {
            out.push_str("</div></div>");
        }
    }
    out
}

fn html_lang_for_locale(locale: &str) -> String {
    let key = if locale.is_empty() { "en" } else { locale };
    oxshelf_lang::LocaleManager::locale_map()
        .iter()
        .find(|&&(code, _)| code == key)
        .map_or_else(|| key.replace('_', "-"), |&(_, mapped)| mapped.replace('_', "-"))
}

/// Computes a stable policy fingerprint combining the v2 navigation mode, the
/// normalized effective CSP directives (excluding the per-response nonce), and a
/// non-secret session-bound HMAC digest so any CSP or authentication/session
/// change forces a full document reload before swapping the DOM.
pub(super) fn shell_policy_tag(app: &WebApp, actor: &UserContext, csrf_token: &str) -> String {
    let mode = if app.uses_v2_shell() && app.scripts_filtered() {
        "v2-strict"
    } else {
        "v2-full"
    };
    let (normalized_csp, allow_ext_frames) =
        crate::web::m4c_themes::content_security_policy(&app.config, "__OXSHELF_NONCE__");
    let principal = format!("{}:{}:{}", actor.id(), actor.security_epoch(), actor.is_guest());
    let session_digest = oxshelf_core::auth::derive_session_binding(&app.wire_key, &principal, csrf_token);
    let payload = format!(
        "{mode}\n{normalized_csp}\n{}\n{session_digest}",
        if allow_ext_frames { "1" } else { "0" }
    );
    let digest = oxshelf_core::auth::sha256_hex(payload.as_bytes());
    format!("{mode}-{}", &digest[..24])
}

/// Renders a v2 shell screen through the unified Oxwire host.
pub(in crate::web) async fn render_v2(
    req: &mut WebRequest<'_>,
    path: &str,
    shell: V2ShellData,
) -> Result<Response> {
    let actor = req.actor()?.clone();
    let policy = shell_policy_tag(req.app, &actor, &req.ctx.csrf_token);
    let mut response = forward(req, Method::GET, path, None, Some(shell), Body::empty()).await?;
    match response.status() {
        StatusCode::OK => {
            if let Ok(value) = HeaderValue::from_str(&policy) {
                response.headers_mut().insert(SHELL_POLICY_HEADER, value);
            }
            if !req.headers.contains_key("x-livewire-navigate") {
                return Ok(response);
            }
            // The v2 stylesheet contains the wire directive defaults. Livewire
            // serializes the DOM during history navigation, stripping nonce
            // attributes in the process. Do not feed its parser an inline
            // copy of the framework's stylesheet.
            let (mut parts, body) = response.into_parts();
            let bytes = axum::body::to_bytes(body, oxwire::OxwireConfig::default().max_output_bytes)
                .await
                .map_err(|_| Failure::Internal)?;
            let mut html = String::from_utf8(bytes.to_vec()).map_err(|_| Failure::Internal)?;
            let style = format!(
                "<!-- Livewire Styles --><style nonce=\"{}\" data-livewire-style>",
                req.ctx.csp_nonce
            );
            if let Some(start) = html.find(&style)
                && let Some(end) = html[start + style.len()..].find("</style>")
            {
                html.replace_range(start..start + style.len() + end + "</style>".len(), "");
            }
            parts.headers.remove(header::CONTENT_LENGTH);
            Ok(Response::from_parts(parts, Body::from(html)))
        }
        status => Err(Failure::Status(status)),
    }
}

/// Inner Oxwire GET handler backing all mounted v2 shell routes.
pub(super) async fn host(request: laravel::http::Request) -> oxwire::Result<oxwire::PageView> {
    let host = request
        .extension::<WireHost>()
        .ok_or_else(|| laravel::abort(403))?;
    let actor = host.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
    let shell = host.v2_shell.as_ref().ok_or_else(|| laravel::abort(403))?;
    laravel::view::use_csp_nonce(&host.view.csp_nonce);

    let dark = host
        .view
        .preferences
        .get("dark-mode-enabled")
        .or_else(|| host.view.settings.get("app-dark-mode"))
        .or_else(|| host.view.settings.get("dark-mode-enabled"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| host.app.config.default_dark_mode());
    let locale_key = if host.view.locale.is_empty() {
        "en"
    } else {
        host.view.locale.as_str()
    };
    let lang = html_lang_for_locale(locale_key);
    let dir = if oxshelf_lang::LocaleManager::is_rtl(locale_key) {
        "rtl"
    } else {
        "ltr"
    };
    let app_name = host
        .view
        .settings
        .get("app-name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("OxShelf")
        .to_owned();
    let full_title = if shell.page_title.is_empty() {
        app_name.clone()
    } else {
        format!("{} | {app_name}", shell.page_title)
    };
    let app_logo = host
        .view
        .settings
        .get("app-logo")
        .and_then(Value::as_str)
        .and_then(|path| safe_image_url(&host.app, path))
        .unwrap_or_default();
    let custom_head = host.view.theme.get("head").cloned().unwrap_or_default();
    let footer_links: Vec<Value> = host
        .view
        .settings
        .get("app-footer-links")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let label = item.get("label").and_then(Value::as_str)?.trim();
                    let url = safe_link_url(item.get("url").and_then(Value::as_str)?)?;
                    if label.is_empty() {
                        return None;
                    }
                    Some(json!({ "label": label, "url": url }))
                })
                .collect()
        })
        .unwrap_or_default();

    let is_guest = actor.is_guest();
    let user_name = host
        .view
        .user
        .as_ref()
        .and_then(|u| u.get("name"))
        .and_then(Value::as_str)
        .unwrap_or(if is_guest {
            "Guest"
        } else {
            actor.user().name.as_str()
        })
        .to_owned();
    let user_avatar = host
        .view
        .user
        .as_ref()
        .and_then(|u| u.get("avatar_url"))
        .and_then(Value::as_str)
        .filter(|path| path.trim() != "/user_avatar.png")
        .and_then(|path| safe_image_url(&host.app, path))
        .unwrap_or_default();
    let settings_dest = settings_destination(actor);
    let can_settings = settings_dest.is_some();
    let can_create_book = actor.has(Permission::BookCreateAll) || actor.has(Permission::BookCreateOwn);
    let can_create_shelf =
        actor.has(Permission::BookshelfCreateAll) || actor.has(Permission::BookshelfCreateOwn);
    let can_navigate = host.app.uses_v2_shell() && host.app.scripts_filtered();
    let policy_tag = shell_policy_tag(&host.app, actor, &host.view.csrf_token);

    let flash_message = host
        .view
        .session
        .get("success")
        .and_then(Value::as_str)
        .map(|msg| ("success", msg.to_owned()))
        .or_else(|| {
            host.view
                .session
                .get("warning")
                .and_then(Value::as_str)
                .map(|msg| ("warning", msg.to_owned()))
        })
        .or_else(|| {
            host.view
                .session
                .get("error")
                .and_then(Value::as_str)
                .map(|msg| ("error", msg.to_owned()))
        });

    let (screen_kind, screen_data) = match &shell.screen {
        V2Screen::Home(data) => ("home", data.clone()),
        V2Screen::Library {
            initial_tab,
            initial_view,
            is_home,
        } => (
            "library",
            json!({
                "initial_tab": initial_tab,
                "initial_view": initial_view,
                "is_home": is_home,
            }),
        ),
        V2Screen::Shelf(data) => ("shelf", data.clone()),
        V2Screen::Book(data) => ("book", data.clone()),
        V2Screen::Chapter(data) => ("chapter", data.clone()),
        V2Screen::Page(data) => ("page", data.clone()),
        V2Screen::RecentlyUpdated(data) => ("recent", data.clone()),
    };

    let brand_css = custom_brand_css(&host.view.settings).unwrap_or_default();
    let has_brand_css = !brand_css.is_empty();
    let page_body_html = if matches!(shell.screen, V2Screen::Page(_)) {
        screen_data
            .get("html")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    } else {
        String::new()
    };
    let comments_html = if matches!(shell.screen, V2Screen::Page(_)) {
        render_comment_branches_html(&screen_data, "active_comment_branches")
    } else {
        String::new()
    };
    let archived_comments_html = if matches!(shell.screen, V2Screen::Page(_)) {
        render_comment_branches_html(&screen_data, "archived_comment_branches")
    } else {
        String::new()
    };
    let quick_create_url = shell.new_url.clone().or_else(|| {
        if can_create_book {
            Some(host.app.location("/create-book"))
        } else if can_create_shelf {
            Some(host.app.location("/create-shelf"))
        } else {
            None
        }
    });

    let logout_path = match host.app.config.auth_method() {
        oxshelf_core::config::AuthMethod::Saml2 => "/saml2/logout",
        oxshelf_core::config::AuthMethod::Oidc => "/oidc/logout",
        _ => "/logout",
    };

    let mut view = json!({
        "lang": lang,
        "dir": dir,
        "dark": dark,
        "full_title": full_title,
        "app_name": app_name,
        "app_logo": app_logo,
        "show_app_sub": !app_name.eq_ignore_ascii_case("OxShelf"),
        "csp_nonce": host.view.csp_nonce,
        "csrf_token": host.view.csrf_token,
        "policy_tag": policy_tag,
        "can_navigate": can_navigate,
        "v2_css_url": host.app.location("/dist/v2.css"),
        "favicon_url": host.app.location("/favicon.ico"),
        "shell_js_url": host.app.location("/dist/shell.js"),
        "dark_toggle_url": host.app.location("/preferences/toggle-dark-mode"),
        "home_url": host.app.location("/"),
        "library_url": host.app.location("/books"),
        "recent_url": host.app.location("/pages/recently-updated"),
        "settings_url": host.app.location(settings_dest.unwrap_or("/my-account/profile")),
        "login_url": host.app.location("/login"),
        "logout_url": host.app.location(logout_path),
        "active_nav": shell.active_nav,
        "breadcrumbs": shell.breadcrumbs,
        "new_url": shell.new_url.clone().unwrap_or_default(),
        "new_label": shell.new_label,
        "has_library_create": matches!(shell.screen, V2Screen::Library { .. }) && (can_create_book || can_create_shelf),
        "quick_create_url": quick_create_url.unwrap_or_default(),
        "edit_url": shell.edit_url.clone().unwrap_or_default(),
        "is_page": matches!(shell.screen, V2Screen::Page(_)),
        "screen_kind": screen_kind,
        "screen": screen_data,
        "user_name": user_name,
        "user_initials": initials(&user_name),
        "user_hue": hue_class(u64::from(actor.id())),
        "user_avatar": user_avatar,
        "user_subtitle": if is_guest { "Guest" } else if can_settings { "Admin" } else { "Member" },
        "is_guest": is_guest,
        "footer_links": footer_links,
        "flash_category": flash_message.as_ref().map_or("", |(cat, _)| *cat),
        "flash_message": flash_message.as_ref().map_or("", |(_, msg)| msg.as_str()),
        "has_brand_css": has_brand_css,
    });
    view["hover_preview_base"] = json!(host.app.location("/ajax/hover-preview/"));
    Ok(oxwire::view("oxshelf-wire::v2-layout", view)
        .with_html("brand_css_html", laravel::view::Html::raw(brand_css))
        .with_html("custom_head_html", laravel::view::Html::raw(custom_head))
        .with_html("page_body_html", laravel::view::Html::raw(page_body_html))
        .with_html("comments_html", laravel::view::Html::raw(comments_html))
        .with_html(
            "archived_comments_html",
            laravel::view::Html::raw(archived_comments_html),
        ))
}

#[cfg(test)]
mod tests {
    use super::safe_web_url;

    #[test]
    fn image_and_link_validator_rejects_unsafe_schemes() {
        assert_eq!(
            safe_web_url(None, "/uploads/images/system/logo.png").as_deref(),
            Some("/uploads/images/system/logo.png")
        );
        assert_eq!(
            safe_web_url(None, "https://cdn.example.test/logo.png").as_deref(),
            Some("https://cdn.example.test/logo.png")
        );
        assert_eq!(
            safe_web_url(None, "http://cdn.example.test/avatar.png").as_deref(),
            Some("http://cdn.example.test/avatar.png")
        );
        assert_eq!(safe_web_url(None, "javascript:alert(1)"), None);
        assert_eq!(safe_web_url(None, "JAVASCRIPT:alert(1)"), None);
        assert_eq!(safe_web_url(None, "data:image/svg+xml,<svg/>"), None);
        assert_eq!(safe_web_url(None, "//evil.test/logo.png"), None);
        assert_eq!(safe_web_url(None, "/\\evil.test/logo.png"), None);
        assert_eq!(safe_web_url(None, "relative/logo.png"), None);
        assert_eq!(safe_web_url(None, "/uploads/bad\n.png"), None);
    }
}
