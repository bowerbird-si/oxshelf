use super::{
    ApiError, ApiRequest, ApiResult, Response, comments, domain_field, escape, expand_users,
    input::{Input, image_file},
    no_content, response, timestamp,
};
use axum::{
    Json,
    http::{Method, StatusCode},
    response::IntoResponse,
};
use oxshelf_core::{
    DomainError,
    api_content::{BookNode, CoveredContainer},
    entities::{ContainerPatch, ContentOptions, FieldUpdate},
    media::{ImageService, RASTER_UPLOAD_LIMIT},
    models::{ContainerData, Entity, EntityKey, EntityType, Page},
    permissions::{Permission, PermissionApplicator},
    references::PageIncludeParser,
    revisions::PageInput,
    trash::TrashCan,
};
use serde_json::{Value, json};

const USERS: &[&str] = &["created_by", "updated_by", "owned_by"];

pub(super) async fn route(
    req: &mut ApiRequest<'_>,
    kind: EntityType,
    id: Option<u64>,
) -> ApiResult<Response> {
    let repo = &req.app.repo;
    let key = id.map(|id| EntityKey::new(id, kind));
    if req.method == Method::DELETE {
        let key = key.ok_or(DomainError::NotFound)?;
        visible(req, key).await?;
        let lifetime = repo
            .setting("recycle-bin-lifetime")
            .await?
            .and_then(|setting| setting.value.parse::<i32>().ok())
            .or_else(|| req.app.config.get("RECYCLE_BIN_LIFETIME")?.parse().ok())
            .unwrap_or(30);
        let trash = TrashCan::new(repo);
        trash
            .soft_destroy(&req.actor, key)
            .await
            .map_err(|err| match err {
                DomainError::Invalid(message) => ApiError {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message: (if message == "cannot delete the active custom homepage" {
                        "Cannot delete a page while it is set as a homepage"
                    } else {
                        message
                    })
                    .into(),
                    validation: None,
                },
                _ => err.into(),
            })?;
        trash.auto_clear_old(lifetime).await?;
        return Ok(no_content());
    }
    let display = match (req.method.clone(), kind, key) {
        (Method::GET | Method::HEAD, EntityType::Page, Some(key)) => {
            let page = repo
                .visible_page(&req.actor, key.id)
                .await?
                .ok_or(DomainError::NotFound)?;
            #[derive(serde::Serialize)]
            struct WithComments {
                #[serde(flatten)]
                page: Value,
                comments: Box<serde_json::value::RawValue>,
            }
            return Ok(Json(WithComments {
                page: page_json(req, &page).await?,
                comments: comments::for_page(req, &page).await?,
            })
            .into_response());
        }
        (Method::GET | Method::HEAD, _, Some(key)) => container_json(req, key, true).await?,
        (_, EntityType::Page, _) => {
            let page = save_page(req, id).await?;
            page_json(req, &page).await?
        }
        _ => {
            let key = save_container(req, kind, key).await?;
            container_json(req, key, false).await?
        }
    };
    Ok(response(display))
}

async fn visible(req: &ApiRequest<'_>, key: EntityKey) -> ApiResult<Entity> {
    req.app
        .repo
        .visible_entity(&req.actor, key)
        .await?
        .ok_or_else(|| DomainError::NotFound.into())
}

async fn can_update(req: &ApiRequest<'_>, entity: &Entity) -> ApiResult<()> {
    if !PermissionApplicator::new(&req.app.repo, &req.actor)
        .check_ownable_user_access(entity, Permission::Update)
        .await?
    {
        return Err(DomainError::Forbidden.into());
    }
    Ok(())
}

async fn container(req: &ApiRequest<'_>, key: EntityKey) -> ApiResult<(Entity, ContainerData)> {
    let repo = &req.app.repo;
    let actor = &req.actor;
    let result = match key.kind {
        EntityType::Shelf => repo
            .visible_shelf(actor, key.id)
            .await?
            .map(|row| (row.entity, row.data)),
        EntityType::Book => repo
            .visible_book(actor, key.id)
            .await?
            .map(|row| (row.entity, row.data)),
        EntityType::Chapter => repo
            .visible_chapter(actor, key.id)
            .await?
            .map(|row| (row.entity, row.data)),
        EntityType::Page => None,
    };
    result.ok_or_else(|| DomainError::NotFound.into())
}

