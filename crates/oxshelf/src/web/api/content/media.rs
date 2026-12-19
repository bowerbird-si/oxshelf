use super::{
    ApiError, ApiRequest, ApiResult, Response, domain_field, escape, expand_users,
    input::{Input, image_file, take_file},
    invalid, no_content, normalize_media_dates, response,
};
use axum::{
    body::Body,
    http::{HeaderValue, Method, StatusCode, header},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use oxshelf_core::{
    DomainError,
    attachments::{AttachmentService, AttachmentUpload, ByteRange, select_range},
    media::{ImageRecord, ImageService, PageImageKind, RASTER_UPLOAD_LIMIT, ServedImage, StoredObject},
    permissions::Permission,
};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

const USERS: &[&str] = &["created_by", "updated_by"];

pub(super) async fn attachment(req: &mut ApiRequest<'_>, id: Option<u32>) -> ApiResult<Response> {
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage);
    if matches!(req.method, Method::GET | Method::HEAD | Method::DELETE) {
        let id = id.ok_or(DomainError::NotFound)?;
        let item = service.api_visible(&req.actor, id).await?;
        if req.method == Method::DELETE {
            service.api_delete(&req.actor, id).await?;
            return Ok(no_content());
        }
        let url = req
            .app
            .config
            .url(&["attachments", &id.to_string()])
            .map_err(|_| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR))?;
        let mut data = json!(&item);
        normalize_media_dates(&mut data);
        expand_users(req, &mut data, USERS).await?;
        data["links"] = json!({
            "html":format!("<a target=\"_blank\" href=\"{}\">{}</a>",escape(url.as_str()),escape(&item.name)),
            "markdown":format!("[{}]({url})",item.name),
        });
        if item.external {
            data["content"] = json!(item.api_link_content().ok_or(DomainError::NotFound)?);
            return Ok(response(data));
        }
        let object = service.api_object(&item).await?;
        if req.method == Method::HEAD {
            return Ok(([(header::CONTENT_TYPE, "application/json")], Body::empty()).into_response());
        }
        return encoded_json(data, object).await;
    }

    let create = id.is_none();
    if create && !req.actor.has(Permission::AttachmentCreateAll) {
        return Err(DomainError::Forbidden.into());
    }
    let mut input = Input::new(req);
    if create {
        input.required("name");
        input.required("uploaded_to");
        input.either("file", "link");
    }
    let name = input.string("name", 1, 255);
    let link = input.string("link", 1, 2000);
    let page = input.id("uploaded_to", false, true);
    input.file("file", false);
    input.finish()?;
    let upload = take_file(&mut req.body, "file").map(|file| AttachmentUpload {
        name: file.file_name,
        file: file.file,
        len: file.len,
    });
    let result = if let Some(id) = id {
        service
            .api_update(&req.actor, id, page, name.as_deref(), link.as_deref(), upload)
            .await
    } else {
        service
            .api_create(
                &req.actor,
                page.ok_or(DomainError::NotFound)?,
                name.as_deref().unwrap_or_default(),
                link.as_deref(),
                upload,
            )
            .await
    };
    let item = result.map_err(|error| {
        let field = match &error {
            DomainError::Invalid(message) if message.contains("link") => "link",
            DomainError::Invalid(message) if message.contains("filename") => "file",
            _ => "name",
        };
        domain_field(error, field)
    })?;
    let mut data = json!(item);
    normalize_media_dates(&mut data);
    Ok(response(data))
}

