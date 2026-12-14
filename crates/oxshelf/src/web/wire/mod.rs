//! Unified multi-component Oxwire host bridge and reactive UI components.

pub(super) mod audit;
pub(super) mod cmd_palette;
pub(super) mod library;
mod media_manager;
pub(super) mod nav_tree;
mod page_comments;
pub(super) mod page_menu;
pub(super) mod page_status;
mod upload_grants;
pub(super) mod v2;
pub(super) mod webhook_deliveries;

pub(super) use upload_grants::authorize_ingress;

use super::{
    Body, Bytes, Failure, IntoResponse, Method, Response, Result, StatusCode, WebApp, WebRequest, header,
    json,
};
use axum::extract::{ConnectInfo, FromRequestParts, Request};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use laravel::{
    Application,
    config::Env,
    http::{Middleware, Next},
};
use laravel_http::session::SessionSeed;
use oxblade_basecoat::{BasecoatConfig, BasecoatServiceProvider};
use oxblade_icons::{IconSet, laravel::IconsServiceProvider};
use oxshelf_core::auth::UserContext;
use oxshelf_views::RenderRequestContext;
use oxwire::{BindMode, OxwireConfig, OxwireServiceProvider, RenderRuntime, ReplayExtension};
use serde::Deserialize;
use serde_json::Value;
use std::sync::{Arc, atomic::Ordering};
use tower::ServiceExt as _;

pub(super) const PREFIX: &str = "/wire";
pub(super) const UPLOAD: &str = "/wire/upload";
pub(super) const PREVIEW: &str = "/wire/preview/";
pub(super) const UPDATE: &str = "/wire/update";
pub(super) const SCRIPT: &str = "/wire/livewire.csp.min.js";
pub(super) const BASECOAT_PREFIX: &str = "/vendor/basecoat";
pub(super) const SLICE_A: &str = "/_v2/shell";
pub(super) const SLICE_B: &str = "/_v2/shell/other";
pub(super) const MAX_BODY: usize = 1024 * 1024;
const BINDING: &str = "_oxwire_bind";
const EDITABLE_PAGES: &str = "_oxshelf_editable_pages";

/// Pre-seeds Oxwire's session binding secret when a session is created or
/// rotated so concurrent first mounts share one stable binding value.
pub(super) fn seed_binding(wire: &mut serde_json::Map<String, Value>, secret: String) {
    wire.clear();
    wire.insert(BINDING.into(), Value::String(secret));
}

#[derive(Clone)]
pub(super) struct WireHost {
    pub(super) app: Arc<WebApp>,
    pub(super) actor: Option<UserContext>,
    pub(super) view: RenderRequestContext,
    pub(super) raw_query: String,
    pub(super) screen: Option<(String, String)>,
    pub(super) v2_shell: Option<v2::V2ShellData>,
    pub(super) webhook_id: Option<u32>,
}

impl ReplayExtension for WireHost {}

impl FromRequestParts<()> for WireHost {
    type Rejection = StatusCode;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _: &(),
    ) -> std::result::Result<Self, StatusCode> {
        parts
            .extensions
            .get::<Self>()
            .cloned()
            .ok_or(StatusCode::FORBIDDEN)
    }
}

#[derive(Clone, Copy)]
struct ApplyHostNonce;

impl Middleware for ApplyHostNonce {
    async fn handle(
        &self,
        request: laravel::http::Request,
        next: Next,
    ) -> oxwire::Result<laravel::http::Response> {
        if let Some(host) = request.extension::<WireHost>() {
            laravel::view::use_csp_nonce(&host.view.csp_nonce);
        }
        Ok(next.run(request).await)
    }
}

pub(super) fn framework_error(error: Failure) -> laravel::Error {
    laravel::abort(match error {
        Failure::Status(status) => status,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    })
}

fn domain_error(error: oxshelf_core::DomainError) -> laravel::Error {
    match error.into() {
        Failure::Invalid(message) => laravel::abort_with(422, message),
        other => framework_error(other),
    }
}