async fn save_container(
    req: &mut ApiRequest<'_>,
    kind: EntityType,
    key: Option<EntityKey>,
) -> ApiResult<EntityKey> {
    let repo = &req.app.repo;
    let actor = &req.actor;
    let chapter = kind == EntityType::Chapter;
    if key.is_none() {
        let permission = match kind {
            EntityType::Shelf => Some(Permission::BookshelfCreateAll),
            EntityType::Book => Some(Permission::BookCreateAll),
            _ => None,
        };
        if permission.is_some_and(|permission| !actor.has(permission)) {
            return Err(DomainError::Forbidden.into());
        }
    }
    // Shelf and book controllers check permissions before validating the request.
    if let Some(key) = key.filter(|_| !chapter) {
        can_update(req, &visible(req, key).await?).await?;
    }
    let mut data = Input::new(req);
    if key.is_none() {
        data.required("name");
    }
    let name = data.string("name", 1, 255);
    let plain = data.string("description", 0, 1900);
    let html = data.string("description_html", 0, 2000);
    let tags = data.tags();
    let books = if kind == EntityType::Shelf {
        data.books()
    } else {
        None
    };
    let template = if kind != EntityType::Shelf && data.has("default_template_id") {
        FieldUpdate::Set(data.id("default_template_id", true, false).filter(|id| *id != 0))
    } else {
        FieldUpdate::Keep
    };
    let book = if chapter {
        if key.is_none() {
            data.required("book_id");
        }
        data.id("book_id", false, false)
    } else {
        None
    };
    let priority = if chapter { data.priority() } else { None };
    let cover_change = !chapter && data.has("image");
    if cover_change {
        data.file("image", true);
    }
    data.finish()?;
    if let Some(key) = key.filter(|_| chapter) {
        can_update(req, &visible(req, key).await?).await?;
    }
    let plain = plain.as_deref().filter(|_| html.is_none());
    let description = html.or_else(|| plain.map(paragraph));
    let input = ContainerPatch {
        name: name.as_deref(),
        description: plain,
        description_html: description.as_deref(),
        default_template_id: template,
        tags: tags.as_deref(),
    };
    let name_error = |error| match error {
        DomainError::Invalid(message @ "The selected book was not found") => ApiError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
            validation: None,
        },
        _ => domain_field(error, "name"),
    };
    if chapter {
        if key.is_none()
            && let Some(book) = book
            && repo.visible_book(actor, book).await?.is_none()
        {
            return Err(DomainError::NotFound.into());
        }
        let id = match key {
            Some(key) => {
                repo.api_update_chapter(actor, key.id, &input, book, priority)
                    .await
                    .map_err(name_error)?
                    .key
                    .id
            }
            None => repo
                .api_create_chapter(actor, book.ok_or(DomainError::NotFound)?, &input, priority)
                .await
                .map_err(name_error)?,
        };
        return Ok(EntityKey::new(id, kind));
    }
    let cover = if cover_change {
        let upload = image_file(&mut req.body, RASTER_UPLOAD_LIMIT).await?;
        let images = ImageService::new(repo, &req.app.media_storage);
        FieldUpdate::Set(match upload {
            Some((name, bytes)) => Some(
                images
                    .prepare_cover(&name, bytes)
                    .await
                    .map_err(|error| domain_field(error, "image"))?,
            ),
            None => None,
        })
    } else {
        FieldUpdate::Keep
    };
    let target = match key {
        Some(key) => CoveredContainer::Update(key),
        None if kind == EntityType::Shelf => CoveredContainer::CreateShelf,
        None => CoveredContainer::CreateBook,
    };
    repo.api_save_covered_container(
        actor,
        &req.app.media_storage,
        target,
        &input,
        books.as_deref(),
        cover,
    )
    .await
    .map_err(name_error)
}

fn paragraph(text: &str) -> String {
    format!("<p>{}</p>", escape(text).replace('\n', "<br>\n"))
}

