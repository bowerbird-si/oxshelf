use super::*;
use dom_query::Document;
use oxshelf_core::{
    knowledge_graph::{WikiLink, WikiLinkState, WorkflowStatus, wikilink_spans},
    models::{Entity, EntityKey, EntityType},
    references::{CrossLinkParser, CrossLinkTarget},
};
use std::collections::{HashMap, VecDeque};

pub(super) fn status(value: &str) -> Option<WorkflowStatus> {
    match value {
        "verified" => Some(WorkflowStatus::Verified),
        "in_review" => Some(WorkflowStatus::InReview),
        "outdated" => Some(WorkflowStatus::Outdated),
        "draft" => Some(WorkflowStatus::Draft),
        _ => None,
    }
}

pub(super) fn status_label(value: WorkflowStatus) -> &'static str {
    match value {
        WorkflowStatus::Verified => "Verified",
        WorkflowStatus::InReview => "In review",
        WorkflowStatus::Outdated => "Outdated",
        WorkflowStatus::Draft => "Draft",
    }
}

pub(super) fn status_choices() -> impl Iterator<Item = WorkflowStatus> {
    [
        WorkflowStatus::Verified,
        WorkflowStatus::InReview,
        WorkflowStatus::Outdated,
        WorkflowStatus::Draft,
    ]
    .into_iter()
}

pub(super) fn kind_name(kind: EntityType) -> &'static str {
    if kind == EntityType::Shelf {
        "shelf"
    } else {
        kind.as_str()
    }
}

async fn entity_location_for_actor(
    app: &WebApp,
    actor: &oxshelf_core::auth::UserContext,
    entity: &Entity,
) -> Result<Option<String>> {
    let book_slug = if let Some(id) = entity.book_id.filter(|id| *id != 0) {
        let Some(book) = app
            .repo
            .visible_graph_entity(actor, EntityKey::new(id, EntityType::Book))
            .await?
        else {
            return Ok(None);
        };
        book.slug
    } else {
        String::new()
    };
    Ok(Some(app.location(&wiki::url(entity, &book_slug, false))))
}

fn route_key(kind: &str, id: &str) -> Result<EntityKey> {
    let kind = if kind == "shelf" { "bookshelf" } else { kind };
    Ok(EntityKey::new(
        wiki::number(id)?,
        EntityType::try_from(kind.to_owned()).map_err(|_| missing())?,
    ))
}

pub(super) async fn preview(req: &WebRequest<'_>, kind: &str, id: &str) -> Result<Response> {
    let key = route_key(kind, id)?;
    let preview = req
        .app
        .repo
        .entity_hover_preview(req.actor()?, key)
        .await?
        .ok_or_else(missing)?;
    let now = jiff::ZonedDateTime::now();
    let updated_relative = preview
        .updated_at()
        .and_then(|time| wiki::relative_activity_time(time, &now, &req.ctx.locale));
    let validator = json!([preview.etag(), req.ctx.locale, updated_relative]).to_string();
    let etag = format!("\"{}\"", oxshelf_core::auth::sha256_hex(validator.as_bytes()));
    let unchanged = req
        .headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(',').map(str::trim))
        .any(|v| v == "*" || v.strip_prefix("W/").unwrap_or(v) == etag);
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(json!({
            "title": preview.title(),
            "breadcrumbs": preview.breadcrumbs().iter().map(|e| json!({"label":e.name})).collect::<Vec<_>>(),
            "excerpt": preview.excerpt(),
            "status": preview.workflow_status().map(WorkflowStatus::as_str),
            "updated_at": preview.updated_at().and_then(|time| time.format(&time::format_description::well_known::Rfc3339).ok()),
            "updated_relative": updated_relative,
        })).into_response()
    };
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&etag).map_err(|_| Failure::Internal)?,
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Cookie"));
    Ok(response)
}

