use super::{Response, Result, WebRequest};
use crate::web::{
    Method, method_not_allowed, missing,
    wiki::{entity_view, number},
};
use oxshelf_core::{
    models::{EntityKey, EntityType},
    permissions::PermissionApplicator,
    search::{SearchOptions, SearchPage, SearchRunner, SearchScope},
    settings::SettingsRepo,
};
use serde_json::{Value, json};

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    match path {
        ["search"]
        | ["search", "book" | "chapter", _]
        | ["search", "entity", "siblings"]
        | [
            "search",
            "entity-selector" | "entity-selector-templates" | "suggest",
        ] => Some(handle(req, path).await),
        _ => None,
    }
}

async fn handle(req: &WebRequest<'_>, path: &[&str]) -> Result<Response> {
    if !matches!(req.method, Method::GET | Method::HEAD) {
        return Err(method_not_allowed());
    }
    let repo = &req.app.repo;
    let actor = req.actor()?;
    let runner = SearchRunner::new(repo, actor);
    let signed_in = !actor.is_guest();
    let options = SearchOptions::parse(req.query.text("term"), signed_in);
    match path {
        ["search"] => full(req, &runner, signed_in).await,
        ["search", scope @ ("book" | "chapter"), id] => {
            let id = number(id)?;
            let scope = if *scope == "book" {
                repo.visible_book(actor, id).await?.ok_or_else(missing)?;
                SearchScope::Book(id)
            } else {
                let chapter = repo.visible_chapter(actor, id).await?.ok_or_else(missing)?;
                repo.visible_book(actor, chapter.entity.book_id.ok_or_else(missing)?)
                    .await?
                    .ok_or_else(missing)?;
                SearchScope::Chapter(id)
            };
            let results = runner.run(&options, scope, 1, 20).await?;
            req.render(
                "search.list",
                json!({"entities": result_views(results, false, false), "show_path": false}),
            )
        }
        ["search", "entity", "siblings"] => siblings(req, &runner).await,
        ["search", "entity-selector"] => {
            let kinds: Vec<_> = req.query.get("types").filter(|s| !s.is_empty()).map_or_else(
                || vec![EntityType::Page, EntityType::Chapter, EntityType::Book],
                |raw| {
                    raw.split(',')
                        .filter_map(|kind| EntityType::try_from(kind.to_owned()).ok())
                        .collect()
                },
            );
            let options = options.for_types(&kinds);
            let mut rows = if req.query.get("term").is_none() {
                runner.popular(&options).await?
            } else {
                runner.run(&options, SearchScope::All, 1, 20).await?
            };
            let mut entities = Vec::with_capacity(rows.results.len());
            let permission = req.query.get("permission").filter(|s| *s != "view");
            for result in rows.results.drain(..) {
                let mut view = result_view(&result, false, false);
                if let Some(permission) = permission {
                    let allowed = match permission.parse() {
                        Ok(permission) => match PermissionApplicator::new(repo, actor)
                            .check_ownable_user_access(&result.entity, permission)
                            .await
                        {
                            Ok(allowed) => allowed,
                            Err(oxshelf_core::DomainError::Invalid(_)) => false,
                            Err(error) => return Err(error.into()),
                        },
                        Err(_) => false,
                    };
                    view["locked"] = json!(!allowed);
                }
                entities.push(view);
            }
            req.render(
                "search.selector",
                json!({"entities": entities, "suggestions": false}),
            )
        }
        ["search", "entity-selector-templates"] => {
            let results = runner.run(&options, SearchScope::Templates, 1, 20).await?;
            req.render(
                "search.selector",
                json!({"entities": result_views(results, false, false), "suggestions": false}),
            )
        }
        ["search", "suggest"] => {
            let results = runner.run(&options, SearchScope::All, 1, 5).await?;
            req.render(
                "search.selector",
                json!({"entities": result_views(results, true, false), "suggestions": true}),
            )
        }
        _ => Err(missing()),
    }
}

fn result_view(hit: &oxshelf_core::search::SearchResult, hide_excerpt: bool, highlight: bool) -> Value {
    let mut view = entity_view(&hit.entity, hit.book_slug.as_deref().unwrap_or_default(), false);
    view["book"] = json!(hit.book_name.as_ref().map(|name| json!({"name": name})));
    view["chapter"] = json!(hit.chapter_name.as_ref().map(|name| json!({"name": name})));
    view["matched_excerpt"] = json!(if hide_excerpt { "" } else { &hit.excerpt });
    if highlight {
        view["tags"] = json!(hit.tags);
        view["matched_name"] = json!(hit.preview_name);
    }
    view
}

fn result_views(page: SearchPage, hide_excerpt: bool, highlight: bool) -> Vec<Value> {
    page.results
        .iter()
        .map(|hit| result_view(hit, hide_excerpt, highlight))
        .collect()
}

