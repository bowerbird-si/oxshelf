use axum::{
    Json,
    body::Body,
    http::{Method, StatusCode, header},
    response::IntoResponse,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use oxshelf_core::media::{GalleryFilter, ImageRecord, ImageService, PageImageKind};
use serde_json::json;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use super::{Response, Result, WebRequest};
use crate::web::{Failure, UploadedFile, method_not_allowed, missing};

const IMAGE_LIMIT: u64 = 50 * 1024 * 1024;
const INVALID_DRAWING: Failure = Failure::Invalid("expected a PNG data URI");

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    match path.first() {
        Some(&"images") => Some(manage(req, &path[1..]).await),
        Some(&"uploads") if path.get(1) == Some(&"images") => Some(serve(req, &path[2..]).await),
        _ => None,
    }
}

async fn serve(req: &WebRequest<'_>, path: &[&str]) -> Result<Response> {
    if !matches!(req.method, Method::GET | Method::HEAD) {
        return Err(method_not_allowed());
    }
    let service = ImageService::new(&req.app.repo, &req.app.media_storage).with_strict_hierarchy();
    let path = format!("uploads/images/{}", path.join("/"));
    let image = service.serve(req.actor.as_ref(), &path).await?;
    let len = image.object.metadata().len;
    let body = if req.method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(ReaderStream::new(image.object.reader(None).await?))
    };
    Response::builder()
        .header(header::CONTENT_TYPE, image.mime)
        .header(header::CONTENT_LENGTH, len)
        .body(body)
        .map_err(|_| Failure::Internal)
}

async fn manage(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let app = req.app;
    let service = ImageService::new(&app.repo, &app.media_storage).with_strict_hierarchy();
    match (path, &req.method) {
        ([kind @ ("gallery" | "drawio")], &Method::GET) => {
            let (images, has_more) = service
                .list(
                    req.actor()?,
                    image_kind(kind),
                    GalleryFilter {
                        page: req.query.get("page").and_then(|p| p.parse().ok()).unwrap_or(1),
                        uploaded_to: req.query.get("uploaded_to").map(page_id).transpose()?,
                        filter_type: req.query.get("filter_type").filter(|filter| *filter != "user"),
                        search: req.query.get("search"),
                    },
                )
                .await?;
            req.render(
                "pages.parts.image-manager-list",
                json!({
                    "images": images, "has_more": has_more, "warning": "",
                }),
            )
            .await
        }
        (["gallery"], &Method::POST) => {
            req.member()?;
            let page = page_id(req.form.text("uploaded_to"))?;
            let upload = take_upload(req)?;
            let (name, data) = read_image(upload).await?;
            let row = service
                .create(req.member()?, PageImageKind::Gallery, page, &name, data)
                .await?;
            Ok(Json(row).into_response())
        }
        (["drawio"], &Method::POST) => {
            let page = page_id(req.form.text("uploaded_to"))?;
            let actor = req.member()?;
            let encoded = req
                .form
                .text("image")
                .strip_prefix(crate::web::input::DRAWIO_PREFIX)
                .ok_or(INVALID_DRAWING)?;
            let data = STANDARD.decode(encoded).map_err(|_| INVALID_DRAWING)?;
            if data.len() as u64 > req.app.config.file_upload_limit_bytes() {
                return Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE));
            }
            let name = format!("Drawing-{}-{}.png", actor.id(), unix_timestamp());
            let row = service
                .create(actor, PageImageKind::Drawio, page, &name, data)
                .await?;
            Ok(Json(row).into_response())
        }
        (["drawio", "base64", id], &Method::GET) => {
            let bytes = service.drawing(req.actor()?, record_id(id)?).await?;
            Ok(Json(json!({"content": STANDARD.encode(bytes)})).into_response())
        }
        (["edit", id], &Method::GET) => {
            let row = service.details(req.actor()?, record_id(id)?).await?;
            let usage = req.query.get("delete").is_some();
            render_edit(req, &service, row, usage).await
        }
        ([id], &Method::PUT) => {
            let row = service
                .rename(req.member()?, record_id(id)?, req.form.text("name"))
                .await?;
            render_edit(req, &service, row, false).await
        }
        ([id, "file"], &Method::PUT) => {
            req.member()?;
            let upload = take_upload(req)?;
            let (name, data) = read_image(upload).await?;
            service
                .replace(req.member()?, record_id(id)?, &name, data)
                .await?;
            Ok(StatusCode::OK.into_response())
        }
        ([id, "rebuild-thumbnails"], &Method::PUT) => {
            service.rebuild(req.member()?, record_id(id)?).await?;
            Ok("Image thumbnails rebuilt.".into_response())
        }
        ([id], &Method::DELETE) => {
            service.delete(req.member()?, record_id(id)?).await?;
            Ok(StatusCode::OK.into_response())
        }
        ([_], _) | (["edit", _] | [_, "file" | "rebuild-thumbnails"] | ["drawio", "base64", _], _) => {
            Err(method_not_allowed())
        }
        _ => Err(missing()),
    }
}

