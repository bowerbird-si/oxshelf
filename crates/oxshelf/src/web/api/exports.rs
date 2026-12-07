use axum::{
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use oxshelf_core::{
    exports::ExportFormat,
    models::{EntityKey, EntityType},
    permissions::Permission,
};

use super::{ApiError, ApiRequest, ApiResult};
use crate::web::m4a_exports;

pub(super) async fn dispatch(request: &ApiRequest<'_>) -> ApiResult<Option<Response>> {
    let mut parts = request.path.trim_start_matches('/').split('/');
    let (Some("api"), Some(collection), Some(id), Some("export"), Some(format), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Ok(None);
    };
    let kind = match collection {
        "books" => EntityType::Book,
        "chapters" => EntityType::Chapter,
        "pages" => EntityType::Page,
        _ => return Ok(None),
    };
    let format = ExportFormat::from_path(format).ok_or_else(|| ApiError::status(StatusCode::NOT_FOUND))?;
    if !matches!(request.method, Method::GET | Method::HEAD) {
        let mut response = ApiError::status(StatusCode::METHOD_NOT_ALLOWED).into_response();
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return Ok(Some(response));
    }
    if !request.actor.has(Permission::ContentExport) {
        let locale = m4a_exports::actor_locale(request.app, &request.actor).await?;
        return Ok(Some(m4a_exports::denied(request.app, &locale)));
    }
    let id = id
        .parse()
        .map_err(|_| ApiError::from(oxshelf_core::DomainError::NotFound))?;
    let response = m4a_exports::generate(
        request.app,
        &request.actor,
        EntityKey::new(id, kind),
        format,
        None,
        request.headers,
        &request.method,
    )
    .await?;
    Ok(Some(response))
}

pub(super) fn is_zip_path(path: &str) -> bool {
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    matches!(
        parts.as_slice(),
        ["api", "books" | "pages" | "chapters", _, "export", "zip"]
    )
}