pub(super) async fn image(req: &mut ApiRequest<'_>, id: Option<u32>) -> ApiResult<Response> {
    let service = ImageService::new(&req.app.repo, &req.app.media_storage).with_strict_hierarchy();
    if matches!(req.method, Method::GET | Method::HEAD | Method::DELETE) {
        let id = id.ok_or(DomainError::NotFound)?;
        if req.method == Method::DELETE {
            service.delete(&req.actor, id).await?;
            return Ok(no_content());
        }
        let item = service.details(&req.actor, id).await?;
        return Ok(response(image_metadata(req, item).await?));
    }
    let create = id.is_none();
    if create && !req.actor.has(Permission::ImageCreateAll) {
        return Err(DomainError::Forbidden.into());
    }
    let mut input = Input::new(req);
    let mut kind = PageImageKind::Gallery;
    let page = if create {
        for field in ["type", "uploaded_to", "image"] {
            input.required(field);
        }
        match input.string("type", 0, usize::MAX).as_deref() {
            Some("drawio") => kind = PageImageKind::Drawio,
            Some("gallery") | None => {}
            Some(_) => return Err(invalid("type", "The selected type is invalid.")),
        }
        input.id("uploaded_to", false, false)
    } else {
        None
    };
    let name = input.string("name", 0, 180);
    input.file("image", false);
    input.finish()?;
    let is_drawing = if let Some(id) = id {
        let row = service.visible(&req.actor, id).await?;
        if !service.can_update(&req.actor, &row) {
            return Err(DomainError::Forbidden.into());
        }
        row.kind == "drawio"
    } else {
        matches!(kind, PageImageKind::Drawio)
    };
    let limit = if is_drawing {
        req.app.config.file_upload_limit_bytes().min(RASTER_UPLOAD_LIMIT)
    } else {
        RASTER_UPLOAD_LIMIT
    };
    let upload = image_file(&mut req.body, limit).await?;
    let result = if let Some(id) = id {
        let (filename, bytes) = upload.unzip();
        let file = filename.as_deref().zip(bytes);
        service
            .api_update_gallery(&req.actor, id, name.as_deref(), file)
            .await
    } else {
        let (filename, bytes) = upload.ok_or_else(|| invalid("image", "The image field is required."))?;
        service
            .create_named(
                &req.actor,
                kind,
                page.ok_or(DomainError::NotFound)?,
                &filename,
                bytes,
                name.as_deref(),
            )
            .await
    };
    let item = result.map_err(|error| {
        let field = if matches!(error, DomainError::Invalid("invalid image name")) {
            "name"
        } else {
            "image"
        };
        domain_field(error, field)
    })?;
    Ok(response(image_metadata(req, item).await?))
}

