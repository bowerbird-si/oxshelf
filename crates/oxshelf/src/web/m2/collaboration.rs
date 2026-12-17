use super::super::{
    Failure, Response, Result, WebRequest, intended, method_not_allowed, missing, redirect,
    wiki::{
        canonical, meta_view_with_time, number, part, preferred_list_options, preferred_sort,
        relative_activity_time,
    },
};
use axum::{
    Json,
    http::{Method, StatusCode},
    response::IntoResponse,
};
use oxshelf_core::{
    DomainError,
    collaboration::{
        Comment, CommentBranch, CommentChange, CommentRepo, CommentTree, Favourites, Preference, TagRepo,
        Watches, save_preference,
    },
    models::{EntityKey, EntityType},
    permissions::Permission,
    repository::UserProfileInfo,
    settings::coerce,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    Some(match path {
        ["tags"] => get(req, async { tags(req).await }).await,
        ["ajax", "tags", "suggest", kind @ ("names" | "values")] => {
            get(req, async {
                let suggestions = TagRepo::new(&req.app.repo)
                    .suggest(
                        req.actor()?,
                        *kind == "values",
                        req.query.text("search"),
                        req.query.text("name"),
                    )
                    .await?;
                Ok(Json(suggestions).into_response())
            })
            .await
        }
        ["templates"] => get(req, async { templates(req).await }).await,
        ["templates", id] => {
            get(req, async {
                let page = req
                    .app
                    .repo
                    .visible_template(req.actor()?, number(id)?)
                    .await?
                    .ok_or_else(missing)?;
                Ok(Json(json!({"html":page.html,"markdown":page.markdown})).into_response())
            })
            .await
        }
        ["comment", id, tail @ ..] => comment(req, id, tail).await,
        ["search", "users", kind @ ("mention" | "select")] => {
            get(req, async { users(req, kind).await }).await
        }
        ["favourites"] => get(req, async { favourites(req).await }).await,
        ["favourites", action @ ("add" | "remove")] => personal_entity(req, action).await,
        ["watching", "update"] => personal_entity(req, "watch").await,
        ["preferences", tail @ ..] => preference(req, tail).await,
        _ => return None,
    })
}

async fn get(req: &WebRequest<'_>, run: impl Future<Output = Result<Response>>) -> Result<Response> {
    if matches!(req.method, Method::GET | Method::HEAD) {
        run.await
    } else {
        Err(method_not_allowed())
    }
}

fn page_number(req: &WebRequest<'_>) -> u64 {
    req.query
        .text("page")
        .parse::<u64>()
        .unwrap_or(1)
        .clamp(1, u64::from(u32::MAX))
}

fn page_link(req: &WebRequest<'_>, path: &str, page: u64, keys: &[&str]) -> String {
    let mut pairs = url::form_urlencoded::Serializer::new(String::new());
    for key in keys {
        if let Some(value) = req.query.get(key) {
            pairs.append_pair(key, value);
        }
    }
    pairs.append_pair("page", &page.to_string());
    format!("{path}?{}", pairs.finish())
}

async fn templates(req: &WebRequest<'_>) -> Result<Response> {
    let page = page_number(req);
    let rows = req
        .app
        .repo
        .visible_templates(req.actor()?, req.query.text("search"), (page - 1) * 10)
        .await?;
    let link = |num| page_link(req, "/templates", num, &["search"]);
    let pagination = if page > 1 || rows.len() > 10 {
        json!({"links":[{"label":page,"active":true}], "previous":(page > 1).then(|| link(page - 1)),
            "next":(rows.len() > 10).then(|| link(page + 1))})
    } else {
        json!({})
    };
    let now = jiff::ZonedDateTime::now();
    let templates: Vec<_> = rows.into_iter().take(10).map(|row| json!({
        "id":row.key.id,"name":row.name,"updated_at_absolute":row.updated_at.map(|time|time.to_string()),
        "updated_at_relative":row.updated_at.and_then(|t| relative_activity_time(t, &now, &req.ctx.locale)).unwrap_or_default()
    })).collect();
    req.render(
        "pages.parts.template-manager-list",
        json!({"templates":templates,"templates_pagination":pagination}),
    )
    .await
}

