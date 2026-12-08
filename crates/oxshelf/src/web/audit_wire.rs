use super::{
    Body, Bytes, Failure, IntoResponse, Method, QueryParams, Response, Result, StatusCode, WebApp,
    WebRequest, header, json, m3c,
};
use axum::extract::{ConnectInfo, FromRequestParts, Request};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use laravel::{Application, config::Env};
use laravel_http::session::SessionSeed;
use oxshelf_core::{auth::UserContext, permissions::Permission};
use oxshelf_views::RenderRequestContext;
use oxwire::{BindMode, Cx, GuardCx, OxwireConfig, OxwireServiceProvider};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt as _;

const PAGE: &str = "/settings/audit";
pub(super) const UPDATE: &str = "/settings/audit/update";
pub(super) const SCRIPT: &str = "/settings/audit/livewire.csp.min.js";
pub(super) const MAX_BODY: usize = 1024 * 1024;
const ALLOWED: &str = "oxshelf_audit_allowed";
const URL_FIELDS: [&str; 8] = [
    "event",
    "user",
    "date_from",
    "date_to",
    "ip",
    "sort",
    "order",
    "page",
];

#[derive(Clone)]
struct AuditRequest {
    app: Arc<WebApp>,
    actor: Option<UserContext>,
    view: RenderRequestContext,
    screen: Option<(String, String)>,
    raw_query: String,
}

impl FromRequestParts<()> for AuditRequest {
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

fn can_view(actor: &UserContext) -> bool {
    !actor.is_guest() && actor.has(Permission::SettingsManage) && actor.has(Permission::UsersManage)
}

async fn guard(cx: &mut GuardCx) -> oxwire::Result<()> {
    // Replay preserves the Laravel session, not arbitrary Axum extensions. This
    // value is freshly seeded by OxShelf on both GET and POST, never by the client.
    if cx.request().session()?.get::<bool>(ALLOWED) == Some(true) {
        Ok(())
    } else {
        Err(laravel::abort(403))
    }
}

#[oxwire::component(name = "audit-log", view = "audit-wire::component", guard = guard)]
#[derive(Default, Deserialize, Serialize)]
struct AuditLog {
    #[url(history, except = "")]
    event: String,
    #[url(history, except = "")]
    user: String,
    #[url(history, except = "")]
    date_from: String,
    #[url(history, except = "")]
    date_to: String,
    #[url(history, except = "")]
    ip: String,
    #[url(history, except = "")]
    sort: String,
    #[url(history, except = "")]
    order: String,
    #[url(history, except = "")]
    page: String,
    #[locked]
    extra_query: String,
}

impl oxwire::Hooks for AuditLog {
    fn updated(&mut self, path: &oxwire::Path<'_>, _: &mut Cx) -> oxwire::Result<()> {
        if matches!(path.segments(), ["date_from" | "date_to" | "user"]) {
            self.apply_filters();
        }
        Ok(())
    }
}

#[oxwire::actions]
impl AuditLog {
    async fn mount(&mut self, #[cx] cx: &mut Cx) -> oxwire::Result<()> {
        let request: AuditRequest = cx.extract().await?;
        let query = QueryParams::parse(request.raw_query.as_bytes()).map_err(framework_error)?;
        // OxShelf's query keys are literal and last-wins. Read the original
        // strings, not Livewire's JSON/PHP-style coercions (e.g. "true" → "1").
        self.event = query.text("event").to_owned();
        self.user = query.text("user").to_owned();
        self.date_from = query.text("date_from").to_owned();
        self.date_to = query.text("date_to").to_owned();
        self.ip = query.text("ip").to_owned();
        self.sort = query.text("sort").to_owned();
        self.order = query.text("order").to_owned();
        self.page = query.text("page").to_owned();
        self.extra_query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(query.iter().filter(|(key, _)| !URL_FIELDS.contains(key)))
            .finish();
        Ok(())
    }