async fn save_page(req: &ApiRequest<'_>, id: Option<u64>) -> ApiResult<Page> {
    let mut data = Input::new(req);
    if id.is_none() {
        data.required("name");
        data.either("book_id", "chapter_id");
        data.either("html", "markdown");
    }
    let name = data.string("name", 1, 255);
    let html = data.string("html", 0, usize::MAX);
    let markdown = data.string("markdown", 0, usize::MAX);
    let summary = data.string("changelog", 1, 180);
    let priority = data.priority();
    let tags = data.tags();
    let book = data.id("book_id", false, false);
    let chapter = data.id("chapter_id", false, false);
    data.finish()?;
    if let Some(id) = id {
        can_update(req, &visible(req, EntityKey::new(id, EntityType::Page)).await?).await?;
    }
    let parent = chapter
        .map(|id| EntityKey::new(id, EntityType::Chapter))
        .or_else(|| book.map(|id| EntityKey::new(id, EntityType::Book)));
    let editor = oxshelf_core::revisions::content_editor(markdown.as_deref(), html.as_deref());
    let input = PageInput {
        name: name.as_deref(),
        html: html
            .as_deref()
            .or_else(|| markdown.as_deref().filter(|value| value.is_empty())),
        markdown: markdown.as_deref(),
        summary: summary.as_deref(),
        editor,
        tags,
        ..Default::default()
    };
    let repo = &req.app.repo;
    let result = match id {
        Some(id) => {
            repo.api_update_page(&req.actor, id, &input, parent, priority)
                .await
        }
        None => {
            let parent = parent.ok_or(DomainError::NotFound)?;
            let target = visible(req, parent).await?;
            let location = if parent.kind == EntityType::Chapter {
                (target.book_id.ok_or(DomainError::NotFound)?, Some(parent.id))
            } else {
                (parent.id, None)
            };
            repo.api_create_page(&req.actor, location, &input, priority).await
        }
    };
    Ok(result?)
}

fn common(entity: &Entity) -> Value {
    json!({
        "id":entity.key.id,"name":entity.name,"slug":entity.slug,"type":entity.key.kind.as_str(),
        "created_at":timestamp(entity.created_at),"updated_at":timestamp(entity.updated_at),
        "created_by":entity.created_by,"updated_by":entity.updated_by,"owned_by":entity.owned_by,
    })
}

fn compact(entity: &Entity) -> Value {
    json!({"id":entity.key.id,"name":entity.name,"slug":entity.slug})
}

async fn visible_default(
    repo: &oxshelf_core::repository::Repository,
    actor: &oxshelf_core::auth::UserContext,
    id: Option<u64>,
) -> oxshelf_core::DomainResult<Option<u64>> {
    let ids = repo.project_template_ids(actor, id.as_slice()).await?;
    Ok(id.filter(|id| ids.contains(id)))
}

async fn container_json(req: &ApiRequest<'_>, key: EntityKey, read: bool) -> ApiResult<Value> {
    let (entity, data) = container(req, key).await?;
    let repo = &req.app.repo;
    let actor = &req.actor;
    let mut output = common(&entity);
    output["description"] = json!(data.description);
    let description = if data.description_html.is_empty() {
        paragraph(&data.description)
    } else {
        data.description_html
    };
    output["description_html"] = json!(ContentOptions::default().prepare(&description)?.1);
    output["tags"] = json!(repo.api_entity_tags(actor, key).await?);
    if key.kind != EntityType::Shelf {
        output["default_template_id"] = json!(visible_default(repo, actor, data.default_template_id).await?);
    }
    if key.kind == EntityType::Chapter {
        output["priority"] = json!(entity.priority);
        output["book_id"] = json!(entity.book_id);
        output["book_slug"] = json!(repo.api_parent_book_slug(entity.key).await?);
    } else {
        let images = ImageService::new(repo, &req.app.media_storage);
        output["cover"] = if let Some(id) = data.image_id {
            let mut cover = json!(images.api_cover(key, id).await?);
            if cover.is_object() {
                super::normalize_media_dates(&mut cover);
                if let Some(object) = cover.as_object_mut() {
                    object.remove("thumbs");
                }
            }
            cover
        } else {
            Value::Null
        };
        if key.kind == EntityType::Book {
            output["image_id"] = json!(data.image_id);
            output["sort_rule_id"] = json!(data.sort_rule_id);
        }
    }
    if read {
        expand_users(req, &mut output, USERS).await?;
        match key.kind {
            EntityType::Shelf => {
                let books = repo.shelf_books(actor, key.id).await?;
                let ids = books
                    .iter()
                    .filter_map(|row| row.data.default_template_id)
                    .collect::<Vec<_>>();
                let visible = repo.project_template_ids(actor, &ids).await?;
                output["books"] = json!(
                    books
                        .iter()
                        .map(|row| {
                            let mut summary = common(&row.entity);
                            summary["description"] = json!(row.data.description);
                            summary["image_id"] = json!(row.data.image_id);
                            summary["default_template_id"] =
                                json!(row.data.default_template_id.filter(|id| visible.contains(id)));
                            summary["sort_rule_id"] = json!(row.data.sort_rule_id);
                            summary
                        })
                        .collect::<Vec<_>>()
                );
            }
            EntityType::Book => {
                output["shelves"] = json!(
                    repo.api_book_shelves(actor, key.id)
                        .await?
                        .iter()
                        .map(compact)
                        .collect::<Vec<_>>()
                );
                output["contents"] = json!(contents(req, &entity).await?);
            }
            EntityType::Chapter => output["pages"] = json!(repo.api_chapter_pages(actor, key.id).await?),
            EntityType::Page => {}
        }
    }
    Ok(output)
}