fn tag_search_url(term: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("term", term)
        .finish()
        .replace('*', "%2A");
    format!("/search?{query}")
}

async fn tags(req: &WebRequest<'_>) -> Result<Response> {
    let page = page_number(req);
    let search = req.query.text("search");
    let name = req.query.text("name");
    let (field, descending) = preferred_sort(req, "tags", "name", false);
    let rows = TagRepo::new(&req.app.repo)
        .list_with_counts(
            req.actor()?,
            search,
            name,
            field == "usages",
            descending,
            (page - 1) * 50,
        )
        .await?;
    let has_more = rows.len() > 50;
    let link = |num| page_link(req, "/tags", num, &["search", "name", "sort", "order"]);
    let pagination = if page > 1 || has_more {
        json!({
            "links": [{"label": page, "active": true}],
            "previous": (page > 1).then(|| link(page - 1)),
            "next": has_more.then(|| link(page + 1)),
        })
    } else {
        json!({})
    };
    let by_value = !name.is_empty() || !search.is_empty();
    let tags: Vec<Value> = rows
        .into_iter()
        .take(50)
        .map(|tag| {
            let val = tag.value.as_deref().unwrap_or_default();
            let name_term = format!("[{}]", tag.name);
            let value_term = format!("[{}={}]", tag.name, val);
            let base_term = if tag.value.is_some() && !val.is_empty() {
                value_term.clone()
            } else {
                name_term.clone()
            };
            let filter_query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("name", &tag.name)
                .finish();
            json!({
                "name": tag.name,
                "value": val,
                "name_url": tag_search_url(&name_term),
                "value_url": tag_search_url(&value_term),
                "search_url": tag_search_url(&base_term),
                "page_url": tag_search_url(&format!("{base_term} {{type:page}}")),
                "chapter_url": tag_search_url(&format!("{base_term} {{type:chapter}}")),
                "book_url": tag_search_url(&format!("{base_term} {{type:book}}")),
                "shelf_url": tag_search_url(&format!("{base_term} {{type:bookshelf}}")),
                "filter_url": format!("/tags?{filter_query}"),
                "values": if by_value { 0 } else { tag.values },
                "usages": tag.usages,
                "page_count": tag.page_count,
                "chapter_count": tag.chapter_count,
                "book_count": tag.book_count,
                "shelf_count": tag.shelf_count,
            })
        })
        .collect();
    let mut list_options = preferred_list_options("tags", field, descending);
    list_options["search"] = json!(search);
    let active_filter_tag = if !name.is_empty() {
        json!({
            "name": name,
            "value": "",
            "name_url": tag_search_url(&format!("[{name}]")),
            "value_url": tag_search_url(&format!("[{name}]")),
        })
    } else {
        Value::Null
    };
    req.render(
        "tags.index",
        json!({
            "tags": tags,
            "tags_pagination": pagination,
            "name_filter": name,
            "active_filter_tag": active_filter_tag,
            "list_options": list_options,
            "page_title": "Tags",
        }),
    )
    .await
}

async fn users(req: &WebRequest<'_>, kind: &str) -> Result<Response> {
    let mentions = kind == "mention";
    let rows = req
        .app
        .repo
        .collaboration_users(req.member()?, mentions, req.query.text("search"))
        .await?;
    let ids: Vec<u32> = rows.iter().map(|(id, _, _)| *id).collect();
    let profiles = req.app.repo.user_profiles_by_ids(&ids).await?;
    let users: Vec<_> = rows
        .into_iter()
        .map(|(id, name, slug)| {
            let avatar = profiles
                .get(&id)
                .and_then(|info| info.avatar_path.as_deref())
                .unwrap_or("/user_avatar.png");
            json!({
                "id": id,
                "name": name,
                "profile_url": format!("/user/{}", part(&slug)),
                "slug": slug,
                "avatar_url": avatar,
            })
        })
        .collect();
    let view = if mentions {
        "form.user-mention-list"
    } else {
        "form.user-select-list"
    };
    req.render(view, json!({"users":users})).await
}