pub(super) fn is_asset_path(path: &str) -> bool {
    if path == SCRIPT {
        return true;
    }
    if let Some(file) = path.strip_prefix("/wire/js/") {
        return safe_module_name(file, ".js");
    }
    if let Some(file) = path.strip_prefix("/wire/css/") {
        return safe_module_name(file, ".css");
    }
    if let Some(file) = path.strip_prefix("/vendor/basecoat/js/") {
        return safe_module_name(file, ".js");
    }
    if let Some(file) = path.strip_prefix("/vendor/basecoat/css/") {
        return safe_module_name(file, ".css");
    }
    false
}

fn safe_module_name(file: &str, suffix: &str) -> bool {
    !file.is_empty()
        && file.len() <= 260
        && file.ends_with(suffix)
        && !file.starts_with('.')
        && !file.contains("..")
        && file
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn allowed(path: &[&str]) -> Option<&'static str> {
    match path {
        ["wire", "update" | "upload"] => Some("POST"),
        ["wire", "preview", _] => Some("GET"),
        ["_v2", "shell"] | ["_v2", "shell", "other"] => Some("GET, HEAD"),
        _ => None,
    }
}

pub(super) fn disallowed_method(path: &[&str], method: &Method) -> Option<&'static str> {
    let allow = allowed(path)?;
    (!allow.split(", ").any(|candidate| candidate == method.as_str())).then_some(allow)
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    match path {
        ["wire", "update"] => update(req).await,
        ["wire", "upload"] => {
            req.member()?;
            let body = req.wire_body.take().ok_or(Failure::Internal)?;
            forward(req, Method::POST, UPLOAD, None, None, Body::from(body)).await
        }
        ["wire", "preview", filename] => {
            upload_grants::authorize_preview(req)?;
            forward(
                req,
                Method::GET,
                &format!("{PREVIEW}{filename}"),
                None,
                None,
                Body::empty(),
            )
            .await
        }
        ["_v2", "shell"] => mount_slice(req, SLICE_A).await,
        ["_v2", "shell", "other"] => mount_slice(req, SLICE_B).await,
        _ => Err(super::missing()),
    }
}

