//! Instance, admin, search and related REST routes.

use super::{ApiError, ApiRequest, ApiResult, Response};
use axum::{
    Json,
    http::{HeaderValue, Method, StatusCode, header},
    response::IntoResponse,
};
use oxshelf_core::settings::SettingsRepo;
use serde_json::json;
use url::Url;

pub(super) async fn dispatch(request: &mut ApiRequest<'_>) -> ApiResult<Option<Response>> {
    if request.path != "/api/system" {
        return Ok(None);
    }
    if !matches!(request.method, Method::GET | Method::HEAD) {
        let mut response = ApiError::status(StatusCode::METHOD_NOT_ALLOWED).into_response();
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Ok(Some(response));
    }
    let app = request.app;
    let settings = SettingsRepo::new(&app.repo);
    let logo = settings.get("app-logo").await?;
    let base = app
        .config
        .url(&[])
        .map_err(|_| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR))?;
    let app_logo = match logo.as_str() {
        Some("none") => None,
        Some(path) if !path.is_empty() => {
            if let Ok(url) = Url::parse(path) {
                Some(url)
            } else {
                let mount = app.config.mount_path();
                let path = if mount.is_empty() {
                    path
                } else {
                    path.strip_prefix(mount)
                        .filter(|suffix| suffix.starts_with('/'))
                        .unwrap_or(path)
                };
                base.join(path.trim_start_matches('/')).ok()
            }
        }
        _ => base.join("logo.png").ok(),
    };
    Ok(Some(
        Json(json!({
            "version": format!("v{}", crate::version()),
            "instance_id": settings.get("instance-id").await?,
            "app_name": settings.get("app-name").await?,
            "app_logo": app_logo.map(|url| url.to_string()),
            "base_url": base.as_str().trim_end_matches('/'),
        }))
        .into_response(),
    ))
}
