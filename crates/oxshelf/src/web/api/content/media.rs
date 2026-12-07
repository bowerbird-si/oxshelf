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
    attachments::{AttachmentService, AttachmentUpload},
    media::{ImageRecord, ImageService, StoredObject},
    permissions::Permission,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

const USERS: &[&str] = &["created_by", "updated_by"];

pub(super) async fn attachment(req: &mut ApiRequest<'_>, id: Option<u32>) -> ApiResult<Response> {
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage);
    if req.method == Method::GET || req.method == Method::DELETE {
        let id = id.ok_or(DomainError::NotFound)?;
        let item = service.api_visible(&req.actor, id).await?;
        if req.method == Method::DELETE {
            service.delete(&req.actor, id).await?;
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
        return encoded_json(data, service.api_object(&item).await?).await;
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
    let service = ImageService::new(&req.app.repo, &req.app.media_storage);
    if req.method == Method::GET || req.method == Method::DELETE {
        let id = id.ok_or(DomainError::NotFound)?;
        let item = service.details(&req.actor, id).await?;
        if item.kind != "gallery" {
            return Err(DomainError::NotFound.into());
        }
        if req.method == Method::DELETE {
            service.delete(&req.actor, id).await?;
            return Ok(no_content());
        }
        let object = service
            .api_gallery_data(&req.actor, id)
            .await
            .map_err(image_data_error)?
            .object;
        return encoded_json(image_metadata(req, item).await?, object).await;
    }
    let create = id.is_none();
    if create && !req.actor.has(Permission::ImageCreateAll) {
        return Err(DomainError::Forbidden.into());
    }
    let mut input = Input::new(req);
    let page = if create {
        for field in ["type", "uploaded_to", "image"] {
            input.required(field);
        }
        if let Some(kind) = input.string("type", 0, usize::MAX)
            && kind != "gallery"
        {
            return Err(invalid("type", "The selected type is invalid."));
        }
        input.id("uploaded_to", false, false)
    } else {
        None
    };
    let name = input.string("name", 0, 180);
    input.file("image", false);
    input.finish()?;
    let upload = image_file(&mut req.body).await?;
    let result = if let Some(id) = id {
        let (filename, bytes) = upload.unzip();
        let file = filename.as_deref().zip(bytes);
        service
            .api_update_gallery(&req.actor, id, name.as_deref(), file)
            .await
    } else {
        let (filename, bytes) = upload.ok_or_else(|| invalid("image", "The image field is required."))?;
        service
            .create_gallery(
                &req.actor,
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
    let mut data = json!(item);
    normalize_media_dates(&mut data);
    expand_users(req, &mut data, USERS).await?;
    Ok(data)
}

fn image_data_error(error: DomainError) -> ApiError {
    match error {
        DomainError::Invalid("not a supported image") => ApiError::status(StatusCode::UNSUPPORTED_MEDIA_TYPE),
        _ => error.into(),
    }
}

pub(super) async fn image_data(req: &ApiRequest<'_>, id: u32) -> ApiResult<Response> {
    let service = ImageService::new(&req.app.repo, &req.app.media_storage);
    let served = service
        .api_gallery_data(&req.actor, id)
        .await
        .map_err(image_data_error)?;
    let len = served.object.metadata().len;
    let mut response = if req.method == Method::HEAD {
        Body::empty().into_response()
    } else {
        Body::from_stream(ReaderStream::new(served.object.reader(None).await?)).into_response()
    };
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(served.mime));
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    Ok(response)
}

pub(super) async fn image_url(req: &ApiRequest<'_>) -> ApiResult<Response> {
    let url = req.query.text("url");
    if url.is_empty() {
        return Err(invalid("url", "The url field is required."));
    }
    if !url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
    {
        return Err(invalid("url", "The url format is invalid."));
    }
    let service = ImageService::new(&req.app.repo, &req.app.media_storage);
    let image = service.api_gallery_by_url(&req.actor, url).await?;
    let served = service
        .api_gallery_data(&req.actor, image.id)
        .await
        .map_err(image_data_error)?;
    encoded_json(json!({}), served.object).await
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
    let mut source = object.reader(None).await?;
    let (writer, reader) = tokio::io::duplex(16 * 1024);
    tokio::spawn(async move {
        let mut writer = writer;
        let result: std::io::Result<()> = async {
            writer.write_all(prefix.as_bytes()).await?;
            let mut input = [0; 12_288];
            let mut output = [0; 16_384];
            let mut left = 0;
            loop {
                let read = source.read(&mut input[left..]).await?;
                let eof = read == 0;
                let filled = left + read;
                let encode = if eof { filled } else { filled / 3 * 3 };
                let n = STANDARD
                    .encode_slice(&input[..encode], &mut output)
                    .map_err(std::io::Error::other)?;
                writer.write_all(&output[..n]).await?;
                if eof {
                    break;
                }
                input.copy_within(encode..filled, 0);
                left = filled - encode;
            }
            writer.write_all(b"\"}").await
        }
        .await;
        if result.is_ok() {
            let _ = writer.shutdown().await;
        }
    });
    let mut response = Body::from_stream(ReaderStream::new(reader)).into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(response)
}
