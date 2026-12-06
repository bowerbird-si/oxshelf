mod admin;
mod auth;
mod wiki;

use crate::Services;
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use oxshelf_core::{
    DomainError,
    auth::UserContext,
    config::OxShelfConfig,
    entities::ContentOptions,
    permissions::Permission,
    repository::Repository,
    settings::{SettingsRepo, coerce, default_value},
};
use oxshelf_views::{RenderRequestContext, ViewEngine, ViewError, resolve_public_asset};
use rand::{
    RngExt,
    distr::{Alphanumeric, SampleString},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    io::Read,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

const COOKIE: &str = "oxshelf_session";
const MAX_BODY: usize = 4 * 1024 * 1024;

/// Application state for the mounted wiki, including the session and mail adapters.
///
/// ```no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let root = std::path::Path::new(".");
/// let config = oxshelf_core::config::OxShelfConfig::load(".env")?;
/// let (repo, _) = oxshelf::boot_database(&config).await?;
/// let services = oxshelf::Services::load(&config, root)?;
/// let app = oxshelf::WebApp::new(config, repo, services, root)?;
/// let router = oxshelf::web_router(app);
/// # Ok(())
/// # }
/// ```
pub struct WebApp {
    config: OxShelfConfig,
    repo: Repository,
    services: Services,
    views: ViewEngine,
    public: PathBuf,
    secure: bool,
    locks: [tokio::sync::Mutex<()>; 64],
    session_io: Arc<tokio::sync::RwLock<()>>,
    next_gc: std::sync::Mutex<Instant>,
    auth_limits: std::sync::Mutex<auth::Limits>,
    reset_jobs: Arc<tokio::sync::Semaphore>,
}

impl WebApp {
    /// Loads the confined view tree and applies runtime options to the repository.
    ///
    /// ```no_run
    /// # fn example(config: oxshelf_core::config::OxShelfConfig, repo: oxshelf_core::repository::Repository, services: oxshelf::Services) -> Result<(), oxshelf_views::ViewError> {
    /// let app = oxshelf::WebApp::new(config, repo, services, std::path::Path::new("."))?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(
        config: OxShelfConfig,
        repo: Repository,
        services: Services,
        root: &Path,
    ) -> std::result::Result<Self, ViewError> {
        let theme = config.get("APP_THEME").filter(|name| !name.is_empty());
        if theme.is_some_and(|name| {
            !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        }) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid theme name").into());
        }
        let theme = theme.map(|name| root.join("themes").join(name));
        let secure = config.url(&[]).is_ok_and(|url| url.scheme() == "https")
            || config
                .get("SESSION_SECURE_COOKIE")
                .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "true" | "(true)" | "1"));
        Ok(Self {
            repo: repo
                .with_auth_options(&config)
                .with_content_options(ContentOptions::from_config(&config)),
            config,
            services,
            views: ViewEngine::new(root, theme.as_deref())?,
            public: root.join("public"),
            secure,
            locks: std::array::from_fn(|_| tokio::sync::Mutex::new(())),
            session_io: Default::default(),
            next_gc: std::sync::Mutex::new(Instant::now()),
            auth_limits: Default::default(),
            reset_jobs: Arc::new(tokio::sync::Semaphore::new(16)),
        })
    }

    fn mount(&self) -> &str {
        self.config.mount_path()
    }

    fn location(&self, path: &str) -> String {
        format!("{}{path}", self.mount())
    }
}

/// Builds the full web router with every endpoint confined to the configured mount.
///
/// ```
/// # fn routes(app: oxshelf::WebApp) -> axum::Router {
/// oxshelf::web_router(app)
/// # }
/// ```
pub fn web_router(state: WebApp) -> Router {
    Router::new().fallback(serve).with_state(Arc::new(state))
}

#[derive(Default, Serialize, Deserialize)]
struct Session {
    csrf: String,
    user_id: Option<u32>,
    #[serde(default)]
    fingerprint: Option<String>,
    intended: Option<String>,
    pending_email: Option<String>,
    #[serde(default)]
    preferences: Map<String, Value>,
    flash: Map<String, Value>,
    old: Map<String, Value>,
    errors: Map<String, Value>,
}

