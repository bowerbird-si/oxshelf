use super::super::{
    Failure, Response, Result, WebRequest, forbidden, method_not_allowed, missing,
    wiki::{entity_view, number},
};
use axum::http::Method;
use oxshelf_core::{
    DomainError,
    entities::BookContent,
    models::{EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    settings::SettingsRepo,
    sorting::{BookSorter, SortItem, SortRule, SortRuleOperation, SortRules},
};
use serde_json::{Value, json};

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    Some(match path {
        ["settings", "sorting", tail @ ..] => admin(req, tail).await,
        ["books", slug, action @ ("sort" | "sort-item")] => book(req, slug, action).await,
        _ => return None,
    })
}

fn rule_url(id: u32) -> String {
    format!("/settings/sorting/rules/{id}")
}

fn operation(op: SortRuleOperation) -> Value {
    let label = match op {
        SortRuleOperation::NameAsc => "Name ascending",
        SortRuleOperation::NameDesc => "Name descending",
        SortRuleOperation::NameNumericAsc => "Name (numeric) ascending",
        SortRuleOperation::NameNumericDesc => "Name (numeric) descending",
        SortRuleOperation::CreatedDateAsc => "Created date ascending",
        SortRuleOperation::CreatedDateDesc => "Created date descending",
        SortRuleOperation::UpdatedDateAsc => "Updated date ascending",
        SortRuleOperation::UpdatedDateDesc => "Updated date descending",
        SortRuleOperation::ChaptersFirst => "Chapters first",
        SortRuleOperation::ChaptersLast => "Chapters last",
    };
    json!({"value":op.as_str(),"label":label})
}

fn rule_view(rule: &SortRule) -> Value {
    let operations: Vec<_> = rule.operations().into_iter().map(operation).collect();
    json!({"id":rule.id,"name":rule.name,"sequence":rule.sequence,"operations":operations,
        "books_count":rule.books_count,"url":rule_url(rule.id)})
}