async fn render_edit(
    req: &mut WebRequest<'_>,
    service: &ImageService<'_>,
    row: ImageRecord,
    usage: bool,
) -> Result<Response> {
    let actor = req.actor()?;
    let can_update = service.can_update(actor, &row);
    let can_delete = service.can_delete(actor, &row);
    req.ctx
        .permissions
        .insert(format!("image-update:{}:{}", row.kind, row.id), can_update);
    req.ctx
        .permissions
        .insert(format!("image-delete:{}:{}", row.kind, row.id), can_delete);
    req.ctx.config.insert(
        "app.upload_limit".into(),
        json!(req.app.config.file_upload_limit_bytes() / (1024 * 1024)),
    );
    let mut image = json!(row);
    let date = image["created_at"].clone();
    image["created_at_absolute"] = date.clone();
    image["created_at_relative"] = date;
    let date = image["updated_at"].clone();
    image["updated_at_absolute"] = date.clone();
    image["updated_at_relative"] = date;
    image["created_by"] = if let Some(id) = row.created_by {
        req.app.repo.user(id).await?.map_or(
            serde_json::Value::Null,
            |user| json!({"id": id, "name": user.name}),
        )
    } else {
        serde_json::Value::Null
    };
    image["page"] = serde_json::Value::Null;
    match service.owning_page(req.actor()?, &row).await {
        Ok(page) => {
            let id = page.key.id;
            image["page"] =
                json!({"id": id, "type": "page", "name": page.name, "url": format!("/link/{id}")});
            req.ctx.permissions.insert(format!("page-view:page:{id}"), true);
        }
        Err(oxshelf_core::DomainError::NotFound) => {}
        Err(error) => return Err(error.into()),
    }
    let dependant_pages = if usage {
        let pages = service.usage(req.actor()?, &row).await?;
        Some(
            pages
                .into_iter()
                .map(|page| json!({"name": page.name, "url": format!("/link/{}", page.key.id)}))
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    req.render(
        "pages.parts.image-manager-form",
        json!({
            "image": image, "warning": "", "dependant_pages": dependant_pages,
        }),
    )
    .await
}

pub(super) fn take_upload(req: &mut WebRequest<'_>) -> Result<UploadedFile> {
    let index = req
        .files
        .iter()
        .position(|file| file.field_name == "file")
        .ok_or(Failure::Invalid("a file is required"))?;
    Ok(req.files.swap_remove(index))
}

async fn read_image(upload: UploadedFile) -> Result<(String, Vec<u8>)> {
    if upload.len > IMAGE_LIMIT {
        return Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let mut bytes = Vec::new();
    upload
        .file
        .take(upload.len)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Failure::Internal)?;
    if bytes.len() as u64 != upload.len {
        return Err(Failure::Internal);
    }
    Ok((upload.file_name, bytes))
}

pub(super) fn record_id(id: &str) -> Result<u32> {
    id.parse().ok().filter(|&id| id > 0).ok_or_else(missing)
}

pub(super) fn page_id(id: &str) -> Result<u64> {
    id.parse()
        .ok()
        .filter(|&id| id > 0)
        .ok_or(Failure::Invalid("a valid page ID is required"))
}

fn image_kind(kind: &str) -> PageImageKind {
    match kind {
        "drawio" => PageImageKind::Drawio,
        _ => PageImageKind::Gallery,
    }
}

fn unix_timestamp() -> u64 {
    std::time::SystemTime::UNIX_EPOCH
        .elapsed()
        .map_or(0, |time| time.as_secs())
}
