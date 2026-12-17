use std::collections::{HashMap, VecDeque};

use futures_util::future::BoxFuture;
use laravel_rust_mcp_oauth::{
    fetch::{self, Documents, FetchError},
    protocol::{
        challenge, cimd, dcr,
        known_clients::{self, Source, Verdict},
        metadata::{self, Urls},
        names, pkce, redirect_uri, resource, scope,
        secret::{self, TokenKind},
    },
};
use oxshelf_core::{
    access::mfa::MfaSession,
    mcp::{
        McpAttribution, McpClientVerdict, McpConfig, SUPPORTED_SCOPES,
        store::{
            Approval, Authorization, Client, ClientMetadata, CodeExchange, CodeProof, Digest, Grant,
            GrantIdentity, Pending, PendingAction, RefreshExchange, TokenPair,
        },
        urls,
    },
};
use time::{Duration as Span, OffsetDateTime};
use url::{Url, form_urlencoded::Serializer};

use super::*;

pub(super) trait DocumentSource: Send + Sync {
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, std::result::Result<Vec<u8>, FetchError>>;
}

pub(super) struct ErasedDocuments<D>(pub(super) Arc<D>);

impl<D: Documents> DocumentSource for ErasedDocuments<D> {
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, std::result::Result<Vec<u8>, FetchError>> {
        Box::pin(self.0.get(url))
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Bucket {
    Authorize(Option<IpAddr>),
    FetchDocument(Option<IpAddr>),
    Register(Option<IpAddr>),
    Token(Option<IpAddr>),
    Approval(u32),
}

impl Bucket {
    const fn window(self) -> Duration {
        Duration::from_secs(if matches!(self, Self::Token(_)) { 60 } else { 3600 })
    }
}

#[derive(Default)]
pub(super) struct Limits {
    attempts: HashMap<Bucket, VecDeque<Instant>>,
    next_prune: Option<Instant>,
}

fn limit(app: &WebApp, key: Bucket, max: u32) -> OAuthResult<()> {
    let now = Instant::now();
    let mut limits = app.mcp_limits.lock().map_err(|_| Problem::unavailable())?;
    if limits.next_prune.is_none_or(|next| now >= next) {
        limits.attempts.retain(|bucket, attempts| {
            attempts
                .back()
                .is_some_and(|last| now.duration_since(*last) < bucket.window())
        });
        limits.next_prune = Some(now + Duration::from_secs(5));
    }
    let limited = || {
        Problem::new(
            StatusCode::TOO_MANY_REQUESTS,
            "slow_down",
            "Too many requests. Try again later.",
        )
    };
    if limits.attempts.len() >= 8192 && !limits.attempts.contains_key(&key) {
        return Err(limited());
    }
    let times = limits.attempts.entry(key).or_default();
    while times
        .front()
        .is_some_and(|time| now.duration_since(*time) >= key.window())
    {
        times.pop_front();
    }
    if times.len() >= max as usize {
        return Err(limited());
    }
    times.push_back(now);
    Ok(())
}

pub(super) fn maybe_prune(app: &Arc<WebApp>) {
    if !app.config.mcp().enabled
        || !app.next_mcp_gc.lock().is_ok_and(|mut next| {
            let now = Instant::now();
            if now < *next {
                return false;
            }
            *next = now + Duration::from_secs(600);
            true
        })
    {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        let cfg = app.config.mcp();
        if app
            .repo
            .mcp_oauth()
            .prune_expired(
                OffsetDateTime::now_utc(),
                cfg.retention_days,
                Span::hours(cfg.metadata_max_stale_hours.max(cfg.metadata_cache_hours).into()),
            )
            .await
            .is_err()
        {
            eprintln!("OxShelf MCP cleanup failed");
        }
    });
}

pub(super) async fn eligible(repo: &Repository, actor: &UserContext) -> oxshelf_core::DomainResult<bool> {
    Ok(!actor.is_guest()
        && actor.user().email_confirmed
        && actor.has(Permission::AccessMcp)
        && !MfaSession::new(repo).is_pending_mfa_setup(actor.id()).await?)
}

pub(super) fn discovery(app: &WebApp, request: &axum::http::request::Parts) -> Option<Response> {
    const RESOURCE: &str = "/.well-known/oauth-protected-resource";
    const SERVER: &str = "/.well-known/oauth-authorization-server";
    let path = request.uri.path();
    if !path.starts_with(RESOURCE) && !path.starts_with(SERVER) {
        return None;
    }
    let mount = app.mount();
    let protected = path == format!("{RESOURCE}{mount}/mcp") || (mount.is_empty() && path == RESOURCE);
    let server = path == format!("{SERVER}{mount}");
    let cfg = app.config.mcp();
    if !cfg.enabled || !(protected || server) {
        return Some(StatusCode::NOT_FOUND.into_response());
    }
    if !matches!(request.method, Method::GET | Method::HEAD) {
        return Some(method("GET, HEAD"));
    }
    let urls = urls(&app.config);
    let mut response = if protected {
        json_response(
            StatusCode::OK,
            metadata::protected_resource(&urls, &SUPPORTED_SCOPES),
        )
    } else {
        json_response(
            StatusCode::OK,
            metadata::authorization_server(&urls, &SUPPORTED_SCOPES, cfg.dcr, cfg.cimd),
        )
    };
    if request.method == Method::HEAD {
        *response.body_mut() = Body::empty();
    }
    Some(response)
}

struct Problem {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

type OAuthResult<T> = std::result::Result<T, Problem>;

impl Problem {
    const fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
        }
    }