fn text_input<'a>(req: &'a WebRequest<'_>, name: &str) -> Result<Option<&'a str>> {
    match req.json_body.as_ref().and_then(|value| value.get(name)) {
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(Failure::Invalid("expected a string")),
        None => Ok(req.form.get(name)),
    }
}

fn profile_badge(info: &UserProfileInfo) -> Value {
    json!({
        "id": info.id,
        "name": info.name,
        "profile_url": format!("/user/{}", part(&info.slug)),
        "avatar_url": info.avatar_path.as_deref().unwrap_or("/user_avatar.png"),
    })
}

fn comment_view(
    comment: &Comment,
    profiles: &BTreeMap<u32, UserProfileInfo>,
    now: &jiff::ZonedDateTime,
    locale: &str,
) -> Value {
    let author = comment
        .author_id
        .and_then(|id| profiles.get(&id))
        .map(profile_badge)
        .or_else(|| {
            comment
                .author_name
                .as_ref()
                .zip(comment.author_slug.as_ref())
                .map(|(name, slug)| {
                    json!({
                        "id": comment.author_id,
                        "name": name,
                        "profile_url": format!("/user/{}", part(slug)),
                        "avatar_url": "/user_avatar.png",
                    })
                })
        });
    let updater = comment
        .updated_by
        .and_then(|id| profiles.get(&id))
        .map(profile_badge);
    let created_rel = comment
        .created_at
        .and_then(|t| relative_activity_time(t, now, locale))
        .unwrap_or_default();
    let updated_rel = comment
        .updated_at
        .and_then(|t| relative_activity_time(t, now, locale))
        .unwrap_or_default();
    json!({
        "id":comment.id,"local_id":comment.local_id,"parent_id":comment.parent_id,"safe_html":comment.safe_html,
        "type":"comment","archived":comment.archived,"content_ref":comment.content_ref,"owned_by":comment.author_id,
        "created_by":author,"updated_by":updater,
        "created_at_absolute":comment.created_at.map(|t|t.to_string()),"created_at_relative":created_rel,
        "updated_at_absolute":comment.updated_at.map(|t|t.to_string()),"updated_at_relative":updated_rel,
        "is_updated":comment.created_at != comment.updated_at,
    })
}

async fn comment_profiles(req: &WebRequest<'_>, rows: &[Comment]) -> Result<BTreeMap<u32, UserProfileInfo>> {
    let mut ids: Vec<u32> = rows
        .iter()
        .flat_map(|c| [c.author_id, c.updated_by].into_iter().flatten())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(req.app.repo.user_profiles_by_ids(&ids).await?)
}

fn branch_view(
    branch: &CommentBranch<'_>,
    profiles: &BTreeMap<u32, UserProfileInfo>,
    now: &jiff::ZonedDateTime,
    locale: &str,
) -> Value {
    // Emit open/close events for the template. The HTML remains nested without
    // recursive template includes or deeply nested JSON values.
    let mut pending = vec![Some(branch)];
    let mut nodes = Vec::new();
    while let Some(next) = pending.pop() {
        if let Some(node) = next {
            nodes.push(json!({"comment":comment_view(node.comment, profiles, now, locale)}));
            pending.push(None);
            pending.extend(node.children.iter().rev().map(Some));
        } else {
            nodes.push(Value::Null);
        }
    }
    json!(nodes)
}

