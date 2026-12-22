//! Authentication, request parsing, throttling and routing for the mounted REST API.

mod admin;
mod content;
mod exports;
mod imports;

use super::{
    Failure, Session, WebApp,
    input::{self, ParsedBody, QueryParams},
    session_actor, session_cookies, valid_token,
};
use axum::{
    Json,
    body::Body,
    http::{HeaderValue, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use oxshelf_core::{
    DomainError,
    api_tokens::{ApiAuthError, ApiTokenRepo},
    auth::UserContext,
    permissions::Permission,
    settings::SettingsRepo,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Limits {
    users: HashMap<u32, VecDeque<Instant>>,
    next_prune: Option<Instant>,
}

struct Quota {
    limit: u32,
    remaining: u32,
    retry_after: Option<u64>,
}

impl Limits {
    fn check(&mut self, user_id: u32, limit: u32, now: Instant) -> Quota {
        if self.next_prune.is_none_or(|next| now >= next) {
            self.users
                .retain(|_, times| times.back().is_some_and(|at| now.duration_since(*at) < WINDOW));
            self.next_prune = Some(now + WINDOW);
        }
        if limit == 0 {
            return Quota {
                limit,
                remaining: 0,
                retry_after: Some(WINDOW.as_secs()),
            };
        }
        let times = self.users.entry(user_id).or_default();
        while times.front().is_some_and(|at| now.duration_since(*at) >= WINDOW) {
            times.pop_front();
        }
        if times.len() >= limit as usize {
            let wait = times
                .front()
                .map_or(WINDOW, |at| WINDOW - now.duration_since(*at));
            return Quota {
                limit,
                remaining: 0,
                retry_after: Some(wait.as_secs() + u64::from(wait.subsec_nanos() != 0)),
            };
        }
        times.push_back(now);
        Quota {
            limit,
            remaining: limit - times.len() as u32,
            retry_after: None,
        }
    }
}

impl Quota {
    fn add_headers(&self, response: &mut Response) {
        let headers = response.headers_mut();
        headers.insert("x-ratelimit-limit", HeaderValue::from(self.limit));
        headers.insert("x-ratelimit-remaining", HeaderValue::from(self.remaining));
        if let Some(seconds) = self.retry_after {
            headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
    }
}

type ApiResult<T> = Result<T, ApiError>;

struct ApiError {
    status: StatusCode,
    message: std::borrow::Cow<'static, str>,
    validation: Option<Value>,
}

impl ApiError {
    fn status(status: StatusCode) -> Self {
        Self {
            status,
            message: "An error occurred".into(),
            validation: None,
        }
    }

    fn validation(fields: Value) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: "The given data was invalid.".into(),
            validation: Some(fields),
        }
    }
}

impl From<ApiAuthError> for ApiError {
    fn from(error: ApiAuthError) -> Self {
        Self {
            status: StatusCode::from_u16(error.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            message: error.message().into(),
            validation: None,
        }
    }
}

impl From<Failure> for ApiError {
    fn from(error: Failure) -> Self {
        match error {
            Failure::Status(status) => Self::status(status),
            Failure::Invalid(message) => Self::validation(json!({ "request": [message] })),
            Failure::Unavailable(message) => Self {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: message.into(),
                validation: None,
            },
            Failure::Conflict(message) => Self {
                status: StatusCode::CONFLICT,
                message: message.into(),
                validation: None,
            },
            Failure::Internal => Self::status(StatusCode::INTERNAL_SERVER_ERROR),
        }
    }
}

impl From<DomainError> for ApiError {
    fn from(error: DomainError) -> Self {
        match error {
            DomainError::NotFound => Self {
                status: StatusCode::NOT_FOUND,
                message: "The requested resource could not be found.".into(),
                validation: None,
            },
            other => Failure::from(other).into(),
        }
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(_: sqlx::Error) -> Self {
        Self::status(StatusCode::INTERNAL_SERVER_ERROR)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({ "message": self.message, "code": self.status.as_u16() });
        if let Some(validation) = self.validation {
            body["validation"] = validation;
        }
        (self.status, Json(json!({ "error": body }))).into_response()
    }
}

/// Shared inputs for the content and admin API route modules.
#[allow(dead_code, reason = "M3a and M3b consume these shared request fields")]
struct ApiRequest<'a> {
    app: &'a WebApp,
    path: &'a str,
    method: Method,
    headers: &'a axum::http::HeaderMap,
    actor: UserContext,
    query: QueryParams,
    body: ParsedBody,
}

pub(super) fn is_path(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    (path == "/api" || path.starts_with("/api/"))
        && !matches!(path, "/api/docs" | "/api/docs/download" | "/api/reference")
}

pub(super) fn invalid_path() -> Response {
    api_headers(ApiError::status(StatusCode::NOT_FOUND).into_response())
}

fn api_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub(super) async fn serve(app: &WebApp, path: &str, parts: Parts, body: Body) -> Response {
    // Presence selects the session guard even if the cookie is empty or invalid.
    let mut cookies = session_cookies(&parts.headers, app.cookie_name());
    let session_cookie = cookies.next();
    if cookies.next().is_some() {
        return api_headers(ApiError::from(ApiAuthError::NoPermission).into_response());
    }
    let id = session_cookie.filter(|id| valid_token(id));
    // Match web session lock ordering: bucket first, then session_io when writing.
    let _session_guard = if let Some(id) = id {
        Some(app.lock_session(id).await)
    } else {
        None
    };
    let authentication = match session_cookie {
        Some(_) => authenticate_session(app, &parts.method, id, exports::is_zip_path(path)).await,
        None => authenticate_token(app, &parts).await.map(|actor| (actor, false)),
    };
    let (actor, refresh) = match authentication {
        Ok(authenticated) => authenticated,
        Err(error) => {
            let mut response = error.into_response();
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            }
            return api_headers(response);
        }
    };
    let quota = app
        .api_limits
        .lock()
        .ok()
        .map(|mut limits| limits.check(actor.id(), app.config.api_requests_per_min(), Instant::now()));
    let Some(quota) = quota else {
        return api_headers(ApiError::status(StatusCode::INTERNAL_SERVER_ERROR).into_response());
    };
    if quota.retry_after.is_none()
        && refresh
        && !actor.has(Permission::ContentImport)
        && imports::matches_path(path)
        && !super::m4a_exports::wants_json(&parts.headers)
        && let Some(id) = id
    {
        use oxshelf_lang::{LocaleManager, Translator};
        let _guard = app.session_io.read().await;
        if let Ok(Some(bytes)) = app.services.sessions.read(id)
            && let Ok(mut session) = serde_json::from_slice::<Session>(&bytes)
        {
            let locale = if actor.is_guest() {
                let accepted = parts
                    .headers
                    .get_all(header::ACCEPT_LANGUAGE)
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                    .collect::<Vec<_>>()
                    .join(",");
                Ok(LocaleManager::resolve_for_guest_with_session(
                    Some(&accepted),
                    app.config.auto_lang_public(),
                    session.preferences.get("language").and_then(Value::as_str),
                    app.config.get("APP_LANG").unwrap_or("en"),
                )
                .to_owned())
            } else {
                super::m4a_exports::actor_locale(app, &actor).await
            };
            if let Ok(locale) = locale {
                let message = app
                    .services
                    .translations
                    .translate("errors.permission", &[], Some(&locale));
                session
                    .flash
                    .insert("error".into(), serde_json::Value::String(message));
                if let Ok(bytes) = serde_json::to_vec(&session)
                    && let Err(error) = app.services.sessions.write_if_live(id, &bytes)
                {
                    eprintln!("Failed to persist import permission notification: {error}");
                }
            }
        }
    }
    let mut response = if quota.retry_after.is_some() {
        ApiError::status(StatusCode::TOO_MANY_REQUESTS).into_response()
    } else {
        dispatch(app, path, &parts, body, actor)
            .await
            .unwrap_or_else(IntoResponse::into_response)
    };
    if response.status().is_success()
        && refresh
        && let Some(id) = id
    {
        let _io_guard = app.session_io.read().await;
        if app.services.sessions.refresh(id).is_err() {
            response = ApiError::from(ApiAuthError::Internal).into_response();
        }
    }
    quota.add_headers(&mut response);
    api_headers(response)
}

async fn authenticate_token(app: &WebApp, parts: &Parts) -> ApiResult<UserContext> {
    let authorization = parts
        .headers
        .get(header::AUTHORIZATION)
        .map(|value| value.to_str().map_err(|_| ApiAuthError::BadFormat))
        .transpose()?;
    Ok(ApiTokenRepo::new(&app.repo)
        .authenticate_header(authorization)
        .await?)
}

async fn authenticate_session(
    app: &WebApp,
    method: &Method,
    id: Option<&str>,
    zip_export: bool,
) -> ApiResult<(UserContext, bool)> {
    let existing = id
        .map(|id| app.services.sessions.read(id))
        .transpose()
        .map_err(|_| ApiAuthError::Internal)?
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Session>(&bytes).ok())
        .filter(|session| valid_token(&session.csrf));
    let refresh = existing.is_some();
    let actor = match existing {
        Some(session) => session_actor(app, &session).await?,
        None => None,
    };
    let actor = match actor {
        Some(actor) => actor,
        None if SettingsRepo::new(&app.repo).get("app-public").await?.as_bool() == Some(true) => {
            app.repo.public_user().await?
        }
        None => return Err(ApiAuthError::NoPermission.into()),
    };
    if !actor.has(Permission::AccessApi) {
        return Err(ApiAuthError::NoPermission.into());
    }
    if *method != Method::GET {
        let mut error = ApiError::from(ApiAuthError::CookieGetOnly);
        // ZIP HEAD requires a token, without changing cookie-method errors on other routes.
        if *method == Method::HEAD && zip_export {
            error.status = StatusCode::UNAUTHORIZED;
        }
        return Err(error);
    }
    Ok((actor, refresh))
}

async fn dispatch(
    app: &WebApp,
    path: &str,
    parts: &Parts,
    body: Body,
    actor: UserContext,
) -> ApiResult<Response> {
    let query = QueryParams::parse(parts.uri.query().unwrap_or_default().as_bytes())?;
    let body = if matches!(
        parts.method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        let segments: Vec<_> = path.trim_matches('/').split('/').collect();
        input::parse_body(
            &parts.headers,
            body,
            app.config.file_upload_limit_bytes(),
            &app.upload_limiter,
            input::BodyOptions {
                drawio: false,
                page_content: matches!(segments.as_slice(), ["api", "pages"] | ["api", "pages", _]),
            },
        )
        .await?
    } else {
        ParsedBody::default()
    };
    let mut request = ApiRequest {
        app,
        path,
        method: body.effective_method(parts.method.clone()),
        headers: &parts.headers,
        actor,
        query,
        body,
    };
    if let Some(response) = imports::dispatch(&mut request).await? {
        return Ok(response);
    }
    if let Some(response) = exports::dispatch(&request).await? {
        return Ok(response);
    }
    if let Some(response) = content::dispatch(&mut request).await? {
        return Ok(response);
    }
    if let Some(response) = admin::dispatch(&mut request).await? {
        return Ok(response);
    }
    Err(ApiError::status(StatusCode::NOT_FOUND))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[test]
    fn quotas_slide_per_principal() {
        let mut limits = Limits::default();
        let now = Instant::now();
        assert_eq!(limits.check(1, 2, now).remaining, 1);
        assert_eq!(limits.check(1, 2, now + Duration::from_secs(15)).remaining, 0);
        assert_eq!(limits.check(2, 2, now).remaining, 1);
        assert_eq!(
            limits
                .check(1, 2, now + Duration::from_millis(59_900))
                .retry_after,
            Some(1)
        );
        assert_eq!(limits.check(1, 2, now + WINDOW).retry_after, None);
        assert_eq!(limits.check(1, 2, now + WINDOW).retry_after, Some(15));
        assert!(!limits.users.contains_key(&2));
    }

    #[tokio::test]
    async fn validation_is_nested_under_error() -> Result<(), Box<dyn std::error::Error>> {
        let error = ApiError::validation(json!({"name": ["The name field is required."]}));
        let response = api_headers(error.into_response());
        assert_eq!(response.status(), 422);
        let body = to_bytes(response.into_body(), 1024).await?;
        assert_eq!(
            serde_json::from_slice::<Value>(&body)?,
            json!({
                "error": {"code":422,"message":"The given data was invalid.","validation":{"name":["The name field is required."]}}
            })
        );
        Ok(())
    }
}