    const fn bad(message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }

    const fn unavailable() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "temporarily_unavailable",
            "Try again later.",
        )
    }

    const fn invalid_grant() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "The credential or its bindings are not valid.",
        )
    }

    const fn invalid_client() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_client",
            "The client is not registered.",
        )
    }

    const fn invalid_scope() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_scope",
            "The requested scopes are not available.",
        )
    }

    const fn invalid_target() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_target",
            "The resource does not identify this MCP server.",
        )
    }

    fn json(self) -> Response {
        json_response(self.status, challenge::error_body(self.code, self.message))
    }

    fn html(self, app: &WebApp, ctx: &RenderRequestContext) -> Response {
        let rendered = app
            .views
            .render("mcp.problem", json!({"message": self.message}), ctx);
        let mut response = match rendered {
            Ok(html) => (self.status, Html(html)).into_response(),
            Err(_) => (self.status, self.message).into_response(),
        };
        approval_headers(&mut response);
        response
    }
}

impl From<sqlx::Error> for Problem {
    fn from(_: sqlx::Error) -> Self {
        Self::unavailable()
    }
}

fn method(allow: &'static str) -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, allow), (header::CACHE_CONTROL, "no-store")],
    )
        .into_response()
}

fn json_response(status: StatusCode, data: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(data)).into_response()
}

pub(super) fn approval_headers(response: &mut Response) {
    let h = response.headers_mut();
    let csp = h
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let csp = csp
        .split(';')
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.starts_with("frame-ancestors"))
        .chain(["frame-ancestors 'none'"])
        .collect::<Vec<_>>()
        .join("; ");
    if let Ok(value) = HeaderValue::from_str(&csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, value);
    }
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("same-origin"));
}

pub(super) async fn serve(
    app: &WebApp,
    path: &str,
    parts: axum::http::request::Parts,
    body: Body,
) -> Response {
    let cfg = app.config.mcp();
    let ip = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip());
    match path {
        "/oauth/register" if !cfg.dcr => StatusCode::NOT_FOUND.into_response(),
        "/oauth/register" if parts.method == Method::POST => register(app, ip, &parts.headers, body)
            .await
            .unwrap_or_else(Problem::json),
        "/oauth/authorize" if parts.method == Method::GET => {
            authorize(app, ip, parts.uri.query().unwrap_or_default().as_bytes())
                .await
                .unwrap_or_else(|problem| problem.html(app, &RenderRequestContext::default()))
        }
        "/oauth/token" | "/oauth/revoke" if parts.method == Method::POST => {
            token_action(app, path, ip, &parts.headers, body)
                .await
                .unwrap_or_else(Problem::json)
        }
        "/oauth/register" | "/oauth/token" | "/oauth/revoke" => method("POST"),
        "/oauth/authorize" => method("GET"),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) fn has_content_type(headers: &HeaderMap, expected: &str) -> bool {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    types
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case(expected))
        && types.next().is_none()
}