async fn slice_host(
    request: laravel::http::Request,
    slice_id: &'static str,
    title: &'static str,
    alt_path: &'static str,
    alt_label: &'static str,
) -> oxwire::Result<oxwire::PageView> {
    let host = request
        .extension::<WireHost>()
        .ok_or_else(|| laravel::abort(403))?;
    if host.actor.is_none() {
        return Err(laravel::abort(403));
    }
    laravel::view::use_csp_nonce(&host.view.csp_nonce);
    let dark = host
        .view
        .preferences
        .get("dark-mode-enabled")
        .or_else(|| host.view.settings.get("dark-mode-enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let lang = if host.view.locale.is_empty() {
        "en".to_owned()
    } else {
        host.view.locale.clone()
    };
    Ok(oxwire::view(
        "oxshelf-wire::v2-slice",
        json!({
            "lang": lang,
            "dark": dark,
            "slice_id": slice_id,
            "page_title": title,
            "v2_css_url": host.app.location("/dist/v2.css"),
            "alt_url": host.app.location(alt_path),
            "alt_label": alt_label,
        }),
    ))
}

async fn slice_host_a(request: laravel::http::Request) -> oxwire::Result<oxwire::PageView> {
    slice_host(request, "a", "Workspace Shell", SLICE_B, "Secondary Shell").await
}

async fn slice_host_b(request: laravel::http::Request) -> oxwire::Result<oxwire::PageView> {
    slice_host(request, "b", "Secondary Shell", SLICE_A, "Workspace Shell").await
}

fn build_application(app: &WebApp) -> oxwire::Result<Application> {
    build_application_with(app, None)
}

fn build_application_with(
    app: &WebApp,
    wire_views_dir: Option<std::path::PathBuf>,
) -> oxwire::Result<Application> {
    let url = app.config.url(&[])?;
    // Multi-worker deployments must set the same APP_KEY so snapshot HMAC keys
    // match across workers. The random fallback in WebApp::new is for a single worker only.
    let key = format!("base64:{}", STANDARD.encode(app.wire_key));
    let prefix = app.location(PREFIX);
    let update = app.location(UPDATE);
    let script = app.location(SCRIPT);
    let basecoat_base = app.location(BASECOAT_PREFIX);
    let audit_page = app.location(audit::PAGE);
    let webhook_page = app.location(webhook_deliveries::ROUTE);
    let slice_a = app.location(SLICE_A);
    let slice_b = app.location(SLICE_B);
    let v2_paths = vec![
        app.location("/"),
        app.location("/home"),
        app.location("/books"),
        app.location("/shelves"),
        app.location("/shelves/{slug}"),
        app.location("/books/{book}"),
        app.location("/books/{book}/chapter/{chapter}"),
        app.location("/books/{book}/page/{page}"),
        app.location("/books/{book}/page/{page}/edit"),
        app.location("/books/{book}/draft/{id}"),
        app.location("/books/{book}/create-page"),
        app.location("/books/{book}/chapter/{chapter}/create-page"),
        app.location("/pages/recently-updated"),
    ];
    let disk = app.root.join("storage/framework/oxwire-tmp");
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.create(&disk)?;
    if !disk.symlink_metadata()?.is_dir() {
        return Err(laravel::abort(500));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o700))?;
    }
    let limit_kib = usize::try_from(app.config.file_upload_limit_bytes().div_ceil(1024))
        .map_err(|_| laravel::abort(500))?;
    let test_base = wire_views_dir.is_some().then(|| app.root.clone());
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "production"),
            ("SESSION_DRIVER", "cookie"),
        ]))
        .with_providers({
            let wire_views_dir = wire_views_dir.clone();
            move |providers| {
                let wire_views_dir = wire_views_dir.clone();
                providers.add(oxblade_laravel::BladeServiceProvider::new(move |_| {
                    let engine = oxblade_laravel::BladeEngine::new();
                    match wire_views_dir.as_ref() {
                        Some(dir) => engine.namespace("oxshelf-wire", dir),
                        None => engine,
                    }
                }));
                providers.add(
                    IconsServiceProvider::new().set(
                        IconSet::from_static(
                            oxblade_lucide::NAME,
                            oxblade_lucide::PREFIX,
                            oxblade_lucide::ICONS,
                        )
                        .class("lucide"),
                    ),
                );
                providers.add(BasecoatServiceProvider);
                providers.add(
                    OxwireServiceProvider::default()
                        .replay_extension::<WireHost>()
                        .update_middleware(ApplyHostNonce),
                );
            }
        })
        .with_config(move |config, _| {
            if let Some(base) = test_base {
                config.app.base_path = base;
            }
            config.app.url = url.to_string();
            config.app.key = Some(key);
            config.set(BasecoatConfig::default().asset_base_url(basecoat_base));
            config
                .filesystems
                .add_disk("oxwire-tmp", laravel::config::filesystems::LocalDisk::new(disk));
            let wire = config.section_mut::<OxwireConfig>();
            wire.path = prefix;
            wire.update_uri = Some(update);
            wire.script_uri = Some(script);
            wire.csp = true;
            wire.inject_morph_markers = true;
            wire.payload.max_body_bytes = Some(MAX_BODY);
            wire.bind = BindMode::Session;
            wire.temporary_file_upload.disk = Some("oxwire-tmp".into());
            wire.temporary_file_upload.session_binding = oxwire::UploadSessionBinding::SessionBinding;
            wire.temporary_file_upload.rules = vec![
                oxwire::UploadRule::File,
                oxwire::UploadRule::MaxKilobytes(limit_kib),
            ];
            wire.temporary_file_upload.preview_mimes =
                ["png", "jpg", "gif", "webp", "bmp"].map(str::to_owned).into();
            wire.component_locations.clear();
            wire.component_namespaces.clear();
        })
        .with_views(|views, _| {
            views.namespace("oxshelf-wire", laravel::embed!("src/web/wire-views"));
        })
        .with_errors(|errors, _| {
            errors.report_all(|error| {
                if error.status().is_server_error() {
                    eprintln!("OxShelf wire component: {error}");
                }
            });
        })
        .with_routing(move |routing, _| {
            routing.web(move |routes| {
                routes
                    .get(&audit_page, audit::host)
                    .middleware(ApplyHostNonce)
                    .middleware(oxwire::CaptureGuardContext);
                routes
                    .get(&webhook_page, webhook_deliveries::host)
                    .middleware(ApplyHostNonce)
                    .middleware(oxwire::CaptureGuardContext);
                routes
                    .get(&slice_a, slice_host_a)
                    .middleware(ApplyHostNonce)
                    .middleware(oxwire::CaptureGuardContext);
                routes
                    .get(&slice_b, slice_host_b)
                    .middleware(ApplyHostNonce)
                    .middleware(oxwire::CaptureGuardContext);
                for route in &v2_paths {
                    routes
                        .get(route, v2::host)
                        .middleware(ApplyHostNonce)
                        .middleware(oxwire::CaptureGuardContext);
                }
            });
        })
        .try_create()
        .map_err(Into::into)
}