pub(in crate::web) async fn page_comments(req: &mut WebRequest<'_>, page: u64) -> Result<Value> {
    // The page route already authorized the page. A direct share still
    // need not expose discussions beneath a chapter the reader cannot view.
    let rows = match CommentRepo::new(&req.app.repo).list(req.actor()?, page).await {
        Ok(Some(rows)) => rows,
        Ok(None) | Err(DomainError::NotFound) => return Ok(json!({"enabled":false})),
        Err(error) => return Err(error.into()),
    };
    project_comment_permissions(req, &rows)?;
    let profiles = comment_profiles(req, &rows).await?;
    let now = jiff::ZonedDateTime::now();
    let actor = req.actor()?;
    let can_update = actor.has(Permission::CommentUpdateAll)
        || (actor.has(Permission::CommentUpdateOwn)
            && rows.iter().any(|row| row.author_id == Some(actor.id())));
    let (archived, active): (Vec<_>, Vec<_>) = CommentTree::new(&rows)
        .roots
        .iter()
        .map(|branch| {
            (
                branch.comment.archived,
                branch_view(branch, &profiles, &now, &req.ctx.locale),
            )
        })
        .partition(|(archived, _)| *archived);
    let archived: Vec<_> = archived.into_iter().map(|(_, branch)| branch).collect();
    let active: Vec<_> = active.into_iter().map(|(_, branch)| branch).collect();
    Ok(json!({
        "enabled":true, "active_thread_count":active.len(), "archived":archived, "active":active, "can_update_any":can_update,
    }))
}

fn project_comment_permissions(req: &mut WebRequest<'_>, rows: &[Comment]) -> Result<()> {
    let actor = req.actor()?;
    let id = actor.id();
    let member = !actor.is_guest();
    let grants = [
        (
            "comment-update",
            actor.has(Permission::CommentUpdateAll),
            actor.has(Permission::CommentUpdateOwn),
        ),
        (
            "comment-delete",
            actor.has(Permission::CommentDeleteAll),
            actor.has(Permission::CommentDeleteOwn),
        ),
    ];
    for row in rows {
        for (action, all, own) in grants {
            let allowed = member && (all || (own && row.author_id == Some(id)));
            req.ctx
                .permissions
                .insert(format!("{action}:comment:{}", row.id), allowed);
        }
    }
    Ok(())
}

