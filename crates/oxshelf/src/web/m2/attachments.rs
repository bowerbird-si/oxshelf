use axum::{
    Json,
    body::Body,
    http::{Method, StatusCode, header},
    response::IntoResponse,
};
use oxshelf_core::attachments::{
    Attachment, AttachmentDownload, AttachmentService, AttachmentUpload, ByteRange, SNIFF_BYTES, disposition,
    select_range, sniff_prefix,
};
use serde_json::{Value, json};
use tokio_util::io::ReaderStream;

use super::{
    Response, Result, WebRequest,
    media::{page_id, record_id, take_upload},
};
use crate::web::{Failure, method_not_allowed, missing, redirect};

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    let ["attachments", rest @ ..] = path else {
        return None;
    };
    Some(manage(req, rest).await)
}

async fn manage(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage).with_strict_hierarchy();
    match (path, &req.method) {
        (["upload"], &Method::POST) => {
            let page = page_id(req.form.text("uploaded_to"))?;
            let upload = upload_input(req)?;
            let row = service.upload(req.member()?, page, upload).await?;
            Ok(Json(row).into_response())
        }
        (["upload", id], &Method::POST) => {
            let upload = upload_input(req)?;
            let row = service.replace(req.member()?, record_id(id)?, upload).await?;
            Ok(Json(row).into_response())
        }
        (["link"], &Method::POST) => {
            let page = page_id(field(req, "attachment_link_uploaded_to", "uploaded_to"))?;
            service
                .link(
                    req.member()?,
                    page,
                    field(req, "attachment_link_name", "name"),
                    field(req, "attachment_link_url", "url"),
                )
                .await?;
            req.render("attachments.manager-link-form", json!({"page_id": page}))
                .await
        }
        (["edit", id], &Method::GET) => {
            let row = service.editable(req.member()?, record_id(id)?).await?;
            render_edit(req, row).await
        }
        ([id], &Method::PUT) => {
            let row = service
                .update(
                    req.member()?,
                    record_id(id)?,
                    field(req, "attachment_edit_name", "name"),
                    req.form
                        .get("attachment_edit_url")
                        .or_else(|| req.form.get("url"))
                        .filter(|s| !s.is_empty()),
                )
                .await?;
            render_edit(req, row).await
        }
        (["get", "page", id], &Method::GET) => {
            let rows = service.list(req.actor()?, page_id(id)?).await?;
            let actor = req.actor()?;
            let updates_allowed = service.can_edit_page(actor, page_id(id)?).await?;
            let grants = rows
                .iter()
                .flat_map(|row| {
                    [
                        (
                            format!("attachment-update:attachment:{}", row.id),
                            updates_allowed && service.can_update(actor, row),
                        ),
                        (
                            format!("attachment-delete:attachment:{}", row.id),
                            service.can_delete(actor, row),
                        ),
                    ]
                })
                .collect::<Vec<_>>();
            req.ctx.permissions.extend(grants);
            let attachments: Vec<Value> = rows.iter().map(|row| list_item(req, row)).collect();
            req.render("attachments.manager-list", json!({"attachments": attachments}))
                .await
        }
        (["sort", "page", id], &Method::PUT) => {
            let order = req
                .json_body
                .as_ref()
                .and_then(|body| body.get("order"))
                .and_then(Value::as_array)
                .ok_or(Failure::Invalid("order must be an array"))?;
            let ids = order
                .iter()
                .map(|v| {
                    v.as_u64()
                        .and_then(|id| u32::try_from(id).ok())
                        .or_else(|| v.as_str().and_then(|id| id.parse().ok()))
                        .filter(|&id| id != 0)
                        .ok_or(Failure::Invalid("order must contain attachment IDs"))
                })
                .collect::<Result<Vec<_>>>()?;
            service.sort(req.member()?, page_id(id)?, &ids).await?;
            Ok(Json(json!({"message": "Attachment order updated"})).into_response())
        }
        ([id], &Method::DELETE) => {
            service.delete(req.member()?, record_id(id)?).await?;
            Ok(Json(json!({"message": "Attachment deleted"})).into_response())
        }
        ([id], &Method::GET | &Method::HEAD) => download(req, &service, record_id(id)?).await,
        ([_] | ["edit" | "upload", _] | ["sort" | "get", "page", _], _) => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}

