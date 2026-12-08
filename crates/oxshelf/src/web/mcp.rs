use laravel_rust_mcp_oauth::protocol::challenge;
use oxshelf_core::{
    activity::with_request_ip,
    mcp::{store::AuthenticatedMcpGrant, urls, with_mcp_attribution},
};
use time::OffsetDateTime;

use super::*;

const BODY_LIMIT: usize = 2 * 1024 * 1024;
const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

pub(super) async fn serve(app: &WebApp, parts: axum::http::request::Parts, body: Body) -> Response {
    if !app.config.mcp().enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    let origin = match allowed_origin(app, &parts.headers) {
        Ok(origin) => origin,
        Err(()) => {
            return failure(
                StatusCode::FORBIDDEN,
                "forbidden",
                "The browser origin is not allowed.",
            );
        }
    };
    let mut response = match parts.method {
        Method::OPTIONS => (
            StatusCode::NO_CONTENT,
            [(header::ALLOW, "GET, POST, DELETE, OPTIONS")],
        )
            .into_response(),
        Method::POST => post(app, &parts, body).await,
        _ => (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, "POST, OPTIONS")]).into_response(),
    };
    let h = response.headers_mut();
    h.insert(header::VARY, HeaderValue::from_static("Origin"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Some(origin) = origin {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        h.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("WWW-Authenticate, Retry-After"),
        );
        if parts.method == Method::OPTIONS {
            h.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("POST, OPTIONS"),
            );
            h.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("Authorization, Content-Type, MCP-Protocol-Version"),
            );
        }
    }
    response
}

fn allowed_origin<'a>(
    app: &WebApp,
    headers: &'a HeaderMap,
) -> std::result::Result<Option<&'a HeaderValue>, ()> {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(header) = origins.next() else {
        return Ok(None);
    };
    let origin = header.to_str().map_err(|_| ())?;
    if origins.next().is_some() {
        return Err(());
    }
    let config_origin = app
        .config
        .url(&[])
        .ok()
        .map(|url| url.origin().ascii_serialization());
    if config_origin.as_deref() == Some(origin)
        || app
            .config
            .mcp()
            .allowed_origins
            .iter()
            .any(|allowed| allowed == origin)
    {
        Ok(Some(header))
    } else {
        Err(())
    }
}

fn failure(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(challenge::error_body(error, description)),
    )
        .into_response()
}

fn unavailable() -> Response {
    let mut response = failure(
        StatusCode::SERVICE_UNAVAILABLE,
        "temporarily_unavailable",
        "Try again later.",
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
    response
}

fn bearer_failure(app: &WebApp, missing: Option<&str>, invalid: bool) -> Response {
    let metadata = urls(&app.config).resource_metadata;
    let (status, error, description, auth) = if let Some(scope) = missing {
        (
            StatusCode::FORBIDDEN,
            "insufficient_scope",
            "The access token lacks the required scope.",
            challenge::insufficient_scope(&metadata, &[scope.into()]),
        )
    } else {
        let (error, description) = if invalid {
            ("invalid_token", "The access token is not valid for this account.")
        } else {
            ("unauthorized", "An OAuth bearer token is required.")
        };
        (
            StatusCode::UNAUTHORIZED,
            error,
            description,
            challenge::unauthorized(
                &metadata,
                &["mcp:read".into()],
                invalid.then_some((error, description)),
            ),
        )
    };
    let mut response = failure(status, error, description);
    if let Some(value) = auth.ok().and_then(|value| HeaderValue::from_str(&value).ok()) {
        response.headers_mut().insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

fn bearer(headers: &HeaderMap) -> std::result::Result<Option<&str>, ()> {
    let mut fields = headers.get_all(header::AUTHORIZATION).iter();
    let Some(field) = fields.next() else {
        return Ok(None);
    };
    if fields.next().is_some() {
        return Err(());
    }
    let (scheme, token) = field
        .to_str()
        .ok()
        .and_then(|value| value.split_once(' '))
        .ok_or(())?;
    let token = token.trim_start_matches(' ');
    if !scheme.eq_ignore_ascii_case("Bearer")
        || token.is_empty()
        || token.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(());
    }
    Ok(Some(token))
}

async fn post(app: &WebApp, parts: &axum::http::request::Parts, body: Body) -> Response {
    let token = match bearer(&parts.headers) {
        Ok(Some(token)) => token,
        Ok(None) => return bearer_failure(app, None, false),
        Err(()) => return bearer_failure(app, None, true),
    };
    let grant = match app
        .repo
        .mcp_oauth()
        .authenticate_access_token(token, OffsetDateTime::now_utc())
        .await
    {
        Ok(Some(grant)) => grant,
        Ok(None) => return bearer_failure(app, None, true),
        Err(_) => return unavailable(),
    };
    let actor = match app.repo.user_context(grant.grant.user_id).await {
        Ok(actor) => actor,
        Err(DomainError::NotFound) => return bearer_failure(app, None, true),
        Err(_) => return unavailable(),
    };
    match mcp_oauth::eligible(&app.repo, &actor).await {
        Ok(false) => return bearer_failure(app, None, true),
        Ok(true) => {}
        Err(_) => return unavailable(),
    }
    if !has_scope(&grant, "mcp:read") {
        return bearer_failure(app, Some("mcp:read"), false);
    }
    if !mcp_oauth::has_content_type(&parts.headers, "application/json") {
        return failure(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_request",
            "Expected application/json.",
        );
    }
    let mut versions = parts.headers.get_all("mcp-protocol-version").iter();
    if versions
        .next()
        .is_some_and(|version| !version.to_str().is_ok_and(|v| PROTOCOLS.contains(&v)))
        || versions.next().is_some()
    {
        return failure(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Unsupported MCP protocol version.",
        );
    }
    let bytes = match axum::body::to_bytes(body, BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "invalid_request",
                "Request body exceeds 2 MiB.",
            );
        }
    };
    let message: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return rpc_error(StatusCode::BAD_REQUEST, &Value::Null, -32700, "Parse error"),
    };
    let ip = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip());
    rpc(app, &actor, &grant, ip, &message).await
}