fn token() -> String {
    Alphanumeric.sample_string(&mut rand::rng(), 40)
}

fn valid_token(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    let mut ids = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .filter_map(|(name, value)| (name == COOKIE && valid_token(value)).then_some(value));
    let first = ids.next()?;
    ids.next().is_none().then_some(first)
}

fn relative<'a>(mount: &str, path: &'a str) -> Option<&'a str> {
    let suffix = path.strip_prefix(mount)?;
    if suffix.is_empty() {
        Some("/")
    } else if suffix.starts_with('/') {
        Some(suffix)
    } else {
        None
    }
}

fn decode_path(path: &str) -> Option<String> {
    let decoded = percent_encoding::percent_decode_str(path).decode_utf8().ok()?;
    if decoded.contains(['\\', '%', '?', '#'])
        || decoded.contains("//")
        || decoded.chars().any(char::is_control)
        || decoded.split('/').any(|p| matches!(p, "." | ".."))
        || path.split('/').count() != decoded.split('/').count()
    {
        return None;
    }
    Some(decoded.into_owned())
}

fn intended(mount: &str, url: &str) -> Option<String> {
    if !url.starts_with('/')
        || url.starts_with("//")
        || url.contains(['\\', '#'])
        || url.chars().any(char::is_control)
    {
        return None;
    }
    let raw = url.split('?').next()?;
    let path = decode_path(relative(mount, raw)?)?;
    let all = percent_encoding::percent_decode_str(url).decode_utf8().ok()?;
    if all.contains(['\\', '%'])
        || all.chars().any(char::is_control)
        || path.contains("..")
        || matches!(
            path.split('/').nth(1),
            Some("login" | "logout" | "register" | "password")
        )
    {
        return None;
    }
    Some(url.into())
}

type Result<T> = std::result::Result<T, Failure>;

enum Failure {
    Status(StatusCode),
    Invalid(&'static str),
    Internal,
}

impl From<DomainError> for Failure {
    fn from(error: DomainError) -> Self {
        match error {
            DomainError::NotFound => Self::Status(StatusCode::NOT_FOUND),
            DomainError::Forbidden => Self::Status(StatusCode::FORBIDDEN),
            DomainError::Invalid(message) => Self::Invalid(message),
            DomainError::Html(_) => Self::Invalid("Invalid HTML content"),
            _ => Self::Internal,
        }
    }
}

impl From<sqlx::Error> for Failure {
    fn from(_: sqlx::Error) -> Self {
        Self::Internal
    }
}

fn missing() -> Failure {
    Failure::Status(StatusCode::NOT_FOUND)
}
fn forbidden() -> Failure {
    Failure::Status(StatusCode::FORBIDDEN)
}
fn method_not_allowed() -> Failure {
    Failure::Status(StatusCode::METHOD_NOT_ALLOWED)
}

#[derive(Default)]
struct Fields(Vec<(String, String)>);

impl Fields {
    fn parse(value: &[u8]) -> Self {
        Self(url::form_urlencoded::parse(value).into_owned().collect())
    }

    fn bounded(pairs: impl IntoIterator<Item = (String, String)>) -> Result<Self> {
        let mut fields = Vec::new();
        for (key, value) in pairs {
            if fields.len() >= 1024 || key.len() > 256 || value.len() > 1024 * 1024 {
                return Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE));
            }
            fields.push((key, value));
        }
        Ok(Self(fields))
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .rev()
            .find_map(|(k, v)| (k == key).then_some(v.as_str()))
    }

    fn text(&self, key: &str) -> &str {
        self.get(key).unwrap_or_default()
    }
}

