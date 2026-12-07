use axum::{
    Json,
    http::{Method, StatusCode},
    response::IntoResponse,
};
use oxshelf_core::{DomainError, exports::ImportUploadError, permissions::Permission};
use serde_json::json;

use super::{ApiError, ApiRequest, ApiResult, Response};
use crate::web::m4b_imports;

pub(super) async fn dispatch(req: &mut ApiRequest<'_>) -> ApiResult<Option<Response>> {
    let Some(path) = req.path.trim_end_matches('/').strip_prefix("/api/imports") else {
        return Ok(None);
    };
    let id = if path.is_empty() {
        None
    } else if let Some(value) = path.strip_prefix('/') {
        Some(value.parse::<u32>().map_err(|_| DomainError::NotFound)?)
    } else {
        return Ok(None);
    };
    if !req.actor.has(Permission::ContentImport) {
        return Err(DomainError::Forbidden.into());
    }
    let repo = m4b_imports::repo(req.app);
    let response = match (id, req.method.clone()) {
        (None, Method::GET | Method::HEAD) => {
            let page = repo
                .list_api(&req.actor, &req.app.config, req.query.iter())
                .await?;
            let data: Vec<_> = page
                .data
                .into_iter()
                .map(|item| {
                    let mut row = json!(item);
                    if let Some(fields) = row.as_object_mut() {
                        fields.remove("path");
                    }
                    row
                })
                .collect();
            Json(json!({"data":data,"total":page.total})).into_response()
        }
        (None, Method::POST) => {
            let bytes = m4b_imports::upload(&mut req.body.files)
                .await?
                .ok_or_else(|| ApiError::validation(json!({"file":["The file field is required."]})))?;
            match repo.store(&req.actor, bytes).await {
                Ok(item) => Json(item).into_response(),
                Err(error @ ImportUploadError::Validation(_)) => formatted(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "ZIP upload failed with the following validation errors:",
                    error,
                ),
                Err(ImportUploadError::Domain(error)) => return Err(error.into()),
            }
        }
        (Some(id), Method::GET | Method::HEAD) => {
            let item = repo.find(&req.actor, id).await?;
            let mut value = json!(&item);
            value["details"] = item.details()?;
            Json(value).into_response()
        }
        (Some(id), Method::DELETE) => {
            repo.delete(&req.actor, id).await?;
            StatusCode::NO_CONTENT.into_response()
        }
        (Some(id), Method::POST) => {
            let item = repo.find(&req.actor, id).await?;
            let parent = if item.r#type == "book" {
                None
            } else {
                let kind = req
                    .body
                    .form
                    .get("parent_type")
                    .ok_or_else(|| invalid("parent_type", "The parent type field is required."))?;
                if !matches!(kind, "book" | "chapter") {
                    return Err(invalid("parent_type", "The selected parent type is invalid."));
                }
                let parent_id = req
                    .body
                    .form
                    .get("parent_id")
                    .ok_or_else(|| invalid("parent_id", "The parent id field is required."))?;
                Some(
                    m4b_imports::parent(kind, parent_id)
                        .ok_or_else(|| invalid("parent_id", "The parent id must be an integer."))?,
                )
            };
            match repo.run(&req.actor, id, parent, &req.app.config).await {
                Ok(entity) => Json(entity.attributes).into_response(),
                Err(error) => formatted(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "ZIP import failed with the following errors:",
                    error,
                ),
            }
        }
        _ => return Err(ApiError::status(StatusCode::METHOD_NOT_ALLOWED)),
    };
    Ok(Some(response))
}

fn invalid(field: &str, message: &str) -> ApiError {
    ApiError::validation(json!({ field: [message] }))
}

fn formatted(status: StatusCode, intro: &str, error: ImportUploadError) -> Response {
    let messages = m4b_imports::errors(error).join("\n");
    let payload = json!({"message":format!("{intro} \n{messages}"),"status":"error"});
    (status, Json(payload)).into_response()
}
