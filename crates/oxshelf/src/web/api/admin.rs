//! Instance, admin, search and related REST routes.

use super::{ApiError, ApiRequest, ApiResult, Response};
use axum::{
    Json,
    http::{HeaderValue, Method, StatusCode, header},
    response::IntoResponse,
};
use oxshelf_core::settings::SettingsRepo;
use serde_json::json;
use url::Url;

mod accounts;
mod input;

use self::input::Validation;
use oxshelf_core::{
    DomainError,
    api_admin::{AdminListing, ContentPermissionsPatch},
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    search::{SearchOptions, SearchRunner, SearchScope},
    trash::TrashCan,
};
use serde_json::Value;

const READ: &str = "GET, HEAD";
const COLLECTION: &str = "GET, HEAD, POST";
const RESOURCE: &str = "GET, HEAD, PUT, DELETE";
const UPDATE: &str = "GET, HEAD, PUT";
const DELETE_OR_RESTORE: &str = "PUT, DELETE";

pub(super) async fn dispatch(request: &mut ApiRequest<'_>) -> ApiResult<Option<Response>> {
    let path: Vec<_> = request.path.trim_matches('/').split('/').collect();
    let allowed = match path.as_slice() {
        [
            "api",
            "system" | "search" | "docs.json" | "openapi.json" | "audit-log" | "recycle-bin",
        ]
        | ["api", "search", "book" | "chapter", _]
        | ["api", "tags", "names" | "values-for-name"] => READ,
        ["api", "roles" | "users"] => COLLECTION,
        ["api", "roles" | "users", _] => RESOURCE,
        ["api", "content-permissions", _, _] => UPDATE,
        ["api", "recycle-bin", _] => DELETE_OR_RESTORE,
        _ => return Ok(None),
    };
    if !allowed
        .split(", ")
        .any(|method| method == request.method.as_str())
    {
        let mut response = ApiError::status(StatusCode::METHOD_NOT_ALLOWED).into_response();
        if let Ok(allowed) = HeaderValue::from_str(allowed) {
            response.headers_mut().insert(header::ALLOW, allowed);
        }
        return Ok(Some(response));
    }
    let repo = &request.app.repo;
    let actor = &request.actor;
    let read = matches!(request.method, Method::GET | Method::HEAD);
    let response = match path.as_slice() {
        ["api", "system"] => system(request).await?,
        ["api", "docs.json"] => Json(crate::web::api_docs::docs(&request.app.config)).into_response(),
        ["api", "openapi.json"] => {
            let app_name = SettingsRepo::new(repo)
                .get("app-name")
                .await?
                .as_str()
                .unwrap_or("OxShelf")
                .to_owned();
            Json(crate::web::openapi::spec(&request.app.config, &app_name)).into_response()
        }
        ["api", "search"] => search(request, None).await?,
        ["api", "search", kind, value] => {
            let kind = if *kind == "book" {
                EntityType::Book
            } else {
                EntityType::Chapter
            };
            search(request, Some(EntityKey::new(id(value)?, kind))).await?
        }
        ["api", "tags", "names"] => listing(request, AdminListing::TagNames).await?,
        ["api", "tags", "values-for-name"] => {
            let query = input::query_value(request, "name");
            let mut validation = Validation::default();
            let name = validation.string(query.as_ref(), "name", true, 0, usize::MAX);
            validation.finish()?;
            listing(request, AdminListing::TagValues(name.unwrap_or_default())).await?
        }
        ["api", "audit-log"] => {
            require(request, Permission::SettingsManage)?;
            require(request, Permission::UsersManage)?;
            listing(request, AdminListing::Audit).await?
        }
        ["api", "recycle-bin", rest @ ..] => {
            require(request, Permission::SettingsManage)?;
            require(request, Permission::RestrictionsManageAll)?;
            if let [value] = rest {
                let trash = TrashCan::new(repo);
                let id = id(value)?;
                if request.method == Method::PUT {
                    Json(json!({"restore_count":trash.restore_api_deletion(actor,id).await.map_err(domain)?}))
                        .into_response()
                } else {
                    Json(json!({"delete_count":trash.destroy_from_deletion(actor,id).await.map_err(domain)?}))
                        .into_response()
                }
            } else {
                listing(request, AdminListing::Deletions).await?
            }
        }
        ["api", "content-permissions", kind, value] => {
            let kind = EntityType::try_from((*kind).to_owned()).map_err(|_| not_found())?;
            let key = EntityKey::new(id(value)?, kind);
            let updater = PermissionsUpdater::new(repo);
            let current = updater
                .read_entity_permissions(actor, key)
                .await
                .map_err(domain)?;
            if read {
                Json(current).into_response()
            } else {
                update_permissions(request, key, &updater).await?
            }
        }
        ["api", "roles", rest @ ..] => accounts::roles(request, rest.first().copied(), read).await?,
        ["api", "users", rest @ ..] => accounts::users(request, rest.first().copied(), read).await?,
        _ => return Ok(None),
    };
    Ok(Some(response))
}