async fn bounded_body(headers: &HeaderMap, body: Body, expected: &str) -> OAuthResult<Bytes> {
    if !has_content_type(headers, expected) {
        return Err(Problem::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_request",
            "Unexpected content type.",
        ));
    }
    axum::body::to_bytes(body, 16 * 1024)
        .await
        .map_err(|_| Problem::bad("The request body is invalid or too large."))
}

type Params = HashMap<String, String>;

fn params(raw: &[u8]) -> OAuthResult<Params> {
    let mut result = HashMap::new();
    let query = QueryParams::parse(raw).map_err(|_| Problem::bad("The parameters are too large."))?;
    for (key, value) in query.iter() {
        if result.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(Problem::bad("A request parameter was repeated."));
        }
    }
    Ok(result)
}

fn arg<'a>(input: &'a Params, key: &str) -> Option<&'a str> {
    input.get(key).map(String::as_str)
}

fn client_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
}

async fn register(
    app: &WebApp,
    ip: Option<IpAddr>,
    headers: &HeaderMap,
    body: Body,
) -> OAuthResult<Response> {
    let cfg = app.config.mcp();
    limit(app, Bucket::Register(ip), cfg.registrations_per_hour)?;
    let raw = bounded_body(headers, body, "application/json").await?;
    let registration = dcr::parse_registration(&raw)
        .map_err(|e| Problem::new(StatusCode::BAD_REQUEST, e.code(), e.description()))?;
    let id = secret::client_id(&cfg.client_id_prefix);
    let now = OffsetDateTime::now_utc();
    app.repo
        .mcp_oauth()
        .insert_dcr_client(
            &ClientMetadata {
                client_id: id.clone(),
                name: registration.client_name.clone(),
                client_uri: registration.client_uri.clone(),
                logo_uri: registration.logo_uri.clone(),
                redirect_uris: registration.redirect_uris.clone(),
                family: "other".into(),
            },
            now,
        )
        .await?;
    Ok(json_response(
        StatusCode::CREATED,
        registration.response(&id, now.unix_timestamp()),
    ))
}

fn fresh(client: &Client, now: OffsetDateTime, hours: u32) -> bool {
    client
        .metadata_fetched_at
        .is_some_and(|fetched| now - fetched < Span::hours(hours.into()))
}

async fn resolve_client(app: &WebApp, ip: Option<IpAddr>, id: &str) -> OAuthResult<Option<Client>> {
    if !client_id(id) {
        return Ok(None);
    }
    let cfg = app.config.mcp();
    let store = app.repo.mcp_oauth();
    if !cimd::is_document_url(id) {
        return Ok(store.find_client(id).await?.filter(|c| c.registration == "dcr"));
    }
    if !cfg.cimd || !fetch::is_fetchable_url(id) {
        return Ok(None);
    }

    let observed = store.find_client(id).await?;
    let now = OffsetDateTime::now_utc();
    if let Some(client) = &observed {
        if client.registration != "cimd" {
            return Ok(None);
        }
        if fresh(client, now, cfg.metadata_cache_hours) {
            return Ok(observed.filter(|c| !c.redirect_uris.is_empty()));
        }
    }
    limit(app, Bucket::FetchDocument(ip), cfg.authorizations_per_hour)?;
    let document = match app.mcp_documents.fetch(id).await {
        Ok(bytes) => cimd::parse_document(id, &bytes).ok(),
        Err(FetchError::Transient) => {
            // Reread in case a concurrent fetch removed the callback.
            return Ok(store.find_client(id).await?.filter(|c| {
                c.registration == "cimd"
                    && !c.redirect_uris.is_empty()
                    && fresh(c, OffsetDateTime::now_utc(), cfg.metadata_max_stale_hours)
            }));
        }
        Err(_) => None,
    };
    let now = OffsetDateTime::now_utc();
    let Some(document) = document.filter(|doc| {
        observed.as_ref().is_none_or(|old| {
            old.redirect_uris.iter().all(|previous| {
                doc.redirect_uris
                    .iter()
                    .any(|current| redirect_uri::matches(current, previous))
            })
        })
    }) else {
        store.invalidate_cimd_client(id, now).await?;
        return Ok(None);
    };
    let metadata = ClientMetadata {
        client_id: document.client_id,
        name: document.client_name,
        client_uri: document.client_uri,
        logo_uri: document.logo_uri,
        redirect_uris: document.redirect_uris,
        family: known_clients::family(id, None, "", &known_clients::built_in()),
    };
    Ok(store
        .upsert_or_refresh_cimd_client(observed.as_ref(), &metadata, now)
        .await?
        .filter(|c| !c.redirect_uris.is_empty()))
}