fn upload_input(req: &mut WebRequest<'_>) -> Result<AttachmentUpload> {
    let upload = take_upload(req)?;
    Ok(AttachmentUpload {
        name: upload.file_name,
        file: upload.file,
        len: upload.len,
    })
}

fn field<'a>(req: &'a WebRequest<'_>, bookstack: &str, alias: &str) -> &'a str {
    req.form.get(bookstack).unwrap_or_else(|| req.form.text(alias))
}

async fn render_edit(req: &WebRequest<'_>, row: Attachment) -> Result<Response> {
    let mut data = json!(row);
    data["path"] = json!(row.external_url());
    req.render("attachments.manager-edit-form", json!({"attachment": data}))
        .await
}

fn list_item(req: &WebRequest<'_>, row: &Attachment) -> Value {
    fn escape(value: &str) -> String {
        value
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;")
    }
    let path = format!("/attachments/{}", row.id);
    let url = format!("{}{}", req.ctx.base_url, path);
    let name = row.name.replace(['[', ']', '\\'], "");
    let content = if matches!(
        row.extension.to_ascii_lowercase().as_str(),
        "mp4" | "webm" | "mkv" | "ogg" | "avi"
    ) {
        let video = format!(
            "<video src=\"{}?open=true\" controls width=\"480\" height=\"270\"></video>",
            escape(&url)
        );
        json!({"text/html": video, "text/plain": video})
    } else {
        json!({"text/html": format!("<a target=\"_blank\" href=\"{}\">{}</a>", escape(&url), escape(&row.name)),
               "text/plain": format!("[{name}](<{url}>)")})
    };
    let mut item = json!(row);
    item["editor_content"] = content;
    item["type"] = json!("attachment");
    item["url"] = json!(path);
    item["owned_by"] = json!(row.created_by);
    item
}

async fn download(req: &WebRequest<'_>, service: &AttachmentService<'_>, id: u32) -> Result<Response> {
    let (name, mut object) = match service.download(req.actor()?, id).await? {
        AttachmentDownload::Link(url) => return Ok(redirect(url.as_str())),
        AttachmentDownload::File { name, object } => (name, object),
    };
    let head = req.method == Method::HEAD;
    let meta = object.metadata().clone();
    let now = std::time::SystemTime::now();
    let date = httpdate::fmt_http_date(now);
    let response_date = httpdate::parse_http_date(&date).map_err(|_| Failure::Internal)?;
    let range = if head {
        ByteRange::Full
    } else {
        let mut ranges = req.headers.get_all(header::RANGE).iter();
        let range = ranges.next().and_then(|value| value.to_str().ok());
        let mut validators = req.headers.get_all(header::IF_RANGE).iter();
        let if_range = validators.next().map(|value| value.to_str().unwrap_or(""));
        if ranges.next().is_some() || validators.next().is_some() {
            ByteRange::Full
        } else {
            select_range(&meta, range, if_range, response_date)
        }
    };
    let mut response = Response::builder()
        .header(header::DATE, date)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if let Some(etag) = meta.etag {
        response = response.header(header::ETAG, etag);
    }
    if let Some(modified) = meta.last_modified {
        response = response.header(header::LAST_MODIFIED, modified);
    }
    if range == ByteRange::Unsatisfiable {
        return response
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{}", meta.len))
            .header(header::CONTENT_LENGTH, 0)
            .body(Body::empty())
            .map_err(|_| Failure::Internal);
    }
    let mime = sniff_prefix(&object.prefix(SNIFF_BYTES).await?);
    response = response.header(header::CONTENT_TYPE, mime.mime).header(
        header::CONTENT_DISPOSITION,
        disposition(&name, mime.inline && req.query.get("open") == Some("true")),
    );
    let bytes = if let ByteRange::Partial(start, end) = range {
        response = response
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{}", meta.len))
            .header(header::CONTENT_LENGTH, end - start + 1);
        Some((start, end))
    } else {
        response = response.header(header::CONTENT_LENGTH, meta.len);
        None
    };
    let body = if head {
        Body::empty()
    } else {
        Body::from_stream(ReaderStream::new(object.reader(bytes).await?))
    };
    response.body(body).map_err(|_| Failure::Internal)
}
