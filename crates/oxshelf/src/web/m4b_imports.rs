use axum::http::Method;
use oxshelf_core::{
    exports::{ImportRepo, ImportUploadError},
    models::{EntityKey, EntityType},
    permissions::Permission,
};
use oxshelf_lang::Translator;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::{
    Failure, Response, Result, WebApp, WebRequest, input::UploadedFile, method_not_allowed, missing,
};

pub(super) fn repo(app: &WebApp) -> ImportRepo<'_> {
    ImportRepo::new(
        &app.repo,
        &app.media_storage,
        app.config.file_upload_limit_bytes(),
    )
}

pub(super) fn parent(kind: &str, id: &str) -> Option<EntityKey> {
    let kind = match kind {
        "book" => EntityType::Book,
        "chapter" => EntityType::Chapter,
        _ => return None,
    };
    Some(EntityKey::new(id.parse().ok()?, kind))
}

pub(super) async fn upload(files: &mut Vec<UploadedFile>) -> Result<Option<Vec<u8>>> {
    let Some(index) = files.iter().position(|file| file.field_name == "file") else {
        return Ok(None);
    };
    let file = files.swap_remove(index);
    let mut bytes = Vec::new();
    file.file
        .take(file.len + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Failure::Internal)?;
    if bytes.len() as u64 != file.len {
        return Err(Failure::Internal);
    }
    Ok(Some(bytes))
}

pub(super) fn errors(error: ImportUploadError) -> Vec<String> {
    match error {
        ImportUploadError::Validation(error) => error
            .0
            .into_iter()
            .map(|(key, value)| format!("[{key}] {value}"))
            .collect(),
        ImportUploadError::Domain(error) => vec![error.to_string()],
    }
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let id = match path {
        [] => None,
        [id] => Some(id.parse::<u32>().map_err(|_| missing())?),
        _ => return Err(missing()),
    };
    let actor = req.actor()?.clone();
    if !actor.has(Permission::ContentImport) {
        if super::m4a_exports::wants_json(req.headers) {
            return Ok(super::m4a_exports::denied(req.app, &req.ctx.locale));
        }
        let message =
            req.app
                .services
                .translations
                .translate("errors.permission", &[], Some(&req.ctx.locale));
        req.flash("error", &message);
        return Ok(req.redirect("/"));
    }
    let repo = repo(req.app);
    match (id, req.method.clone()) {
        (None, Method::GET | Method::HEAD) => {
            req.render("exports.import", json!({"imports":repo.list(&actor).await?}))
        }
        (None, Method::POST) => {
            let Some(bytes) = upload(&mut req.files).await? else {
                return Ok(flash_errors(
                    req,
                    "validation_errors",
                    vec!["The file field is required.".into()],
                    "/import",
                ));
            };
            match repo.store(&actor, bytes).await {
                Ok(import) => Ok(req.redirect(&format!("/import/{}", import.id))),
                Err(error @ ImportUploadError::Validation(_)) => {
                    Ok(flash_errors(req, "validation_errors", errors(error), "/import"))
                }
                Err(ImportUploadError::Domain(error)) => Err(error.into()),
            }
        }
        (Some(id), Method::GET | Method::HEAD) => {
            let import = repo.find(&actor, id).await?;
            let details = import.details()?;
            req.render(
                "exports.import-show",
                json!({
                    "import": import, "details": details, "needs_parent": import.r#type != "book",
                    "parent_types": if import.r#type == "chapter" { "book" } else { "chapter,book" },
                    "parent_permission": format!("{}-create", import.r#type),
                }),
            )
        }
        (Some(id), Method::POST) => {
            let found = repo.find(&actor, id).await?;
            let here = format!("/import/{id}");
            let parent = if found.r#type == "book" {
                None
            } else {
                let Some(key) = req
                    .form
                    .get("parent")
                    .and_then(|value| value.split_once(':'))
                    .and_then(|(kind, id)| parent(kind, id))
                else {
                    return Ok(flash_errors(
                        req,
                        "import_errors",
                        vec!["The parent field is required.".into()],
                        &here,
                    ));
                };
                Some(key)
            };
            match repo.run(&actor, id, parent, &req.app.config).await {
                Ok(entity) => Ok(super::redirect(&entity.path)),
                Err(error) => Ok(flash_errors(req, "import_errors", errors(error), &here)),
            }
        }
        (Some(id), Method::DELETE) => {
            repo.delete(&actor, id).await?;
            Ok(req.redirect("/import"))
        }
        _ => Err(method_not_allowed()),
    }
}

fn flash_errors(req: &mut WebRequest<'_>, key: &str, errors: Vec<String>, path: &str) -> Response {
    req.flash("error", "ZIP import failed.");
    req.session.flash.insert(key.into(), Value::from(errors));
    req.redirect(path)
}