fn client_matches(client: &Client, redirect: &str) -> bool {
    client
        .redirect_uris
        .iter()
        .any(|registered| redirect_uri::matches(registered, redirect))
}

struct Callback<'a> {
    uri: &'a str,
    state: Option<&'a str>,
    urls: &'a Urls,
}

impl Callback<'_> {
    fn respond_inner(&self, req: Option<&WebRequest<'_>>, pairs: &[(&str, &str)]) -> Response {
        let mut query = Serializer::new(String::new());
        query.extend_pairs(pairs.iter().copied());
        query.append_pair("iss", &self.urls.issuer);
        if let Some(state) = self.state {
            query.append_pair("state", state);
        }
        // Preserve the registered callback bytes, including any pre-existing query.
        let separator = if self.uri.contains('?') { "&" } else { "?" };
        let target = format!("{}{separator}{}", self.uri, query.finish());
        let mut response = match req {
            Some(req) => super::inertia::external_location(req, &target),
            None => redirect(&target),
        };
        response
            .headers_mut()
            .insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        if let Some(location) = response.headers_mut().get_mut(header::LOCATION) {
            location.set_sensitive(true);
        }
        if let Some(location) = response
            .headers_mut()
            .get_mut(header::HeaderName::from_static("x-inertia-location"))
        {
            location.set_sensitive(true);
        }
        approval_headers(&mut response);
        response
    }

    fn respond(&self, pairs: &[(&str, &str)]) -> Response {
        self.respond_inner(None, pairs)
    }

    fn respond_web(&self, req: &WebRequest<'_>, pairs: &[(&str, &str)]) -> Response {
        self.respond_inner(Some(req), pairs)
    }

    fn error(&self, problem: Problem) -> Response {
        self.respond(&[("error", problem.code), ("error_description", problem.message)])
    }

    fn error_web(&self, req: &WebRequest<'_>, problem: Problem) -> Response {
        self.respond_web(
            req,
            &[("error", problem.code), ("error_description", problem.message)],
        )
    }
}

async fn authorize(app: &WebApp, ip: Option<IpAddr>, raw: &[u8]) -> OAuthResult<Response> {
    let cfg = app.config.mcp();
    limit(app, Bucket::Authorize(ip), cfg.authorizations_per_hour)?;
    let input = params(raw)?;
    let redirect_uri =
        arg(&input, "redirect_uri").ok_or_else(|| Problem::bad("A registered redirect URI is required."))?;
    let client = resolve_client(
        app,
        ip,
        arg(&input, "client_id").ok_or_else(Problem::invalid_client)?,
    )
    .await?
    .filter(|client| client_matches(client, redirect_uri))
    .ok_or_else(|| Problem::bad("The client or redirect URI could not be verified."))?;
    let urls = urls(&app.config);
    let callback = Callback {
        uri: redirect_uri,
        state: arg(&input, "state"),
        urls: &urls,
    };

    let auth = match authorization(&input, &urls, redirect_uri) {
        Ok(auth) => auth,
        Err(problem) => return Ok(callback.error(problem)),
    };
    let now = OffsetDateTime::now_utc();
    let pending = app
        .repo
        .mcp_oauth()
        .insert_pending(
            &client.id,
            &auth,
            callback.state,
            now + Span::seconds(cfg.pending_ttl_seconds.into()),
            now,
        )
        .await?;
    let mut response = redirect(&app.location(&format!("/oauth/approve/{pending}")));
    approval_headers(&mut response);
    Ok(response)
}