fn contents_entity(req: &ApiRequest<'_>, node: &BookNode, slug: &str, root: bool) -> ApiResult<Value> {
    let entity = &node.entity;
    let kind = entity.key.kind.as_str();
    let url = if node.draft == Some(true) {
        req.app
            .config
            .url(&["books", slug, "draft", &entity.key.id.to_string()])
    } else {
        req.app.config.url(&["books", slug, kind, &entity.slug])
    }
    .map_err(|_| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR))?;
    let mut data = compact(entity);
    data["url"] = json!(url.as_str());
    for (name, value) in [
        ("book_id", json!(entity.book_id)),
        ("chapter_id", json!(entity.chapter_id.filter(|id| *id != 0))),
        ("priority", json!(entity.priority)),
        ("created_at", json!(timestamp(entity.created_at))),
        ("updated_at", json!(timestamp(entity.updated_at))),
        ("draft", json!(node.draft)),
        ("template", json!(node.template)),
    ] {
        if !value.is_null() {
            data[name] = value;
        }
    }
    if entity.key.kind == EntityType::Page && data.get("chapter_id").is_none() {
        data["chapter_id"] = Value::Null;
    }
    if root {
        data["type"] = json!(kind);
    }
    Ok(data)
}

async fn contents(req: &ApiRequest<'_>, book: &Entity) -> ApiResult<Vec<Value>> {
    use std::collections::{HashMap, HashSet};
    let nodes = req.app.repo.api_book_tree(&req.actor, book.key.id).await?;
    let chapters: HashSet<_> = nodes
        .iter()
        .filter(|node| node.entity.key.kind == EntityType::Chapter)
        .map(|node| node.entity.key.id)
        .collect();
    let mut roots = Vec::new();
    let mut children = HashMap::<u64, Vec<BookNode>>::new();
    for node in nodes {
        match node.entity.chapter_id.filter(|id| chapters.contains(id)) {
            Some(chapter) if node.entity.key.kind == EntityType::Page => {
                children.entry(chapter).or_default().push(node)
            }
            _ => roots.push(node),
        }
    }
    let mut items = Vec::new();
    for node in roots {
        let mut item = contents_entity(req, &node, &book.slug, true)?;
        if node.entity.key.kind == EntityType::Chapter {
            let mut rows = children.remove(&node.entity.key.id).unwrap_or_default();
            rows.sort_by_key(|row| row.draft != Some(true));
            item["pages"] = json!(
                rows.iter()
                    .map(|row| contents_entity(req, row, &book.slug, false))
                    .collect::<ApiResult<Vec<_>>>()?
            );
        }
        items.push(item);
    }
    Ok(items)
}

async fn page_json(req: &ApiRequest<'_>, page: &Page) -> ApiResult<Value> {
    let repo = &req.app.repo;
    let mut data = common(&page.entity);
    data["book_id"] = json!(page.entity.book_id);
    data["chapter_id"] = json!(page.entity.chapter_id.filter(|id| *id != 0));
    data["book_slug"] = json!(repo.api_parent_book_slug(page.entity.key).await?);
    data["priority"] = json!(page.entity.priority);
    data["draft"] = json!(page.draft);
    data["template"] = json!(page.template);
    data["editor"] = json!(page.editor);
    data["revision_count"] = json!(page.revision_count);
    data["raw_html"] = json!(page.html);
    data["html"] = json!(PageIncludeParser::new(repo, &req.actor).render_api(page).await?);
    data["markdown"] = json!(page.markdown);
    data["tags"] = json!(repo.api_entity_tags(&req.actor, page.entity.key).await?);
    expand_users(req, &mut data, USERS).await?;
    Ok(data)
}