async fn fields(headers: &HeaderMap, body: Body) -> Result<(Fields, bool)> {
    let bad = || Failure::Status(StatusCode::BAD_REQUEST);
    let bytes = to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| Failure::Status(StatusCode::PAYLOAD_TOO_LARGE))?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    match content_type.split(';').next().unwrap_or_default().trim() {
        "application/x-www-form-urlencoded" => Ok((
            Fields::bounded(url::form_urlencoded::parse(&bytes).into_owned())?,
            true,
        )),
        "multipart/form-data" => {
            let boundary = multer::parse_boundary(content_type).map_err(|_| bad())?;
            let body = Body::from(bytes);
            let constraints = multer::Constraints::new().size_limit(
                multer::SizeLimit::new()
                    .whole_stream(MAX_BODY as u64)
                    .per_field(1024 * 1024),
            );
            let mut multipart =
                multer::Multipart::with_constraints(body.into_data_stream(), boundary, constraints);
            let mut fields = Vec::new();
            let mut count = 0;
            while let Some(field) = multipart.next_field().await.map_err(|_| bad())? {
                count += 1;
                if count > 1024 || field.name().is_some_and(|key| key.len() > 256) {
                    return Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE));
                }
                if field.file_name().is_none()
                    && let Some(name) = field.name().map(str::to_owned)
                {
                    let value = field.text().await.map_err(|_| bad())?;
                    if value.len() > 1024 * 1024 {
                        return Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE));
                    }
                    fields.push((name, value));
                }
            }
            Ok((Fields(fields), true))
        }
        "application/json" => {
            let mut pairs = Vec::new();
            if !bytes.is_empty() {
                let object: Map<String, Value> = serde_json::from_slice(&bytes).map_err(|_| bad())?;
                if object.len() > 1024 || object.keys().any(|key| key.len() > 256) {
                    return Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE));
                }
                for (key, value) in object {
                    match value {
                        Value::String(value) => pairs.push((key, value)),
                        Value::Bool(_) | Value::Number(_) => pairs.push((key, value.to_string())),
                        _ => {}
                    }
                }
            }
            Ok((Fields::bounded(pairs)?, false))
        }
        _ => Ok((Fields::default(), false)),
    }
}

struct WebRequest<'a> {
    app: &'a Arc<WebApp>,
    rendered: AtomicBool,
    client_ip: Option<IpAddr>,
    session: Session,
    rotate: bool,
    actor: Option<UserContext>,
    ctx: RenderRequestContext,
    form: Fields,
    query: Fields,
    method: Method,
}