fn authorization(input: &Params, urls: &Urls, redirect: &str) -> OAuthResult<Authorization> {
    if arg(input, "response_type") != Some("code") {
        return Err(Problem::new(
            StatusCode::BAD_REQUEST,
            "unsupported_response_type",
            "Only the code response type is supported.",
        ));
    }
    let code_challenge = arg(input, "code_challenge")
        .filter(|challenge| {
            arg(input, "code_challenge_method") == Some("S256") && pkce::challenge_is_valid(challenge)
        })
        .ok_or_else(|| Problem::bad("PKCE with S256 is required."))?;
    let requested = arg(input, "resource");
    resource::check(requested, &urls.resource).map_err(|_| Problem::invalid_target())?;
    let scopes =
        scope::parse(arg(input, "scope").unwrap_or("mcp:read")).map_err(|_| Problem::invalid_scope())?;
    if scopes
        .iter()
        .any(|value| value != "offline_access" && !SUPPORTED_SCOPES.contains(&value.as_str()))
    {
        return Err(Problem::invalid_scope());
    }
    Ok(Authorization {
        redirect_uri: redirect.to_owned(),
        code_challenge: code_challenge.to_owned(),
        resource: requested.map(|_| urls.resource.clone()),
        scopes,
    })
}

#[derive(Serialize)]
struct AppDisplay {
    name: String,
    host: String,
    verdict: &'static str,
    imitates: Option<String>,
    family: String,
    #[serde(skip)]
    trust: McpClientVerdict,
}

fn display(config: &OxShelfConfig, wiki_name: &str, client: &Client, selected: &str) -> AppDisplay {
    let known = known_clients::built_in();
    let protected = [
        "OxShelf",
        "BookStack",
        config.get("APP_NAME").unwrap_or_default(),
        wiki_name,
    ];
    let verdict = known_clients::identify(
        &client.client_id,
        client.name.as_deref(),
        selected,
        &known,
        &protected,
    );
    let host = if client.registration == "cimd"
        && !matches!(
            verdict,
            Verdict::Verified {
                source: Source::Redirect,
                ..
            }
        ) {
        Url::parse(&client.client_id)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
    } else {
        redirect_uri::host_for_display(selected)
    }
    .unwrap_or_else(|| "Local application".into());
    let claimed = client
        .name
        .as_deref()
        .map(names::clean)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| host.clone());
    let (name, verdict, trust, imitates) = match verdict {
        Verdict::Verified { name, .. } => (name, "Verified", McpClientVerdict::Verified, None),
        Verdict::LocalProgram { claims } => (claims, "LocalProgram", McpClientVerdict::LocalProgram, None),
        Verdict::Unreviewed { .. } => (claimed, "Unreviewed", McpClientVerdict::Unreviewed, None),
        Verdict::Lookalike { of, .. } => (claimed, "Lookalike", McpClientVerdict::Lookalike, Some(of)),
    };
    AppDisplay {
        name,
        host,
        verdict,
        trust,
        imitates,
        family: known_clients::family(&client.client_id, None, selected, &known),
    }
}