async fn comment(req: &mut WebRequest<'_>, id: &str, path: &[&str]) -> Result<Response> {
    let comments = CommentRepo::new(&req.app.repo);
    let actor = req.member()?;
    let body = || text_input(req, "html")?.ok_or(Failure::Invalid("Comment HTML is required"));
    match (&req.method, path) {
        (&Method::POST, []) => {
            let parent = match req.json_body.as_ref().and_then(|value| value.get("parent_id")) {
                Some(Value::Null) => None,
                Some(Value::Number(value)) => {
                    Some(value.as_i64().ok_or(Failure::Invalid("invalid parent ID"))?)
                }
                Some(Value::String(value)) => Some(number(value)?),
                Some(_) => return Err(Failure::Invalid("invalid parent ID")),
                None => req
                    .form
                    .get("parent_id")
                    .filter(|value| !value.is_empty())
                    .map(number)
                    .transpose()?,
            };
            let reference = text_input(req, "content_ref")?.unwrap_or_default();
            let comment = comments
                .create(actor, number(id)?, body()?, parent, reference)
                .await?;
            project_comment_permissions(req, std::slice::from_ref(&comment))?;
            let profiles = comment_profiles(req, std::slice::from_ref(&comment)).await?;
            let now = jiff::ZonedDateTime::now();
            req.render(
                "comments.comment-branch",
                json!({"branch":[{"comment":comment_view(&comment, &profiles, &now, &req.ctx.locale)},null],"read_only":false}),
            ).await
        }
        (&Method::PUT, []) => {
            let rows = comments
                .change(actor, number(id)?, CommentChange::Edit(body()?))
                .await?;
            let comment = rows.first().ok_or(Failure::Internal)?;
            project_comment_permissions(req, &rows)?;
            let profiles = comment_profiles(req, &rows).await?;
            let now = jiff::ZonedDateTime::now();
            req.render(
                "comments.comment",
                json!({"comment":comment_view(comment, &profiles, &now, &req.ctx.locale),"read_only":false}),
            )
            .await
        }
        (&Method::PUT, [action @ ("archive" | "unarchive")]) => {
            let id: u32 = number(id)?;
            let rows = comments
                .change(actor, id, CommentChange::Archive(*action == "archive"))
                .await
                .map_err(|error| match error {
                    DomainError::Invalid(_) => Failure::Status(StatusCode::BAD_REQUEST),
                    other => other.into(),
                })?;
            project_comment_permissions(req, &rows)?;
            let profiles = comment_profiles(req, &rows).await?;
            let now = jiff::ZonedDateTime::now();
            let tree = CommentTree::new(&rows);
            let branch = tree
                .roots
                .iter()
                .find(|branch| branch.comment.id == id)
                .ok_or(Failure::Internal)?;
            req.render(
                "comments.comment-branch",
                json!({"branch":branch_view(branch, &profiles, &now, &req.ctx.locale),"read_only":false}),
            )
            .await
        }
        (&Method::DELETE, []) => {
            comments.change(actor, number(id)?, CommentChange::Delete).await?;
            Ok(Json(json!({"message":"Comment deleted"})).into_response())
        }
        (_, [] | ["archive" | "unarchive"]) => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}

async fn favourites(req: &WebRequest<'_>) -> Result<Response> {
    let page = page_number(req);
    let rows = Favourites::new(&req.app.repo)
        .list(req.member()?, (page - 1) * 20)
        .await?;
    let now = jiff::ZonedDateTime::now();
    let shown = &rows[..rows.len().min(20)];
    let keys: Vec<EntityKey> = shown.iter().map(|r| r.entity.key).collect();
    let covers = req.app.repo.entity_cover_paths(&keys).await?;
    let entities: Vec<_> = shown
        .iter()
        .map(|row| {
            let mut v = meta_view_with_time(row, &now, &req.ctx.locale);
            if let Some(cover) = covers.get(&row.entity.key) {
                v["cover_url"] = json!(cover);
            }
            v
        })
        .collect();
    let more = (rows.len() > 20).then(|| page_link(req, "/favourites", page + 1, &[]));
    req.render(
        "common.detailed-listing-with-more",
        json!({"entities":entities,"title":"My Favourites","page_title":"My Favourites","has_more_link":more}),
    ).await
}

async fn personal_entity(req: &WebRequest<'_>, action: &str) -> Result<Response> {
    if req.method
        != if action == "watch" {
            Method::PUT
        } else {
            Method::POST
        }
    {
        return Err(method_not_allowed());
    }
    let actor = req.member()?;
    let kind = EntityType::try_from(req.form.text("type").to_owned())
        .map_err(|_| Failure::Invalid("invalid entity type"))?;
    let key = EntityKey::new(number(req.form.text("id"))?, kind);
    let repo = &req.app.repo;
    let entity = repo.visible_entity(actor, key).await?.ok_or_else(missing)?;
    let target = canonical(req, &entity).await?;
    if action == "watch" {
        Watches::new(repo)
            .set(actor, key, req.form.text("level").parse()?)
            .await?;
    } else {
        Favourites::new(repo).set(actor, key, action == "add").await?;
    }
    Ok(req.redirect(&target))
}

async fn preference(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    if req.method != Method::PATCH {
        return Err(method_not_allowed());
    }
    let actor = req.actor()?;
    let parse_bool = |name| -> Result<bool> {
        match (
            req.json_body.as_ref().and_then(|json| json.get(name)),
            req.form.get(name),
        ) {
            (Some(Value::Bool(v)), _) => Ok(*v),
            (Some(Value::Number(n)), _) if n.as_u64().is_some_and(|x| x <= 1) => Ok(n.as_u64() == Some(1)),
            (Some(Value::String(_)) | None, Some("1")) => Ok(true),
            (Some(Value::String(_)) | None, Some("0")) => Ok(false),
            (Some(Value::String(_)) | None, Some("true")) if name == "expand" => Ok(true),
            (Some(Value::String(_)) | None, Some("false")) | (None, None) if name == "expand" => Ok(false),
            _ => Err(Failure::Invalid("expected a boolean")),
        }
    };
    let change = match path {
        ["change-view", kind] => Preference::View {
            kind,
            value: text_input(req, "view")?.unwrap_or_default(),
        },
        ["change-sort", kind] => Preference::Sort {
            kind,
            sort: text_input(req, "sort")?.unwrap_or_default(),
            order: text_input(req, "order")?.unwrap_or_default(),
        },
        ["change-expansion", kind] => Preference::Expansion {
            kind,
            expanded: parse_bool("expand")?,
        },
        ["toggle-dark-mode"] => Preference::ToggleDark,
        ["update-code-language-favourite"] => Preference::CodeLanguage {
            language: text_input(req, "language")?.unwrap_or_default(),
            active: parse_bool("active")?,
        },
        _ => return Err(missing()),
    };
    let no_content = matches!(
        change,
        Preference::Expansion { .. } | Preference::CodeLanguage { .. }
    );
    let is_toggle_dark = matches!(change, Preference::ToggleDark);
    let wants_json = req
        .headers
        .get(crate::web::header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("application/json"));
    let toggled_dark = if actor.is_guest() {
        // Guests have a session preference store, never the shared public user's settings.
        let mut changes = change.settings()?;
        let mut next_dark = None;
        if is_toggle_dark {
            let current = req
                .ctx
                .preferences
                .get("dark-mode-enabled")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| req.app.config.default_dark_mode());
            let next = !current;
            next_dark = Some(next);
            changes.push(("dark-mode-enabled".into(), next.to_string()));
        }
        if matches!(change, Preference::CodeLanguage { .. }) {
            req.member()?;
        }
        for (key, value) in changes {
            req.session
                .preferences
                .insert(key, coerce(&value, "string", Value::Null));
        }
        next_dark
    } else {
        save_preference(&req.app.repo, actor, change).await?;
        if is_toggle_dark && wants_json {
            let settings = crate::web::SettingsRepo::new(&req.app.repo);
            Some(
                settings
                    .get_user(actor.id(), "dark-mode-enabled")
                    .await?
                    .as_bool()
                    .unwrap_or_else(|| req.app.config.default_dark_mode()),
            )
        } else {
            None
        }
    };
    if no_content {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if wants_json && let Some(dark) = toggled_dark {
        return Ok(Json(json!({ "dark": dark })).into_response());
    }
    Ok(req
        .form
        .get("_return")
        .and_then(|url| intended(req.app.mount(), url))
        .map_or_else(|| req.redirect("/"), |url| redirect(&url)))
}

pub(in crate::web) async fn entity_details(
    req: &WebRequest<'_>,
    row: &oxshelf_core::models::Entity,
    view: &mut Value,
    show_personal: bool,
) -> Result<()> {
    let actor = req.actor()?;
    let repo = &req.app.repo;
    let search_url = |term: &str| {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("term", term)
            .finish()
            .replace('*', "%2A");
        format!("/search?{query}")
    };
    let tags: Vec<_> = TagRepo::new(repo)
        .for_entity(actor, row.key)
        .await?
        .into_iter()
        .map(|tag| {
            json!({
                "name_url": search_url(&format!("[{}]", tag.name)),
                "value_url": search_url(&format!("[{}={}]", tag.name, tag.value)),
                "name": tag.name, "value": tag.value,
            })
        })
        .collect();
    // The entity tag template adds the app mount to these relative URLs.
    view["tags"] = json!(tags);
    let now = jiff::ZonedDateTime::now();
    if let Some(created) = row.created_at {
        view["created_at_relative"] =
            json!(relative_activity_time(created, &now, &req.ctx.locale).unwrap_or_default());
    }
    if let Some(updated) = row.updated_at {
        view["updated_at_relative"] =
            json!(relative_activity_time(updated, &now, &req.ctx.locale).unwrap_or_default());
    }
    let mut user_ids: Vec<u32> = [row.created_by, row.updated_by, row.owned_by]
        .into_iter()
        .flatten()
        .collect();
    user_ids.sort_unstable();
    user_ids.dedup();
    if !user_ids.is_empty() {
        let profiles = repo.user_profiles_by_ids(&user_ids).await?;
        if let Some(id) = row.created_by
            && let Some(info) = profiles.get(&id)
        {
            view["created_by"] = profile_badge(info);
        }
        if let Some(id) = row.updated_by
            && let Some(info) = profiles.get(&id)
        {
            view["updated_by"] = profile_badge(info);
            view["updated_by_loaded"] = json!(true);
        }
        if let Some(id) = row.owned_by
            && let Some(info) = profiles.get(&id)
        {
            view["owned_by"] = profile_badge(info);
        }
    }
    if !show_personal {
        return Ok(());
    }
    view["is_favourite"] = json!(Favourites::new(repo).contains(actor, row.key).await?);
    let can_watch =
        !actor.is_guest() && actor.has(Permission::ReceiveNotifications) && row.key.kind != EntityType::Shelf;
    let mut options = json!({"can_watch":can_watch,"is_watching":false});
    if can_watch {
        use oxshelf_core::collaboration::WatchLevel;
        let watches = Watches::new(repo);
        let level = watches.level(actor, row.key).await?;
        let mut levels = json!({"default":-1,"ignore":0,"updates":2,"comments":3});
        if row.key.kind != EntityType::Page {
            levels["new"] = json!(1);
        }
        view["watch_levels"] = levels;
        options["watch_level"] = json!(level.as_str());
        options["is_watching"] = json!(level != WatchLevel::Default);
        if level == WatchLevel::Default {
            for (id, kind) in [
                (row.chapter_id, EntityType::Chapter),
                (row.book_id, EntityType::Book),
            ] {
                let Some(id) = id.filter(|id| *id != 0) else {
                    continue;
                };
                let parent = watches.level(actor, EntityKey::new(id, kind)).await?;
                if parent != WatchLevel::Default {
                    options["watched_parent"] =
                        json!({"type":kind.as_str(),"ignoring":parent == WatchLevel::Ignore});
                    break;
                }
            }
        }
    }
    view["watch_options"] = options;
    Ok(())
}

pub(in crate::web) fn tags_input(
    req: &WebRequest<'_>,
) -> Result<Option<Vec<oxshelf_core::collaboration::Tag>>> {
    use oxshelf_core::collaboration::Tag;
    if let Some(tags) = req.json_body.as_ref().and_then(|body| body.get("tags")) {
        return serde_json::from_value(tags.clone())
            .map(Some)
            .map_err(|_| Failure::Invalid("invalid tags"));
    }
    let mut rows: Vec<Tag> = Vec::new();
    let mut positions = std::collections::HashMap::new();
    let mut submitted = false;
    for (field, value) in &req.form.0 {
        let Some((id, kind)) = field
            .strip_prefix("tags[")
            .and_then(|field| field.split_once("]["))
        else {
            continue;
        };
        let Some(kind) = kind
            .strip_suffix(']')
            .filter(|kind| matches!(*kind, "name" | "value"))
        else {
            continue;
        };
        submitted = true;
        if id == "randrowid" {
            continue;
        }
        let index = *positions.entry(id).or_insert_with(|| {
            let index = rows.len();
            rows.push(Tag {
                name: String::new(),
                value: String::new(),
            });
            index
        });
        if kind == "name" {
            rows[index].name.clone_from(value);
        } else {
            rows[index].value.clone_from(value);
        }
    }
    Ok(submitted.then_some(rows))
}