    async fn with(&self, #[cx] cx: &mut Cx) -> oxwire::Result<Value> {
        let request: AuditRequest = cx.extract().await?;
        let initial = request.screen.is_some();
        let query_string = if initial {
            request.raw_query
        } else {
            let properties = [
                &self.event,
                &self.user,
                &self.date_from,
                &self.date_to,
                &self.ip,
                &self.sort,
                &self.order,
                &self.page,
            ];
            let mut query = url::form_urlencoded::Serializer::new(String::new());
            query.extend_pairs(url::form_urlencoded::parse(self.extra_query.as_bytes()));
            query.extend_pairs(
                URL_FIELDS
                    .into_iter()
                    .zip(properties)
                    .filter(|(_, value)| !value.is_empty()),
            );
            query.finish()
        };
        let query = QueryParams::parse(query_string.as_bytes()).map_err(framework_error)?;
        let actor = request.actor.as_ref().ok_or_else(|| laravel::abort(403))?;
        let data = m3c::audit_data(&request.app.repo, actor, &query)
            .await
            .map_err(framework_error)?;
        let mut ctx = request.view;
        ctx.query = query
            .iter()
            .map(|(key, value)| (key.to_owned(), json!(value)))
            .collect();
        if !initial {
            ctx.current_url = request.app.location(PAGE);
            if !query_string.is_empty() {
                ctx.current_url.push('?');
                ctx.current_url.push_str(&query_string);
            }
        }
        let markup = request
            .app
            .views
            .render_fragment("settings.audit", "audit-log", data, &ctx)
            .map_err(|error| {
                eprintln!("OxShelf audit view: {error}");
                laravel::abort(500)
            })?;
        Ok(json!({"markup": markup}))
    }

    pub fn apply_filters(&mut self) {
        self.page.clear();
    }

    pub fn select_event(&mut self, event: String) {
        self.event = event;
        self.apply_filters();
    }

    pub fn select_sort(&mut self, sort: String) {
        self.sort = if sort == "type" { sort } else { "created_at".into() };
        if self.order != "asc" {
            self.order = "desc".into();
        }
    }

    pub fn toggle_order(&mut self) {
        self.order = if self.order == "asc" { "desc" } else { "asc" }.into();
        if self.sort != "type" {
            self.sort = "created_at".into();
        }
    }

    pub fn go_to_page(&mut self, page: u32) {
        self.page = page.clamp(1, 1_000_000).to_string();
    }
}

fn framework_error(error: Failure) -> laravel::Error {
    laravel::abort(match error {
        Failure::Status(status) => status,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    })
}

async fn host(request: laravel::http::Request) -> oxwire::Result<oxwire::PageView> {
    let data = request
        .extension::<AuditRequest>()
        .ok_or_else(|| laravel::abort(403))?;
    let (before, after) = data.screen.as_ref().ok_or_else(|| laravel::abort(500))?;
    laravel::view::use_csp_nonce(&data.view.csp_nonce);
    Ok(oxwire::view("audit-wire::host", ())
        .with_html("before", laravel::view::Html::raw(before))
        .with_html("after", laravel::view::Html::raw(after)))
}

async fn router(app: &WebApp) -> oxwire::Result<axum::Router> {
    let url = app.config.url(&[])?;
    // Multi-worker deployments must set the same APP_KEY so snapshot HMAC keys
    // match across workers. The random fallback is for a single worker only.
    let key = app
        .config
        .app_key()
        .map_or_else(rand::random, |key| *key.as_bytes());
    let key = format!("base64:{}", STANDARD.encode(key));
    let path = app.location("/settings/audit/wire-assets");
    let page = app.location(PAGE);
    let update = app.location(UPDATE);
    let script = app.location(SCRIPT);
    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "production"),
            ("SESSION_DRIVER", "cookie"),
        ]))
        .with_providers(|providers| {
            providers.add(oxblade_laravel::BladeServiceProvider::new(|_| {
                oxblade_laravel::BladeEngine::new().extend(|builder| {
                    // Only the rendered component view supplies this argument. The
                    // OxShelf engine escapes audit row data before it crosses here.
                    builder.helper(
                        "audit_markup",
                        Arc::new(|args| {
                            Ok(oxblade::value::Value::html(
                                args.first()
                                    .and_then(oxblade::value::Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                            ))
                        }),
                    )
                })
            }));
            providers.add(OxwireServiceProvider::default());
        })
        .with_config(move |config, _| {
            config.app.url = url.to_string();
            config.app.key = Some(key);
            let wire = config.section_mut::<OxwireConfig>();
            wire.path = path;
            wire.update_uri = Some(update);
            wire.script_uri = Some(script);
            wire.csp = true;
            wire.payload.max_body_bytes = Some(MAX_BODY);
            wire.bind = BindMode::Session;
            wire.component_locations.clear();
            wire.component_namespaces.clear();
        })
        .with_views(|views, _| {
            views.namespace("audit-wire", laravel::embed!("src/web/audit-wire-views"));
        })
        .with_errors(|errors, _| {
            errors.report_all(|error| {
                if error.status().is_server_error() {
                    eprintln!("OxShelf audit component: {error}");
                }
            });
        })
        .with_routing(move |routing, _| {
            routing.web(move |routes| {
                routes.get(&page, host).middleware(oxwire::CaptureGuardContext);
            });
        })
        .try_create()?;
    OxwireServiceProvider::router(app).await
}