async fn siblings(req: &WebRequest<'_>, runner: &SearchRunner<'_>) -> Result<Response> {
    let repo = &req.app.repo;
    let actor = req.actor()?;
    let kind = EntityType::try_from(req.query.text("entity_type").to_owned()).map_err(|_| missing())?;
    let id = number(req.query.text("entity_id"))?;
    let row = repo
        .visible_entity(actor, EntityKey::new(id, kind))
        .await?
        .ok_or_else(missing)?;
    if kind == EntityType::Page {
        repo.visible_page(actor, id)
            .await?
            .filter(|page| !page.draft)
            .ok_or_else(missing)?;
    }
    let scope = match kind {
        EntityType::Page | EntityType::Chapter => {
            let book = row.book_id.ok_or_else(missing)?;
            repo.visible_book(actor, book).await?.ok_or_else(missing)?;
            if let Some(chapter) = row.chapter_id.filter(|&cid| kind == EntityType::Page && cid != 0) {
                SearchScope::Chapter(chapter)
            } else {
                SearchScope::BookSiblings(book)
            }
        }
        _ => SearchScope::SiblingType(kind),
    };
    let results = runner.run(&SearchOptions::default(), scope, 1, 1000).await?;
    let mut entities = result_views(results, true, false);
    if kind == EntityType::Book
        && let Some(shelf) = req.query.get("shelf").and_then(|id| id.parse().ok())
        && repo.visible_shelf(actor, shelf).await?.is_some()
    {
        let rows = repo.shelf_books_meta(actor, shelf).await?;
        if rows.iter().any(|book| book.entity.key.id == id) {
            entities = rows.iter().map(crate::web::wiki::meta_view).collect();
        }
    }
    req.render(
        "entities.list-basic",
        json!({"entities": entities, "style": "compact"}),
    )
}

async fn full(req: &WebRequest<'_>, runner: &SearchRunner<'_>, signed_in: bool) -> Result<Response> {
    let options = SearchOptions::from_pairs(req.query.iter(), signed_in);
    let page: u32 = req
        .query
        .get("page")
        .and_then(|n| n.parse().ok())
        .unwrap_or(1)
        .max(1);
    let count = SettingsRepo::new(&req.app.repo)
        .get_with_default("lists-page-count-search", json!(18))
        .await?;
    let count = count.as_i64().unwrap_or(18).clamp(1, 1000) as u32;
    let mut results = runner.run(&options, SearchScope::All, page, count).await?;
    runner.load_tags(&mut results, &options).await?;
    let total = results.total;
    let link = |page: u32| {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.extend_pairs(req.query.iter().filter(|(k, _)| *k != "page"));
        query.append_pair("page", &page.to_string());
        format!("/search?{}", query.finish())
    };
    let last = (total as u64)
        .div_ceil(u64::from(count))
        .max(1)
        .min(u64::from(u32::MAX)) as u32;
    let more = page < last;
    let mut links = Vec::new();
    if last > 1 || page > 1 {
        let start = page.saturating_sub(2).max(1);
        let end = last.min(page.saturating_add(2));
        if start > 1 {
            links.push(json!({"label":1,"url":link(1)}));
        }
        if start > 2 {
            links.push(json!({"label":"…"}));
        }
        for n in start..=end {
            links.push(json!({"label":n,"active":n==page,"url":link(n)}));
        }
        if end.saturating_add(1) < last {
            links.push(json!({"label":"…"}));
        }
        if end < last {
            links.push(json!({"label":last,"url":link(last)}));
        }
    }
    let fields = options.form_fields();
    let field = |key: &str| {
        fields
            .iter()
            .find(|f| f.0 == key)
            .map(|f| f.1.as_str())
            .unwrap_or_default()
    };
    let values = |key: &str| {
        fields
            .iter()
            .filter_map(|f| (f.0 == key).then_some(f.1.as_str()))
            .chain([""])
            .collect::<Vec<_>>()
    };
    let types = values("types[]");
    let types = ["page", "chapter", "book", "bookshelf"].map(|kind| {
        json!({
            "kind":kind, "checked":types.len() == 1 || types.contains(&kind),
        })
    });
    let filters = [
        ("in_title", "Title contains", "text"), ("in_body", "Body contains", "text"),
        ("created_by", "Created by", "text"), ("updated_by", "Updated by", "text"), ("owned_by", "Owned by", "text"),
        ("created_after", "Created after", "date"), ("created_before", "Created before", "date"),
        ("updated_after", "Updated after", "date"), ("updated_before", "Updated before", "date"),
    ].map(|(name, label, input_type)| json!({"name": name, "label": label, "input_type": input_type, "value": field(&format!("filters[{name}]"))}));
    let toggles = [
        ("viewed_by_me", "Viewed by me"), ("not_viewed_by_me", "Not viewed by me"),
        ("is_restricted", "Has custom permissions"), ("is_template", "Is a template"),
    ].into_iter().filter(|(name, _)| signed_in || !matches!(*name, "viewed_by_me" | "not_viewed_by_me"))
        .map(|(name, label)| json!({"name": name, "label": label, "checked": !field(&format!("filters[{name}]")).is_empty()}))
        .collect::<Vec<_>>();
    req.render("search.all", json!({
        "entities": result_views(results, false, true), "total": total, "term": options.to_string(),
        "search": field("search"), "extras": field("extras"), "exacts": values("exact[]"), "tags": values("tags[]"),
        "types": types, "filters": filters, "toggles": toggles,
        "sort_by_comment": field("filters[sort_by]") == "last_commented",
        "pagination": {"links": links,
            "previous": (page > 1).then(|| link(page - 1)), "next": more.then(|| link(page.saturating_add(1)))},
    }))
}
