//! Content, media and collaboration REST routes.

mod comments;
mod entities;
mod input;
mod media;

use super::{ApiError, ApiRequest, ApiResult, Response};
use axum::{
    Json,
    body::Body,
    http::{HeaderValue, Method, StatusCode, header},
    response::IntoResponse,
};
use oxshelf_core::{DomainError, api_content::ContentList, models::EntityType};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Clone, Copy)]
enum Route {
    Collection(ContentList),
    Item(ContentList, u64),
    ImageData(u32),
    ImageUrl,
}

impl Route {
    fn parse(path: &str) -> Option<Self> {
        let path = path.trim_end_matches('/').strip_prefix("/api/")?;
        let mut parts = path.split('/');
        let resource = match parts.next()? {
            "shelves" => ContentList::Entity(EntityType::Shelf),
            "books" => ContentList::Entity(EntityType::Book),
            "chapters" => ContentList::Entity(EntityType::Chapter),
            "pages" => ContentList::Entity(EntityType::Page),
            "attachments" => ContentList::Attachment,
            "image-gallery" => ContentList::Image,
            "comments" => ContentList::Comment,
            _ => return None,
        };
        match (parts.next(), parts.next(), parts.next()) {
            (None, None, None) => Some(Self::Collection(resource)),
            (Some(id), None, None) => Some(Self::Item(resource, id.parse().unwrap_or_default())),
            (Some("url"), Some("data"), None) if matches!(resource, ContentList::Image) => {
                Some(Self::ImageUrl)
            }
            (Some(id), Some("data"), None) if matches!(resource, ContentList::Image) => {
                Some(Self::ImageData(id.parse().unwrap_or_default()))
            }
            _ => None,
        }
    }

    fn allow(self, method: &Method) -> Option<&'static str> {
        match self {
            Self::Collection(_) if !matches!(*method, Method::GET | Method::HEAD | Method::POST) => {
                Some("GET, HEAD, POST")
            }
            Self::Item(..)
                if !matches!(*method, Method::GET | Method::HEAD | Method::PUT | Method::DELETE) =>
            {
                Some("GET, HEAD, PUT, DELETE")
            }
            Self::ImageData(_) | Self::ImageUrl if !matches!(*method, Method::GET | Method::HEAD) => {
                Some("GET, HEAD")
            }
            _ => None,
        }
    }
}

pub(super) async fn dispatch(req: &mut ApiRequest<'_>) -> ApiResult<Option<Response>> {
    let Some(route) = Route::parse(req.path) else {
        return Ok(None);
    };
    if let Some(allow) = route.allow(&req.method) {
        let mut response = ApiError::status(StatusCode::METHOD_NOT_ALLOWED).into_response();
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static(allow));
        return Ok(Some(response));
    }
    let head = req.method == Method::HEAD;
    if head {
        req.method = Method::GET;
    }
    let mut response = execute(req, route).await.map_err(|mut error| {
        if error.status == StatusCode::FORBIDDEN {
            error.message = "You do not have permission to perform the requested action.";
        }
        error
    })?;

    if head {
        *response.body_mut() = Body::empty();
    }
    Ok(Some(response))
}

async fn execute(req: &mut ApiRequest<'_>, route: Route) -> ApiResult<Response> {
    Ok(match route {
        Route::Collection(resource) if req.method == Method::GET => Json(
            req.app
                .repo
                .api_content_list(&req.actor, &req.app.config, resource, req.query.iter())
                .await?,
        )
        .into_response(),
        Route::Collection(resource) => resource_request(req, resource, None).await?,
        Route::Item(resource, id) if id != 0 => resource_request(req, resource, Some(id)).await?,
        Route::Item(..) => return Err(DomainError::NotFound.into()),
        Route::ImageData(id) => media::image_data(req, id).await?,
        Route::ImageUrl => media::image_url(req).await?,
    })
}

async fn resource_request(
    req: &mut ApiRequest<'_>,
    resource: ContentList,
    id: Option<u64>,
) -> ApiResult<Response> {
    match resource {
        ContentList::Entity(kind) => entities::route(req, kind, id).await,
        ContentList::Attachment => media::attachment(req, id.map(narrow_id).transpose()?).await,
        ContentList::Image => media::image(req, id.map(narrow_id).transpose()?).await,
        ContentList::Comment => comments::route(req, id.map(narrow_id).transpose()?).await,
    }
}

fn narrow_id(id: u64) -> ApiResult<u32> {
    u32::try_from(id).map_err(|_| DomainError::NotFound.into())
}

fn timestamp(value: Option<OffsetDateTime>) -> Option<String> {
    value.and_then(|date| date.format(&Rfc3339).ok())
}

fn normalize_media_dates(value: &mut Value) {
    for key in ["created_at", "updated_at"] {
        if let Some(date) = value[key].as_str() {
            value[key] = json!(format!("{}Z", date.replace(' ', "T")));
        }
    }
}

async fn expand_users(req: &ApiRequest<'_>, data: &mut Value, fields: &[&str]) -> ApiResult<()> {
    for &field in fields {
        let user = if let Some(id) = data[field].as_u64().and_then(|id| u32::try_from(id).ok()) {
            req.app.repo.user(id).await?
        } else {
            None
        };
        data[field] = user.map_or(
            Value::Null,
            |user| json!({"id":user.id,"name":user.name,"slug":user.slug}),
        );
    }
    Ok(())
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#039;")
}

fn response(value: Value) -> Response {
    Json(value).into_response()
}

fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

fn invalid(field: &str, message: impl Into<String>) -> ApiError {
    ApiError::validation(json!({field:[message.into()]}))
}

fn domain_field(error: DomainError, field: &str) -> ApiError {
    match error {
        DomainError::Invalid(message) => invalid(field, message),
        _ => error.into(),
    }
}