pub(super) async fn neighborhood(req: &WebRequest<'_>, kind: &str, id: &str) -> Result<Response> {
    let root = route_key(kind, id)?;
    let hops = match req.query.get("hops") {
        None | Some("1") => 1,
        Some("2") => 2,
        _ => return Err(Failure::Status(StatusCode::BAD_REQUEST)),
    };
    let repo = &req.app.repo;
    let graph = repo
        .knowledge_graph(req.actor()?, root, hops, 64, 128)
        .await?
        .ok_or_else(missing)?;
    let ids: Vec<_> = graph
        .nodes()
        .iter()
        .filter(|e| e.key.kind == EntityType::Page)
        .map(|e| e.key.id)
        .collect();
    let statuses = repo.page_extensions_batch(&ids).await?;
    let mut nodes = Vec::new();
    let mut visible = std::collections::HashSet::new();
    let mut books = HashMap::new();
    for entity in graph.nodes() {
        let location = if let Some(book) = entity.book_id.filter(|id| *id != 0) {
            if let std::collections::hash_map::Entry::Vacant(slot) = books.entry(book) {
                slot.insert(
                    repo.visible_graph_entity(req.actor()?, EntityKey::new(book, EntityType::Book))
                        .await?
                        .map(|e| e.slug),
                );
            }
            books[&book]
                .as_ref()
                .map(|slug| req.app.location(&wiki::url(entity, slug, false)))
        } else {
            Some(req.app.location(&wiki::url(entity, "", false)))
        };
        let Some(url) = location else { continue };
        visible.insert(entity.key);
        let status = (entity.key.kind == EntityType::Page)
            .then(|| {
                statuses
                    .get(&entity.key.id)
                    .and_then(|e| e.workflow_status)
                    .map(WorkflowStatus::as_str)
            })
            .flatten();
        nodes.push(json!({"id":entity.key.id, "kind":kind_name(entity.key.kind), "title":entity.name, "url":url, "status": status}));
    }
    if !visible.contains(&root) {
        return Err(missing());
    }
    let edges: Vec<_> = graph.edges().iter().zip(graph.edge_types())
        .filter(|&((from, to), _)| visible.contains(from) && visible.contains(to))
        .map(|((from, to), kind)| json!({
            "from_id":from.id, "from_kind":kind_name(from.kind), "to_id":to.id, "to_kind":kind_name(to.kind), "kind":kind,
        })).collect();
    Ok(Json(json!({"center":{"id":root.id,"kind":kind_name(root.kind)}, "hops":hops, "nodes":nodes, "edges":edges})).into_response())
}