async fn image_metadata(req: &ApiRequest<'_>, item: ImageRecord) -> ApiResult<Value> {
    let mut data = json!(&item);
    normalize_media_dates(&mut data);
    expand_users(req, &mut data, USERS).await?;
    let url = escape(&item.url);
    let (html, markdown) = if item.kind == "drawio" {
        let html = format!(r#"<div drawio-diagram="{}"><img src="{url}"></div>"#, item.id);
        (html.clone(), html)
    } else {
        let display = data["thumbs"]["display"].as_str().unwrap_or(&item.url);
        let html = format!(
            r#"<a href="{url}" target="_blank"><img src="{}" alt="{}"></a>"#,
            escape(display),
            escape(&item.name)
        );
        let markdown = format!(
            "![{}]({})",
            item.name.replace(['[', ']'], ""),
            display.replace(['[', ']'], "")
        );
        (html, markdown)
    };
    data["content"] = json!({"html":html,"markdown":markdown});
    Ok(data)
}

fn image_data_error(error: DomainError) -> ApiError {
    match error {
        DomainError::Invalid("not a supported image") => ApiError {
            status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
            message: "Invalid non-image file type when streaming from storage.".into(),
            validation: None,
        },
        _ => error.into(),
    }
}

pub(super) async fn image_data(req: &ApiRequest<'_>, id: u32) -> ApiResult<Response> {
    let service = ImageService::new(&req.app.repo, &req.app.media_storage).with_strict_hierarchy();
    let served = service
        .api_gallery_data(&req.actor, id)
        .await
        .map_err(image_data_error)?;
    stream_image(req, served).await
}

pub(super) async fn image_url(req: &ApiRequest<'_>) -> ApiResult<Response> {
    let url = req.query.text("url");
    if url.is_empty() {
        return Err(invalid("url", "The url field is required."));
    }
    let url = url::Url::parse(url)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
        .ok_or_else(|| invalid("url", "The url format is invalid."))?;
    let service = ImageService::new(&req.app.repo, &req.app.media_storage).with_strict_hierarchy();
    let served = service
        .api_image_for_url(&req.actor, &url)
        .await
        .map_err(image_data_error)?;
    stream_image(req, served).await
}

async fn stream_image(req: &ApiRequest<'_>, served: ServedImage) -> ApiResult<Response> {
    let meta = served.object.metadata();
    let now = std::time::SystemTime::now();
    let date = httpdate::fmt_http_date(now);
    let range = if req.method == Method::GET {
        let mut ranges = req.headers.get_all(header::RANGE).iter();
        let range = ranges.next().and_then(|value| value.to_str().ok());
        let mut validators = req.headers.get_all(header::IF_RANGE).iter();
        let if_range = validators.next().map(|value| value.to_str().unwrap_or(""));
        if ranges.next().is_some() || validators.next().is_some() {
            ByteRange::Full
        } else {
            select_range(meta, range, if_range, now)
        }
    } else {
        ByteRange::Full
    };
    let mut response = Response::builder()
        .header(header::DATE, date)
        .header(header::CONTENT_TYPE, served.mime)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::ACCEPT_RANGES, "bytes");
    if let Some(etag) = &meta.etag {
        response = response.header(header::ETAG, etag);
    }
    if let Some(modified) = &meta.last_modified {
        response = response.header(header::LAST_MODIFIED, modified);
    }
    let bytes = match range {
        ByteRange::Unsatisfiable => {
            return response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{}", meta.len))
                .header(header::CONTENT_LENGTH, 0)
                .body(Body::empty())
                .map_err(|_| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR));
        }
        ByteRange::Partial(start, end) => {
            response = response
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{}", meta.len))
                .header(header::CONTENT_LENGTH, end - start + 1);
            Some((start, end))
        }
        ByteRange::Full => {
            response = response.header(header::CONTENT_LENGTH, meta.len);
            None
        }
    };
    let body = if req.method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(ReaderStream::new(served.object.reader(bytes).await?))
    };
    response
        .body(body)
        .map_err(|_| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR))
}

// Keep memory bounded for migrated files that may exceed the current upload limit.
// Base64 cannot contain JSON delimiters and is written only between the fixed quotes.
async fn encoded_json(metadata: Value, object: StoredObject) -> ApiResult<Response> {
    let mut prefix =
        serde_json::to_string(&metadata).map_err(|_| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR))?;
    prefix.pop();
    if prefix.len() > 1 {
        prefix.push(',');
    }
    prefix.push_str("\"content\":\"");
    let len = object.metadata().len;
    let source = object.reader(None).await?;
    let chunks = futures_util::stream::try_unfold(
        (source, Some(prefix), len, false),
        |(mut source, prefix, remaining, closed)| async move {
            if let Some(prefix) = prefix {
                return Ok::<_, std::io::Error>(Some((prefix, (source, None, remaining, false))));
            }
            if remaining == 0 {
                return Ok((!closed).then_some(("\"}".to_owned(), (source, None, 0, true))));
            }
            // Only the final chunk can need base64 padding. A short read is an
            // HTTP body error, not a successful EOF with a truncated JSON string.
            let count = usize::try_from(remaining.min(12_288)).map_err(std::io::Error::other)?;
            let mut input = [0; 12_288];
            source.read_exact(&mut input[..count]).await?;
            Ok(Some((
                STANDARD.encode(&input[..count]),
                (source, None, remaining - count as u64, false),
            )))
        },
    );
    let mut response = Body::from_stream(chunks).into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(response)
}