async fn admin(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let actor = req.member()?;
    if !actor.has(Permission::SettingsManage) {
        return Err(forbidden());
    }
    let repo = &req.app.repo;
    let rules = SortRules::new(repo);
    let get = matches!(req.method, Method::GET | Method::HEAD);
    match path {
        [] if get => {
            req.ctx.route_name = "settings.category".into();
            let settings = SettingsRepo::new(repo);
            let default = settings
                .get_integer("sorting-book-default", 0, 0, i64::from(u32::MAX))
                .await?;
            req.ctx
                .settings
                .insert("sorting-book-default".into(), json!(default));
            for kind in ["shelves", "books", "search"] {
                let key = format!("lists-page-count-{kind}");
                let val = settings.get_integer(&key, 18, 1, 1000).await?;
                req.ctx.settings.insert(key, json!(val));
            }
            let sort_rules: Vec<_> = rules.list().await?.iter().map(rule_view).collect();
            req.render(
                "settings.categories.sorting",
                json!({
                    "category":"sorting","version":crate::version(),"sort_rules":sort_rules,"page_title":"Settings"
                }),
            ).await
        }
        [] if req.method == Method::POST => {
            let mut limits = Vec::new();
            for kind in ["shelves", "books", "search"] {
                let key = format!("lists-page-count-{kind}");
                if let Some(value) = req.form.get(&format!("setting-{key}")) {
                    let value: u16 = number(value)?;
                    if !(1..=1000).contains(&value) {
                        return Err(Failure::Invalid("invalid list page count"));
                    }
                    limits.push((key, value));
                }
            }
            let default: Option<u32> = req
                .form
                .get("setting-sorting-book-default")
                .map(number)
                .transpose()?;
            rules.configure(actor, default, &limits).await?;
            Ok(req.redirect("/settings/sorting"))
        }
        ["rules", "new"] if get => {
            let available: Vec<_> = SortRuleOperation::ALL.into_iter().map(operation).collect();
            req.render(
                "settings.sort-rules.create",
                json!({"configured_ops":[],"available_ops":available,"page_title":"Create Sort Rule"}),
            )
            .await
        }
        ["rules"] if req.method == Method::POST => save(req, None).await,
        ["rules", id] if *id != "new" => {
            let id = number(id)?;
            match req.method {
                _ if get => {
                    let rule = rules.get(id).await?;
                    let configured = rule.operations();
                    let available: Vec<_> = SortRuleOperation::ALL
                        .into_iter()
                        .filter(|op| !configured.contains(op))
                        .map(operation)
                        .collect();
                    let data = rule_view(&rule);
                    req.render(
                        "settings.sort-rules.edit",
                        json!({"rule":data,
                        "configured_ops":data["operations"],"available_ops":available,"page_title":"Edit Sort Rule"}),
                    ).await
                }
                Method::PUT => save(req, Some(id)).await,
                Method::DELETE => {
                    if !rules
                        .delete(actor, id, req.form.text("confirm") == "true")
                        .await?
                    {
                        let path = format!("{}#delete", rule_url(id));
                        return Ok(req.validation(
                            &path,
                            "delete",
                            "Confirm removal of an assigned or default rule.",
                            &[],
                        ));
                    }
                    Ok(req.redirect("/settings/sorting"))
                }
                _ => Err(method_not_allowed()),
            }
        }
        [] | ["rules"] | ["rules", "new"] => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}

async fn save(req: &mut WebRequest<'_>, id: Option<u32>) -> Result<Response> {
    let name = req.form.text("name");
    let sequence = req.form.text("sequence");
    let result = SortRules::new(&req.app.repo)
        .save(req.member()?, id, name, sequence)
        .await;
    match result {
        Ok(_) => Ok(req.redirect("/settings/sorting")),
        Err(DomainError::Invalid(message)) => {
            let path = id.map_or("/settings/sorting/rules/new".into(), rule_url);
            let field = if name.trim().is_empty() || name.trim().chars().count() > 191 {
                "name"
            } else {
                "sequence"
            };
            Ok(req.validation(&path, field, message, &["name", "sequence"]))
        }
        Err(error) => Err(error.into()),
    }
}

async fn book(req: &WebRequest<'_>, slug: &str, action: &str) -> Result<Response> {
    let show = matches!(req.method, Method::GET | Method::HEAD);
    if !(show || action == "sort" && req.method == Method::PUT) {
        return Err(method_not_allowed());
    }
    let repo = &req.app.repo;
    let actor = req.actor()?;
    let row = repo
        .visible_by_slug(actor, EntityType::Book, slug, None)
        .await?
        .ok_or_else(missing)?;
    let id = row.key.id;
    if action == "sort"
        && !PermissionApplicator::new(repo, actor)
            .check_ownable_user_access(&row, Permission::Update)
            .await?
    {
        return Err(forbidden());
    }
    let mut book = entity_view(&row, "", false);
    if !show {
        let map = map_from_request(req)?;
        let rule = req
            .form
            .get("auto-sort")
            .filter(|val| !val.is_empty())
            .map(number)
            .transpose()?;
        BookSorter::new(repo).update(actor, id, &map, rule).await?;
        return Ok(req.redirect(book["url"].as_str().ok_or(Failure::Internal)?));
    }
    let stored = repo.visible_book(actor, id).await?.ok_or_else(missing)?;
    let rules = SortRules::new(repo);
    book["sort_rule_id"] = json!(stored.data.sort_rule_id);
    book["sort_rule"] = Value::Null;
    if let Some(rule) = stored.data.sort_rule_id {
        match rules.get(rule).await {
            Ok(rule) => book["sort_rule"] = rule_view(&rule),
            Err(DomainError::NotFound) => (),
            Err(e) => return Err(e.into()),
        }
    }
    let children: Vec<_> = repo
        .book_contents(actor, id, false)
        .await?
        .items
        .iter()
        .map(|item| match item {
            BookContent::Page(page) => entity_view(&page.entity, &row.slug, false),
            BookContent::Chapter(chapter) => {
                let mut view = entity_view(&chapter.chapter.entity, &row.slug, false);
                let pages: Vec<_> = chapter
                    .pages
                    .iter()
                    .map(|page| entity_view(&page.entity, &row.slug, false))
                    .collect();
                view["visible_pages"] = json!(pages);
                view
            }
        })
        .collect();
    if action == "sort-item" {
        return req
            .render(
                "books.parts.sort-box",
                json!({"book":book,"book_children":children}),
            )
            .await;
    }
    let sort_rules: Vec<_> = rules.list().await?.iter().map(rule_view).collect();
    req.render(
        "books.sort",
        json!({"book":book,"current":book,"sort_rules":sort_rules,"book_children":children,"page_title":format!("Sort Book {}", row.name)}),
    ).await
}

fn map_from_request(req: &WebRequest<'_>) -> Result<Vec<SortItem>> {
    let map = match req.json_body.as_ref() {
        Some(value) if value.is_array() => value.clone(),
        Some(value) if value.get("sort-tree").is_some_and(Value::is_array) => value["sort-tree"].clone(),
        _ => {
            let text = req.form.text("sort-tree");
            if text.is_empty() {
                return Ok(Vec::new());
            }
            serde_json::from_str(text).map_err(|_| Failure::Invalid("invalid sort tree"))?
        }
    };
    let rows = map.as_array().ok_or(Failure::Invalid("invalid sort tree"))?;
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let num = |key| {
            row.get(key)
                .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
        };
        let kind = row
            .get("type")
            .and_then(Value::as_str)
            .and_then(|value| EntityType::try_from(value.to_owned()).ok())
            .ok_or(Failure::Invalid("invalid sort tree"))?;
        let id = num("id").ok_or(Failure::Invalid("invalid sort tree"))?;
        let key = EntityKey::new(id, kind);
        if !seen.insert(key) {
            return Err(Failure::Invalid("duplicate sort item"));
        }
        let position = num("sort")
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(Failure::Invalid("invalid sort tree"))?;
        let book = num("book").ok_or(Failure::Invalid("invalid sort tree"))?;
        let chapter = match row.get("parentChapter") {
            None | Some(Value::Null | Value::Bool(false)) => None,
            Some(Value::String(value)) if value.is_empty() => None,
            Some(_) => {
                Some(num("parentChapter").ok_or(Failure::Invalid("invalid sort tree"))?).filter(|id| *id != 0)
            }
        };
        items.push(SortItem {
            key,
            position,
            book,
            chapter,
        });
    }
    Ok(items)
}