fn id<T: std::str::FromStr>(value: &str) -> ApiResult<T> {
    value.parse().map_err(|_| not_found())
}

fn not_found() -> ApiError {
    DomainError::NotFound.into()
}

fn denied() -> ApiError {
    ApiError {
        message: "You do not have permission to perform the requested action.".into(),
        ..ApiError::status(StatusCode::FORBIDDEN)
    }
}

fn require(request: &ApiRequest<'_>, perm: Permission) -> ApiResult<()> {
    if request.actor.has(perm) {
        Ok(())
    } else {
        Err(denied())
    }
}

fn domain(error: DomainError) -> ApiError {
    match error {
        DomainError::Forbidden => denied(),
        other => other.into(),
    }
}

async fn listing(request: &ApiRequest<'_>, listing: AdminListing<'_>) -> ApiResult<Response> {
    let page = request
        .app
        .repo
        .admin_api_listing(&request.actor, &request.app.config, listing, request.query.iter())
        .await
        .map_err(domain)?;
    Ok(Json(page).into_response())
}

fn date(timestamp: Option<time::OffsetDateTime>) -> Option<String> {
    let t = timestamp?.to_offset(time::UtcOffset::UTC);
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.microsecond()
    ))
}

async fn search(request: &ApiRequest<'_>, container: Option<EntityKey>) -> ApiResult<Response> {
    let query = input::query_value(request, "query");
    let page = input::query_value(request, "page");
    let count = input::query_value(request, "count");
    let mut validation = Validation::default();
    let term = validation.string(query.as_ref(), "query", true, 0, usize::MAX);
    let page = validation.integer(page.as_ref(), "page", false, 1, i64::from(u32::MAX));
    let count = validation.integer(count.as_ref(), "count", false, 1, 100);
    validation.finish()?;
    let repo = &request.app.repo;
    let actor = &request.actor;
    let scope = if let Some(key) = container {
        match key.kind {
            EntityType::Book => SearchScope::Book(key.id),
            _ => SearchScope::Chapter(key.id),
        }
    } else {
        SearchScope::All
    };
    let options = SearchOptions::parse(term.unwrap_or_default(), !actor.is_guest());
    let runner = SearchRunner::for_api(repo, actor);
    let page = runner
        .run(
            &options,
            scope,
            page.unwrap_or(1) as u32,
            count.unwrap_or(20) as u32,
        )
        .await?;
    let keys: Vec<_> = page.results.iter().map(|hit| hit.entity.key).collect();
    let mut details = repo.admin_api_search_details(actor, &keys).await?;
    let mut results = Vec::with_capacity(page.results.len());
    for hit in page.results {
        let e = &hit.entity;
        let Some(mut item) = details.remove(&e.key) else {
            continue;
        };
        item["id"] = json!(e.key.id);
        item["type"] = json!(e.key.kind);
        item["name"] = json!(e.name);
        item["slug"] = json!(e.slug);
        item["created_at"] = json!(date(e.created_at));
        item["updated_at"] = json!(date(e.updated_at));
        item["preview_html"] = json!({"name":hit.preview_name,"content":hit.excerpt});
        let url = match e.key.kind {
            EntityType::Book => request.app.config.url(&["books", &e.slug]),
            EntityType::Shelf => request.app.config.url(&["shelves", &e.slug]),
            kind => {
                let book_id = e.book_id.ok_or_else(not_found)?;
                item["book_id"] = json!(book_id);
                item["priority"] = json!(e.priority);
                if let (Some(name), Some(slug)) = (&hit.book_name, &hit.book_slug) {
                    item["book"] = json!({"id":book_id,"name":name,"slug":slug});
                }
                if kind == EntityType::Page
                    && let Some(chapter_id) = e.chapter_id
                {
                    item["chapter_id"] = json!(chapter_id);
                }
                let book_slug = hit.book_slug.as_deref().ok_or_else(not_found)?;
                request
                    .app
                    .config
                    .url(&["books", book_slug, kind.as_str(), &e.slug])
            }
        }
        .map_err(|_| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR))?;
        item["url"] = json!(url.as_str());
        results.push(item);
    }
    Ok(Json(json!({"data":results,"total":page.total})).into_response())
}

