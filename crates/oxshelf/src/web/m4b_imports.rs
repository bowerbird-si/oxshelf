use axum::http::Method;
use oxshelf_core::{
    exports::{ImportRepo, ImportUploadError},
    models::{EntityKey, EntityType},
    permissions::Permission,
};
use oxshelf_lang::Translator;
use serde_json::{Value, json};

use super::{Response, Result, WebApp, WebRequest, input::UploadedFile, method_not_allowed, missing};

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

pub(super) fn upload(files: &mut Vec<UploadedFile>) -> Option<tokio::fs::File> {
    let index = files.iter().position(|file| file.field_name == "file")?;
    Some(files.swap_remove(index).file)
}

pub(super) fn errors(app: &WebApp, locale: &str, error: ImportUploadError) -> Vec<String> {
    let translations = &app.services.translations;
    match error {
        ImportUploadError::Validation(error) => error
            .0
            .into_iter()
            .map(|(key, issue)| {
                let field = key.rsplit('.').next().unwrap_or(&key);
                let mut size = app.config.file_upload_limit_bytes() / (1024 * 1024);
                if issue.rule == "validation.zip_files_total_size" {
                    size *= 5;
                }
                let size = size.to_string();
                let mut values = vec![
                    ("attribute", field),
                    ("size", size.as_str()),
                    ("max", "191"),
                    ("values", "link"),
                ];
                values.extend(issue.values.iter().map(|(key, value)| (*key, value.as_str())));
                let translated = translations.translate(issue.rule, &values, Some(locale));
                format!("[{key}] {translated}")
            })
            .collect(),
        ImportUploadError::Domain(oxshelf_core::DomainError::ImportPermissions(errors)) => errors
            .into_iter()
            .map(|message| {
                let rule = if message.ends_with("books.") {
                    "errors.import_perms_books"
                } else if message.ends_with("chapters.") {
                    "errors.import_perms_chapters"
                } else if message.ends_with("pages.") {
                    "errors.import_perms_pages"
                } else if message.ends_with("images.") {
                    "errors.import_perms_images"
                } else {
                    "errors.import_perms_attachments"
                };
                translations.translate(rule, &[], Some(locale))
            })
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
            req.render(
                "exports.import",
                json!({"imports":repo.list(&actor).await?,"page_title":"Import"}),
            )
            .await
        }
        (None, Method::POST) => {
            let Some(bytes) = upload(&mut req.files) else {
                return Ok(flash_errors(
                    req,
                    "validation_errors",
                    vec![req.app.services.translations.translate(
                        "validation.required",
                        &[("attribute", "file")],
                        Some(&req.ctx.locale),
                    )],
                    "/import",
                ));
            };
            match repo.store_file(&actor, bytes).await {
                Ok(import) => Ok(req.redirect(&format!("/import/{}", import.id))),
                Err(error @ ImportUploadError::Validation(_)) => Ok(flash_errors(
                    req,
                    "validation_errors",
                    errors(req.app, &req.ctx.locale, error),
                    "/import",
                )),
                Err(ImportUploadError::Domain(error)) => Err(error.into()),
            }
        }
        (Some(id), Method::GET | Method::HEAD) => {
            let import = repo.find(&actor, id).await?;
            let details = import.details()?;
            let mut items = Vec::new();
            preview(&details, &import.r#type, 0, &mut items);
            let uploader = match import.created_by {
                Some(id) => req.app.repo.user(id).await?.map(|user| user.name),
                None => None,
            };
            let size = format!("{:.2} MB", f64::from(import.size) / 1_000_000.0);
            req.render(
                "exports.import-show",
                json!({
                    "import": import, "items": items, "uploader": uploader, "size": size, "needs_parent": import.r#type != "book",
                    "parent_types": if import.r#type == "chapter" { "book" } else { "chapter,book" },
                    "parent_permission": format!("{}-create", import.r#type),
                    "page_title": format!("Import {}", import.name),
                }),
            ).await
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
                Err(error) => Ok(flash_errors(
                    req,
                    "import_errors",
                    errors(req.app, &req.ctx.locale, error),
                    &here,
                )),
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
    let message = req.app.services.translations.translate(
        "errors.import_zip_failed_notification",
        &[],
        Some(&req.ctx.locale),
    );
    req.flash("error", &message);
    req.session.flash.insert(key.into(), Value::from(errors));
    req.redirect(path)
}

fn preview(item: &Value, kind: &str, depth: u8, rows: &mut Vec<Value>) {
    let count = |key: &str| item[key].as_array().map_or(0, Vec::len);
    rows.push(json!({
        "name": item["name"], "type": kind, "depth": depth,
        "attachments": count("attachments"), "images": count("images"), "tags": count("tags"),
    }));
    let mut children: Vec<_> = item["pages"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|value| ("page", value))
        .chain(
            item["chapters"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|value| ("chapter", value)),
        )
        .collect();
    if kind == "book" {
        children.sort_by_key(|(_, value)| value["priority"].as_i64().unwrap_or_default());
    }
    for (kind, child) in children {
        preview(child, kind, depth + 1, rows);
    }
}