impl WebRequest<'_> {
    fn actor(&self) -> Result<&UserContext> {
        self.actor.as_ref().ok_or_else(forbidden)
    }

    fn member(&self) -> Result<&UserContext> {
        self.actor()?.filter_member()
    }

    fn render(&self, view: &str, data: Value) -> Result<Response> {
        self.app
            .views
            .render(view, data, &self.ctx)
            .map(|s| {
                if self.method != Method::HEAD && s.contains(&self.ctx.csrf_token) {
                    self.rendered.store(true, Ordering::Relaxed);
                }
                Html(s).into_response()
            })
            .map_err(|error| {
                eprintln!("OxShelf view {view}: {error}");
                Failure::Internal
            })
    }

    fn error(&self, failure: Failure, ajax: bool) -> Response {
        let (status, message) = match failure {
            Failure::Status(status) => (status, status.canonical_reason().unwrap_or("Page Expired")),
            Failure::Invalid(message) => (StatusCode::UNPROCESSABLE_ENTITY, message),
            Failure::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"),
        };
        if ajax {
            return (status, Json(json!({"message": message}))).into_response();
        }
        let view = match status {
            StatusCode::NOT_FOUND => "errors.404",
            StatusCode::FORBIDDEN => "errors.403",
            StatusCode::INTERNAL_SERVER_ERROR => "errors.500",
            _ => return (status, message).into_response(),
        };
        let data = if status == StatusCode::INTERNAL_SERVER_ERROR {
            json!({"message": message})
        } else {
            json!({})
        };
        match self.render(view, data) {
            Ok(mut response) => {
                *response.status_mut() = status;
                response
            }
            Err(_) => (status, message).into_response(),
        }
    }

    fn redirect(&self, path: &str) -> Response {
        redirect(&self.app.location(path))
    }

    fn validation(&mut self, destination: &str, field: &str, message: &str, keep: &[&str]) -> Response {
        let mut old = Map::new();
        let mut remaining = 32 * 1024;
        for &key in keep {
            let value = match key {
                "roles" => {
                    if !self
                        .actor()
                        .is_ok_and(|actor| actor.has(Permission::UserRolesManage))
                    {
                        continue;
                    }
                    json!(admin::submitted_roles(&self.form))
                }
                "permissions" => json!(
                    admin::submitted_grants(&self.form)
                        .iter()
                        .map(|p| p.as_str())
                        .collect::<Vec<_>>()
                ),
                _ => match self.form.get(key).filter(|value| value.len() <= 2048) {
                    Some(value) => json!(value),
                    None => continue,
                },
            };
            let size = value.to_string().len() + key.len() + 5;
            if size < remaining {
                remaining -= size;
                old.insert(key.into(), value);
            }
        }
        self.session.old = old;
        self.session
            .errors
            .insert("default".into(), json!({field: [message]}));
        self.session.flash.insert("error".into(), json!(message));
        self.redirect(destination)
    }

    fn flash(&mut self, kind: &str, message: &str) {
        self.session.flash.insert(kind.into(), json!(message));
    }

    fn sign_in(&mut self, actor: Option<&UserContext>) {
        self.rotate = true;
        self.session.csrf = token();
        self.session.user_id = actor.map(UserContext::id);
        self.session.fingerprint =
            actor.and_then(|actor| actor.session_fingerprint(self.session.csrf.as_bytes()));
        self.ctx.csrf_token.clone_from(&self.session.csrf);
    }

    async fn load_context(&mut self) -> Result<()> {
        let settings = SettingsRepo::new(&self.app.repo);
        self.ctx.settings = settings
            .list(None)
            .await?
            .into_iter()
            .map(|s| (s.setting_key, coerce(&s.value, &s.value_type, Value::Null)))
            .collect();
        self.ctx
            .settings
            .insert("app-public".into(), settings.get("app-public").await?);
        self.ctx.settings.entry("app-name").or_insert(json!("OxShelf"));
        self.ctx.settings.entry("app-name-header").or_insert(json!(true));
        for key in ["app-color", "app-color-dark", "app-homepage-type", "app-editor"] {
            self.ctx.settings.entry(key).or_insert_with(|| default_value(key));
        }

        self.ctx.config.insert(
            "auth.method".into(),
            json!(self.app.config.get("AUTH_METHOD").unwrap_or("standard")),
        );
        self.ctx.query = self
            .query
            .0
            .iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect();
        if let Some(id) = self.session.user_id {
            let actor = self.app.repo.session_user(id).await?;
            let valid = actor
                .as_ref()
                .and_then(|a| a.session_fingerprint(self.session.csrf.as_bytes()))
                .zip(self.session.fingerprint.as_deref())
                .is_some_and(|(current, stored)| bool::from(current.as_bytes().ct_eq(stored.as_bytes())));
            if valid {
                self.actor = actor;
            } else {
                self.session = Session::default();
                self.sign_in(None);
            }
        }
        if self.actor.is_none() && self.ctx.settings.get("app-public").and_then(Value::as_bool) == Some(true)
        {
            self.actor = Some(self.app.repo.public_user().await?);
        }
        if let Some(actor) = &self.actor {
            self.ctx.permissions.extend(
                actor
                    .permission_names()
                    .map(|permission| (permission.into(), true)),
            );
            if !actor.is_guest() {
                self.ctx.user = admin::user_view(actor.user(), &[]).as_object().cloned();
                let prefix = format!("user:{}:", actor.id());
                self.ctx.preferences = settings
                    .list(Some(actor.id()))
                    .await?
                    .into_iter()
                    .filter_map(|s| {
                        Some((
                            s.setting_key.strip_prefix(&prefix)?.to_owned(),
                            coerce(&s.value, &s.value_type, Value::Null),
                        ))
                    })
                    .collect();
                for key in [
                    "dark-mode-enabled",
                    "books_view_type",
                    "bookshelf_view_type",
                    "bookshelves_view_type",
                ] {
                    if !self.ctx.preferences.contains_key(key) {
                        self.ctx
                            .preferences
                            .insert(key.into(), settings.get_user(actor.id(), key).await?);
                    }
                }
                if let Some(locale) = self
                    .ctx
                    .preferences
                    .get("language")
                    .and_then(Value::as_str)
                    .filter(|lang| !lang.is_empty())
                {
                    self.ctx.locale = locale.into();
                }
            } else {
                self.ctx.preferences = self.session.preferences.clone();
            }
        }
        Ok(())
    }
}