async fn router(app: &WebApp) -> oxwire::Result<axum::Router> {
    OxwireServiceProvider::router(build_application(app)?).await
}

async fn serve_on_runtime(app: Arc<WebApp>, request: Request) -> Result<Response> {
    let router = app.wire.get_or_try_init(|| router(&app)).await.map_err(|error| {
        eprintln!("OxShelf oxwire router: {error}");
        Failure::Internal
    })?;
    let mut response = match router.clone().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    // This inner session is a request-local projection. Only OxShelf may issue
    // browser cookies or persist a session.
    response.headers_mut().remove(header::SET_COOKIE);
    Ok(response)
}

async fn serve(app: Arc<WebApp>, request: Request) -> Result<Response> {
    if tokio::runtime::Handle::current().runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
        return serve_on_runtime(app, request).await;
    }
    // Current-thread callers share a runtime so mount and updates can reuse
    // the same booted router, signing key and render admission pool.
    static RUNTIME: std::sync::LazyLock<std::io::Result<RenderRuntime>> = std::sync::LazyLock::new(|| {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.worker_threads(2).enable_all();
        oxwire::build_runtime(builder, 512)
    });
    let runtime = RUNTIME.as_ref().map_err(|_| Failure::Internal)?;
    runtime
        .spawn(serve_on_runtime(app, request))
        .await
        .map_err(|_| Failure::Internal)?
}

fn inner_request(app: &WebApp, method: Method, path: &str, query: &str, body: Body) -> Result<Request> {
    let origin = app
        .config
        .url(&[])
        .map_err(|_| Failure::Internal)?
        .origin()
        .ascii_serialization();
    // Laravel's vendor asset helper registers `/vendor/{package}/{*path}` at
    // router root regardless of APP_URL subpath, while Oxwire routes use the
    // mounted location prefix. External requests are still confined under mount.
    let target = if path.starts_with(BASECOAT_PREFIX) {
        path.to_owned()
    } else if path == "/" && !app.mount().is_empty() {
        app.mount().to_owned()
    } else {
        app.location(path)
    };
    let mut uri = format!("{origin}{target}");
    if !query.is_empty() {
        uri.push('?');
        uri.push_str(query);
    }
    Request::builder()
        .method(method)
        .uri(uri)
        .body(body)
        .map_err(|_| Failure::Internal)
}