async fn serve_on_runtime(app: Arc<WebApp>, request: Request) -> Result<Response> {
    let router = app
        .audit_wire
        .get_or_try_init(|| router(&app))
        .await
        .map_err(|error| {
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
    // Oxwire renders Blade through block_in_place. An embedding caller (including
    // OxShelf's current-thread HTTP fixtures) may not provide that Tokio runtime.
    static RUNTIME: std::sync::OnceLock<std::io::Result<tokio::runtime::Runtime>> =
        std::sync::OnceLock::new();
    let runtime = RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|_| Failure::Internal)?;
    runtime
        .spawn(serve_on_runtime(app, request))
        .await
        .map_err(|_| Failure::Internal)?
}

fn inner_request(app: &WebApp, method: Method, path: &str, body: Body) -> Result<Request> {
    let origin = app
        .config
        .url(&[])
        .map_err(|_| Failure::Internal)?
        .origin()
        .ascii_serialization();
    Request::builder()
        .method(method)
        .uri(format!("{origin}{}", app.location(path)))
        .body(body)
        .map_err(|_| Failure::Internal)
}

async fn forward(
    req: &mut WebRequest<'_>,
    path: &str,
    screen: Option<(String, String)>,
    body: Body,
) -> Result<Response> {
    let mount = screen.is_some();
    let method = if mount { Method::GET } else { Method::POST };
    let mut request = inner_request(req.app, method, path, body)?;
    for name in ["accept", "content-type", "x-csrf-token", "x-livewire"] {
        if let Some(value) = req.headers.get(name) {
            request.headers_mut().insert(name, value.clone());
        }
    }
    let actor = req.actor.clone();
    let mut seed = req.session.audit_wire.clone();
    seed.insert("_token".into(), json!(req.session.csrf));
    seed.insert(ALLOWED.into(), json!(actor.as_ref().is_some_and(can_view)));
    request.extensions_mut().insert(SessionSeed(seed));
    if let Some(ip) = req.client_ip {
        request
            .extensions_mut()
            .insert(ConnectInfo(std::net::SocketAddr::new(ip, 0)));
    }
    request.extensions_mut().insert(AuditRequest {
        app: req.app.clone(),
        actor,
        view: req.ctx.clone(),
        screen,
        raw_query: req.raw_query.clone(),
    });

    let mut response = serve(req.app.clone(), request).await?;
    if let Some(session) = response.extensions_mut().remove::<laravel::session::Session>() {
        let mut attributes = session.all();
        attributes.remove("_token");
        attributes.remove(ALLOWED);
        attributes.remove("_previous");
        req.session.audit_wire = attributes;
    }
    Ok(response)
}

pub(super) async fn mount(req: &mut WebRequest<'_>) -> Result<Response> {
    if !can_view(req.actor()?) {
        return Err(super::forbidden());
    }
    let mut data = json!({"audit_shell": true});
    super::m4c_themes::apply_layout(req, "settings.audit", &mut data);
    let shell = req.app.views.render("settings.audit", data, &req.ctx);
    let slot = format!(r#"<div data-audit-mount="{}"></div>"#, req.ctx.csp_nonce);
    let Some((before, after)) = shell.as_deref().ok().and_then(|html| html.split_once(&slot)) else {
        if req.app.theme.root.is_some() {
            // A whole-page theme override predating the component may not
            // use the audit fragment or its mount slot. Keep its original GET.
            let mut data = m3c::audit_data(&req.app.repo, req.member()?, &req.query).await?;
            data["list_options"]["sort_control"]["audit_wire"] = Value::Bool(false);
            return req.render("settings.audit", data);
        }
        if let Err(error) = shell {
            eprintln!("OxShelf audit shell: {error}");
        }
        return Err(Failure::Internal);
    };
    let response = forward(
        req,
        PAGE,
        Some((before.to_owned(), after.to_owned())),
        Body::empty(),
    )
    .await?;
    match response.status() {
        StatusCode::OK => Ok(response),
        status => Err(Failure::Status(status)),
    }
}

pub(super) async fn update(req: &mut WebRequest<'_>) -> Result<Response> {
    if !can_view(req.actor()?) {
        return Err(super::forbidden());
    }
    let body = req.audit_wire_body.take().ok_or(Failure::Internal)?;
    forward(req, UPDATE, None, Body::from(body)).await
}

pub(super) async fn script(app: &Arc<WebApp>, method: Method) -> Response {
    match inner_request(app, method, SCRIPT, Body::empty()) {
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