fn has_scope(grant: &AuthenticatedMcpGrant, scope: &str) -> bool {
    grant.scopes.iter().any(|s| s == scope)
}

async fn rpc(
    app: &WebApp,
    actor: &UserContext,
    grant: &AuthenticatedMcpGrant,
    ip: Option<IpAddr>,
    message: &Value,
) -> Response {
    let id = message
        .get("id")
        .filter(|id| id.is_string() || id.is_number() || id.is_null());
    let Some(method) = message.get("method").and_then(Value::as_str).filter(|_| {
        message.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
            && (id.is_some() || message.get("id").is_none())
    }) else {
        return rpc_error(
            StatusCode::BAD_REQUEST,
            id.unwrap_or(&Value::Null),
            -32600,
            "Invalid Request",
        );
    };
    let Some(id) = id else {
        // A notification never receives a JSON-RPC response and cannot invoke a tool.
        return StatusCode::ACCEPTED.into_response();
    };
    let params = &message["params"];
    let result = match method {
        "initialize" => {
            let Some(requested) = params["protocolVersion"].as_str() else {
                return rpc_error(StatusCode::OK, id, -32602, "Missing protocolVersion");
            };
            let version = if PROTOCOLS.contains(&requested) {
                requested
            } else {
                PROTOCOLS[0]
            };
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "OxShelf", "version": env!("CARGO_PKG_VERSION")}
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": mcp_tools::tools().filter(|tool| has_scope(grant, tool.scope()))
            .map(mcp_tools::Tool::schema).collect::<Vec<_>>()}),
        "tools/call" => {
            let Some(tool) = params["name"].as_str().and_then(mcp_tools::find) else {
                return rpc_error(StatusCode::OK, id, -32602, "Unknown tool");
            };
            if !has_scope(grant, tool.scope()) {
                return bearer_failure(app, Some(tool.scope()), false);
            }
            let wiki_name = match SettingsRepo::new(&app.repo).get("app-name").await {
                Ok(name) => name,
                Err(_) => return unavailable(),
            };
            let attribution = mcp_oauth::attribution(
                &app.config,
                wiki_name.as_str().unwrap_or_default(),
                &grant.client,
                &grant.grant,
                grant.identity.as_ref(),
                grant.redirect_uri.as_deref(),
            );
            match with_request_ip(
                ip,
                app.config.ip_address_precision(),
                with_mcp_attribution(attribution, tool.call(app, actor, params.get("arguments"))),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => return unavailable(),
            }
        }
        _ => return rpc_error(StatusCode::OK, id, -32601, "Method not found"),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

fn rpc_error(status: StatusCode, id: &Value, code: i32, message: &str) -> Response {
    (
        status,
        Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})),
    )
        .into_response()
}