async fn update_permissions(
    request: &ApiRequest<'_>,
    key: EntityKey,
    updater: &PermissionsUpdater<'_>,
) -> ApiResult<Response> {
    let data = input::body(request)?;
    let mut v = Validation::default();
    let owner = v
        .integer(data.get("owner_id"), "owner_id", false, i64::MIN, i64::MAX)
        .and_then(|id| u32::try_from(id).ok());
    let roles = v.array(data.get("role_permissions"), "role_permissions");
    let mut rules = Vec::new();
    if let Some(roles) = &roles {
        for (index, row) in roles {
            let path = format!("role_permissions.{index}");
            let field = format!("{path}.role_id");
            let role = v.integer(row.get("role_id"), &field, true, i64::MIN, i64::MAX);
            let mut rule = parse_rule(&mut v, row, &path, true);
            if let Some(role) = role {
                let id = u32::try_from(role).ok();
                if let Some(id) = id
                    && request.app.repo.role(id).await?.is_some()
                {
                    rule.role_id = id;
                    rules.push(rule);
                } else {
                    v.error(
                        &field,
                        format!("The selected {} is invalid.", input::label(&field)),
                    );
                }
            }
        }
    }
    let fallback = data.get("fallback_permissions").map(|value| {
        if value.is_null() || value.as_str().is_some_and(|s| s.trim().is_empty()) {
            return None;
        }
        let inheriting = v.boolean(value.get("inheriting"), "fallback_permissions.inheriting", true);
        let rule = parse_rule(&mut v, value, "fallback_permissions", inheriting == Some(false));
        (inheriting == Some(false)).then_some(rule)
    });
    v.finish()?;
    let patch = ContentPermissionsPatch {
        owner,
        roles: roles.as_ref().map(|_| rules.as_slice()),
        fallback,
    };
    Ok(Json(
        updater
            .patch_entity_permissions(&request.actor, key, patch)
            .await
            .map_err(domain)?,
    )
    .into_response())
}

fn parse_rule(v: &mut Validation, row: &Value, path: &str, required: bool) -> EntityPermissionRule {
    let mut get = |field| {
        v.boolean(row.get(field), &format!("{path}.{field}"), required)
            .unwrap_or_default()
    };
    EntityPermissionRule {
        role_id: 0,
        view: get("view"),
        create: get("create"),
        update: get("update"),
        delete: get("delete"),
    }
}

async fn system(request: &ApiRequest<'_>) -> ApiResult<Response> {
    let app = request.app;
    let settings = SettingsRepo::new(&app.repo);
    let logo = settings.get("app-logo").await?;
    let base = app
        .config
        .url(&[])
        .map_err(|_| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR))?;
    let app_logo = match logo.as_str() {
        Some("none") => None,
        Some(path) if !path.is_empty() => {
            if let Ok(url) = Url::parse(path) {
                Some(url)
            } else {
                let mount = app.config.mount_path();
                let path = if mount.is_empty() {
                    path
                } else {
                    path.strip_prefix(mount)
                        .filter(|suffix| suffix.starts_with('/'))
                        .unwrap_or(path)
                };
                base.join(path.trim_start_matches('/')).ok()
            }
        }
        _ => base.join("logo.png").ok(),
    };
    Ok(Json(json!({
        "version": format!("v{}", crate::version()),
        "instance_id": settings.get("instance-id").await?,
        "app_name": settings.get("app-name").await?,
        "app_logo": app_logo.map(|url| url.to_string()),
        "base_url": base.as_str().trim_end_matches('/'),
    }))
    .into_response())
}