impl AppDisplay {
    fn identity(&self) -> GrantIdentity {
        GrantIdentity {
            client_name: self.name.chars().take(120).collect(),
            client_host: self.host.chars().take(255).collect(),
            client_verdict: self.trust,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct ConsentSnapshot {
    pending_id: String,
    client_id: String,
    redirect_uri: String,
    identity: GrantIdentity,
    family: String,
    imitates: Option<String>,
    nonce: String,
}

impl ConsentSnapshot {
    fn matches(&self, pending: &Pending, app: &AppDisplay) -> bool {
        self.pending_id == pending.id
            && self.client_id == pending.client_id
            && self.redirect_uri == pending.authorization.redirect_uri
            && self.identity == app.identity()
            && self.family == app.family
            && self.imitates == app.imitates
    }
}

async fn render_consent(
    req: &mut WebRequest<'_>,
    pending: &Pending,
    app: AppDisplay,
    changed: bool,
) -> OAuthResult<Response> {
    let member = req.actor.as_ref().filter(|actor| !actor.is_guest());
    let can_approve = match member {
        Some(actor) => eligible(&req.app.repo, actor)
            .await
            .map_err(|_| Problem::unavailable())?,
        None => false,
    };
    let nonce = if can_approve {
        let snapshots = &mut req.session.mcp_consent;
        // A form from an older tab must not approve a newer snapshot.
        let nonce = snapshots
            .iter()
            .find(|snapshot| snapshot.matches(pending, &app))
            .map_or_else(token, |snapshot| snapshot.nonce.clone());
        snapshots.retain(|snapshot| snapshot.pending_id != pending.id);
        snapshots.push(ConsentSnapshot {
            pending_id: pending.id.clone(),
            client_id: pending.client_id.clone(),
            redirect_uri: pending.authorization.redirect_uri.clone(),
            identity: app.identity(),
            family: app.family.clone(),
            imitates: app.imitates.clone(),
            nonce: nonce.clone(),
        });
        if snapshots.len() > 8 {
            snapshots.drain(..snapshots.len() - 8);
        }
        Some(nonce)
    } else {
        None
    };
    let scopes = pending
        .authorization
        .scopes
        .iter()
        .map(|scope| {
            let description = match scope.as_str() {
                "mcp:read" => "Read wiki content you can see.",
                "mcp:write" => "Create and edit wiki content using your permissions.",
                "mcp:delete" => "Delete wiki content using your permissions.",
                "offline_access" => "Keep access when you are away.",
                _ => "",
            };
            json!({"name": scope, "description": description})
        })
        .collect::<Vec<_>>();
    req.render("mcp.approve", json!({
        "app": app, "scopes": scopes, "can_approve": can_approve, "changed": changed, "consent_nonce": nonce,
        "action": req.app.location(&format!("/oauth/approve/{}", pending.id)),
        "account": member.map(|actor| &actor.user().name),
    })).await.map_err(|_| Problem::unavailable())
}

pub(super) fn attribution(
    config: &OxShelfConfig,
    wiki_name: &str,
    client: &Client,
    grant: &Grant,
    identity: Option<&GrantIdentity>,
    redirect: Option<&str>,
) -> McpAttribution {
    let identity = identity
        .cloned()
        .unwrap_or_else(|| display(config, wiki_name, client, redirect.unwrap_or_default()).identity());
    McpAttribution {
        grant_id: Some(grant.id.clone()),
        client_id: client.client_id.clone(),
        client_name: identity.client_name,
        client_host: identity.client_host,
        client_family: grant.family.clone(),
        client_verdict: identity.client_verdict,
    }
}

fn expired() -> Problem {
    Problem::bad(
        "This connection request has expired, was already decided, or no longer has a registered callback.",
    )
}

pub(super) async fn approval(req: &mut WebRequest<'_>, segments: &[&str]) -> Result<Response> {
    let ["oauth", "approve", id] = segments else {
        return Err(missing());
    };
    match decide(req, id).await {
        Ok(response) => Ok(response),
        Err(error) => {
            let mut response = if super::inertia::is_inertia_request(req) {
                super::inertia::render(
                    req,
                    "Mcp/Problem",
                    json!({"message": error.message, "pageTitle": "MCP connection problem"}),
                    error.status,
                    false,
                )
                .await
                .unwrap_or_else(|_| error.html(req.app, &req.ctx))
            } else {
                error.html(req.app, &req.ctx)
            };
            approval_headers(&mut response);
            Ok(response)
        }
    }
}

async fn decide(req: &mut WebRequest<'_>, id: &str) -> OAuthResult<Response> {
    if id.len() != 26 || !id.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
        return Err(expired());
    }
    let store = req.app.repo.mcp_oauth();
    let cfg = req.app.config.mcp();
    let member = req.actor.as_ref().filter(|actor| !actor.is_guest());
    let post = req.method == Method::POST;
    if post && let Some(actor) = member {
        limit(req.app, Bucket::Approval(actor.id()), cfg.approvals_per_hour)?;
    }
    let now = OffsetDateTime::now_utc();
    let pending = store.find_live_pending(id, now).await?.ok_or_else(expired)?;
    let client = store
        .client_by_id(&pending.client_id)
        .await?
        .filter(|client| client_matches(client, &pending.authorization.redirect_uri))
        .ok_or_else(expired)?;
    // Refresh stale metadata for signed-in viewers; anonymous viewers only use the cache.
    let decision = req.form.get("decision").unwrap_or_default();
    let client = if member.is_some() && client.registration == "cimd" {
        resolve_client(req.app, req.client_ip, &client.client_id)
            .await?
            .filter(|client| client_matches(client, &pending.authorization.redirect_uri))
            .ok_or_else(expired)?
    } else {
        client
    };
    let path = format!("/oauth/approve/{id}");
    if !post {
        let wiki_name = SettingsRepo::new(&req.app.repo).get("app-name").await?;
        let app = display(
            &req.app.config,
            wiki_name.as_str().unwrap_or_default(),
            &client,
            &pending.authorization.redirect_uri,
        );
        return render_consent(req, &pending, app, false).await;
    }
    let sign_in = |req: &mut WebRequest<'_>| {
        req.session.intended = Some(req.app.location(&path));
        req.redirect("/login")
    };
    let Some(actor) = member else {
        return if decision == "sign_in" || req.rotate {
            Ok(sign_in(req))
        } else {
            Err(Problem::bad("Sign in before deciding."))
        };
    };
    if decision == "switch" {
        req.session = Session::default();
        req.sign_in(None);
        return Ok(sign_in(req));
    }
    let now = OffsetDateTime::now_utc();
    let code = match decision {
        "approve" => Some(secret::generate(&cfg.token_prefix, TokenKind::Code)),
        "deny" => None,
        _ => return Err(Problem::bad("Choose an approval decision.")),
    };
    let decided = store
        .decide_pending(id, now, |pending, client, wiki_name| {
            let Some(code) = code.as_ref() else {
                return Ok(PendingAction::Deny);
            };
            let app = display(
                &req.app.config,
                wiki_name,
                client,
                &pending.authorization.redirect_uri,
            );
            let nonce = req.form.get("consent_nonce");
            let identity_confirmed =
                req.session.mcp_consent.iter().any(|snapshot| {
                    nonce == Some(snapshot.nonce.as_str()) && snapshot.matches(pending, &app)
                });
            Ok(PendingAction::Approve {
                approval: Approval {
                    user_id: actor.id(),
                    security_epoch: req.session.security_epoch,
                    mfa_verified: req.session.mfa_verified_for(actor.id()),
                    identity: app.identity(),
                    family: app.family.clone(),
                    code_hash: Digest::of(code.expose()),
                    expires_at: now + Span::seconds(cfg.code_ttl_seconds.into()),
                },
                redisplay: (!identity_confirmed).then_some(app),
            })
        })
        .await;
    let decided = match decided {
        Ok(Some(decided)) => decided,
        Ok(None) => {
            req.session
                .mcp_consent
                .retain(|snapshot| snapshot.pending_id != id);
            return Err(expired());
        }
        Err(DomainError::StaleSession) => {
            req.session = Session::default();
            req.sign_in(None);
            return Ok(sign_in(req));
        }
        Err(DomainError::Forbidden) => {
            return Err(Problem::new(
                StatusCode::FORBIDDEN,
                "access_denied",
                "This account cannot approve the connection.",
            ));
        }
        Err(_) => return Err(Problem::unavailable()),
    };
    if let Some(app) = decided.redisplay {
        return render_consent(req, &decided.pending, app, true).await;
    }
    req.session
        .mcp_consent
        .retain(|snapshot| snapshot.pending_id != id);
    let urls = urls(&req.app.config);
    let callback = Callback {
        uri: &decided.pending.authorization.redirect_uri,
        state: decided.pending.state.as_deref(),
        urls: &urls,
    };
    if let Some(code) = code {
        Ok(callback.respond_web(req, &[("code", code.expose())]))
    } else {
        Ok(callback.error_web(
            req,
            Problem::new(
                StatusCode::FORBIDDEN,
                "access_denied",
                "The connection was declined.",
            ),
        ))
    }
}

async fn token_action(
    app: &WebApp,
    path: &str,
    ip: Option<IpAddr>,
    headers: &HeaderMap,
    body: Body,
) -> OAuthResult<Response> {
    let cfg = app.config.mcp();
    limit(app, Bucket::Token(ip), cfg.tokens_per_minute)?;
    let input = params(&bounded_body(headers, body, "application/x-www-form-urlencoded").await?)?;
    let id = arg(&input, "client_id")
        .filter(|id| client_id(id))
        .ok_or_else(Problem::invalid_client)?;
    if headers.contains_key(header::AUTHORIZATION)
        || input.contains_key("client_secret")
        || input.contains_key("client_assertion")
    {
        return Err(Problem::invalid_client());
    }
    let now = OffsetDateTime::now_utc();
    let store = app.repo.mcp_oauth();
    if path == "/oauth/revoke" {
        let token = arg(&input, "token").ok_or_else(|| Problem::bad("The token parameter is required."))?;
        if secret::fits(token)
            && let Some(client) = store.find_client(id).await?
        {
            store
                .revoke_live_token_grant(&Digest::of(token), &client.id, now)
                .await?;
        }
        return Ok((StatusCode::OK, [(header::CACHE_CONTROL, "no-store")]).into_response());
    }

    let urls = urls(&app.config);
    let mut issued = None;
    let mut error = Problem::invalid_grant();
    let ok = match arg(&input, "grant_type") {
        Some("authorization_code") => {
            let code = credential(&input, "code")?;
            let proof = CodeProof {
                client_id: id,
                redirect_uri: arg(&input, "redirect_uri").unwrap_or_default(),
                verifier: arg(&input, "code_verifier").unwrap_or_default(),
            };
            matches!(
                store
                    .exchange_code(&Digest::of(code), proof, now, |code, _, _| {
                        if resource::check(arg(&input, "resource"), &urls.resource)
                            .and_then(|()| {
                                resource::check(code.authorization.resource.as_deref(), &urls.resource)
                            })
                            .is_err()
                        {
                            error = Problem::invalid_target();
                            return None;
                        }
                        Some(issue(cfg, code.authorization.scopes.clone(), now, &mut issued))
                    })
                    .await?,
                CodeExchange::Issued(_)
            )
        }
        Some("refresh_token") => {
            let refresh = credential(&input, "refresh_token")?;
            resource::check(arg(&input, "resource"), &urls.resource)
                .map_err(|_| Problem::invalid_target())?;
            let client = store.find_client(id).await?.ok_or_else(Problem::invalid_client)?;
            matches!(
                store
                    .rotate_refresh(
                        &Digest::of(refresh),
                        &client.id,
                        now,
                        cfg.refresh_grace_seconds,
                        |token, grant| {
                            let scopes = scope::narrow(
                                arg(&input, "scope"),
                                token.scopes.as_deref().unwrap_or(&grant.scopes),
                            );
                            match scopes {
                                Ok(scopes) => Some(issue(cfg, scopes, now, &mut issued)),
                                Err(_) => {
                                    error = Problem::invalid_scope();
                                    None
                                }
                            }
                        }
                    )
                    .await?,
                RefreshExchange::Issued(_)
            )
        }
        Some(_) => {
            return Err(Problem::new(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "The grant type is not supported.",
            ));
        }
        None => return Err(Problem::bad("The grant_type parameter is required.")),
    };
    if ok && let Some(issued) = issued {
        Ok(json_response(StatusCode::OK, issued))
    } else {
        Err(error)
    }
}

fn credential<'a>(input: &'a Params, key: &str) -> OAuthResult<&'a str> {
    arg(input, key)
        .filter(|value| secret::fits(value))
        .ok_or_else(Problem::invalid_grant)
}

fn issue(cfg: &McpConfig, scopes: Vec<String>, now: OffsetDateTime, issued: &mut Option<Value>) -> TokenPair {
    let access = secret::generate(&cfg.token_prefix, TokenKind::Access);
    let refresh = scopes
        .iter()
        .any(|scope| scope == "offline_access")
        .then(|| secret::generate(&cfg.token_prefix, TokenKind::Refresh));
    let mut data = json!({
        "access_token": access.expose(), "token_type": "Bearer", "expires_in": cfg.access_ttl_seconds,
        "scope": scope::join(&scopes),
    });
    if let Some(refresh) = &refresh {
        data["refresh_token"] = json!(refresh.expose());
    }
    *issued = Some(data);
    TokenPair {
        access_hash: Digest::of(access.expose()),
        access_expires_at: now + Span::seconds(cfg.access_ttl_seconds.into()),
        refresh: refresh.map(|refresh| {
            (
                Digest::of(refresh.expose()),
                now + Span::days(cfg.refresh_days.into()),
            )
        }),
        scopes: Some(scopes),
    }
}