pub(super) async fn forward(
    req: &mut WebRequest<'_>,
    method: Method,
    path: &str,
    screen: Option<(String, String)>,
    v2_shell: Option<v2::V2ShellData>,
    body: Body,
) -> Result<Response> {
    let is_mount = method == Method::GET && !path.starts_with(PREVIEW);
    if is_mount {
        req.rendered.store(true, Ordering::Relaxed);
    }
    let query = if is_mount || path == UPLOAD || path.starts_with(PREVIEW) {
        req.raw_query.as_str()
    } else {
        ""
    };
    let mut request = inner_request(req.app, method, path, query, body)?;
    for name in [
        "accept",
        "content-type",
        "x-csrf-token",
        "x-livewire",
        "x-livewire-navigate",
    ] {
        if let Some(value) = req.headers.get(name) {
            request.headers_mut().insert(name, value.clone());
        }
    }
    let mut seed = serde_json::Map::new();
    seed.insert("_token".into(), json!(req.session.csrf));
    if path == UPDATE {
        seed.insert(
            EDITABLE_PAGES.into(),
            json!(std::mem::take(&mut req.wire_editable_pages)),
        );
    }
    if let Some(binding) = req.session.wire.get(BINDING).and_then(Value::as_str) {
        seed.insert(BINDING.into(), json!(binding));
    } else if is_mount && let Some(session_id) = req.session_id.as_deref() {
        // Legacy sessions created before `_oxwire_bind` pre-seeding derive one
        // deterministic binding on mount so concurrent first mounts agree.
        let derived =
            oxshelf_core::auth::derive_session_binding(&req.app.wire_key, session_id, &req.session.csrf);
        seed.insert(BINDING.into(), Value::String(derived));
    }
    request.extensions_mut().insert(SessionSeed(seed));
    if let Some(ip) = req.client_ip {
        request
            .extensions_mut()
            .insert(ConnectInfo(std::net::SocketAddr::new(ip, 0)));
    }
    let webhook_id = path
        .strip_prefix("/settings/webhooks/")
        .and_then(|rest| rest.parse::<u32>().ok());
    request.extensions_mut().insert(WireHost {
        app: req.app.clone(),
        actor: req.actor.clone(),
        view: req.ctx.clone(),
        raw_query: req.raw_query.clone(),
        screen,
        v2_shell,
        webhook_id,
    });

    let mut response = serve(req.app.clone(), request).await?;
    if let Some(session) = response.extensions_mut().remove::<laravel::session::Session>() {
        req.session.wire.clear();
        if let Some(binding) = session.get::<String>(BINDING) {
            req.session.wire.insert(BINDING.into(), Value::String(binding));
        }
    }
    Ok(response)
}

async fn mount_slice(req: &mut WebRequest<'_>, path: &str) -> Result<Response> {
    let _ = req.actor()?;
    let response = forward(req, Method::GET, path, None, None, Body::empty()).await?;
    match response.status() {
        StatusCode::OK => Ok(response),
        status => Err(Failure::Status(status)),
    }
}

pub(super) async fn update(req: &mut WebRequest<'_>) -> Result<Response> {
    let _ = req.actor()?;
    let body = req.wire_body.take().ok_or(Failure::Internal)?;
    let (grants, editable_pages) = upload_grants::preflight(req, &body).await?;
    req.wire_editable_pages = editable_pages;
    let response = forward(req, Method::POST, UPDATE, None, None, Body::from(body)).await?;
    if !grants || !response.status().is_success() {
        return Ok(response);
    }
    let (parts, body) = response.into_parts();
    let body = axum::body::to_bytes(body, 16 * MAX_BODY)
        .await
        .map_err(|_| Failure::Internal)?;
    upload_grants::persist(req, &body).await?;
    Ok(Response::from_parts(parts, Body::from(body)))
}