trait Member {
    fn filter_member(&self) -> Result<&Self>;
}

impl Member for UserContext {
    fn filter_member(&self) -> Result<&Self> {
        if self.is_guest() {
            Err(forbidden())
        } else {
            Ok(self)
        }
    }
}

fn redirect(path: &str) -> Response {
    match HeaderValue::from_str(path) {
        Ok(location) => (StatusCode::FOUND, [(header::LOCATION, location)]).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn headers(response: &mut Response, nonce: &str, dynamic: bool) {
    let h = response.headers_mut();
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "same-origin"),
        ("x-frame-options", "SAMEORIGIN"),
    ] {
        h.insert(name, HeaderValue::from_static(value));
    }
    if dynamic {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        let policy = format!(
            "script-src 'nonce-{nonce}' 'strict-dynamic' 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'self'"
        );
        if let Ok(value) = HeaderValue::from_str(&policy) {
            h.insert(header::CONTENT_SECURITY_POLICY, value);
        }
    }
}

fn static_file(app: &WebApp, file: &str, query: &Fields) -> Response {
    let result = resolve_public_asset(&app.public, file).and_then(|mut asset| {
        let mut bytes = Vec::new();
        asset.file.read_to_end(&mut bytes)?;
        Ok((asset.content_type, Bytes::from(bytes)))
    });
    let Ok((mime, bytes)) = result else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let cache = if query.get("version").is_some_and(|value| !value.is_empty()) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, cache)],
        bytes,
    )
        .into_response()
}

fn meta(app: &WebApp, path: &str, query: &Fields) -> Option<Response> {
    Some(match path {
        "/status" => Json(json!({"status": "ok"})).into_response(),
        "/robots.txt" => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], "User-agent: *\nDisallow: /\n").into_response(),
        "/manifest.json" => Json(json!({"name":"OxShelf", "short_name":"OxShelf", "start_url":app.location("/"), "scope":app.location("/"), "display":"standalone", "icons":[{"src":app.location("/icon-180.png"),"sizes":"180x180","type":"image/png"}]})).into_response(),
        "/favicon.ico" => static_file(app, "icon.ico", query),
        _ if path.starts_with("/dist/") || matches!(path, "/book_default_cover.png" | "/icon.ico" | "/logo.png" | "/user_avatar.png" | "/loading.gif" | "/loading_error.png" | "/icon.png" | "/icon-32.png" | "/icon-64.png" | "/icon-128.png" | "/icon-180.png") => static_file(app, path.trim_start_matches('/'), query),
        _ => return None,
    })
}

