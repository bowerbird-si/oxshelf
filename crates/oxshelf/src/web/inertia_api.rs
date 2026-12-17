//! Clean, CSRF-protected JSON endpoints (`/ajax/ui/*`) backing OxShelf's Vue 3 + Reka UI components.

use super::{Failure, Method, Result, StatusCode, WebRequest, forbidden, graph, inertia, missing, wiki};
use axum::{Json, response::IntoResponse};
use oxshelf_core::{
    attachments::{Attachment, AttachmentService, AttachmentUpload},
    auth::UserContext,
    collaboration::{
        Comment, CommentChange, CommentRepo, Favourites, Preference, TagRepo, WatchLevel, Watches,
        save_preference,
    },
    entities::{EntityMeta, ListingSort},
    media::{GalleryFilter, ImageRecord, ImageService, PageImageKind},
    models::{EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    search::{SearchOptions, SearchRunner, SearchScope},
    trash::TrashCan,
    webhooks::WebhookRepo,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use tokio::io::AsyncReadExt;

/// Returns the HTTP `Allow` header value when `segments` matches `/ajax/ui/*` with an invalid method.
pub(super) fn disallowed_method(segments: &[&str], method: &Method) -> Option<&'static str> {
    let ["ajax", "ui", rest @ ..] = segments else {
        return None;
    };
    let allowed = match rest {
        ["nav", "book", _] | ["search"] | ["pages", _, "attachments"] => "GET, HEAD",
        ["pages", _, "comments"] | ["pages", _, "media"] => "GET, HEAD, POST",
        ["pages", _, "comments", _, "archive"]
        | ["pages", _, "status"]
        | ["pages", _, "attachments", "upload" | "link"]
        | ["preferences", "theme"]
        | ["favourites", "toggle"]
        | ["watches", "update"]
        | ["library", "bulk-move" | "bulk-delete"] => "POST",
        ["pages", _, "attachments", "sort"] => "PUT",
        ["pages", _, "comments", _] | ["pages", _, "media", _] | ["pages", _, "attachments", _] => {
            "PUT, DELETE"
        }
        ["webhooks", _, "deliveries"] => "GET, HEAD, DELETE",
        _ => return None,
    };
    (!allowed.split(", ").any(|m| m == method.as_str())).then_some(allowed)
}

/// Dispatches `/ajax/ui/*` requests. Returns `None` if `segments` is not under `/ajax/ui/`.
pub(super) async fn dispatch(
    req: &mut WebRequest<'_>,
    segments: &[&str],
) -> Option<Result<axum::response::Response>> {
    let ["ajax", "ui", rest @ ..] = segments else {
        return None;
    };
    Some(route(req, rest).await)
}

async fn route(req: &mut WebRequest<'_>, rest: &[&str]) -> Result<axum::response::Response> {
    let get = matches!(req.method, Method::GET | Method::HEAD);
    match rest {
        ["nav", "book", id] if get => nav_book(req, parse_u64(id)?).await,
        ["search"] if get => search_palette(req).await,
        ["pages", page_id, "comments"] if get => list_comments(req, parse_u64(page_id)?).await,
        ["pages", page_id, "comments"] if req.method == Method::POST => {
            create_comment(req, parse_u64(page_id)?).await
        }
        ["pages", page_id, "comments", id] if req.method == Method::PUT => {
            edit_comment(req, parse_u64(page_id)?, parse_u32(id)?).await
        }
        ["pages", page_id, "comments", id] if req.method == Method::DELETE => {
            delete_comment(req, parse_u64(page_id)?, parse_u32(id)?).await
        }
        ["pages", page_id, "comments", id, "archive"] if req.method == Method::POST => {
            archive_comment(req, parse_u64(page_id)?, parse_u32(id)?).await
        }
        ["pages", page_id, "media"] if get => list_media(req, parse_u64(page_id)?).await,
        ["pages", page_id, "media"] if req.method == Method::POST => {
            upload_media(req, parse_u64(page_id)?).await
        }
        ["pages", page_id, "media", id] if req.method == Method::PUT => {
            rename_media(req, parse_u64(page_id)?, parse_u32(id)?).await
        }
        ["pages", page_id, "media", id] if req.method == Method::DELETE => {
            delete_media(req, parse_u64(page_id)?, parse_u32(id)?).await
        }
        ["pages", page_id, "attachments"] if get => list_attachments(req, parse_u64(page_id)?).await,
        ["pages", page_id, "attachments", "upload"] if req.method == Method::POST => {
            upload_attachment(req, parse_u64(page_id)?).await
        }
        ["pages", page_id, "attachments", "link"] if req.method == Method::POST => {
            link_attachment(req, parse_u64(page_id)?).await
        }
        ["pages", page_id, "attachments", "sort"] if req.method == Method::PUT => {
            sort_attachments(req, parse_u64(page_id)?).await
        }
        ["pages", page_id, "attachments", id] if req.method == Method::PUT => {
            update_attachment(req, parse_u64(page_id)?, parse_u32(id)?).await
        }
        ["pages", page_id, "attachments", id] if req.method == Method::DELETE => {
            delete_attachment(req, parse_u64(page_id)?, parse_u32(id)?).await
        }
        ["pages", page_id, "status"] if req.method == Method::POST => {
            set_page_status(req, parse_u64(page_id)?).await
        }
        ["webhooks", id, "deliveries"] if get => list_webhook_deliveries(req, parse_u32(id)?).await,
        ["webhooks", id, "deliveries"] if req.method == Method::DELETE => {
            clear_webhook_deliveries(req, parse_u32(id)?).await
        }
        ["preferences", "theme"] if req.method == Method::POST => toggle_theme(req).await,
        ["favourites", "toggle"] if req.method == Method::POST => toggle_favourite(req).await,
        ["watches", "update"] if req.method == Method::POST => update_watch(req).await,
        ["library", "bulk-move"] if req.method == Method::POST => library_bulk_move(req).await,
        ["library", "bulk-delete"] if req.method == Method::POST => library_bulk_delete(req).await,
        _ => Err(missing()),
    }
}

fn parse_u64(raw: &str) -> Result<u64> {
    raw.parse::<u64>().map_err(|_| missing())
}

fn parse_u32(raw: &str) -> Result<u32> {
    raw.parse::<u32>().map_err(|_| missing())
}

fn field_str<'a>(req: &'a WebRequest<'_>, key: &str) -> Option<&'a str> {
    req.json_body
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .or_else(|| req.form.get(key))
}

fn field_bool(req: &WebRequest<'_>, key: &str) -> Option<bool> {
    req.json_body
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(Value::as_bool)
        .or_else(|| {
            req.form
                .get(key)
                .map(|s| matches!(s, "1" | "true" | "on" | "yes"))
        })
}

fn field_u64(req: &WebRequest<'_>, key: &str) -> Option<u64> {
    req.json_body
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(Value::as_u64)
        .or_else(|| req.form.get(key).and_then(|s| s.parse::<u64>().ok()))
}

fn field_u64_list(req: &WebRequest<'_>, key: &str) -> Vec<u64> {
    req.json_body
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default()
}

async fn nav_book(req: &WebRequest<'_>, book_id: u64) -> Result<axum::response::Response> {
    let actor = req.actor()?;
    let repo = &req.app.repo;
    let book = repo
        .visible_entity(actor, EntityKey::new(book_id, EntityType::Book))
        .await?
        .ok_or_else(missing)?;
    let nodes = repo.visible_book_tree_meta(actor, book_id).await?;
    let page_ids: Vec<_> = nodes
        .iter()
        .filter(|n| n.entity.key.kind == EntityType::Page)
        .map(|n| n.entity.key.id)
        .collect();
    let extensions = repo.page_extensions_batch(&page_ids).await?;
    let visible_chapter_ids: BTreeSet<_> = nodes
        .iter()
        .filter(|n| n.entity.key.kind == EntityType::Chapter)
        .map(|n| n.entity.key.id)
        .collect();

    let mut sub_pages: BTreeMap<u64, Vec<&EntityMeta>> = BTreeMap::new();
    let mut chapter_pages: BTreeMap<u64, Vec<&EntityMeta>> = BTreeMap::new();
    let mut direct_items: Vec<&EntityMeta> = Vec::new();
    for node in &nodes {
        match node.entity.key.kind {
            EntityType::Chapter => direct_items.push(node),
            EntityType::Page => {
                if let Some(parent) = extensions.get(&node.entity.key.id).and_then(|e| e.parent_page_id) {
                    sub_pages.entry(parent).or_default().push(node);
                } else if let Some(cid) = node
                    .entity
                    .chapter_id
                    .filter(|id| visible_chapter_ids.contains(id))
                {
                    chapter_pages.entry(cid).or_default().push(node);
                } else {
                    direct_items.push(node);
                }
            }
            _ => {}
        }
    }

    fn build_page(
        req: &WebRequest<'_>,
        book_slug: &str,
        node: &EntityMeta,
        sub_pages: &BTreeMap<u64, Vec<&EntityMeta>>,
        depth: usize,
    ) -> Value {
        let id = node.entity.key.id;
        let children: Vec<Value> = if depth < usize::from(oxshelf_core::knowledge_graph::MAX_SUBPAGE_DEPTH) {
            sub_pages
                .get(&id)
                .map(|kids| {
                    kids.iter()
                        .map(|kid| build_page(req, book_slug, kid, sub_pages, depth + 1))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let path = wiki::url(&node.entity, book_slug, node.draft);
        json!({
            "id": id,
            "kind": "page",
            "name": node.entity.name,
            "slug": node.entity.slug,
            "url": req.app.location(&path),
            "draft": node.draft,
            "children": children,
        })
    }

    let items: Vec<Value> = direct_items
        .into_iter()
        .map(|node| {
            let id = node.entity.key.id;
            if node.entity.key.kind == EntityType::Chapter {
                let pages: Vec<Value> = chapter_pages
                    .get(&id)
                    .map(|list| {
                        list.iter()
                            .map(|p| build_page(req, &book.slug, p, &sub_pages, 0))
                            .collect()
                    })
                    .unwrap_or_default();
                json!({
                    "id": id,
                    "kind": "chapter",
                    "name": node.entity.name,
                    "slug": node.entity.slug,
                    "url": req.app.location(&format!("/books/{}/chapter/{}", book.slug, node.entity.slug)),
                    "children": pages,
                })
            } else {
                build_page(req, &book.slug, node, &sub_pages, 0)
            }
        })
        .collect();

    Ok(Json(json!({ "book_id": book_id, "items": items })).into_response())
}

async fn search_palette(req: &WebRequest<'_>) -> Result<axum::response::Response> {
    let actor = req.actor()?;
    let repo = &req.app.repo;
    let term: String = req
        .query
        .get("q")
        .unwrap_or_default()
        .trim()
        .chars()
        .take(200)
        .collect();
    let mut results = Vec::new();
    let mut recent = Vec::new();

    if !term.is_empty() {
        let options = SearchOptions::parse(&term, !actor.is_guest());
        let page = SearchRunner::new(repo, actor)
            .with_embeddings(req.app.embedding_provider())
            .run(&options, SearchScope::All, 1, 12)
            .await?;
        for item in page.results {
            let mut url = match item.entity.key.kind {
                EntityType::Shelf => req.app.location(&format!("/shelves/{}", item.entity.slug)),
                EntityType::Book => req.app.location(&format!("/books/{}", item.entity.slug)),
                EntityType::Chapter => {
                    let book_slug = item.book_slug.as_deref().unwrap_or("");
                    req.app
                        .location(&format!("/books/{book_slug}/chapter/{}", item.entity.slug))
                }
                EntityType::Page => {
                    let book_slug = item.book_slug.as_deref().unwrap_or("");
                    req.app
                        .location(&format!("/books/{book_slug}/page/{}", item.entity.slug))
                }
            };
            if item.entity.key.kind == EntityType::Page
                && let Some(ref anchor) = item.matched_anchor
            {
                url.push('#');
                url.push_str(anchor);
            }
            let base_sub = item.book_name.or(item.book_slug).unwrap_or_default();
            let subtitle = match item.matched_heading.as_deref() {
                Some(heading) if !base_sub.is_empty() => format!("{base_sub} · § {heading}"),
                Some(heading) => format!("§ {heading}"),
                None => base_sub,
            };
            results.push(json!({
                "id": item.entity.key.id,
                "kind": item.entity.key.kind.as_str(),
                "name": item.entity.name,
                "url": url,
                "book": subtitle,
                "preview": item.excerpt,
                "match_kind": if item.matched_heading.is_some() { "semantic" } else { "keyword" },
            }));
        }
    } else {
        let recents = repo
            .visible_entities_page(actor, EntityType::Page, (ListingSort::Updated, true), 8, 0)
            .await?;
        for meta in recents {
            if meta.draft {
                continue;
            }
            let book_slug = meta.book_slug.as_deref().unwrap_or_default();
            recent.push(json!({
                "id": meta.entity.key.id,
                "kind": "page",
                "name": meta.entity.name,
                "url": req.app.location(&format!("/books/{book_slug}/page/{}", meta.entity.slug)),
                "book": book_slug,
            }));
        }
    }

    let tag_rows = TagRepo::new(repo)
        .list_navigable_with_counts(actor, &term, "", true, true, 0)
        .await?;
    let tags: Vec<Value> = tag_rows
        .into_iter()
        .take(6)
        .map(|row| {
            let label = match row.value.as_deref().filter(|v| !v.is_empty()) {
                Some(val) => format!("{}: {}", row.name, val),
                None => row.name.clone(),
            };
            let filter = match row.value.as_deref().filter(|v| !v.is_empty()) {
                Some(val) => format!("[{}={}]", row.name, val),
                None => format!("[{}]", row.name),
            };
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("term", &filter)
                .finish();
            json!({
                "name": label,
                "count": row.usages,
                "url": req.app.location(&format!("/search?{query}")),
            })
        })
        .collect();

    Ok(Json(json!({
        "query": term,
        "results": results,
        "recent": recent,
        "tags": tags,
    }))
    .into_response())
}

fn can_edit_comment(actor: &UserContext, row: &Comment) -> bool {
    !actor.is_guest()
        && (actor.has(Permission::CommentUpdateAll)
            || (row.author_id == Some(actor.id()) && actor.has(Permission::CommentUpdateOwn)))
}

fn can_delete_comment(actor: &UserContext, row: &Comment) -> bool {
    !actor.is_guest()
        && (actor.has(Permission::CommentDeleteAll)
            || (row.author_id == Some(actor.id()) && actor.has(Permission::CommentDeleteOwn)))
}

fn format_comment_time(
    ts: Option<time::OffsetDateTime>,
    now: &jiff::ZonedDateTime,
    locale: &str,
) -> (Option<String>, String) {
    let Some(ts) = ts else {
        return (None, String::new());
    };
    let iso = ts.format(&time::format_description::well_known::Rfc3339).ok();
    let rel = wiki::relative_activity_time(ts, now, locale).unwrap_or_default();
    (iso, rel)
}

fn comment_json(
    req: &WebRequest<'_>,
    actor: &UserContext,
    row: &Comment,
    replies: Vec<Value>,
    now: &jiff::ZonedDateTime,
) -> Value {
    let author_name = row.author_name.as_deref().unwrap_or("Deleted user");
    let (created_at, created_relative) = format_comment_time(row.created_at, now, &req.ctx.locale);
    let (updated_at, updated_relative) = format_comment_time(row.updated_at, now, &req.ctx.locale);
    let edited = row.created_at.zip(row.updated_at).is_some_and(|(c, u)| u > c);
    json!({
        "id": row.id,
        "local_id": row.local_id,
        "parent_id": row.parent_id,
        "html": row.safe_html,
        "content_ref": row.content_ref,
        "archived": row.archived,
        "author": {
            "id": row.author_id,
            "name": author_name,
            "slug": row.author_slug,
            "initials": inertia::initials(author_name),
            "hue": inertia::hue_index(u64::from(row.author_id.unwrap_or(row.id))),
            "profile_url": row.author_slug.as_deref().map(|s| req.app.location(&format!("/user/{s}"))),
        },
        "created_at": created_at,
        "created_relative": created_relative,
        "updated_at": updated_at,
        "updated_relative": updated_relative,
        "edited": edited,
        "can_edit": can_edit_comment(actor, row),
        "can_delete": can_delete_comment(actor, row),
        "can_archive": row.parent_id.is_none() && can_edit_comment(actor, row),
        "replies": replies,
    })
}

async fn list_comments(req: &WebRequest<'_>, page_id: u64) -> Result<axum::response::Response> {
    let actor = req.actor()?;
    let rows = CommentRepo::new(&req.app.repo)
        .list(actor, page_id)
        .await?
        .ok_or_else(missing)?;
    let now = jiff::ZonedDateTime::now();

    let mut by_parent: BTreeMap<u32, Vec<&Comment>> = BTreeMap::new();
    let mut roots: Vec<&Comment> = Vec::new();
    for row in &rows {
        if let Some(parent_local) = row.parent_id {
            by_parent.entry(parent_local).or_default().push(row);
        } else {
            roots.push(row);
        }
    }

    fn collect_tree(
        req: &WebRequest<'_>,
        actor: &UserContext,
        row: &Comment,
        by_parent: &BTreeMap<u32, Vec<&Comment>>,
        now: &jiff::ZonedDateTime,
        depth: usize,
    ) -> Value {
        let replies: Vec<Value> = if depth < 8 {
            by_parent
                .get(&row.local_id)
                .map(|kids| {
                    kids.iter()
                        .map(|kid| collect_tree(req, actor, kid, by_parent, now, depth + 1))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        comment_json(req, actor, row, replies, now)
    }

    let mut active = Vec::new();
    let mut archived = Vec::new();
    for root in roots {
        let node = collect_tree(req, actor, root, &by_parent, &now, 0);
        if root.archived {
            archived.push(node);
        } else {
            active.push(node);
        }
    }

    let can_create = !actor.is_guest() && actor.has(Permission::CommentCreateAll);
    Ok(Json(json!({
        "page_id": page_id,
        "can_create": can_create,
        "total": rows.len(),
        "active": active,
        "archived": archived,
    }))
    .into_response())
}

fn render_comment_body(raw: &str, is_html: bool) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Failure::Invalid("Comment cannot be empty."));
    }
    if trimmed.len() > 16_000 {
        return Err(Failure::Invalid("Comment exceeds maximum length."));
    }
    if is_html {
        Ok(trimmed.to_owned())
    } else {
        Ok(oxshelf_core::markdown::markdown_to_html(trimmed)?)
    }
}

async fn create_comment(req: &WebRequest<'_>, page_id: u64) -> Result<axum::response::Response> {
    let actor = req.member()?;
    if !actor.has(Permission::CommentCreateAll) {
        return Err(forbidden());
    }
    let body = field_str(req, "body")
        .or_else(|| field_str(req, "text"))
        .or_else(|| field_str(req, "html"))
        .ok_or(Failure::Invalid("Comment body is required."))?;
    let is_html = field_str(req, "body").is_none()
        && field_str(req, "text").is_none()
        && field_str(req, "html").is_some();
    let html = render_comment_body(body, is_html)?;
    let parent_id = match field_u64(req, "parent_id") {
        Some(id) => Some(i64::from(
            u32::try_from(id).map_err(|_| Failure::Invalid("Invalid parent comment ID."))?,
        )),
        None => None,
    };
    let content_ref = field_str(req, "content_ref").unwrap_or("");
    let created = CommentRepo::new(&req.app.repo)
        .create(actor, page_id, &html, parent_id, content_ref)
        .await?;
    let now = jiff::ZonedDateTime::now();
    Ok((
        StatusCode::CREATED,
        Json(json!({ "comment": comment_json(req, actor, &created, Vec::new(), &now) })),
    )
        .into_response())
}

async fn edit_comment(req: &WebRequest<'_>, page_id: u64, id: u32) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let body = field_str(req, "body")
        .or_else(|| field_str(req, "html"))
        .ok_or(Failure::Invalid("Comment body is required."))?;
    let is_html = field_bool(req, "is_html").unwrap_or(false);
    let html = render_comment_body(body, is_html)?;
    let repo = CommentRepo::new(&req.app.repo);
    let _ = repo.get_for_page(actor, page_id, id).await?;
    repo.change_for_page(actor, page_id, id, CommentChange::Edit(&html))
        .await?;
    let updated = repo.get_for_page(actor, page_id, id).await?;
    let now = jiff::ZonedDateTime::now();
    let comment = comment_json(req, actor, &updated, Vec::new(), &now);
    Ok(Json(json!({ "comment": comment })).into_response())
}

async fn archive_comment(req: &WebRequest<'_>, page_id: u64, id: u32) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let archived = field_bool(req, "archived").unwrap_or(true);
    let repo = CommentRepo::new(&req.app.repo);
    let _ = repo.get_for_page(actor, page_id, id).await?;
    repo.change_for_page(actor, page_id, id, CommentChange::Archive(archived))
        .await?;
    Ok(Json(json!({ "id": id, "archived": archived })).into_response())
}

async fn delete_comment(req: &WebRequest<'_>, page_id: u64, id: u32) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let repo = CommentRepo::new(&req.app.repo);
    let _ = repo.get_for_page(actor, page_id, id).await?;
    repo.change_for_page(actor, page_id, id, CommentChange::Delete)
        .await?;
    Ok(Json(json!({ "deleted": id })).into_response())
}

fn image_json(
    req: &WebRequest<'_>,
    service: &ImageService<'_>,
    actor: &UserContext,
    row: &ImageRecord,
) -> Option<Value> {
    let url = inertia::safe_image_url(req.app, &row.url)?;
    let data = serde_json::to_value(row).ok()?;
    let thumb = data["thumbs"]["gallery"]
        .as_str()
        .or_else(|| data["thumbs"]["display"].as_str())
        .and_then(|raw| inertia::safe_image_url(req.app, raw))
        .unwrap_or_else(|| url.clone());
    Some(json!({
        "id": row.id,
        "name": row.name,
        "url": url,
        "thumb_url": thumb,
        "uploaded_to": row.uploaded_to,
        "can_update": service.can_update(actor, row),
        "can_delete": service.can_delete(actor, row),
    }))
}

async fn list_media(req: &WebRequest<'_>, page_id: u64) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let att_svc = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    if !att_svc.can_edit_page(actor, page_id).await? {
        return Err(forbidden());
    }
    let service = ImageService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    let page = req
        .query
        .get("page")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let search = req.query.get("search").unwrap_or("").trim();
    let search_bounded = search.get(..search.floor_char_boundary(255)).unwrap_or_default();
    let filter_raw = req.query.get("filter").unwrap_or("all");
    let (items, has_more) = service
        .list(
            actor,
            PageImageKind::Gallery,
            GalleryFilter {
                page,
                uploaded_to: Some(page_id),
                filter_type: Some(filter_raw),
                search: Some(search_bounded),
            },
        )
        .await?;
    let images: Vec<Value> = items
        .iter()
        .filter_map(|row| image_json(req, &service, actor, row))
        .collect();
    Ok(Json(json!({
        "images": images,
        "page": page,
        "has_more": has_more,
        "can_create": actor.has(Permission::ImageCreateAll),
    }))
    .into_response())
}

async fn upload_media(req: &mut WebRequest<'_>, page_id: u64) -> Result<axum::response::Response> {
    let actor = req.member()?.clone();
    let att_svc = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    if !att_svc.can_edit_page(&actor, page_id).await? {
        return Err(forbidden());
    }
    if !actor.has(Permission::ImageCreateAll) {
        return Err(forbidden());
    }
    let idx = req
        .files
        .iter()
        .position(|f| f.field_name == "file" || f.field_name == "image")
        .or_else(|| (!req.files.is_empty()).then_some(0))
        .ok_or(Failure::Invalid("An image file is required."))?;
    let upload = req.files.swap_remove(idx);
    let max_bytes = req.app.config.file_upload_limit_bytes();
    if upload.len > max_bytes {
        return Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(upload.len).unwrap_or(0));
    upload
        .file
        .take(upload.len)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Failure::Internal)?;
    let filename = field_str(req, "name")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(upload.file_name.as_str())
        .to_owned();
    let service = ImageService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    let created = service
        .create(&actor, PageImageKind::Gallery, page_id, &filename, bytes)
        .await?;
    let payload = image_json(req, &service, &actor, &created).ok_or(Failure::Internal)?;
    Ok((StatusCode::CREATED, Json(json!({ "image": payload }))).into_response())
}

async fn rename_media(req: &WebRequest<'_>, page_id: u64, id: u32) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let att_svc = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    if !att_svc.can_edit_page(actor, page_id).await? {
        return Err(forbidden());
    }
    let name = field_str(req, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(Failure::Invalid("Image name is required."))?;
    let service = ImageService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    let updated = service.update_for_page(actor, page_id, id, name).await?;
    let payload = image_json(req, &service, actor, &updated).ok_or(Failure::Internal)?;
    Ok(Json(json!({ "image": payload })).into_response())
}

async fn delete_media(req: &WebRequest<'_>, page_id: u64, id: u32) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let att_svc = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    if !att_svc.can_edit_page(actor, page_id).await? {
        return Err(forbidden());
    }
    let service = ImageService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    service.delete_for_page(actor, page_id, id).await?;
    Ok(Json(json!({ "deleted": id })).into_response())
}

fn attachment_json(
    req: &WebRequest<'_>,
    service: &AttachmentService<'_>,
    actor: &UserContext,
    row: &Attachment,
) -> Option<Value> {
    let url = if row.external {
        row.external_url()?
    } else {
        req.app.location(&format!("/attachments/{}", row.id))
    };
    Some(json!({
        "id": row.id,
        "name": row.name,
        "extension": row.extension,
        "external": row.external,
        "order": row.order,
        "url": url,
        "download_url": req.app.location(&format!("/attachments/{}", row.id)),
        "can_update": service.can_update(actor, row),
        "can_delete": service.can_delete(actor, row),
    }))
}

async fn list_attachments(req: &WebRequest<'_>, page_id: u64) -> Result<axum::response::Response> {
    let actor = req.actor()?;
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    let limit = req
        .query
        .get("limit")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(50)
        .clamp(1, 50);
    let offset = req
        .query
        .get("offset")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let (rows, has_more) = service.list_page(actor, page_id, limit, offset).await?;
    let can_edit = !actor.is_guest() && service.can_edit_page(actor, page_id).await.unwrap_or(false);
    let items: Vec<Value> = rows
        .iter()
        .filter_map(|row| attachment_json(req, &service, actor, row))
        .collect();
    Ok(Json(json!({
        "attachments": items,
        "has_more": has_more,
        "can_edit": can_edit,
        "can_create": can_edit && actor.has(Permission::AttachmentCreateAll),
    }))
    .into_response())
}

async fn upload_attachment(req: &mut WebRequest<'_>, page_id: u64) -> Result<axum::response::Response> {
    let actor = req.member()?.clone();
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    if !service.can_edit_page(&actor, page_id).await? {
        return Err(forbidden());
    }
    if !actor.has(Permission::AttachmentCreateAll) {
        return Err(forbidden());
    }
    let idx = req
        .files
        .iter()
        .position(|f| f.field_name == "file")
        .or_else(|| (!req.files.is_empty()).then_some(0))
        .ok_or(Failure::Invalid("A file is required."))?;
    let upload = req.files.swap_remove(idx);
    let name = field_str(req, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(upload.file_name.as_str())
        .to_owned();
    let created = service
        .upload(
            &actor,
            page_id,
            AttachmentUpload {
                name,
                file: upload.file,
                len: upload.len,
            },
        )
        .await?;
    let payload = attachment_json(req, &service, &actor, &created).ok_or(Failure::Internal)?;
    Ok((StatusCode::CREATED, Json(json!({ "attachment": payload }))).into_response())
}

async fn link_attachment(req: &WebRequest<'_>, page_id: u64) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let name = field_str(req, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(Failure::Invalid("Link name is required."))?;
    let link = field_str(req, "link")
        .or_else(|| field_str(req, "url"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(Failure::Invalid("Link URL is required."))?;
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    let created = service.link(actor, page_id, name, link).await?;
    let payload = attachment_json(req, &service, actor, &created).ok_or(Failure::Internal)?;
    Ok((StatusCode::CREATED, Json(json!({ "attachment": payload }))).into_response())
}

async fn update_attachment(req: &WebRequest<'_>, page_id: u64, id: u32) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let name = field_str(req, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(Failure::Invalid("Attachment name is required."))?;
    let link = field_str(req, "link").or_else(|| field_str(req, "url"));
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    let updated = service.update_for_page(actor, page_id, id, name, link).await?;
    let payload = attachment_json(req, &service, actor, &updated).ok_or(Failure::Internal)?;
    Ok(Json(json!({ "attachment": payload })).into_response())
}

async fn delete_attachment(req: &WebRequest<'_>, page_id: u64, id: u32) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    service.delete_for_page(actor, page_id, id).await?;
    Ok(Json(json!({ "deleted": id })).into_response())
}

async fn sort_attachments(req: &WebRequest<'_>, page_id: u64) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let order: Vec<u32> = req
        .json_body
        .as_ref()
        .and_then(|v| v.get("order"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
                .collect()
        })
        .unwrap_or_default();
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    service.sort(actor, page_id, &order).await?;
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn toggle_theme(req: &mut WebRequest<'_>) -> Result<axum::response::Response> {
    let current = req
        .ctx
        .preferences
        .get("dark-mode-enabled")
        .or_else(|| req.ctx.settings.get("app-dark-mode"))
        .or_else(|| req.ctx.settings.get("dark-mode-enabled"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| req.app.config.default_dark_mode());
    let next = field_bool(req, "dark").unwrap_or(!current);
    if let Some(actor) = req.actor.as_ref().filter(|a| !a.is_guest()) {
        if next != current {
            save_preference(&req.app.repo, actor, Preference::ToggleDark).await?;
        }
    } else {
        req.session
            .preferences
            .insert("dark-mode-enabled".into(), json!(next));
    }
    Ok(Json(json!({ "darkMode": next })).into_response())
}

fn parse_entity_kind(raw: &str) -> Option<EntityType> {
    match raw {
        "shelf" | "bookshelf" => Some(EntityType::Shelf),
        "book" => Some(EntityType::Book),
        "chapter" => Some(EntityType::Chapter),
        "page" => Some(EntityType::Page),
        _ => None,
    }
}

async fn toggle_favourite(req: &WebRequest<'_>) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let kind = field_str(req, "type")
        .and_then(parse_entity_kind)
        .ok_or(Failure::Invalid("Invalid entity type."))?;
    let id = field_u64(req, "id").ok_or(Failure::Invalid("Entity ID is required."))?;
    let key = EntityKey::new(id, kind);
    let repo = Favourites::new(&req.app.repo);
    let active = if let Some(explicit) = field_bool(req, "active") {
        explicit
    } else {
        !repo.contains(actor, key).await?
    };
    repo.set(actor, key, active).await?;
    Ok(Json(json!({ "active": active })).into_response())
}

async fn update_watch(req: &WebRequest<'_>) -> Result<axum::response::Response> {
    let actor = req.member()?;
    if !actor.has(Permission::ReceiveNotifications) {
        return Err(forbidden());
    }
    let kind = field_str(req, "type")
        .and_then(parse_entity_kind)
        .ok_or(Failure::Invalid("Invalid entity type."))?;
    let id = field_u64(req, "id").ok_or(Failure::Invalid("Entity ID is required."))?;
    let level_raw = field_str(req, "level").unwrap_or("default");
    let level = match level_raw {
        "ignore" => WatchLevel::Ignore,
        "updates" => WatchLevel::Updates,
        "comments" => WatchLevel::Comments,
        "new" => WatchLevel::New,
        _ => WatchLevel::Default,
    };
    let key = EntityKey::new(id, kind);
    let watches = Watches::new(&req.app.repo);
    let entity = watches.set(actor, key, level).await?;
    let effective = watches.effective_level(actor, &entity).await?;
    Ok(Json(json!({
        "level": level.as_str(),
        "effective": effective.as_str(),
        "is_watching": matches!(effective, WatchLevel::New | WatchLevel::Updates | WatchLevel::Comments),
    }))
    .into_response())
}

async fn set_page_status(req: &WebRequest<'_>, page_id: u64) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let page = req
        .app
        .repo
        .visible_graph_entity(actor, EntityKey::new(page_id, EntityType::Page))
        .await?
        .ok_or_else(missing)?;
    let allowed = PermissionApplicator::new(&req.app.repo, actor)
        .check_ownable_user_access(&page, Permission::PageUpdate)
        .await?;
    if !allowed {
        return Err(forbidden());
    }
    let raw = field_str(req, "status").unwrap_or("").trim();
    let next = graph::status(raw);
    if next.is_none() && !raw.is_empty() {
        return Err(Failure::Invalid("Invalid workflow status."));
    }
    req.app.repo.set_page_status(actor, page_id, next).await?;
    Ok(Json(json!({
        "status": next.map(|s| s.as_str()).unwrap_or_default(),
        "label": next.map(graph::status_label).unwrap_or("No status"),
    }))
    .into_response())
}

async fn list_webhook_deliveries(req: &WebRequest<'_>, id: u32) -> Result<axum::response::Response> {
    let actor = req.member()?;
    if !actor.has(Permission::SettingsManage) {
        return Err(forbidden());
    }
    let filter_raw = req.query.get("status").unwrap_or("").trim();
    let filter = matches!(filter_raw, "succeeded" | "retrying" | "failed").then_some(filter_raw);
    let rows = WebhookRepo::new(&req.app.repo)
        .list_deliveries(actor, id, filter, 50)
        .await?;
    let deliveries: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "delivery_id": row.delivery_id,
                "event": row.event,
                "attempt": row.attempt,
                "status": row.status,
                "http_status": row.http_status,
                "duration_ms": row.duration_ms,
                "error_summary": row.error_summary,
                "next_retry_at": row.next_retry_at.map(|t| t.to_string()),
                "response_excerpt": row.response_excerpt,
            })
        })
        .collect();
    Ok(Json(json!({ "deliveries": deliveries })).into_response())
}

async fn clear_webhook_deliveries(req: &WebRequest<'_>, id: u32) -> Result<axum::response::Response> {
    let actor = req.member()?;
    if !actor.has(Permission::SettingsManage) {
        return Err(forbidden());
    }
    let cleared = WebhookRepo::new(&req.app.repo)
        .clear_deliveries(actor, id)
        .await?;
    Ok(Json(json!({ "cleared": cleared })).into_response())
}

async fn library_bulk_move(req: &WebRequest<'_>) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let shelf_id = field_u64(req, "shelf_id").ok_or(Failure::Invalid("Shelf ID is required."))?;
    let book_ids = field_u64_list(req, "book_ids");
    if book_ids.is_empty() {
        return Err(Failure::Invalid("Select at least one book."));
    }
    let repo = &req.app.repo;
    let shelf = repo
        .visible_entity(actor, EntityKey::new(shelf_id, EntityType::Shelf))
        .await?
        .ok_or_else(missing)?;
    let can_update = PermissionApplicator::new(repo, actor)
        .check_ownable_user_access(&shelf, Permission::BookshelfUpdate)
        .await?;
    if !can_update {
        return Err(forbidden());
    }
    let mut moved = 0usize;
    let mut skipped = 0usize;
    for book_id in book_ids.into_iter().take(200) {
        match repo.attach_shelf_book(actor, shelf_id, book_id).await {
            Ok(()) => moved += 1,
            Err(_) => skipped += 1,
        }
    }
    Ok(Json(json!({
        "moved": moved,
        "skipped": skipped,
        "shelf_name": shelf.name,
    }))
    .into_response())
}

async fn library_bulk_delete(req: &WebRequest<'_>) -> Result<axum::response::Response> {
    let actor = req.member()?;
    let book_ids = field_u64_list(req, "book_ids");
    if book_ids.is_empty() {
        return Err(Failure::Invalid("Select at least one book."));
    }
    let trash = TrashCan::new(&req.app.repo);
    let mut deleted = 0usize;
    let mut skipped = 0usize;
    for book_id in book_ids.into_iter().take(200) {
        match trash.soft_destroy_book(actor, book_id).await {
            Ok(_) => deleted += 1,
            Err(_) => skipped += 1,
        }
    }
    Ok(Json(json!({ "deleted": deleted, "skipped": skipped })).into_response())
}