pub(super) async fn asset(app: &Arc<WebApp>, method: Method, path: &str, query: &str) -> Response {
    match inner_request(app, method, path, query, Body::empty()) {
        Ok(request) => serve(app.clone(), request)
            .await
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct UpdateToken {
    _token: Option<String>,
}

pub(super) fn token(body: &Bytes) -> Option<String> {
    serde_json::from_slice::<UpdateToken>(body).ok()?._token
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;
    use laravel::testing::MakesConsoleRequests as _;
    use oxshelf_core::{config::OxShelfConfig, repository::Repository};

    #[tokio::test]
    async fn oxwire_blade_check_passes_for_all_registered_wire_views()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let db_path = tmp.path().join("wire-blade-check.sqlite");
        let db_str = db_path.to_str().ok_or("non-utf8 tempdir path")?;
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("APP_URL", "https://example.test"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DB_DATABASE", db_str),
            ("MAIL_DRIVER", "array"),
            ("CACHE_DRIVER", "array"),
        ])?;
        let (repo, _) = Repository::boot(&config).await?;
        let services = Services::load(&config, tmp.path())?;
        let web_app = WebApp::new(config, repo, services, tmp.path())?;
        let wire_views_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/web/wire-views");

        // 1. Check all packaged oxshelf-wire::* templates directly.
        let app = build_application_with(&web_app, Some(wire_views_dir.clone()))
            .map_err(|error| format!("{error}"))?;
        let result = app.command("blade:check").await;
        let stdout = result.output();
        let stderr = result.error_output();
        assert!(
            stdout.contains("0 errors, 0 warnings") && stdout.contains("Checked "),
            "unexpected blade:check summary:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        result.assert_successful();

        // 2. Inline the included `nav-page` partial into its owning `nav-tree` component view
        //    so any literal `wire:` typo added to `nav-page.blade.html` is checked against `NavTree`.
        let staged = tmp.path().join("staged-wire-views");
        std::fs::create_dir_all(&staged)?;
        for entry in std::fs::read_dir(&wire_views_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("html") {
                std::fs::copy(&path, staged.join(entry.file_name()))?;
            }
        }
        let nav_tree_path = staged.join("nav-tree.blade.html");
        let nav_tree = std::fs::read_to_string(&nav_tree_path)?;
        let nav_page = std::fs::read_to_string(staged.join("nav-page.blade.html"))?;
        let inlined_nav_tree = format!("{nav_tree}\n<ul>{nav_page}</ul>\n");
        std::fs::write(&nav_tree_path, &inlined_nav_tree)?;

        let inlined_app =
            build_application_with(&web_app, Some(staged.clone())).map_err(|error| format!("{error}"))?;
        let inlined_result = inlined_app.command("blade:check").await;
        assert!(
            inlined_result.output().contains("0 errors, 0 warnings"),
            "inlined nav-page partial failed blade:check:\n{}",
            inlined_result.output()
        );
        inlined_result.assert_successful();

        // 3. Negative control: prove oxwire 0.4.0 rejects an unknown literal action and model path.
        let broken_nav_tree = format!(
            "{inlined_nav_tree}\n<button type=\"button\" wire:click=\"toggle_pgae(1)\">Broken</button>\n"
        );
        std::fs::write(&nav_tree_path, broken_nav_tree)?;
        let media_path = staged.join("media-manager.blade.html");
        let media = std::fs::read_to_string(&media_path)?;
        std::fs::write(
            &media_path,
            format!("{media}\n<input type=\"text\" wire:model=\"nonexistent_field\">\n"),
        )?;

        let broken_app =
            build_application_with(&web_app, Some(staged)).map_err(|error| format!("{error}"))?;
        let broken_result = broken_app.command("blade:check").await;
        let broken_out = broken_result.output();
        assert!(
            broken_out.contains("toggle_pgae") && broken_out.contains("nonexistent_field"),
            "expected oxwire blade:check to reject unknown action and model path:\n{broken_out}"
        );
        broken_result.assert_failed();
        Ok(())
    }
}