async fn serve(State(app): State<Arc<WebApp>>, request: Request) -> Response {
    let gc_due = app.next_gc.lock().is_ok_and(|mut next| {
        let now = Instant::now();
        if now < *next {
            return false;
        }
        *next = now + Duration::from_secs(600);
        true
    });
    if gc_due {
        let app = app.clone();
        tokio::spawn(async move {
            let guard = app.session_io.clone().write_owned().await;
            let _ = tokio::task::spawn_blocking(move || {
                let _guard = guard;
                if app.services.sessions.gc().is_err() {
                    eprintln!("OxShelf session cleanup failed");
                }
            })
            .await;
        });
    }
    let (parts, body) = request.into_parts();
    let head = parts.method == Method::HEAD;
    let query = Fields::parse(parts.uri.query().unwrap_or_default().as_bytes());
    let nonce = STANDARD_NO_PAD.encode(rand::rng().random::<[u8; 24]>());
    let Some(relative_path) = relative(app.mount(), parts.uri.path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(path) = decode_path(relative_path) else {
        let mut response = StatusCode::NOT_FOUND.into_response();
        headers(&mut response, &nonce, true);
        return response;
    };
    let mut response = if (parts.method == Method::GET || head)
        && let Some(mut response) = meta(&app, &path, &query)
    {
        headers(&mut response, &nonce, false);
        response
    } else {
        let mut response = dynamic(&app, &path, parts, body, nonce.clone(), query).await;
        headers(&mut response, &nonce, true);
        response
    };
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}

async fn dynamic(
    app: &Arc<WebApp>,
    path: &str,
    parts: axum::http::request::Parts,
    body: Body,
    nonce: String,
    query: Fields,
) -> Response {
    let ajax = path.starts_with("/ajax/");
    let changing = matches!(
        parts.method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    let (form, is_form) = if changing {
        match fields(&parts.headers, body).await {
            Ok(fields) => fields,
            Err(Failure::Status(status)) => return status.into_response(),
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        }
    } else {
        (Fields::default(), false)
    };
    // Serialization per incoming cookie prevents a racing refresh from recreating
    // an authenticated file after logout or ID rotation in this server process.
    let old_id = cookie(&parts.headers);
    let _guard = if let Some(id) = old_id {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        id.hash(&mut h);
        Some(
            app.locks[(h.finish() % app.locks.len() as u64) as usize]
                .lock()
                .await,
        )
    } else {
        None
    };
    let existing = match old_id.map(|id| app.services.sessions.read(id)).transpose() {
        Ok(value) => value
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Session>(&bytes).ok())
            .filter(|s| valid_token(&s.csrf)),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let fresh = existing.is_none();
    let mut session = existing.unwrap_or_else(|| Session {
        csrf: token(),
        ..Default::default()
    });
    if changing {
        let from_form = is_form.then(|| form.get("_token")).flatten();
        let from_header = parts
            .headers
            .get("x-csrf-token")
            .and_then(|value| value.to_str().ok());
        if fresh
            || !from_form
                .or(from_header)
                .is_some_and(|value| bool::from(session.csrf.as_bytes().ct_eq(value.as_bytes())))
        {
            let status = StatusCode::from_u16(419).unwrap_or(StatusCode::FORBIDDEN);
            return if ajax {
                (status, Json(json!({"message":"Page Expired"}))).into_response()
            } else {
                (status, "Page Expired").into_response()
            };
        }
    }
    let method = if parts.method == Method::POST && is_form {
        match form.text("_method").to_ascii_uppercase().as_str() {
            "PUT" => Method::PUT,
            "PATCH" => Method::PATCH,
            "DELETE" => Method::DELETE,
            _ => Method::POST,
        }
    } else {
        parts.method
    };
    let keep_flash = ajax
        || method != Method::GET
        || path.starts_with("/search/")
        || path.starts_with("/permissions/form-row/");
    let ctx = RenderRequestContext {
        csp_nonce: nonce,
        csrf_token: session.csrf.clone(),
        app_url: app.mount().into(),
        base_url: app.config.url(&[]).map_or_else(
            |_| String::new(),
            |url| url.as_str().trim_end_matches('/').to_owned(),
        ),
        current_url: parts
            .uri
            .path_and_query()
            .map_or_else(|| parts.uri.path().into(), ToString::to_string),
        locale: app.config.get("APP_LANG").unwrap_or("en").into(),
        session: if keep_flash {
            session.flash.clone()
        } else {
            std::mem::take(&mut session.flash)
        },
        old_input: (if keep_flash {
            session.old.clone()
        } else {
            std::mem::take(&mut session.old)
        })
        .into(),
        errors: if keep_flash {
            session.errors.clone()
        } else {
            std::mem::take(&mut session.errors)
        },
        ..Default::default()
    };
    let mut req = WebRequest {
        app,
        rendered: AtomicBool::new(false),
        client_ip: parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|address| address.0.ip()),
        session,
        rotate: false,
        actor: None,
        ctx,
        form,
        query,
        method,
    };
    let result = match req.load_context().await {
        Ok(()) => dispatch(&mut req, path, ajax).await,
        Err(error) => Err(error),
    };
    let mut response = result.unwrap_or_else(|error| req.error(error, ajax));
    if fresh
        && (response.status() == StatusCode::NOT_FOUND
            || (!req.rendered.load(Ordering::Relaxed)
                && req.session.intended.is_none()
                && req.session.flash.is_empty()
                && req.session.user_id.is_none()
                && !req.rotate))
    {
        return response;
    }
    let _io_guard = app.session_io.read().await;
    let replace = fresh || req.rotate;
    let id = if replace {
        token()
    } else {
        old_id.unwrap_or_default().to_owned()
    };
    if req.rotate
        && let Some(previous) = old_id
        && app.services.sessions.destroy(previous).is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if serde_json::to_vec(&req.session).map_or(true, |s| app.services.sessions.write(&id, &s).is_err()) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if replace {
        let scope = if app.mount().is_empty() { "/" } else { app.mount() };
        let secure = if app.secure { "; Secure" } else { "" };
        if let Ok(value) = HeaderValue::from_str(&format!(
            "{COOKIE}={id}; Path={scope}; HttpOnly; SameSite=Lax{secure}"
        )) {
            response.headers_mut().insert(header::SET_COOKIE, value);
        }
    }
    response
}

async fn dispatch(req: &mut WebRequest<'_>, path: &str, ajax: bool) -> Result<Response> {
    let segments: Vec<_> = path
        .trim_start_matches('/')
        .trim_end_matches('/')
        .split('/')
        .collect();
    let segments = if segments == [""] { &[][..] } else { &segments[..] };
    if matches!(
        segments.first(),
        Some(&("login" | "logout" | "register" | "password"))
    ) {
        return auth::dispatch(req, segments).await;
    }
    if req.actor.is_none() {
        if ajax {
            return Ok((
                StatusCode::UNAUTHORIZED,
                Json(json!({"message":"Unauthenticated"})),
            )
                .into_response());
        }
        if req.method == Method::GET {
            req.session.intended = intended(req.app.mount(), &req.ctx.current_url);
        }
        return Ok(req.redirect("/login"));
    }
    if matches!(
        segments.first(),
        Some(&("settings" | "my-account" | "preferences" | "user"))
    ) {
        admin::dispatch(req, segments).await
    } else {
        wiki::dispatch(req, segments).await
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_path, intended, relative};

    #[test]
    fn intended_locations_stay_inside_mount_and_skip_auth_routes() {
        assert_eq!(
            intended("/books", "/books/books/guide?view=list").as_deref(),
            Some("/books/books/guide?view=list")
        );
        for location in [
            "https://outside.example/kb/books",
            "//outside.example/kb",
            "/kbx/books",
            "/kb//outside.example/",
            "/kb/../outside",
            "/kb/%2e%2e/outside",
            "/kb/%252e%252e/outside",
            "/kb/%2foutside",
            "/kb/\\outside",
            "/kb/%5coutside",
            "/kb/books?search=%0A",
            "/kb/login",
            "/kb/%6cogout",
            "/kb/register/confirm",
            "/kb/password/email",
        ] {
            assert!(intended("/kb", location).is_none(), "{location}");
        }
        assert_eq!(relative("/kb", "/kb"), Some("/"));
        assert_eq!(relative("/kb", "/kbc"), None);
        assert!(decode_path("/dist/%2fapp.js").is_none());
    }
}