fn escaped(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

type WikiResolution = (WikiLinkState, Option<Entity>);

type HeadingList = Vec<(String, String)>;

async fn resolve_heading_fragment(
    app: &WebApp,
    actor: &oxshelf_core::auth::UserContext,
    target_page_id: u64,
    raw_heading: &str,
    cache: &mut HashMap<u64, HeadingList>,
    resolve_anchors: bool,
) -> Result<String> {
    let wanted = Document::fragment(raw_heading).text().trim().to_owned();
    if wanted.is_empty() {
        return Ok(String::new());
    }
    if resolve_anchors {
        if let std::collections::hash_map::Entry::Vacant(slot) = cache.entry(target_page_id) {
            let mut list = Vec::new();
            if let Some(target_page) = app.repo.visible_page(actor, target_page_id).await? {
                let headings = Box::pin(wiki::v2_page_headings_for_anchor_resolution(
                    app,
                    actor,
                    &target_page,
                ))
                .await?;
                for h in headings {
                    if let (Some(id), Some(text)) = (
                        h.get("id").and_then(Value::as_str),
                        h.get("text").and_then(Value::as_str),
                    ) {
                        list.push((id.to_owned(), text.trim().to_owned()));
                    }
                }
            }
            slot.insert(list);
        }
        if let Some(headings) = cache.get(&target_page_id) {
            // 1. Exact match on an explicit rendered heading ID.
            if let Some((id, _)) = headings.iter().find(|(id, _)| id == &wanted) {
                return Ok(wiki::part(id));
            }
            // 2. Exact match on rendered heading text (deterministic first match in doc order).
            if let Some((id, _)) = headings.iter().find(|(_, text)| text == &wanted) {
                return Ok(wiki::part(id));
            }
            // 3. Case-insensitive match on rendered heading text.
            let wanted_lower = wanted.to_lowercase();
            if let Some((id, _)) = headings
                .iter()
                .find(|(_, text)| text.to_lowercase() == wanted_lower)
            {
                return Ok(wiki::part(id));
            }
        }
    }
    Ok(wiki::part(&wanted))
}

async fn wiki_markup(
    app: &WebApp,
    actor: &oxshelf_core::auth::UserContext,
    link: &WikiLink,
    resolved: Option<&WikiResolution>,
    heading_cache: &mut HashMap<u64, HeadingList>,
    resolve_anchors: bool,
) -> Result<String> {
    if let Some((_, Some(entity))) = resolved
        && let Some(mut url) = entity_location_for_actor(app, actor, entity).await?
    {
        if let Some(heading) = link.heading() {
            let fragment = resolve_heading_fragment(
                app,
                actor,
                entity.key.id,
                heading,
                heading_cache,
                resolve_anchors,
            )
            .await?;
            if !fragment.is_empty() {
                url.push('#');
                url.push_str(&fragment);
            }
        }
        let label = link
            .alias()
            .map(|alias| Document::fragment(alias).text().to_string())
            .unwrap_or_else(|| entity.name.clone());
        let navigate = if app.scripts_filtered() {
            " wire:navigate"
        } else {
            ""
        };
        return Ok(format!(
            "<a href=\"{}\" class=\"ox-wikilink\" data-ox-preview-kind=\"page\" data-ox-preview-id=\"{}\"{navigate}>{}</a>",
            escaped(&url),
            entity.key.id,
            escaped(&label)
        ));
    }
    let label = Document::fragment(link.alias().unwrap_or_else(|| link.raw_target())).text();
    let state = match resolved.map(|(state, _)| *state) {
        Some(WikiLinkState::Deleted) => "deleted",
        Some(WikiLinkState::Ambiguous) => "ambiguous",
        _ => "unresolved",
    };
    Ok(format!(
        "<span class=\"ox-wikilink-unresolved\" data-state=\"{state}\">{}</span>",
        escaped(label.as_ref())
    ))
}

/// Resolve authored prose before rendering Markdown, so CommonMark's removal
/// of backslashes cannot make an escaped occurrence match the index. Markers
/// are restored only as text or as escaped markup in eligible DOM text nodes.
pub(super) async fn page_prose_for_actor_with_anchors(
    app: &WebApp,
    actor: &oxshelf_core::auth::UserContext,
    page: &oxshelf_core::models::Page,
    html: &str,
    resolve_anchors: bool,
) -> Result<String> {
    let markdown =
        !page.markdown.is_empty() && !app.repo.has_canonical_page_doc(actor, page.entity.key.id).await?;
    let source = if markdown { &page.markdown } else { &page.html };
    let spans = wikilink_spans(source, markdown);
    let prefix = format!("oxwikilink{}z", token().to_ascii_lowercase());
    let mut markings = Vec::new();
    let mut rendered = html.to_owned();
    if !spans.is_empty() {
        let mut indexed = app.repo.visible_wikilinks(actor, page.entity.key.id).await?;
        let mut heading_cache = HashMap::new();
        let mut marked = String::new();
        let mut last = 0;
        for (range, link) in spans {
            let placeholder = format!("{prefix}{}z", markings.len());
            marked.push_str(&source[last..range.start]);
            marked.push_str(&placeholder);
            let resolved = indexed.get_mut(link.raw_target()).and_then(VecDeque::pop_front);
            let markup = wiki_markup(
                app,
                actor,
                &link,
                resolved.as_ref(),
                &mut heading_cache,
                resolve_anchors,
            )
            .await?;
            markings.push((placeholder, &source[range.clone()], markup));
            last = range.end;
        }
        marked.push_str(&source[last..]);
        rendered = if markdown {
            oxshelf_core::markdown::markdown_to_html(&marked)?
        } else {
            ContentOptions::default().prepare(&marked)?.1
        };
        if page.html.contains("{{@") {
            let mut projected = page.clone();
            projected.html = rendered;
            rendered = oxshelf_core::references::PageIncludeParser::new(&app.repo, actor)
                .render(&projected)
                .await?;
        }
    }

    let parser = CrossLinkParser::from_config(&app.config);
    let mut keys = HashMap::new();
    for target in parser
        .links(&rendered)
        .into_iter()
        .take(512)
        .filter_map(|href| parser.parse_target(&href))
    {
        if let std::collections::hash_map::Entry::Vacant(slot) = keys.entry(target) {
            let key = anchor_key(app, actor, slot.key()).await?;
            slot.insert(key);
        }
    }
    Ok(decorate_prose(&rendered, &prefix, &markings, &parser, &keys))
}

fn decorate_prose(
    rendered: &str,
    prefix: &str,
    markings: &[(String, &str, String)],
    parser: &CrossLinkParser,
    keys: &HashMap<CrossLinkTarget, Option<EntityKey>>,
) -> String {
    // Work on a neutral fragment, never splice HTML into an attribute or tag.
    let doc = Document::fragment(rendered);
    for node in doc.root().descendants() {
        if node.is_text() {
            let text = node.text();
            if !text.contains(prefix) {
                continue;
            }
            let blocked = node.ancestors_it(None).any(|p| {
                p.node_name().is_some_and(|tag| {
                    matches!(
                        tag.as_ref(),
                        "a" | "pre"
                            | "code"
                            | "title"
                            | "textarea"
                            | "style"
                            | "script"
                            | "select"
                            | "svg"
                            | "math"
                    )
                })
            });
            if blocked {
                let mut value = text.to_string();
                for (marker, original, _) in markings {
                    value = value.replace(marker, original);
                }
                node.set_text(value);
            } else {
                let mut value = escaped(text.as_ref());
                for (marker, _, markup) in markings {
                    value = value.replace(marker, markup);
                }
                node.replace_with_html(value);
            }
        } else if node.is_element() {
            for attr in node.attrs().iter().filter(|a| a.value.contains(prefix)) {
                let mut value = attr.value.to_string();
                for (marker, original, _) in markings {
                    // In a Markdown destination, restoring source must not
                    // undo protocol validation or introduce URL delimiters.
                    let original = if matches!(attr.name.local.as_ref(), "href" | "src") {
                        wiki::part(original)
                    } else {
                        (*original).to_owned()
                    };
                    value = value.replace(marker, &original);
                }
                node.set_attr(attr.name.local.as_ref(), &value);
            }
            node.remove_attrs(&["data-ox-preview-kind", "data-ox-preview-id"]);
            if node.node_name().is_some_and(|name| name.as_ref() == "a")
                && let Some(href) = node.attr("href")
                && let Some(target) = parser.parse_target(&href)
                && let Some(Some(key)) = keys.get(&target)
            {
                node.set_attr("data-ox-preview-kind", kind_name(key.kind));
                node.set_attr("data-ox-preview-id", &key.id.to_string());
            }
        }
    }
    doc.html_root().inner_html().to_string()
}

async fn anchor_key(
    app: &WebApp,
    actor: &oxshelf_core::auth::UserContext,
    target: &CrossLinkTarget,
) -> Result<Option<EntityKey>> {
    let entity = match target {
        CrossLinkTarget::Permalink(id) => {
            return Ok(app
                .repo
                .visible_graph_entity(actor, EntityKey::new(*id, EntityType::Page))
                .await?
                .map(|e| e.key));
        }
        CrossLinkTarget::Shelf(slug) => {
            app.repo
                .visible_by_slug(actor, EntityType::Shelf, slug, None)
                .await?
        }
        CrossLinkTarget::Book(slug) => {
            app.repo
                .visible_by_slug(actor, EntityType::Book, slug, None)
                .await?
        }
        CrossLinkTarget::Child { book, kind, slug } => {
            let Some(book) = app
                .repo
                .visible_by_slug(actor, EntityType::Book, book, None)
                .await?
            else {
                return Ok(None);
            };
            app.repo
                .visible_by_slug(actor, *kind, slug, Some(book.key.id))
                .await?
        }
    };
    let Some(entity) = entity else { return Ok(None) };
    Ok(app
        .repo
        .visible_graph_entity(actor, entity.key)
        .await?
        .map(|e| e.key))
}
