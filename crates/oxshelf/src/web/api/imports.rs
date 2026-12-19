use axum::{
    Json,
    http::{Method, StatusCode},
    response::IntoResponse,
};
use oxshelf_core::{DomainError, exports::ImportUploadError, permissions::Permission};
use oxshelf_lang::Translator;
use serde_json::json;

use super::{ApiError, ApiRequest, ApiResult, Response};
use crate::web::m4b_imports;

pub(super) fn matches_path(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    path == "/api/imports"
        || path
            .strip_prefix("/api/imports/")
            .is_some_and(|id| id.parse::<u32>().is_ok())
}

fn validation(req: &ApiRequest<'_>, locale: &str, rule: &str, attribute: &str) -> [String; 1] {
    [req.app
        .services
        .translations
        .translate(rule, &[("attribute", attribute)], Some(locale))]
}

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
        let response = if crate::web::m4a_exports::wants_json(req.headers) {
            let locale = crate::web::m4a_exports::actor_locale(req.app, &req.actor).await?;
            crate::web::m4a_exports::denied(req.app, &locale)
        } else {
            crate::web::redirect(&req.app.location("/"))
        };
        return Ok(Some(response));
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
            let locale = crate::web::m4a_exports::actor_locale(req.app, &req.actor).await?;
            let bytes = m4b_imports::upload(&mut req.body.files).ok_or_else(|| {
                ApiError::validation(json!({"file":validation(req, &locale, "validation.required", "file")}))
            })?;
            match repo.store_file(&req.actor, bytes).await {
                Ok(item) => Json(item).into_response(),
                Err(error @ ImportUploadError::Validation(_)) => {
                    formatted(
                        req,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "ZIP upload failed with the following validation errors:",
                        error,
                    )
                    .await?
                }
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
                let kind = req.body.form.get("parent_type");
                let parent_id = req.body.form.get("parent_id");
                let mut errors = serde_json::Map::new();
                let locale = crate::web::m4a_exports::actor_locale(req.app, &req.actor).await?;
                match kind {
                    None | Some("") => {
                        errors.insert(
                            "parent_type".into(),
                            json!(validation(req, &locale, "validation.required", "parent type")),
                        );
                    }
                    Some("book" | "chapter") => {}
                    _ => {
                        errors.insert(
                            "parent_type".into(),
                            json!(validation(req, &locale, "validation.in", "parent type")),
                        );
                    }
                }
                match parent_id {
                    None | Some("") => {
                        errors.insert(
                            "parent_id".into(),
                            json!(validation(req, &locale, "validation.required", "parent id")),
                        );
                    }
                    Some(id) if id.parse::<u64>().is_err() => {
                        errors.insert(
                            "parent_id".into(),
                            json!(validation(req, &locale, "validation.integer", "parent id")),
                        );
                    }
                    _ => {}
                }
                if !errors.is_empty() {
                    return Err(ApiError::validation(errors.into()));
                }
                kind.zip(parent_id)
                    .and_then(|(kind, id)| m4b_imports::parent(kind, id))
            };
            match repo.run(&req.actor, id, parent, &req.app.config).await {
                Ok(entity) => Json(entity.attributes).into_response(),
                Err(ImportUploadError::Domain(error @ DomainError::MirroredReadOnly { .. })) => {
                    return Err(error.into());
                }
                Err(error) => {
                    formatted(
                        req,
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "ZIP import failed with the following errors:",
                        error,
                    )
                    .await?
                }
            }
        }
        _ => return Err(ApiError::status(StatusCode::METHOD_NOT_ALLOWED)),
    };
    Ok(Some(response))
}

async fn formatted(
    req: &ApiRequest<'_>,
    status: StatusCode,
    intro: &str,
    error: ImportUploadError,
) -> ApiResult<Response> {
    let locale = crate::web::m4a_exports::actor_locale(req.app, &req.actor).await?;
    let messages = m4b_imports::errors(req.app, &locale, error).join("\n");
    let payload = json!({"message":format!("{intro} \n{messages}"),"status":"error"});
    Ok((status, Json(payload)).into_response())
}
