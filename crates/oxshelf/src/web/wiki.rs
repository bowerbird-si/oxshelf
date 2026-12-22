use super::*;
use EntityType::{Book, Chapter, Page as PageKind, Shelf};
use oxshelf_core::{
    attachments::AttachmentService,
    collaboration::{Favourites, sort_columns},
    editors::Editor,
    entities::{ContainerInput, CopyInput, EntityMeta, FieldUpdate, ListingSort, SlugHistory},
    models::{ContainerData, Entity, EntityKey, EntityType, Page},
    permissions::{EntityPermissionRule, Permission, PermissionApplicator, PermissionsUpdater},
    references::{PageIncludeParser, ReferenceStore, ReferenceUpdater},
    revisions::{PageInput, RevisionMeta, SavedDraft},
    search::{SearchOptions, SearchRunner},
    theming::{ViewBlockContent, page_headings},
    trash::TrashCan,
};

pub(super) const READER_PAGE_SIZE: u32 = 25;

pub(super) fn bounded_list_page(value: &str) -> u32 {
    value.parse::<u32>().unwrap_or(1).clamp(1, u32::MAX - 1)
}

pub(super) async fn reader_attachments(
    req: &WebRequest<'_>,
    id: u64,
    page: u32,
) -> Result<(Vec<Value>, bool)> {
    let service = AttachmentService::new(&req.app.repo, &req.app.media_storage).for_page_manager();
    let (rows, more) = service
        .list_page(
            req.actor()?,
            id,
            READER_PAGE_SIZE,
            u64::from(page - 1) * u64::from(READER_PAGE_SIZE),
        )
        .await?;
    let rows = rows
        .into_iter()
        .filter_map(|row| {
            let url = if row.external {
                row.external_url()?
            } else {
                req.app.location(&format!("/attachments/{}", row.id))
            };
            Some(json!({"name":row.name, "url":url}))
        })
        .collect();
    Ok((rows, more))
}

pub(super) fn number<T: std::str::FromStr>(input: &str) -> Result<T> {
    input.parse().map_err(|_| missing())
}

pub(super) fn checked(value: &str) -> bool {
    matches!(value, "true" | "1" | "on")
}

fn bucket(kind: EntityType) -> &'static str {
    match kind {
        Shelf => "shelves",
        Book => "books",
        Chapter => "chapters",
        PageKind => "pages",
    }
}

fn model(kind: EntityType) -> &'static str {
    match kind {
        Shelf => "shelf",
        Book => "book",
        Chapter => "chapter",
        PageKind => "page",
    }
}

pub(super) fn part(value: &str) -> String {
    // Encode any character that could change the URL structure; keep normal slugs readable.
    const ESCAPE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    percent_encoding::utf8_percent_encode(value, ESCAPE).to_string()
}

fn book_url(slug: &str) -> String {
    format!("/books/{}", part(slug))
}

pub(super) fn url(entity: &Entity, book_slug: &str, draft: bool) -> String {
    match entity.key.kind {
        Shelf => format!("/shelves/{}", part(&entity.slug)),
        Book => book_url(&entity.slug),
        PageKind if draft => format!("{}/draft/{}", book_url(book_slug), entity.key.id),
        _ => format!(
            "{}/{}/{}",
            book_url(book_slug),
            entity.key.kind.as_str(),
            part(&entity.slug)
        ),
    }
}

pub(super) fn entity_view(entity: &Entity, book_slug: &str, draft: bool) -> Value {
    json!({
        "id": entity.key.id, "type": entity.key.kind.as_str(), "name": entity.name,
        "slug": entity.slug, "url": url(entity, book_slug, draft), "book_id": entity.book_id,
        "chapter_id": entity.chapter_id, "draft": draft, "excerpt": "", "tags": [], "attachments": [], "is_favourite":false,
        "created_at": {"timestamp":entity.created_at.map(|time|time.unix_timestamp())},
        "updated_at": {"timestamp":entity.updated_at.map(|time|time.unix_timestamp())},
        "deleted_at": entity.deleted_at.map(|time|time.to_string()),
        "created_at_absolute": entity.created_at.map(|time|time.to_string()),
        "updated_at_absolute": entity.updated_at.map(|time|time.to_string()),
        "created_at_relative":"", "updated_at_relative":"", "created_by":null, "updated_by":null, "updated_by_loaded":false, "owned_by":null
    })
}

fn fill_relative_times(view: &mut Value, entity: &Entity, now: &jiff::ZonedDateTime, locale: &str) {
    if let Some(created) = entity.created_at {
        view["created_at_relative"] = json!(relative_activity_time(created, now, locale).unwrap_or_default());
    }
    if let Some(updated) = entity.updated_at {
        view["updated_at_relative"] = json!(relative_activity_time(updated, now, locale).unwrap_or_default());
    }
}

async fn attach_covers(repo: &Repository, views: &mut [Value], keys: &[EntityKey]) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let covers = repo.entity_cover_paths(keys).await?;
    for (view, key) in views.iter_mut().zip(keys.iter()) {
        if let Some(path) = covers.get(key) {
            view["cover_url"] = json!(path);
        }
    }
    Ok(())
}

async fn container_view(
    req: &WebRequest<'_>,
    entity: &Entity,
    book_slug: &str,
    data: &ContainerData,
) -> Result<Value> {
    let html = ContentOptions::sanitize_for_read(&data.description_html)?;
    let mut view = entity_view(entity, book_slug, false);
    view["description"] = json!(data.description);
    view["description_html"] = json!(html);
    view["excerpt"] = json!(data.description.chars().take(140).collect::<String>());
    let templates = req
        .app
        .repo
        .project_template_ids(req.actor()?, data.default_template_id.as_slice())
        .await?;
    view["default_template_id"] = json!(data.default_template_id.filter(|id| templates.contains(id)));
    Ok(view)
}

fn page_view(page: &Page, book_slug: &str, html: String) -> Value {
    let mut view = entity_view(&page.entity, book_slug, page.draft);
    view["html"] = json!(html);
    view["markdown"] = json!(page.markdown);
    view["text"] = json!(page.text);
    view["excerpt"] = json!(page.text.chars().take(140).collect::<String>());
    view["revision_count"] = json!(page.revision_count);
    view["template"] = json!(page.template);
    view["editor"] = json!(page.editor);
    view
}

fn input<'a>(req: &'a WebRequest<'_>) -> Result<PageInput<'a>> {
    let fields = &req.form;
    Ok(PageInput {
        name: fields.get("name"),
        html: fields.get("html"),
        markdown: fields.get("markdown"),
        summary: fields
            .get("changelog")
            .or(fields.get("summary"))
            .or(fields.get("revision_summary")),
        editor: fields.get("editor"),
        template: fields.get("template").map(checked),
        tags: super::m2::collaboration::tags_input(req)?,
        expected_revision_count: None,
    })
}

fn container_input<'a>(req: &'a WebRequest<'_>) -> Result<ContainerInput<'a>> {
    let fields = &req.form;
    Ok(ContainerInput {
        name: fields.text("name"),
        description_html: fields
            .get("description_html")
            .unwrap_or_else(|| fields.text("description")),
        default_template_id: match fields.get("default_template_id").map(str::trim) {
            Some("") => FieldUpdate::Set(None),
            Some(value) => value
                .parse::<u64>()
                .map_or(FieldUpdate::Keep, |id| FieldUpdate::Set((id != 0).then_some(id))),
            None => FieldUpdate::Keep,
        },
        tags: super::m2::collaboration::tags_input(req)?,
        ..Default::default()
    })
}

fn get(req: &WebRequest<'_>) -> bool {
    matches!(req.method, Method::GET | Method::HEAD)
}

async fn access(req: &WebRequest<'_>, entity: &Entity, action: Permission) -> Result<bool> {
    Ok(PermissionApplicator::new(&req.app.repo, req.actor()?)
        .check_ownable_user_access(entity, action)
        .await?)
}

async fn require(req: &WebRequest<'_>, entity: &Entity, action: Permission) -> Result<()> {
    if access(req, entity, action).await? {
        Ok(())
    } else {
        Err(forbidden())
    }
}

async fn project_access(req: &mut WebRequest<'_>, row: &Entity) -> Result<()> {
    use Permission::*;
    let (typed, extra) = match row.key.kind {
        Shelf => (
            [BookshelfView, BookshelfUpdate, BookshelfDelete],
            [BookCreate, RestrictionsManage],
        ),
        Book => ([BookView, BookUpdate, BookDelete], [ChapterCreate, PageCreate]),
        Chapter => (
            [ChapterView, ChapterUpdate, ChapterDelete],
            [PageCreate, RestrictionsManage],
        ),
        PageKind => (
            [PageView, PageUpdate, PageDelete],
            [RestrictionsManage, RestrictionsManage],
        ),
    };
    let mirrored = req
        .app
        .repo
        .visible_mirror_source(req.actor()?, row.key)
        .await?
        .is_some();
    for p in typed.into_iter().chain(extra).chain([RestrictionsManage, View]) {
        let read_only = mirrored
            && matches!(
                p,
                PageUpdate | PageDelete | PageCreate | ChapterUpdate | ChapterDelete | ChapterCreate
            );
        let allowed = !read_only && access(req, row, p).await?;
        req.ctx.permissions.insert(
            format!("{}:{}:{}", p.as_str(), row.key.kind.as_str(), row.key.id),
            allowed,
        );
    }
    Ok(())
}

pub(super) async fn entity_by_slug(
    req: &WebRequest<'_>,
    kind: EntityType,
    slug: &str,
    book: Option<&Entity>,
) -> Result<Option<Entity>> {
    Ok(req
        .app
        .repo
        .visible_by_slug(req.actor()?, kind, slug, book.map(|book| book.key.id))
        .await?)
}

pub(super) async fn canonical(req: &WebRequest<'_>, entity: &Entity) -> Result<String> {
    let draft = if entity.key.kind == PageKind {
        req.app
            .repo
            .visible_page(req.actor()?, entity.key.id)
            .await?
            .ok_or_else(missing)?
            .draft
    } else {
        false
    };
    let book = if let Some(id) = entity.book_id.filter(|&id| id != 0) {
        req.app
            .repo
            .visible_book(req.actor()?, id)
            .await?
            .ok_or_else(missing)?
            .entity
            .slug
    } else {
        String::new()
    };
    Ok(url(entity, &book, draft))
}

async fn historical(
    req: &WebRequest<'_>,
    kind: EntityType,
    slug: &str,
    book: Option<&str>,
) -> Result<Response> {
    let repo = &req.app.repo;
    let actor = req.actor()?;
    let id = SlugHistory::new(repo)
        .lookup_entity_id_using_slugs(actor, kind, slug, book)
        .await?
        .ok_or_else(missing)?;
    let row = repo
        .visible_entity(actor, EntityKey::new(id, kind))
        .await?
        .ok_or_else(missing)?;
    Ok(req.redirect(&canonical(req, &row).await?))
}

async fn parent_view(req: &WebRequest<'_>, row: &Entity) -> Result<Value> {
    let repo = &req.app.repo;
    let actor = req.actor()?;
    let book = repo
        .visible_book(actor, row.book_id.ok_or_else(missing)?)
        .await?
        .ok_or_else(missing)?;
    Ok(entity_view(&book.entity, "", false))
}

async fn page_data(req: &WebRequest<'_>, page: &Page) -> Result<Value> {
    let (_, html) = ContentOptions::default().prepare(&page.html)?;
    page_view_data(req, page, html).await
}

async fn page_view_data(req: &WebRequest<'_>, page: &Page, html: String) -> Result<Value> {
    let book = parent_view(req, &page.entity).await?;
    let slug = book["slug"].as_str().unwrap_or_default();
    let mut view = page_view(page, slug, html);
    if let Some((path, url)) = req
        .app
        .repo
        .visible_mirror_source(req.actor()?, page.entity.key)
        .await?
    {
        view["mirror"] = json!({"path": path, "url": url});
    }
    super::m2::collaboration::entity_details(req, &page.entity, &mut view, !page.draft).await?;
    let chapter = match page.entity.chapter_id.filter(|&id| id != 0) {
        Some(id) => req.app.repo.visible_chapter(req.actor()?, id).await?,
        None => None,
    };
    view["chapter"] = Value::Null;
    view["has_chapter"] = json!(false);
    if let Some(chapter) = chapter {
        let mut ch = entity_view(&chapter.entity, slug, false);
        ch["book"] = book.clone();
        view["chapter"] = ch;
        view["has_chapter"] = json!(true);
    }
    view["parent"] = if view["chapter"].is_null() {
        book.clone()
    } else {
        view["chapter"].clone()
    };
    view["book"] = book;
    Ok(view)
}

pub(super) async fn rendered_page_data(req: &WebRequest<'_>, page: &Page) -> Result<Value> {
    let mut data = page_data(req, page).await?;
    if page.html.contains("{{@") {
        data["html"] = json!(
            PageIncludeParser::new(&req.app.repo, req.actor()?)
                .render(page)
                .await?
        );
    }
    data["page_nav"] = json!(page_headings(data["html"].as_str().unwrap_or_default()));
    Ok(data)
}

pub(super) fn meta_view(row: &EntityMeta) -> Value {
    let mut view = entity_view(
        &row.entity,
        row.book_slug.as_deref().unwrap_or_default(),
        row.draft,
    );
    view["excerpt"] = json!(row.excerpt);
    view
}

pub(super) fn meta_view_with_time(row: &EntityMeta, now: &jiff::ZonedDateTime, locale: &str) -> Value {
    let mut view = meta_view(row);
    fill_relative_times(&mut view, &row.entity, now, locale);
    view
}

async fn tree(req: &WebRequest<'_>, book: &Entity) -> Result<Vec<Value>> {
    let nodes = req
        .app
        .repo
        .visible_book_tree_meta(req.actor()?, book.key.id)
        .await?;
    let now = jiff::ZonedDateTime::now();
    let locale = if req.ctx.locale.is_empty() {
        "en"
    } else {
        req.ctx.locale.as_str()
    };
    let chapter_ids: std::collections::HashSet<_> = nodes
        .iter()
        .filter(|row| row.entity.key.kind == Chapter)
        .map(|row| row.entity.key.id)
        .collect();
    let mut nested = std::collections::HashMap::<u64, Vec<Value>>::new();
    let mut root = Vec::new();
    for row in &nodes {
        if row.entity.key.kind == PageKind
            && let Some(chapter) = row.entity.chapter_id.filter(|id| chapter_ids.contains(id))
        {
            nested
                .entry(chapter)
                .or_default()
                .push(meta_view_with_time(row, &now, locale));
        } else {
            root.push(row);
        }
    }
    Ok(root
        .into_iter()
        .map(|row| {
            let mut view = meta_view_with_time(row, &now, locale);
            if row.entity.key.kind == Chapter {
                view["visible_pages"] = json!(nested.remove(&row.entity.key.id).unwrap_or_default());
                view["book"] = entity_view(book, "", false);
            }
            view
        })
        .collect())
}

fn tag_sidebar(prefix: &str, model: &str, entity: &Value) -> Value {
    json!({
        "id":format!("builtin_{prefix}-show-tags"),
        "view":format!("{prefix}.parts.show-sidebar-section-tags"),
        "data":{(model):entity},
    })
}

fn sidebar(req: &WebRequest<'_>, location: &str, current: &Value, book: &Value, tree: &[Value]) -> Value {
    let (prefix, model) = match location {
        "pages-show" => ("pages", "page"),
        "chapters-show" => ("chapters", "chapter"),
        _ => ("books", "book"),
    };
    let mut left = vec![tag_sidebar(prefix, model, current)];
    match location {
        "pages-show" => {
            left.push(json!({"id":"builtin_pages-show-attachments","view":"pages.parts.show-sidebar-section-attachments","data":{"page":current}}));
            left.push(json!({"id":"builtin_pages-show-page-nav","view":"pages.parts.show-sidebar-section-page-nav","data":{"page_nav":current["page_nav"]}}));
        }
        "books-show" | "chapters-show" => {
            left.push(json!({"id":format!("builtin_{location}-search-form"),"view":"entities.search-form","data":{"label":super::m4c_themes::translate(req, if location == "books-show" { "entities.books_search_this" } else { "entities.chapters_search_this" })}}));
        }
        _ => {}
    }
    if location != "books-show" {
        let mut book_tree =
            json!({"view":"entities.book-tree","data":{"current":current,"book":book,"book_tree":tree}});
        book_tree["id"] = json!(format!("builtin_{location}-book-tree"));
        left.push(book_tree);
    }
    json!({
        format!("{location}:left"): left,
        format!("{location}:right"): [
            {"id":format!("builtin_{location}-actions"),"view":format!("{prefix}.parts.show-sidebar-section-actions"), "data":{"watch_options":current["watch_options"]}},
        ]
    })
}

fn add_reference_details(data: &mut Value, kind: EntityType, count: i64) {
    let key = format!("{}-show:right", bucket(kind));
    let entity = model(kind);
    let watch_options = data.get("watch_options").cloned().unwrap_or(Value::Null);
    let mut details = json!({"reference_count":count,"watch_options":watch_options});
    details[entity] = data[entity].clone();
    if matches!(kind, PageKind | Chapter) {
        details["book"] = data["book"].clone();
    }
    let block = json!({
        "id":format!("builtin_{}-show-details", bucket(kind)),
        "view":format!("{}.parts.show-sidebar-section-details", bucket(kind)),
        "data":details,
    });
    if data["view_blocks"].is_null() {
        data["view_blocks"] = json!({});
    }
    let right = &mut data["view_blocks"][key];
    if let Some(blocks) = right.as_array_mut() {
        blocks.push(block);
    } else {
        *right = json!([block]);
    }
}

pub(super) fn list_sort(ty: &str) -> Value {
    const ENTITY_COLUMNS: &[&str] = &["name", "created_at", "updated_at"];
    let columns = sort_columns(ty);
    let columns = if columns.is_empty() {
        ENTITY_COLUMNS
    } else {
        columns
    };
    let options: Map<String, Value> = columns
        .iter()
        .map(|&field| {
            let label = match field {
                "created_at" => "Created",
                "updated_at" => "Updated",
                "users_count" => "Assigned users",
                "permissions_count" => "Permissions",
                "last_activity_at" => "Last activity",
                "name" | "display_name" => "Name",
                "default" => "Default",
                "email" => "Email",
                "id" => "Number",
                "usages" => "Usages",
                "endpoint" => "Endpoint",
                _ => "Status",
            };
            (field.into(), json!(label))
        })
        .collect();
    let persisted = matches!(
        ty,
        "books" | "bookshelves" | "shelf_books" | "page_revisions" | "users" | "roles" | "webhooks" | "tags"
    );
    json!({"search":"","sort_control":{"type":ty,"sort":columns[0],"order":"asc","options":options,"use_query":!persisted}})
}

pub(super) fn preferred_sort(
    req: &WebRequest<'_>,
    kind: &str,
    fallback: &'static str,
    desc_default: bool,
) -> (&'static str, bool) {
    let pick = |query, pref: &str, options: &[&'static str]| {
        let valid = |value: &str| options.iter().copied().find(|&option| option == value);
        req.query.get(query).and_then(valid).or_else(|| {
            req.ctx
                .preferences
                .get(pref)
                .and_then(Value::as_str)
                .and_then(valid)
        })
    };
    let field = pick("sort", &format!("{kind}_sort"), sort_columns(kind)).unwrap_or(fallback);
    let descending = pick("order", &format!("{kind}_sort_order"), &["asc", "desc"])
        .map_or(desc_default, |order| order == "desc");
    (field, descending)
}

pub(super) fn preferred_list_options(kind: &str, field: &str, descending: bool) -> Value {
    let mut view = list_sort(kind);
    view["sort_control"]["sort"] = json!(field);
    view["sort_control"]["order"] = json!(if descending { "desc" } else { "asc" });
    view
}

fn sort_kind(kind: EntityType) -> &'static str {
    if kind == Shelf {
        "bookshelves"
    } else {
        bucket(kind)
    }
}

const PAGE_SIZE: u32 = 18;

async fn page_size_for(req: &WebRequest<'_>, kind: EntityType) -> Result<u32> {
    let key = match kind {
        Book => "lists-page-count-books",
        Shelf => "lists-page-count-shelves",
        PageKind => "lists-page-count-pages",
        Chapter => return Ok(PAGE_SIZE),
    };
    let count = SettingsRepo::new(&req.app.repo)
        .get_integer(key, i64::from(PAGE_SIZE), 1, 1000)
        .await?;
    Ok(u32::try_from(count).unwrap_or(PAGE_SIZE))
}

fn page_number(req: &WebRequest<'_>) -> u64 {
    req.query
        .text("page")
        .parse::<u64>()
        .unwrap_or(1)
        .clamp(1, 1_000_000)
}

fn sort(req: &WebRequest<'_>, kind: EntityType) -> (ListingSort, bool, &'static str) {
    let (field, descending) = if matches!(kind, Shelf | Book) {
        preferred_sort(req, sort_kind(kind), "name", false)
    } else {
        let field = match req.query.text("sort") {
            "updated_at" => "updated_at",
            "created_at" => "created_at",
            "name" => "name",
            _ if kind == PageKind => "updated_at",
            _ => "name",
        };
        let descending = match req.query.text("order") {
            "asc" => false,
            "desc" => true,
            _ => kind == PageKind,
        };
        (field, descending)
    };
    let column = match field {
        "updated_at" => ListingSort::Updated,
        "created_at" => ListingSort::Created,
        _ => ListingSort::Name,
    };
    (column, descending, field)
}

fn listing_options(req: &WebRequest<'_>, kind: EntityType) -> Value {
    let (_, descending, field) = sort(req, kind);
    preferred_list_options(sort_kind(kind), field, descending)
}

fn pagination(req: &WebRequest<'_>, more: bool) -> Value {
    let current = page_number(req);
    if current == 1 && !more {
        return json!({});
    }
    let path = req
        .ctx
        .current_url
        .split('?')
        .next()
        .unwrap_or("/")
        .strip_prefix(req.app.mount())
        .unwrap_or("/");
    let link = |page: u64| {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        for key in ["sort", "order", "view"] {
            if let Some(value) = req.query.get(key) {
                query.append_pair(key, value);
            }
        }
        query.append_pair("page", &page.to_string());
        format!("{path}?{}", query.finish())
    };
    json!({"links":[{"label":current,"active":true}],
           "previous":(current > 1).then(|| link(current - 1)),
           "next":more.then(|| link(current + 1))})
}

async fn listed(req: &WebRequest<'_>, kind: EntityType) -> Result<(Vec<Value>, Value)> {
    let (column, descending, _) = sort(req, kind);
    let page_size = page_size_for(req, kind).await?;
    let rows = req
        .app
        .repo
        .visible_entities_page(
            req.actor()?,
            kind,
            (column, descending),
            page_size + 1,
            (page_number(req) - 1) * u64::from(page_size),
        )
        .await?;
    let pager = pagination(req, rows.len() > page_size as usize);
    let shown = &rows[..rows.len().min(page_size as usize)];
    let now = jiff::ZonedDateTime::now();
    let mut values: Vec<Value> = shown
        .iter()
        .map(|row| meta_view_with_time(row, &now, &req.ctx.locale))
        .collect();
    let keys: Vec<EntityKey> = shown.iter().map(|row| row.entity.key).collect();
    attach_covers(&req.app.repo, &mut values, &keys).await?;
    Ok((values, pager))
}

async fn available_books(req: &WebRequest<'_>, attached: &[Value]) -> Result<Vec<Value>> {
    let attached: std::collections::HashSet<_> =
        attached.iter().filter_map(|row| row["id"].as_u64()).collect();
    let mut books = req.app.repo.list_visible_entities(req.actor()?, Book).await?;
    books.sort_by_cached_key(|book| book.name.to_lowercase());
    Ok(books
        .iter()
        .filter(|book| !attached.contains(&book.key.id))
        .map(|book| entity_view(book, "", false))
        .collect())
}

pub(super) fn relative_activity_time(
    time: time::OffsetDateTime,
    now: &jiff::ZonedDateTime,
    locale: &str,
) -> Option<String> {
    use laravel_rust_format_core::carbon::{Locale, Relative, diff_for_humans_in};
    let date = jiff::Timestamp::new(time.unix_timestamp(), time.nanosecond() as i32).ok()?;
    diff_for_humans_in(Locale::new(locale), date, Relative::Now(now.clone())).ok()
}

async fn activity_block(req: &WebRequest<'_>, scope: Option<EntityKey>) -> Result<Vec<Value>> {
    let repo = &req.app.repo;
    let mut rows = ViewBlockContent::new(repo, req.actor()?).activity(scope).await?;
    rows.dedup_by(|a, b| {
        a.event.event == b.event.event && a.event.target.entity.key == b.event.target.entity.key
    });
    let now = jiff::ZonedDateTime::now();
    let mut author_ids: Vec<u32> = rows
        .iter()
        .filter_map(|row| row.author_id.and_then(|id| u32::try_from(id).ok()))
        .collect();
    author_ids.sort_unstable();
    author_ids.dedup();
    let profiles = repo.user_profiles_by_ids(&author_ids).await?;
    let mut activity = Vec::new();
    for row in rows {
        let user = row
            .author_id
            .and_then(|id| u32::try_from(id).ok())
            .and_then(|id| profiles.get(&id))
            .map(|info| {
                json!({
                    "id": info.id,
                    "name": info.name,
                    "slug": info.slug,
                    "profile_url": format!("/user/{}", part(&info.slug)),
                    "avatar_url": info.avatar_path.as_deref().unwrap_or("/user_avatar.png"),
                })
            });
        let row = row.event;
        activity.push(json!({
            "user":user, "loggable":meta_view_with_time(&row.target, &now, &req.ctx.locale), "event":row.event,
            "created_at_absolute":row.happened_at.map(|time|time.to_string()),
            "created_at_relative":row.happened_at.and_then(|time| relative_activity_time(time, &now, &req.ctx.locale)),
        }));
    }
    Ok(activity)
}

async fn home_blocks(req: &WebRequest<'_>, is_default: bool) -> Result<Value> {
    let (location, prefix) = if is_default {
        ("home-default", "default-card")
    } else {
        ("home-non-default", "configured-section")
    };
    let repo = &req.app.repo;
    let actor = req.actor()?;
    let content = ViewBlockContent::new(repo, actor);
    let mut blocks = Map::new();
    for (position, ids) in super::m4c_themes::resolved_layout(req, location) {
        if position == "unused" {
            continue;
        }
        let mut projected = Vec::new();
        for id in ids {
            let Some(name) = id.strip_prefix("builtin_home-") else {
                continue;
            };
            let (suffix, data) = match name {
                "recent-drafts" => (
                    name,
                    json!({"draft_pages":content.recent_drafts().await?.iter().map(meta_view).collect::<Vec<_>>()}),
                ),
                "top-favourites" => {
                    let favourites = if actor.is_guest() {
                        Vec::new()
                    } else {
                        Favourites::new(repo).list(actor, 0).await?
                    };
                    (
                        name,
                        json!({"favourites":favourites.iter().take(6).map(meta_view).collect::<Vec<_>>()}),
                    )
                }
                "recently-viewed-or-recent-books" => {
                    let recents = if actor.is_guest() {
                        repo.visible_entities_page(actor, Book, (ListingSort::Created, true), 10, 0)
                            .await?
                    } else {
                        content.recently_viewed(None, 10).await?
                    };
                    (
                        name,
                        json!({"recents":recents.iter().map(meta_view).collect::<Vec<_>>()}),
                    )
                }
                "recently-updated-pages" => {
                    let updated = repo
                        .visible_entities_page(actor, PageKind, (ListingSort::Updated, true), 8, 0)
                        .await?;
                    (
                        name,
                        json!({"recently_updated_pages":updated.iter().map(meta_view).collect::<Vec<_>>()}),
                    )
                }
                "recent-activity" => (name, json!({"activity":activity_block(req, None).await?})),
                "actions" => (name, json!({})),
                _ => continue,
            };
            projected.push(json!({"id":id,"view":format!("home.parts.{prefix}-{suffix}"),"data":data}));
        }
        blocks.insert(format!("{location}:{position}"), json!(projected));
    }
    Ok(Value::Object(blocks))
}

async fn home(req: &mut WebRequest<'_>) -> Result<Response> {
    if req.app.uses_v2_shell() {
        return home_v2(req).await;
    }
    match req.ctx.settings.get("app-homepage-type").and_then(Value::as_str) {
        Some("books") => index(req, Book, true).await,
        Some("bookshelves") => index(req, Shelf, true).await,
        Some("page") => {
            let id = req
                .ctx
                .settings
                .get("app-homepage")
                .and_then(|value| {
                    value
                        .as_u64()
                        .or_else(|| value.as_str()?.split(':').next()?.parse().ok())
                })
                .ok_or_else(missing)?;
            let page = req
                .app
                .repo
                .visible_page(req.actor()?, id)
                .await?
                .filter(|page| !page.draft)
                .ok_or_else(missing)?;
            if req
                .app
                .repo
                .visible_graph_entity(req.actor()?, page.entity.key)
                .await?
                .is_none()
            {
                return Err(missing());
            }
            req.render("home.specific-page",json!({"custom_homepage":rendered_page_data(req,&page).await?,"home_view":"page","view_blocks":home_blocks(req,false).await?})).await
        }
        _ => {
            req.render(
                "home.default",
                json!({"view_blocks":home_blocks(req,true).await?}),
            )
            .await
        }
    }
}

async fn index(req: &mut WebRequest<'_>, kind: EntityType, home: bool) -> Result<Response> {
    let ty = bucket(kind);
    let preference_type = if kind == Shelf { "bookshelves" } else { ty };
    let list_view = req
        .query
        .get("view")
        .or_else(|| {
            req.ctx
                .preferences
                .get(&format!("{preference_type}_view_type"))
                .and_then(Value::as_str)
        })
        .unwrap_or("list")
        .to_owned();
    if req.app.uses_v2_shell() {
        let initial_tab = if kind == Shelf { "shelves" } else { "books" };
        let initial_view = if req.query.get("view") == Some("grid") {
            "grid"
        } else {
            "table"
        };
        let path = if home {
            "/"
        } else if kind == Shelf {
            "/shelves"
        } else {
            "/books"
        };
        return render_v2_library(req, path, home, initial_tab, initial_view).await;
    }
    let (values, pager) = listed(req, kind).await?;
    let view_blocks = if home {
        home_blocks(req, false).await?
    } else {
        let actor = req.actor()?;
        let repo = &req.app.repo;
        let now = jiff::ZonedDateTime::now();
        let recents_rows = ViewBlockContent::new(repo, actor)
            .recently_viewed(Some(kind), 4)
            .await?;
        let new_rows = repo
            .visible_entities_page(actor, kind, (ListingSort::Created, true), 4, 0)
            .await?;
        let popular_page = SearchRunner::new(repo, actor)
            .popular(&SearchOptions::parse("", !actor.is_guest()).for_types(&[kind]))
            .await?;
        let mut recents: Vec<Value> = recents_rows
            .iter()
            .map(|row| meta_view_with_time(row, &now, &req.ctx.locale))
            .collect();
        let recents_keys: Vec<EntityKey> = recents_rows.iter().map(|r| r.entity.key).collect();
        attach_covers(repo, &mut recents, &recents_keys).await?;
        let mut new_views: Vec<Value> = new_rows
            .iter()
            .map(|row| meta_view_with_time(row, &now, &req.ctx.locale))
            .collect();
        let new_keys: Vec<EntityKey> = new_rows.iter().map(|r| r.entity.key).collect();
        attach_covers(repo, &mut new_views, &new_keys).await?;
        let popular_slice = &popular_page.results[..popular_page.results.len().min(4)];
        let mut popular_views: Vec<Value> = popular_slice
            .iter()
            .map(|row| {
                let mut v = entity_view(&row.entity, row.book_slug.as_deref().unwrap_or_default(), false);
                v["excerpt"] = json!(row.excerpt);
                fill_relative_times(&mut v, &row.entity, &now, &req.ctx.locale);
                v
            })
            .collect();
        let pop_keys: Vec<EntityKey> = popular_slice.iter().map(|r| r.entity.key).collect();
        attach_covers(repo, &mut popular_views, &pop_keys).await?;
        json!({
            format!("{ty}-index:right"): [{"id":format!("builtin_{ty}-index-actions"),"view":format!("{ty}.parts.index-sidebar-section-actions")}],
            format!("{ty}-index:left"): [
                {"id":format!("builtin_{ty}-index-recents"),"view":format!("{ty}.parts.index-sidebar-section-recents"),
                    "data":{"recents":recents}},
                {"id":format!("builtin_{ty}-index-popular"),"view":format!("{ty}.parts.index-sidebar-section-popular"),
                    "data":{"popular":popular_views}},
                {"id":format!("builtin_{ty}-index-new"),"view":format!("{ty}.parts.index-sidebar-section-new"),
                    "data":{"new":new_views}},
            ],
        })
    };
    let page_title = if home {
        Value::Null
    } else if kind == Shelf {
        json!("Shelves")
    } else {
        json!("Books")
    };
    let mut payload = json!({ty:values,format!("{ty}_pagination"):pager,"view":list_view,"list_options":listing_options(req,kind),"home_view":preference_type,"view_blocks":view_blocks});
    if !page_title.is_null() {
        payload["page_title"] = page_title;
    }
    req.render(
        &if home {
            format!("home.{ty}")
        } else {
            format!("{ty}.index")
        },
        payload,
    )
    .await
}

async fn create_container(
    req: &mut WebRequest<'_>,
    kind: EntityType,
    parent: Option<&Entity>,
) -> Result<Response> {
    let actor = req.actor()?;
    let repo = &req.app.repo;
    match kind {
        Shelf
            if !(actor.has(Permission::BookshelfCreateAll) || actor.has(Permission::BookshelfCreateOwn)) =>
        {
            return Err(forbidden());
        }
        Book if !(actor.has(Permission::BookCreateAll) || actor.has(Permission::BookCreateOwn)) => {
            return Err(forbidden());
        }
        Book if parent.is_some() => require(req, parent.ok_or_else(missing)?, Permission::Update).await?,
        Chapter => require(req, parent.ok_or_else(missing)?, Permission::ChapterCreate).await?,
        _ => {}
    }
    if get(req) {
        return req.render(
            &format!("{}.create", bucket(kind)),
            match kind {
                Shelf => json!({"books":available_books(req, &[]).await?,"page_title":"Create New Shelf"}),
                Book => json!({"bookshelf":parent.map(|s| entity_view(s, "", false)),"page_title":"Create New Book"}),
                Chapter => json!({"book":parent.map(|s| entity_view(s, "", false)),"page_title":"Create New Chapter"}),
                PageKind => return Err(missing()),
            },
        ).await;
    }
    if req.method != Method::POST {
        return Err(method_not_allowed());
    }
    let prepared_cover = if matches!(kind, Shelf | Book)
        && let Some((name, bytes)) = super::admin::take_uploaded_bytes(req, "image").await?
    {
        let images = oxshelf_core::media::ImageService::new(&req.app.repo, &req.app.media_storage);
        match images.prepare_cover(&name, bytes).await {
            Ok(prepared) => Some(prepared),
            Err(DomainError::Invalid(message)) => {
                let target = match (kind, parent) {
                    (Shelf, _) => "/create-shelf".to_owned(),
                    (Book, Some(shelf)) => format!("{}/create-book", url(shelf, "", false)),
                    (Book, None) => "/create-book".to_owned(),
                    _ => "/".to_owned(),
                };
                return Ok(req.validation(&target, "image", message, &["name", "description_html"]));
            }
            Err(err) => return Err(err.into()),
        }
    } else {
        None
    };
    let actor = req.actor()?;
    let data = container_input(req)?;
    let row = match kind {
        Shelf => {
            let books = book_ids(&req.form)?;
            repo.create_shelf_with_books_and_cover(
                actor,
                &req.app.media_storage,
                &data,
                &books,
                prepared_cover,
            )
            .await?
            .entity
        }
        Book => {
            repo.create_book_with_cover(
                actor,
                &req.app.media_storage,
                &data,
                parent.map(|shelf| shelf.key.id),
                prepared_cover,
            )
            .await?
            .entity
        }
        Chapter => {
            repo.create_chapter(actor, parent.ok_or_else(missing)?.key.id, &data)
                .await?
                .entity
        }
        PageKind => return Err(missing()),
    };
    req.flash("success", "Created successfully.");
    Ok(req.redirect(&url(&row, parent.map_or("", |row| &row.slug), false)))
}

fn book_ids(fields: &Fields) -> Result<Vec<u64>> {
    fields
        .text("books")
        .split(',')
        .filter(|s| !s.is_empty())
        .map(number)
        .collect()
}

async fn show_container(
    req: &mut WebRequest<'_>,
    row: &Entity,
    parent: Option<&Entity>,
    action: &[&str],
) -> Result<Response> {
    let repo = &req.app.repo;
    let kind = row.key.kind;
    let slug = parent.map_or("", |entity| entity.slug.as_str());
    let path = url(row, slug, false);
    let prefix = bucket(kind);
    match action {
        [] if req.method == Method::PUT => {
            require(req, row, Permission::Update).await?;
            let image_upload = if matches!(kind, Shelf | Book) {
                super::admin::take_uploaded_bytes(req, "image").await?
            } else {
                None
            };
            let image_reset = matches!(kind, Shelf | Book) && checked(req.form.text("image_reset"));
            let prepared_cover = if let Some((name, bytes)) = image_upload {
                let images = oxshelf_core::media::ImageService::new(&req.app.repo, &req.app.media_storage);
                match images.prepare_cover(&name, bytes).await {
                    Ok(prepared) => Some(prepared),
                    Err(DomainError::Invalid(message)) => {
                        return Ok(req.validation(
                            &format!("{path}/edit"),
                            "image",
                            message,
                            &["name", "description_html"],
                        ));
                    }
                    Err(err) => return Err(err.into()),
                }
            } else {
                None
            };
            let books = if kind == Shelf && req.form.get("books").is_some() {
                Some(book_ids(&req.form)?)
            } else {
                None
            };
            let cover_update = if let Some(prepared) = prepared_cover {
                FieldUpdate::Set(Some(prepared))
            } else if image_reset {
                FieldUpdate::Set(None)
            } else {
                FieldUpdate::Keep
            };
            let input = container_input(req)?;
            let updated = if matches!(kind, Shelf | Book) {
                repo.update_container_with_cover(
                    req.actor()?,
                    &req.app.media_storage,
                    row.key,
                    &input,
                    books.as_deref(),
                    cover_update,
                )
                .await?
            } else {
                repo.update_container(req.actor()?, row.key, &input).await?
            };
            req.flash("success", "Saved successfully.");
            return Ok(req.redirect(&url(&updated, slug, false)));
        }
        [] if req.method == Method::DELETE => {
            TrashCan::new(repo).soft_destroy(req.actor()?, row.key).await?;
            req.flash("success", "Deleted successfully.");
            return Ok(req.redirect(&match kind {
                Shelf => "/shelves".into(),
                Book => "/books".into(),
                _ => book_url(slug),
            }));
        }
        ["permissions"] => return permissions(req, row, path).await,
        ["copy"] if matches!(kind, Book | Chapter) => return copy_form(req, row, &path).await,
        ["convert-to-shelf"] if kind == Book && req.method == Method::POST => {
            let shelf = repo
                .convert_book_to_shelf(req.actor()?, row.key.id, &req.app.media_storage)
                .await?;
            return Ok(req.redirect(&url(&shelf, "", false)));
        }
        ["convert-to-book"] if kind == Chapter && req.method == Method::POST => {
            let book = repo.convert_chapter_to_book(req.actor()?, row.key.id).await?;
            return Ok(req.redirect(&url(&book, "", false)));
        }
        ["convert-to-book" | "convert-to-shelf"] => return Err(method_not_allowed()),
        ["move"] if kind == Chapter => return move_form(req, row, path).await,
        ["copy-permissions"] if kind == Shelf && req.method == Method::POST => {
            PermissionsUpdater::new(repo)
                .copy_shelf_permissions_to_books(req.actor()?, row.key.id)
                .await?;
            req.flash("success", "Book permissions updated.");
            return Ok(req.redirect(&path));
        }
        [] | ["edit" | "delete"] if get(req) => {}
        [] | ["edit" | "delete" | "copy-permissions"] => return Err(method_not_allowed()),
        _ => return Err(missing()),
    }
    match action {
        ["edit"] => require(req, row, Permission::Update).await?,
        ["delete"] => require(req, row, Permission::Delete).await?,
        _ => {}
    }
    project_access(req, row).await?;
    if action.is_empty() && req.method == Method::GET {
        if kind == Shelf {
            req.session.context_bookshelf_id = Some(row.key.id);
        } else if kind == Book
            && let Some(shelf) = req.query.get("shelf").and_then(|id| id.parse().ok())
        {
            req.session.context_bookshelf_id = Some(shelf);
        }
    }
    let actor = req.actor()?;
    let mirror = repo.visible_mirror_source(actor, row.key).await?;
    let mut list_options = list_sort(prefix);
    let mut data = match kind {
        Shelf => {
            let shelf = repo.visible_shelf(actor, row.key.id).await?.ok_or_else(missing)?;
            let (field, descending) = preferred_sort(req, "shelf_books", "default", false);
            list_options = preferred_list_options("shelf_books", field, descending);
            let mut books = repo.shelf_books_meta(actor, row.key.id).await?;
            match field {
                "created_at" => books.sort_by_key(|row| row.entity.created_at),
                "updated_at" => books.sort_by_key(|row| row.entity.updated_at),
                "name" => books.sort_by_cached_key(|row| row.entity.name.to_lowercase()),
                _ => {}
            }
            if descending {
                books.reverse();
            }
            let now = jiff::ZonedDateTime::now();
            let mut book_views: Vec<_> = books
                .iter()
                .map(|b| meta_view_with_time(b, &now, &req.ctx.locale))
                .collect();
            let book_keys: Vec<EntityKey> = books.iter().map(|b| b.entity.key).collect();
            attach_covers(repo, &mut book_views, &book_keys).await?;
            let mut view = container_view(req, row, "", &shelf.data).await?;
            attach_covers(repo, std::slice::from_mut(&mut view), &[row.key]).await?;
            super::m2::collaboration::entity_details(req, row, &mut view, action.is_empty()).await?;
            view["visible_books"] = json!(book_views);
            let available = if action == ["edit"] {
                available_books(req, &book_views).await?
            } else {
                Vec::new()
            };
            json!({"shelf":view,"books":available,"sorted_visible_shelf_books":book_views,
            "view_blocks":{
                "shelves-show:left":[tag_sidebar("shelves", "shelf", &view)],
                "shelves-show:right":[{"id":"builtin_shelves-show-actions","view":"shelves.parts.show-sidebar-section-actions","data":{"shelf":view}}],
            }})
        }
        Book => {
            let book = repo.visible_book(actor, row.key.id).await?.ok_or_else(missing)?;
            let mut view = container_view(req, row, "", &book.data).await?;
            attach_covers(repo, std::slice::from_mut(&mut view), &[row.key]).await?;
            super::m2::collaboration::entity_details(req, row, &mut view, action.is_empty()).await?;
            view["mirrored"] = json!(mirror.is_some());
            let children = if action.is_empty() {
                tree(req, row).await?
            } else {
                Vec::new()
            };
            json!({"book":view,"current":view,"book_children":children,"view_blocks":sidebar(req,"books-show",&view,&view,&children)})
        }
        Chapter => {
            let chapter = repo
                .visible_chapter(actor, row.key.id)
                .await?
                .ok_or_else(missing)?;
            let parent = parent.ok_or_else(missing)?;
            let book = parent_view(req, row).await?;
            let mut view = container_view(req, row, slug, &chapter.data).await?;
            super::m2::collaboration::entity_details(req, row, &mut view, action.is_empty()).await?;
            view["book"] = book.clone();
            view["mirrored"] = json!(mirror.is_some());
            let children = if action.is_empty() {
                tree(req, parent).await?
            } else {
                Vec::new()
            };
            let pages = children
                .iter()
                .find(|child| child["type"] == "chapter" && child["id"] == row.key.id)
                .and_then(|child| child.get("visible_pages"))
                .cloned()
                .unwrap_or(json!([]));
            json!({"chapter":view,"current":view,"book":book,"pages":pages,"view_blocks":sidebar(req,"chapters-show",&view,&book,&children)})
        }
        PageKind => return Err(missing()),
    };
    let entity_label = match kind {
        Shelf => "Shelf",
        Book => "Book",
        Chapter => "Chapter",
        PageKind => "Page",
    };
    data["page_title"] = json!(match action {
        ["edit"] => format!("Edit {entity_label} {}", row.name),
        ["delete"] => format!("Delete {entity_label} {}", row.name),
        _ => row.name.clone(),
    });
    data["watch_options"] = data[model(kind)]["watch_options"].clone();
    let shelf_view = req
        .query
        .get("view")
        .or_else(|| {
            req.ctx
                .preferences
                .get("bookshelf_view_type")
                .and_then(Value::as_str)
        })
        .unwrap_or("grid");
    data["view"] = json!(if kind == Shelf { shelf_view } else { "list" });
    data["list_options"] = list_options;
    if action.is_empty() {
        let count = ReferenceStore::new(repo).incoming_count(actor, row.key).await?;
        add_reference_details(&mut data, kind, count);
        if matches!(kind, Shelf | Book) {
            let blocks = data["view_blocks"][format!("{prefix}-show:left")].as_array_mut();
            if let Some(blocks) = blocks {
                blocks.push(json!({"id":format!("builtin_{prefix}-show-activity"),
                    "view":format!("{prefix}.parts.show-sidebar-section-activity"),
                    "data":{"activity":activity_block(req,Some(row.key)).await?}}));
                if kind == Book {
                    let shelves = ViewBlockContent::new(repo, actor)
                        .book_shelves(row.key.id)
                        .await?;
                    blocks.push(json!({"id":"builtin_books-show-shelves","view":"books.parts.show-sidebar-section-shelves",
                        "data":{"shelves":shelves.iter().map(meta_view).collect::<Vec<_>>()}}));
                }
            }
        }
    }
    if action.is_empty() && req.method == Method::GET {
        SearchRunner::new(repo, req.actor()?).record_view(row.key).await?;
    }
    if action.is_empty() && req.app.uses_v2_shell() {
        return render_v2_container(req, kind, row, parent, &path, &data).await;
    }
    req.render(
        &format!("{prefix}.{}", action.first().copied().unwrap_or("show")),
        data,
    )
    .await
}

async fn copy_form(req: &mut WebRequest<'_>, row: &Entity, path: &str) -> Result<Response> {
    let kind = row.key.kind;
    if get(req) {
        let item = match kind {
            Book => entity_view(row, "", false),
            Chapter => {
                let book = parent_view(req, row).await?;
                let mut chapter = entity_view(row, book["slug"].as_str().unwrap_or_default(), false);
                chapter["book"] = book;
                chapter
            }
            PageKind => {
                let page = req
                    .app
                    .repo
                    .visible_page(req.actor()?, row.key.id)
                    .await?
                    .ok_or_else(missing)?;
                page_data(req, &page).await?
            }
            _ => return Err(missing()),
        };
        return req
            .render(
                &format!("{}.copy", bucket(kind)),
                json!({model(kind):item,"page_title":format!("Copy {}", row.name)}),
            )
            .await;
    }
    if req.method != Method::POST {
        return Err(method_not_allowed());
    }
    for field in ["name", "entity_selection"] {
        if req.form.0.iter().filter(|(name, _)| name == field).count() > 1
            || req
                .form
                .0
                .iter()
                .any(|(name, _)| name.starts_with(&format!("{field}[")))
            || req.json_body.as_ref().is_some_and(|body| {
                !body.is_object()
                    || body
                        .get(field)
                        .is_some_and(|value| !value.is_null() && !value.is_string())
            })
        {
            return Err(Failure::Invalid("Invalid copy form value."));
        }
    }
    let actor = req.actor()?;
    let name = match req.form.text("name").trim() {
        "" => row.name.as_str(),
        name => name,
    };
    let form_url = format!("{path}/copy");
    if name.chars().count() > 191 || name.chars().any(char::is_control) {
        return Ok(req.validation(
            &form_url,
            "name",
            "Enter a name of at most 191 characters.",
            &["name"],
        ));
    }
    let selection = req.form.text("entity_selection").trim();
    let destination = if kind == Book {
        selection.is_empty().then_some((None, None))
    } else if selection.is_empty() {
        Some((row.book_id, row.chapter_id.filter(|id| *id != 0)))
    } else if let Some((ty, id)) = selection.split_once(':')
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(id) = id.parse::<u64>()
        && id != 0
    {
        match ty {
            "book" => req
                .app
                .repo
                .visible_entity(actor, EntityKey::new(id, Book))
                .await?
                .map(|_| (Some(id), None)),
            "chapter" if kind == PageKind => req
                .app
                .repo
                .visible_chapter(actor, id)
                .await?
                .and_then(|chapter| chapter.entity.book_id.map(|book| (Some(book), Some(id)))),
            _ => None,
        }
    } else {
        None
    };
    let Some((book_id, chapter_id)) = destination else {
        return Ok(req.validation(
            &form_url,
            "entity_selection",
            "The selected destination was not found.",
            &["name"],
        ));
    };
    let copied = req
        .app
        .repo
        .copy_entity(
            actor,
            row.key,
            &CopyInput {
                name,
                book_id,
                chapter_id,
            },
            &ReferenceUpdater::from_config(&req.app.config),
        )
        .await?;
    req.flash(
        "success",
        match kind {
            Book => "Book successfully copied",
            Chapter => "Chapter successfully copied",
            _ => "Page successfully copied",
        },
    );
    Ok(req.redirect(&canonical(req, &copied).await?))
}

async fn move_form(req: &mut WebRequest<'_>, row: &Entity, path: String) -> Result<Response> {
    let actor = req.actor()?;
    if req.method == Method::PUT {
        let selection = req.form.text("entity_selection");
        if selection.is_empty() {
            return Ok(req.redirect(&path));
        }
        let (kind, id) = selection
            .split_once(':')
            .ok_or(Failure::Invalid("Invalid destination."))?;
        let id = number(id)?;
        let (book, chapter) = match kind {
            "book" => (id, None),
            "chapter" if row.key.kind == PageKind => {
                let chapter = req
                    .app
                    .repo
                    .visible_chapter(actor, id)
                    .await?
                    .ok_or_else(missing)?;
                (chapter.entity.book_id.ok_or_else(missing)?, Some(id))
            }
            _ => return Err(Failure::Invalid("Invalid destination.")),
        };
        let moved = req.app.repo.move_entity(actor, row.key, book, chapter).await?;
        return Ok(req.redirect(&canonical(req, &moved).await?));
    }
    if !get(req) {
        return Err(method_not_allowed());
    }
    require(req, row, Permission::Update).await?;
    require(req, row, Permission::Delete).await?;
    let item = if row.key.kind == PageKind {
        let page = req
            .app
            .repo
            .visible_page(req.actor()?, row.key.id)
            .await?
            .ok_or_else(missing)?;
        page_data(req, &page).await?
    } else {
        let book = parent_view(req, row).await?;
        let mut item = entity_view(row, book["slug"].as_str().unwrap_or_default(), false);
        item["book"] = book;
        item
    };
    let ty = model(row.key.kind);
    req.render(
        &format!("{}.move", bucket(row.key.kind)),
        json!({ty:item,"page_title":row.name}),
    )
    .await
}

fn requested_page_parent(req: &WebRequest<'_>) -> Result<Option<u64>> {
    req.form
        .get("parent_page")
        .or_else(|| req.query.get("parent_page"))
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .parse::<u64>()
                .map_err(|_| Failure::Invalid("Invalid parent page"))
        })
        .transpose()
}

async fn create_page(
    req: &mut WebRequest<'_>,
    book: &Entity,
    chapter: Option<&Entity>,
    guest: bool,
) -> Result<Response> {
    let actor = req.actor()?;
    let parent = chapter.unwrap_or(book);
    let repo = &req.app.repo;
    require(req, parent, Permission::PageCreate).await?;
    let page_parent = requested_page_parent(req)?;
    let chapter_id = chapter.map(|e| e.key.id);
    if req.method == Method::POST {
        let input = input(req)?;
        if guest && !actor.is_guest() && page_parent.is_some() {
            return Err(forbidden());
        }
        if !guest {
            let switch = req
                .form
                .get("switch_editor")
                .filter(|value| {
                    matches!(
                        *value,
                        "markdown" | "markdown-clean" | "markdown-stable" | "wysiwyg" | "wysiwyg2024"
                    )
                })
                .filter(|_| actor.has(Permission::EditorChange));
            if checked(req.form.text("save_draft")) || switch.is_some() {
                let page = if let Some(id) = page_parent {
                    repo.create_sub_page(actor, (book.key.id, chapter_id), id, &input, true)
                        .await?
                } else {
                    repo.create_draft_page_with_input(actor, book.key.id, chapter_id, &input)
                        .await?
                };
                let mut target = url(&page.entity, &book.slug, true);
                let bootstrap = req
                    .form
                    .get("_v2_editor")
                    .filter(|value| Editor::parse(value).is_some() && actor.has(Permission::EditorChange));
                if let Some(editor) = switch.or(bootstrap) {
                    target.push_str("?editor=");
                    target.push_str(editor);
                }
                return Ok(req.redirect(&target));
            }
        }
        let page = if let Some(id) = page_parent {
            repo.create_sub_page(actor, (book.key.id, chapter_id), id, &input, false)
                .await?
        } else if guest {
            repo.create_guest_page(actor, book.key.id, chapter_id, &input)
                .await?
        } else {
            repo.create_page(actor, book.key.id, chapter_id, &input).await?
        };
        let path = url(&page.entity, &book.slug, false);
        return Ok(req.redirect(&if guest { format!("{path}/edit") } else { path }));
    }
    if guest || !get(req) {
        return Err(method_not_allowed());
    }
    if let Some(id) = page_parent {
        let target = repo
            .visible_graph_entity(actor, EntityKey::new(id, PageKind))
            .await?
            .filter(|entity| {
                entity.book_id == Some(book.key.id) && entity.chapter_id.filter(|id| *id != 0) == chapter_id
            })
            .ok_or(Failure::Invalid(
                "Parent must be a visible page in the same book and chapter",
            ))?;
        require(req, &target, Permission::PageUpdate).await?;
        let ancestors = repo
            .page_ancestors(actor, target.key.id)
            .await?
            .ok_or_else(missing)?;
        if ancestors.len() >= usize::from(oxshelf_core::knowledge_graph::MAX_SUBPAGE_DEPTH) {
            return Err(Failure::Invalid("Maximum sub-page depth is 16"));
        }
    }
    let mut parent_view = entity_view(parent, &book.slug, false);
    let book_view = entity_view(book, "", false);
    if chapter.is_some() {
        parent_view["book"] = book_view.clone();
    }
    if actor.is_guest() {
        return req
            .render(
                "pages.guest-create",
                json!({"parent":parent_view,"parent_page":page_parent,"page_title":"New Page"}),
            )
            .await;
    }
    let (html, markdown) = repo
        .page_template(actor, book.key.id, chapter.map(|row| row.key.id))
        .await?;
    let (editor, requested) = editor(req, "", None);
    let (html, markdown) = editor.content(html, markdown, requested)?;
    let editor = editor.as_str();
    let path = format!("{}/create-page", url(parent, &book.slug, false));
    let mut shell = editor_shell(book, chapter_id);
    shell.page_title = "New Page".into();
    shell.screen = super::inertia::V2Screen::CreatePage(json!({
        "action": req.app.location(&path),
        // The read-only page may be reached through a cross-site link.
        // Only a same-origin or address-bar navigation starts a draft automatically.
        "auto_start": req.headers.get("sec-fetch-site").and_then(|value| value.to_str().ok())
            .is_some_and(|site| matches!(site, "same-origin" | "none")),
        "parent_page": page_parent.unwrap_or_default(),
        "editor": editor,
        "html": html,
        "markdown": markdown,
        "cancel_url": req.app.location(&url(parent, &book.slug, false)),
    }));
    super::inertia::render_shell(req, &path, shell).await
}

fn editor_shell(book: &Entity, chapter: Option<u64>) -> super::inertia::V2ShellData {
    super::inertia::V2ShellData {
        page_title: String::new(),
        active_nav: "",
        active_shelf_id: None,
        active_book_id: Some(book.key.id),
        active_chapter_id: chapter,
        active_page_id: None,
        breadcrumbs: Vec::new(),
        new_url: None,
        new_label: String::new(),
        edit_url: None,
        page_headings: Vec::new(),
        export_pdf_url: None,
        page_id: None,
        screen: super::inertia::V2Screen::Editor(Value::Null),
    }
}

pub(super) fn editor<'a>(
    req: &'a WebRequest<'_>,
    stored: &str,
    fallback: Option<&'a str>,
) -> (Editor, Option<&'a str>) {
    let requested = req
        .query
        .get("editor")
        .or(fallback)
        .filter(|value| {
            matches!(
                *value,
                "markdown" | "markdown-clean" | "markdown-stable" | "wysiwyg" | "wysiwyg2024"
            )
        })
        .filter(|_| req.actor().is_ok_and(|actor| actor.has(Permission::EditorChange)));
    let setting = req
        .ctx
        .settings
        .get("app-editor")
        .and_then(Value::as_str)
        .unwrap_or_default();
    (Editor::resolve(stored, setting, requested), requested)
}

fn editor_content(
    actor: &UserContext,
    editor: Editor,
    requested: Option<&str>,
    last_editor: Option<u32>,
    html: String,
    markdown: String,
) -> Result<(String, String)> {
    let (html, markdown) = editor.content(html, markdown, requested)?;
    let html = if editor != Editor::Markdown && last_editor.is_some_and(|id| id != actor.id()) {
        ContentOptions::sanitize_for_read(&html)?
    } else {
        html
    };
    Ok((html, markdown))
}

fn referring_editor<'a>(req: &'a WebRequest<'_>) -> Option<Option<&'a str>> {
    // The pinned client fetches the published version without a query string
    // when discarding a draft. Use its same-origin edit URL when present.
    let referer = req.headers.get(header::REFERER)?.to_str().ok()?;
    let base = req.app.config.url(&[]).ok()?;
    let relative = referer.strip_prefix(base.as_str())?;
    let (path, query) = relative.split_once('?').unwrap_or((relative, ""));
    if !path.ends_with("/edit") && !path.contains("/draft/") {
        return None;
    }
    Some(query.split('&').find_map(|field| field.strip_prefix("editor=")))
}

async fn active_editor_warning(req: &WebRequest<'_>, page: &Page) -> Result<Option<String>> {
    let (others, name) = req
        .app
        .repo
        .active_page_editors(req.actor()?, page.entity.key.id)
        .await?;
    let message = match others {
        0 => return Ok(None),
        1 => format!("{} has started editing this page", name.unwrap_or_default()),
        count => format!("{count} users have started editing this page"),
    };
    Ok(Some(format!(
        "{message} in the last 60 minutes. Take care not to overwrite each other's updates!"
    )))
}

async fn render_guest_edit(req: &mut WebRequest<'_>, page: &Page) -> Result<Response> {
    if !page.draft {
        require(req, &page.entity, Permission::Update).await?;
    }
    project_access(req, &page.entity).await?;
    let actor = req.actor()?;
    let mut name = page.entity.name.clone();
    let mut html = page.html.clone();
    let mut markdown = page.markdown.clone();
    let mut last_editor = page.entity.updated_by;
    let mut is_draft_revision = false;
    let mut warnings = Vec::new();
    if !page.draft
        && let Some(message) = active_editor_warning(req, page).await?
    {
        warnings.push(message);
    }
    if !actor.is_guest()
        && let Some(revision) = req.app.repo.user_draft(actor, page.entity.key.id).await?
    {
        name = revision.name;
        html = revision.html;
        markdown = revision.markdown;
        last_editor = revision.created_by;
        is_draft_revision = !page.draft;
        warnings.push("You are currently editing a saved draft.".into());
        if !page.draft && page.entity.updated_at > revision.updated_at {
            warnings.push("This page has been updated since the draft was saved. It is recommended that you discard this draft.".into());
        }
    }
    let (editor, requested) = editor(req, &page.editor, None);
    let requested_owned = requested.map(str::to_owned);
    let (html, markdown) = editor_content(actor, editor, requested, last_editor, html, markdown)?;
    req.session.page_editor = requested_owned.map(|value| (page.entity.key.id, value));
    let mut data = page_view_data(req, page, html).await?;
    data["name"] = json!(name);
    data["markdown"] = json!(markdown);
    if !warnings.is_empty() {
        req.ctx
            .session
            .insert("warning".into(), json!(warnings.join("\n")));
    }
    let editor = editor.as_str();
    let edit_title = if page.draft {
        format!("Editing Draft {}", page.entity.name)
    } else {
        format!("Editing Page {}", page.entity.name)
    };
    req.render(
        "pages.edit",
        json!({"page":data,"editor":editor,"is_draft":page.draft,
        "is_draft_revision":is_draft_revision,"drafts_enabled":!req.actor()?.is_guest(),"image_types":[],
        "page_title":edit_title,"changelog":""}),
    )
    .await
}

async fn render_edit(req: &mut WebRequest<'_>, page: &Page, book: &Entity) -> Result<Response> {
    let actor = req.actor()?;
    if actor.is_guest() {
        return render_guest_edit(req, page).await;
    }
    let id = page.entity.key.id;
    let state = req.app.repo.load_page_doc_for_edit(actor, id).await?;
    let (_, requested) = editor(req, &page.editor, None);
    let initial_mode = requested
        .and_then(|editor| match editor {
            "markdown" | "markdown-clean" | "markdown-stable" => Some("markdown"),
            "wysiwyg" | "wysiwyg2024" => Some("blocks"),
            _ => None,
        })
        .unwrap_or_default();
    let chapter = page.entity.chapter_id.filter(|id| *id != 0);
    let base = url(&page.entity, &book.slug, page.draft);
    let path = if page.draft {
        base.clone()
    } else {
        format!("{base}/edit")
    };
    let cancel = if page.draft {
        let parent = req
            .app
            .repo
            .page_extension(id)
            .await?
            .and_then(|row| row.parent_page_id);
        if let Some(parent) = parent {
            let parent = req
                .app
                .repo
                .visible_graph_entity(actor, EntityKey::new(parent, PageKind))
                .await?
                .ok_or_else(missing)?;
            url(&parent, &book.slug, false)
        } else {
            parent_location(req, page).await?
        }
    } else {
        base
    };
    let requested = requested.map(str::to_owned);
    let mut shell = editor_shell(book, chapter);
    shell.breadcrumbs.push(json!({
        "label": book.name, "url": req.app.location(&book_url(&book.slug)),
        "crumb_kind": "book", "current": false, "navigable": true,
    }));
    shell.page_title = format!(
        "Editing {} {}",
        if page.draft { "Draft" } else { "Page" },
        state.title
    );
    shell.page_id = Some(id);
    shell.active_page_id = (!page.draft).then_some(id);
    let can_delete = access(req, &page.entity, Permission::Delete).await?;
    let can_change_editor = actor.has(Permission::EditorChange);
    let page_tags = oxshelf_core::collaboration::TagRepo::new(&req.app.repo)
        .for_entity(actor, page.entity.key)
        .await?
        .into_iter()
        .map(|t| json!({ "name": t.name, "value": t.value }))
        .collect::<Vec<_>>();
    shell.screen = super::inertia::V2Screen::Editor(json!({
        "id": id,
        "name": state.title,
        "draft": page.draft,
        "template": page.template,
        "mode": initial_mode,
        "editor_variant": requested.as_deref().unwrap_or_default(),
        "book_id": book.key.id,
        "book_name": book.name,
        "book_url": req.app.location(&book_url(&book.slug)),
        "cancel_url": req.app.location(&cancel),
        "delete_url": can_delete.then(|| req.app.location(&format!("{}/delete", url(&page.entity, &book.slug, page.draft)))),
        "tags": page_tags,
        "can_change_editor": can_change_editor,
        "can_template": actor.has(Permission::TemplatesManage),
    }));
    req.session.page_editor = requested.map(|value| (id, value));
    super::inertia::render_shell(req, &path, shell).await
}

async fn draft(req: &mut WebRequest<'_>, book: &Entity, id: u64, action: &[&str]) -> Result<Response> {
    let repo = &req.app.repo;
    let actor = req.member()?;
    let page = repo
        .visible_page(actor, id)
        .await?
        .filter(|page| page.draft && page.entity.book_id == Some(book.key.id))
        .ok_or_else(missing)?;
    match action {
        [] if get(req) => {
            let parent = if let Some(chapter_id) = page.entity.chapter_id.filter(|id| *id != 0) {
                repo.visible_entity(actor, EntityKey::new(chapter_id, Chapter))
                    .await?
                    .ok_or_else(missing)?
            } else {
                book.clone()
            };
            require(req, &parent, Permission::PageCreate).await?;
            render_edit(req, &page, book).await
        }
        [] if req.method == Method::POST => {
            let page = repo
                .publish_draft_under(actor, id, &input(req)?, requested_page_parent(req)?)
                .await?;
            req.flash("success", "Page published.");
            Ok(req.redirect(&url(&page.entity, &book.slug, false)))
        }
        ["delete"] if get(req) => {
            require(req, &page.entity, Permission::Delete).await?;
            req.render(
                "pages.delete",
                json!({"page":page_data(req,&page).await?,"used_as_template":false,"page_title":format!("Delete Draft: {}", page.entity.name)}),
            ).await
        }
        [] if req.method == Method::DELETE => {
            TrashCan::new(repo).soft_destroy_page(actor, id).await?;
            Ok(req.redirect(&parent_location(req, &page).await?))
        }
        [] | ["delete"] => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}

async fn parent_location(req: &WebRequest<'_>, page: &Page) -> Result<String> {
    let data = page_data(req, page).await?;
    data["chapter"]["url"]
        .as_str()
        .or(data["book"]["url"].as_str())
        .map(str::to_owned)
        .ok_or_else(missing)
}

async fn ajax_page(req: &WebRequest<'_>, id: u64, save: bool) -> Result<Response> {
    let repo = &req.app.repo;
    let actor = req.actor()?;
    let link = repo.resolve_link(actor, id).await?.ok_or_else(missing)?;
    if save {
        if req.method != Method::PUT {
            return Err(method_not_allowed());
        }
        if !link.page.draft {
            require(req, &link.page.entity, Permission::Update).await?;
        }
        if actor.is_guest() {
            return Ok((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"message":"Guests cannot save drafts","status":"error"})),
            )
                .into_response());
        }
        let expected_generation = match req
            .form
            .get("expected_draft_generation")
            .or_else(|| req.query.get("expected_draft_generation"))
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(
                raw.parse::<u64>()
                    .map_err(|_| Failure::Invalid("Invalid expected_draft_generation"))?,
            ),
            None => None,
        };
        let draft = match repo
            .save_draft_checked(
                actor,
                id,
                &PageInput {
                    name: req.form.get("name"),
                    html: req.form.get("html"),
                    markdown: req.form.get("markdown"),
                    ..Default::default()
                },
                expected_generation,
            )
            .await
        {
            Ok(draft) => draft,
            Err(oxshelf_core::DomainError::ConversionLossConfirmationRequired(list)) => {
                return Ok((
                    StatusCode::CONFLICT,
                    Json(json!({
                        "status": "error",
                        "code": "conversion_loss_confirmation_required",
                        "message": list.join(" "),
                        "warnings": list
                    })),
                )
                    .into_response());
            }
            Err(oxshelf_core::DomainError::DraftGenerationConflict { expected, actual }) => {
                return Ok((
                    StatusCode::CONFLICT,
                    Json(json!({
                        "status": "error",
                        "code": "draft_generation_conflict",
                        "message": "A newer draft exists. Reload the editor before saving.",
                        "expected_draft_generation": expected,
                        "draft_generation": actual
                    })),
                )
                    .into_response());
            }
            Err(error) => return Err(error.into()),
        };
        let mut warnings = Vec::new();
        if !link.page.draft
            && let Some(message) = active_editor_warning(req, &link.page).await?
        {
            warnings.push(message);
        }
        let updated = match draft {
            SavedDraft::Page(page) => page.entity.updated_at,
            SavedDraft::Update(revision) => {
                if link.page.entity.updated_at > revision.created_at {
                    warnings.push("This page has been updated since this draft was created. It is recommended that you discard this draft or take care not to overwrite any page changes.".into());
                }
                revision.updated_at
            }
        };
        return Ok(Json(json!({"status":"success","message":"Draft saved at ","warning":warnings.join("\n"),"timestamp":updated.map(|time|time.unix_timestamp())})).into_response());
    }
    if req.method == Method::DELETE {
        TrashCan::new(repo).soft_destroy_page(actor, id).await?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if !get(req) {
        return Err(method_not_allowed());
    }
    let page = link.page;
    let entity = page.entity;
    // Fetch the published source without overlaying the draft this request discards.
    // Match BookStack's getPageAjax contract: return stored markdown as-is, and only
    // purify HTML when the active editor is HTML-based and another user last edited it.
    let session_override = req
        .session
        .page_editor
        .as_ref()
        .filter(|(page_id, _)| *page_id == id)
        .map(|(_, value)| value.as_str());
    let fallback = referring_editor(req).unwrap_or(session_override);
    let (editor, _) = editor(req, &page.editor, fallback);
    let html = if editor != Editor::Markdown
        && entity
            .updated_by
            .is_some_and(|updated_by| updated_by != actor.id())
    {
        ContentOptions::sanitize_for_read(&page.html)?
    } else {
        page.html
    };
    let markdown = page.markdown;
    let timestamp = |value: Option<time::OffsetDateTime>| {
        value.and_then(|time| time.format(&time::format_description::well_known::Rfc3339).ok())
    };
    Ok(Json(json!({
        "id": entity.key.id, "type":"page", "name":entity.name, "slug":entity.slug,
        "book_id":entity.book_id, "chapter_id":entity.chapter_id, "priority":entity.priority,
        "created_at":timestamp(entity.created_at), "updated_at":timestamp(entity.updated_at),
        "created_by":entity.created_by, "updated_by":entity.updated_by, "owned_by":entity.owned_by,
        "page_id":entity.key.id, "html":html, "markdown":markdown,
        "draft":page.draft, "template":page.template, "revision_count":page.revision_count, "editor":page.editor
    })).into_response())
}

async fn published(
    req: &mut WebRequest<'_>,
    row: &Entity,
    book: &Entity,
    action: &[&str],
) -> Result<Response> {
    let repo = &req.app.repo;
    if get(req) && repo.visible_graph_entity(req.actor()?, row.key).await?.is_none() {
        return Err(missing());
    }
    if action == ["revisions"] && get(req) {
        return revisions_index(req, row, book).await;
    }
    let page = repo
        .visible_page(req.actor()?, row.key.id)
        .await?
        .filter(|page| !page.draft)
        .ok_or_else(missing)?;
    let location = url(row, &book.slug, false);
    match action {
        [] if get(req) => {
            project_access(req, row).await?;
            project_access(req, book).await?;
            let book_view = entity_view(book, "", false);
            let mut data = rendered_page_data(req, &page).await?;
            let layout = super::m4c_themes::resolved_layout(req, "pages-show");
            if !req.app.uses_v2_shell()
                && layout.iter().any(|(position, ids)| {
                    *position != "unused" && ids.iter().any(|id| id == "builtin_pages-show-attachments")
                })
            {
                let service = AttachmentService::new(repo, &req.app.media_storage);
                let attachments = service.list(req.actor()?, row.key.id).await?;
                data["attachments"] = json!(attachments.iter().map(|attachment| {
                    let url = if attachment.external { attachment.external_url() } else { Some(format!("/attachments/{}", attachment.id)) };
                    json!({"id":attachment.id,"name":attachment.name,"external":attachment.external,"url":url})
                }).collect::<Vec<_>>());
            }
            if req.method == Method::GET {
                SearchRunner::new(repo, req.actor()?).record_view(row.key).await?;
            }
            if req.app.uses_v2_shell() {
                return render_v2_page(req, &location, &page, book, false, data).await;
            }
            let comment_tree = super::m2::collaboration::page_comments(req, row.key.id).await?;
            let mut view = json!({"page":data, "book":book_view, "page_title":row.name,
                "comment_tree":comment_tree,
                "watch_options":data["watch_options"],
                "view_blocks":sidebar(req,"pages-show",&data,&book_view,&tree(req,book).await?)});
            let count = ReferenceStore::new(repo)
                .incoming_count(req.actor()?, row.key)
                .await?;
            add_reference_details(&mut view, PageKind, count);
            req.render("pages.show", view).await
        }
        ["parent"] if req.method == Method::POST => {
            require(req, row, Permission::PageUpdate).await?;
            let parent = req
                .form
                .get("parent_page_id")
                .filter(|value| !value.trim().is_empty())
                .map(|value| {
                    value
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| Failure::Invalid("Invalid parent page"))
                })
                .transpose()?;
            repo.set_page_parent(req.actor()?, row.key.id, parent).await?;
            Ok(req.redirect(&location))
        }
        ["parent"] => Err(method_not_allowed()),
        ["edit"] if get(req) => render_edit(req, &page, book).await,
        [] if req.method == Method::PUT => {
            let page = repo.update_page(req.actor()?, row.key.id, &input(req)?).await?;
            req.flash("success", "Page updated.");
            Ok(req.redirect(&url(&page.entity, &book.slug, false)))
        }
        ["delete"] if get(req) => {
            require(req, row, Permission::Delete).await?;
            req.render(
                "pages.delete",
                json!({"page":page_data(req,&page).await?,"used_as_template":false,"page_title":format!("Delete Page: {}", row.name)}),
            ).await
        }
        [] if req.method == Method::DELETE => {
            TrashCan::new(repo)
                .soft_destroy_page(req.actor()?, row.key.id)
                .await?;
            req.flash("success", "Page deleted.");
            Ok(req.redirect(&parent_location(req, &page).await?))
        }
        ["move"] => move_form(req, row, location).await,
        ["copy"] => copy_form(req, row, &location).await,
        ["permissions"] => permissions(req, row, location).await,
        ["revisions", tail @ ..] => revisions(req, &page, &location, tail).await,
        [] | ["edit" | "delete"] => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}

async fn rev_view(req: &WebRequest<'_>, row: &RevisionMeta, page: &Value, path: &str) -> Result<Value> {
    let now = jiff::ZonedDateTime::now();
    let author = match row.created_by {
        Some(id) => req
            .app
            .repo
            .user_profiles_by_ids(&[id])
            .await?
            .remove(&id)
            .map(|info| {
                json!({
                    "id": info.id,
                    "name": info.name,
                    "slug": info.slug,
                    "profile_url": format!("/user/{}", part(&info.slug)),
                    "avatar_url": info.avatar_path.as_deref().unwrap_or("/user_avatar.png"),
                })
            }),
        None => None,
    };
    let created_rel = row
        .created_at
        .and_then(|time| relative_activity_time(time, &now, &req.ctx.locale))
        .unwrap_or_default();
    Ok(json!({
        "id":row.id,"name":row.name,"type":"revision","page":page,"url":format!("{path}/revisions/{}",row.id),
        "revision_number":row.revision_number,"is_markdown":row.is_markdown,"summary":row.summary,
        "created_at_absolute":row.created_at.map(|time|time.to_string()),
        "created_at_relative":created_rel,
        "updated_at_absolute":null,"updated_at_relative":null,"updated_by":null,"owned_by":null,
        "created_by":author
    }))
}

async fn revisions_index(req: &mut WebRequest<'_>, row: &Entity, book: &Entity) -> Result<Response> {
    let repo = &req.app.repo;
    let version = repo
        .visible_revision_number(req.actor()?, row.key.id)
        .await?
        .ok_or_else(missing)?;
    project_access(req, row).await?;
    let path = url(row, &book.slug, false);
    let mut page = entity_view(row, &book.slug, false);
    page["book"] = entity_view(book, "", false);
    page["chapter"] = Value::Null;
    if let Some(id) = row.chapter_id.filter(|id| *id != 0)
        && let Some(chapter) = repo
            .visible_entity(req.actor()?, EntityKey::new(id, Chapter))
            .await?
    {
        page["chapter"] = entity_view(&chapter, &book.slug, false);
    }
    page["mirrored"] = json!(repo.visible_mirror_source(req.actor()?, row.key).await?.is_some());
    page["revision_count"] = json!(version);
    let (_, descending) = preferred_sort(req, "page_revisions", "id", true);
    let rows = repo
        .list_revisions_by_id(
            req.actor()?,
            row.key.id,
            descending,
            PAGE_SIZE + 1,
            (page_number(req) - 1) * u64::from(PAGE_SIZE),
        )
        .await?;
    let pager = pagination(req, rows.len() > PAGE_SIZE as usize);
    let shown = rows.iter().take(PAGE_SIZE as usize);
    let attribution = repo
        .revision_attributions(&shown.clone().map(|row| row.id).collect::<Vec<_>>())
        .await?;
    let mut values = Vec::new();
    for row in shown {
        let mut value = rev_view(req, row, &page, &path).await?;
        if let Some(attr) = attribution.get(&row.id) {
            let author = value["created_by"]["name"].as_str().unwrap_or("Deleted user");
            value["mcp_attribution"] = json!(attr.format_actor_label(author));
        }
        values.push(value);
    }
    req.render(
        "pages.revisions",
        json!({"page":page,"revisions":values,"revisions_pagination":pager,
            "list_options":preferred_list_options("page_revisions","id",descending),
            "page_title":format!("Page Revisions for {}", row.name)}),
    )
    .await
}

async fn revisions(req: &mut WebRequest<'_>, page: &Page, location: &str, tail: &[&str]) -> Result<Response> {
    let repo = &req.app.repo;
    let id = page.entity.key.id;
    match tail {
        [revision, "restore"] if req.method == Method::PUT => {
            let updated = repo.restore_revision(req.actor()?, id, number(revision)?).await?;
            Ok(req.redirect(&canonical(req, &updated.entity).await?))
        }
        [revision, "delete"] if req.method == Method::DELETE => {
            repo.delete_revision(req.actor()?, id, number(revision)?).await?;
            Ok(req.redirect(&format!("{location}/revisions")))
        }
        [revision] | [revision, "changes"] if get(req) => {
            project_access(req, &page.entity).await?;
            let mut display = page_data(req, page).await?;
            let row = repo
                .get_revision(req.actor()?, id, number(revision)?)
                .await?
                .ok_or_else(missing)?;
            let diff = if tail.len() == 2 {
                let previous = repo.previous_revision(req.actor()?, id, row.id).await?;
                let before = previous.as_ref().map_or("", |row| row.html.as_str());
                let diff = oxshelf_core::revisions::revision_diff(before, &row.html);
                json!(
                    oxshelf_core::revisions::filter_revision_diff(&req.app.config, &diff).unwrap_or_else(
                        |_| oxshelf_core::revisions::revision_diff_preview(before, &row.html)
                    )
                )
            } else {
                Value::Null
            };
            let meta = RevisionMeta {
                id: row.id,
                name: row.name,
                created_by: row.created_by,
                created_at: row.created_at,
                summary: row.summary,
                revision_number: row.revision_number,
                is_markdown: !row.markdown.is_empty(),
            };
            let revision = rev_view(req, &meta, &display, location).await?;
            display["html"] = if diff.is_null() {
                json!(ContentOptions::sanitize_for_read(&row.html)?)
            } else {
                json!("")
            };
            display["name"] = json!(meta.name);
            req.render(
                "pages.revision",
                json!({"page":display,"revision":revision,"diff":diff,"page_title":format!("Revision #{}: {}", meta.revision_number, meta.name)}),
            ).await
        }
        _ => Err(method_not_allowed()),
    }
}

fn permissions_input(fields: &Fields) -> Vec<EntityPermissionRule> {
    let mut rules = std::collections::BTreeMap::<u32, (bool, EntityPermissionRule)>::new();
    for (name, value) in &fields.0 {
        if let Some((id, action)) = name
            .strip_prefix("permissions[")
            .and_then(|s| s.strip_suffix(']'))
            .and_then(|s| s.split_once("]["))
            && let Ok(id) = id.parse()
        {
            let (active, rule) = rules.entry(id).or_default();
            rule.role_id = id;
            match action {
                "active" => *active = checked(value),
                "view" => rule.view = checked(value),
                "create" => rule.create = checked(value),
                "update" => rule.update = checked(value),
                "delete" => rule.delete = checked(value),
                _ => {}
            }
        }
    }
    rules
        .into_values()
        .filter_map(|(active, rule)| {
            (active && (rule.role_id != 0 || !checked(fields.text("entity-permissions-inherit"))))
                .then_some(rule)
        })
        .collect()
}

fn rule_view(rule: EntityPermissionRule) -> Value {
    json!({"view":rule.view,"create":rule.create,"update":rule.update,"delete":rule.delete})
}

async fn permissions(req: &mut WebRequest<'_>, row: &Entity, path: String) -> Result<Response> {
    let repo = &req.app.repo;
    let actor = req.member()?;
    let updater = PermissionsUpdater::new(repo);
    if req.method == Method::PUT {
        updater
            .update_entity_permissions(
                actor,
                row.key,
                &permissions_input(&req.form),
                req.form.text("owned_by").parse().ok(),
            )
            .await?;
        req.flash("success", "Permissions saved.");
        return Ok(req.redirect(&path));
    }
    if !get(req) {
        return Err(method_not_allowed());
    }
    let rules = updater.entity_rules(actor, row.key).await?;
    let roles = repo.roles_for_forms(actor).await?;
    let mut with = Vec::new();
    let mut without = Vec::new();
    for role in roles.into_iter().filter(|role| role.system_name != "admin") {
        let view = admin::role_view(&role, &[]);
        if let Some(rule) = rules.iter().find(|rule| rule.role_id == role.id) {
            let mut projected = rule_view(*rule);
            projected["role"] = view;
            with.push(projected);
        } else {
            without.push(view);
        }
    }
    let fallback = rules.iter().find(|rule| rule.role_id == 0).copied();
    let mut item = if row.key.kind == PageKind {
        let page = repo.visible_page(actor, row.key.id).await?.ok_or_else(missing)?;
        page_data(req, &page).await?
    } else {
        entity_view(row, "", false)
    };
    item["url"] = json!(path);
    if let Some(owner) = row.owned_by
        && let Some(user) = repo.user(owner).await?
    {
        item["owned_by"] = admin::user_view(&user, &[]);
    }
    if matches!(row.key.kind, Chapter | PageKind) {
        item["book"] = parent_view(req, row).await?;
    }
    let kind = row.key.kind;
    let perm_title = match kind {
        Shelf => "Shelf Permissions",
        Book => "Book Permissions",
        Chapter => "Chapter Permissions",
        PageKind => "Page Permissions",
    };
    req.render(&format!("{}.permissions",bucket(kind)),json!({model(kind):item,"page_title":perm_title,"data":{
        "permissions_with_roles":with,"roles_not_assigned":without,"everyone_else_role":{"id":0,"display_name":"Everyone Else","description":""},
        "everyone_else_permission":rule_view(fallback.unwrap_or_default()),"everyone_else_inheriting":fallback.is_none()
    }})).await
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    match path {
        [] | ["home"] if get(req) => home(req).await,
        [kind @ ("books" | "shelves")] if get(req) => {
            if req.method == Method::GET {
                req.session.context_bookshelf_id = None;
            }
            index(req, if *kind == "books" { Book } else { Shelf }, false).await
        }
        ["create-shelf"] if get(req) => create_container(req, Shelf, None).await,
        ["create-book"] if get(req) => create_container(req, Book, None).await,
        ["graph"] if get(req) => {
            let actor = req.actor()?;
            let refs = ReferenceStore::new(&req.app.repo);
            let candidates = req
                .app
                .repo
                .visible_entities_page(actor, PageKind, (ListingSort::Updated, true), 30, 0)
                .await?;
            let mut ranked: Vec<(i64, usize, Value)> = Vec::new();
            for (idx, row) in candidates.into_iter().filter(|row| !row.draft).enumerate() {
                let count = refs.incoming_count(actor, row.entity.key).await?.max(0);
                let book_slug = row.book_slug.as_deref().unwrap_or_default();
                ranked.push((
                    count,
                    idx,
                    json!({
                        "id": row.entity.key.id,
                        "name": row.entity.name,
                        "book_slug": book_slug,
                        "links_count": count,
                        "url": req.app.location(&url(&row.entity, book_slug, false)),
                        "graph_url": req.app.location(&format!("/ajax/graph/page/{}?hops=2", row.entity.key.id)),
                    }),
                ));
            }
            ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            let recent_pages: Vec<Value> = ranked.into_iter().map(|(_, _, v)| v).collect();
            super::inertia::render(
                req,
                "Wiki/Graph",
                json!({
                    "pageTitle": "Knowledge Graph",
                    "shell": {
                        "activeNav": "graph",
                        "breadcrumbs": [{
                            "label": "Knowledge Graph",
                            "url": req.app.location("/graph"),
                            "crumb_kind": "",
                            "current": true,
                            "navigable": true,
                        }],
                    },
                    "pages": recent_pages,
                }),
                StatusCode::OK,
                true,
            )
            .await
        }
        ["shelves"] if req.method == Method::POST => create_container(req, Shelf, None).await,
        ["books"] if req.method == Method::POST => create_container(req, Book, None).await,
        ["link", id] if get(req) => {
            let link = req
                .app
                .repo
                .resolve_link(req.actor()?, number(id)?)
                .await?
                .ok_or_else(missing)?;
            if !link.page.draft
                && req
                    .app
                    .repo
                    .visible_graph_entity(req.actor()?, link.page.entity.key)
                    .await?
                    .is_none()
            {
                return Err(missing());
            }
            Ok(req.redirect(&url(&link.page.entity, &link.book_slug, link.page.draft)))
        }
        ["pages", "recently-updated"] if get(req) => {
            let (entities, pager) = listed(req, PageKind).await?;
            if req.app.uses_v2_shell() {
                return render_v2_recently_updated(req, entities, pager).await;
            }
            req.render(
                "common.detailed-listing-paginated",
                json!({
                    "title":"Recently Updated Pages","page_title":"Recently Updated Pages","entities":entities,"entities_pagination":pager
                }),
            ).await
        }
        ["search", "entity-selector"] if get(req) => selector(req).await,
        ["search", "users", "select"] if get(req) => admin::select_users(req).await,
        ["ajax", action @ ("hover-preview" | "graph"), kind, id] => {
            if !get(req) {
                return Err(method_not_allowed());
            }
            if *action == "hover-preview" {
                graph::preview(req, kind, id).await
            } else {
                graph::neighborhood(req, kind, id).await
            }
        }
        ["ajax", "page", id] => ajax_page(req, number(id)?, false).await,
        ["ajax", "page", id, "save-draft"] => ajax_page(req, number(id)?, true).await,
        ["page-revisions", "user-drafts", id] if req.method == Method::DELETE => {
            let id = number(id)?;
            let expected_generation = match req
                .form
                .get("expected_draft_generation")
                .or_else(|| req.query.get("expected_draft_generation"))
                .filter(|s| !s.is_empty())
            {
                Some(raw) => Some(
                    raw.parse::<u64>()
                        .map_err(|_| Failure::Invalid("Invalid expected_draft_generation"))?,
                ),
                None => None,
            };
            match req
                .app
                .repo
                .destroy_user_draft_checked(req.actor()?, id, expected_generation)
                .await
            {
                Ok(()) => Ok(StatusCode::OK.into_response()),
                Err(oxshelf_core::DomainError::DraftGenerationConflict { expected, actual }) => Ok((
                    StatusCode::CONFLICT,
                    Json(json!({
                        "status": "error",
                        "code": "draft_generation_conflict",
                        "message": "A newer draft exists. Reload the editor before discarding.",
                        "expected_draft_generation": expected,
                        "draft_generation": actual
                    })),
                )
                    .into_response()),
                Err(error) => Err(error.into()),
            }
        }
        ["permissions", "form-row", kind, id] if get(req) => {
            let actor = req.actor()?;
            if ![
                Permission::RestrictionsManageAll,
                Permission::RestrictionsManageOwn,
            ]
            .into_iter()
            .any(|p| actor.has(p))
            {
                return Err(forbidden());
            }
            let kind = EntityType::try_from((*kind).to_owned()).map_err(|_| missing())?;
            let role = req.app.repo.role(number(id)?).await?.ok_or_else(missing)?;
            req.render("form.entity-permissions-row",json!({"role":admin::role_view(&role,&[]),"entity_type":kind.as_str(),"permission":rule_view(EntityPermissionRule::default()),"inheriting":false})).await
        }
        ["shelves", slug, tail @ ..] => {
            let Some(row) = entity_by_slug(req, Shelf, slug, None).await? else {
                return if tail.is_empty() && get(req) {
                    historical(req, Shelf, slug, None).await
                } else {
                    Err(missing())
                };
            };
            match tail {
                ["create-book"] => create_container(req, Book, Some(&row)).await,
                _ => show_container(req, &row, None, tail).await,
            }
        }
        ["books", slug, tail @ ..] => book_routes(req, slug, tail).await,
        _ => Err(missing()),
    }
}

async fn book_routes(req: &mut WebRequest<'_>, slug: &str, tail: &[&str]) -> Result<Response> {
    let book = entity_by_slug(req, Book, slug, None).await?;
    match tail {
        [kind @ ("chapter" | "page"), child, action @ ..] => {
            let kind = if *kind == "chapter" { Chapter } else { PageKind };
            let row = match &book {
                Some(book) => entity_by_slug(req, kind, child, Some(book)).await?,
                None => None,
            };
            let (Some(row), Some(book)) = (row, book) else {
                return if action.is_empty() && get(req) {
                    historical(req, kind, child, Some(slug)).await
                } else {
                    Err(missing())
                };
            };
            if kind == PageKind {
                return published(req, &row, &book, action).await;
            }
            match action {
                [page @ ("create-page" | "create-guest-page")] => {
                    create_page(req, &book, Some(&row), *page == "create-guest-page").await
                }
                _ => show_container(req, &row, Some(&book), action).await,
            }
        }
        _ => {
            let Some(book) = book else {
                return if tail.is_empty() && get(req) {
                    historical(req, Book, slug, None).await
                } else {
                    Err(missing())
                };
            };
            match tail {
                ["create-chapter"] => create_container(req, Chapter, Some(&book)).await,
                [page @ ("create-page" | "create-guest-page")] => {
                    create_page(req, &book, None, *page == "create-guest-page").await
                }
                ["draft", id, tail @ ..] => draft(req, &book, number(id)?, tail).await,
                _ => show_container(req, &book, None, tail).await,
            }
        }
    }
}

async fn selector(req: &WebRequest<'_>) -> Result<Response> {
    let actor = req.actor()?;
    let repo = &req.app.repo;
    let types = req.query.get("types").unwrap_or("book,chapter,page");
    let term = req.query.text("term").trim().to_lowercase();
    let permission = match req.query.text("permission") {
        "" | "view" => Permission::View,
        "book-create" => Permission::BookCreate,
        "page-create" => Permission::PageCreate,
        "chapter-create" => Permission::ChapterCreate,
        _ => return Err(forbidden()),
    };
    let mut entities = Vec::new();
    for kind in types
        .split(',')
        .filter_map(|kind| EntityType::try_from(kind.to_owned()).ok())
    {
        for row in repo.list_visible_entities(actor, kind).await? {
            if !row.name.to_lowercase().contains(&term) || !access(req, &row, permission).await? {
                continue;
            }
            if kind == PageKind
                && !repo
                    .visible_page(actor, row.key.id)
                    .await?
                    .is_some_and(|page| !page.draft)
            {
                continue;
            }
            let mut view = entity_view(&row, "", false);
            view["url"] = match canonical(req, &row).await {
                Ok(url) => json!(url),
                Err(Failure::Status(StatusCode::NOT_FOUND)) => continue,
                Err(error) => return Err(error),
            };
            entities.push(view);
            if entities.len() == 20 {
                return req.render("entities.list", json!({"entities":entities})).await;
            }
        }
    }
    req.render("entities.list", json!({"entities":entities})).await
}

pub(super) fn v2_tag_badges(req: &WebRequest<'_>, raw_tags: Option<&Value>) -> Vec<Value> {
    let tag_search = |filter: &str| {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("term", filter)
            .finish()
            .replace('*', "%2A");
        req.app.location(&format!("/search?{query}"))
    };
    raw_tags
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item.get("name").and_then(Value::as_str)?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let val = item.get("value").and_then(Value::as_str).unwrap_or("").trim();
                    let name_url = tag_search(&format!("[{name}]"));
                    if val.is_empty() {
                        Some(json!({
                            "name": name,
                            "value": "",
                            "label": name,
                            "name_url": name_url,
                            "url": name_url,
                        }))
                    } else {
                        Some(json!({
                            "name": name,
                            "value": val,
                            "label": format!("{name}: {val}"),
                            "name_url": name_url,
                            "url": tag_search(&format!("[{name}={val}]")),
                        }))
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) async fn v2_author_info(
    req: &WebRequest<'_>,
    row: &Entity,
) -> Result<(String, String, String, String)> {
    let uid = row.updated_by.or(row.created_by).or(row.owned_by).unwrap_or(0);
    if uid == 0 {
        return Ok((
            String::new(),
            "U".to_owned(),
            super::inertia::hue_class(0).to_owned(),
            String::new(),
        ));
    }
    let profile = req.app.repo.user_profiles_by_ids(&[uid]).await?.remove(&uid);
    let (name, avatar) = profile.map_or_else(
        || (String::new(), String::new()),
        |info| {
            let avatar = info
                .avatar_path
                .as_deref()
                .filter(|p| p.trim() != "/user_avatar.png")
                .and_then(|p| super::inertia::safe_image_url(req.app, p))
                .unwrap_or_default();
            (info.name, avatar)
        },
    );
    let initials = super::inertia::initials(&name);
    let hue = super::inertia::hue_class(u64::from(uid)).to_owned();
    Ok((name, initials, hue, avatar))
}

async fn v2_book_parent_shelf(req: &WebRequest<'_>, book_id: u64) -> Result<Option<(u64, String, String)>> {
    let shelves = ViewBlockContent::new(&req.app.repo, req.actor()?)
        .book_shelves(book_id)
        .await?;
    let chosen = req
        .session
        .context_bookshelf_id
        .and_then(|cid| shelves.iter().find(|s| s.entity.key.id == cid))
        .or_else(|| shelves.first());
    Ok(chosen.map(|s| {
        (
            s.entity.key.id,
            s.entity.name.clone(),
            req.app.location(&format!("/shelves/{}", part(&s.entity.slug))),
        )
    }))
}

pub(super) fn v2_relative_time(row: &Entity, now: &jiff::ZonedDateTime, locale: &str) -> String {
    row.updated_at
        .or(row.created_at)
        .and_then(|time| relative_activity_time(time, now, locale))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "recently".to_owned())
}

async fn home_v2(req: &mut WebRequest<'_>) -> Result<Response> {
    match req.ctx.settings.get("app-homepage-type").and_then(Value::as_str) {
        Some("books") => index(req, Book, true).await,
        Some("bookshelves") => index(req, Shelf, true).await,
        Some("page") => {
            let id = req
                .ctx
                .settings
                .get("app-homepage")
                .and_then(|value| {
                    value
                        .as_u64()
                        .or_else(|| value.as_str()?.split(':').next()?.parse().ok())
                })
                .ok_or_else(missing)?;
            let page = req
                .app
                .repo
                .visible_page(req.actor()?, id)
                .await?
                .filter(|page| !page.draft)
                .ok_or_else(missing)?;
            let book_id = page.entity.book_id.ok_or_else(missing)?;
            let book = req
                .app
                .repo
                .visible_book(req.actor()?, book_id)
                .await?
                .ok_or_else(missing)?
                .entity;
            let data = rendered_page_data(req, &page).await?;
            render_v2_page(req, "/", &page, &book, true, data).await
        }
        _ => {
            let actor = req.actor()?;
            let repo = &req.app.repo;
            let now = jiff::ZonedDateTime::now();
            let content = ViewBlockContent::new(repo, actor);
            let drafts_rows = content.recent_drafts().await?;
            let updated_rows = repo
                .visible_entities_page(actor, PageKind, (ListingSort::Updated, true), 8, 0)
                .await?;
            let (recents_heading, recents_rows) = if actor.is_guest() {
                (
                    "Recent books",
                    repo.visible_entities_page(actor, Book, (ListingSort::Created, true), 8, 0)
                        .await?,
                )
            } else {
                ("Recently viewed", content.recently_viewed(None, 8).await?)
            };
            let map_item = |row: &EntityMeta| {
                let book_slug = row.book_slug.as_deref().unwrap_or_default();
                json!({
                    "id": row.entity.key.id,
                    "name": row.entity.name,
                    "url": req.app.location(&url(&row.entity, book_slug, row.draft)),
                    "updated_relative": v2_relative_time(&row.entity, &now, &req.ctx.locale),
                })
            };
            let drafts: Vec<Value> = drafts_rows.iter().map(&map_item).collect();
            let recently_updated: Vec<Value> =
                updated_rows.iter().filter(|r| !r.draft).map(&map_item).collect();
            let recents: Vec<Value> = recents_rows.iter().map(&map_item).collect();
            let can_create_book =
                actor.has(Permission::BookCreateAll) || actor.has(Permission::BookCreateOwn);
            let shell = super::inertia::V2ShellData {
                page_title: String::new(),
                active_nav: "home",
                active_shelf_id: None,
                active_book_id: None,
                active_chapter_id: None,
                active_page_id: None,
                breadcrumbs: vec![json!({
                    "label": "Home",
                    "url": req.app.location("/"),
                    "crumb_kind": "",
                    "current": true,
                    "navigable": true,
                })],
                new_url: can_create_book.then(|| req.app.location("/create-book")),
                new_label: "New book".to_owned(),
                edit_url: None,
                page_headings: Vec::new(),
                export_pdf_url: None,
                page_id: None,
                screen: super::inertia::V2Screen::Home(json!({
                    "drafts": drafts,
                    "recently_updated": recently_updated,
                    "recents_heading": recents_heading,
                    "recents": recents,
                })),
            };
            super::inertia::render_shell(req, "/", shell).await
        }
    }
}

async fn render_v2_library(
    req: &mut WebRequest<'_>,
    path: &str,
    home: bool,
    initial_tab: &str,
    initial_view: &str,
) -> Result<Response> {
    let actor = req.actor()?;
    let active_tab = match req.query.get("tab") {
        Some("books") => "books",
        Some("shelves") => "shelves",
        _ => initial_tab,
    };
    let is_shelves = active_tab == "shelves";
    let can_create = if is_shelves {
        actor.has(Permission::BookshelfCreateAll) || actor.has(Permission::BookshelfCreateOwn)
    } else {
        actor.has(Permission::BookCreateAll) || actor.has(Permission::BookCreateOwn)
    };
    let (new_url, new_label) = if can_create {
        if is_shelves {
            (Some(req.app.location("/create-shelf")), "New shelf".to_owned())
        } else {
            (Some(req.app.location("/create-book")), "New book".to_owned())
        }
    } else {
        (None, String::new())
    };
    let page_title = if home {
        String::new()
    } else if is_shelves {
        "Shelves".to_owned()
    } else {
        "Books".to_owned()
    };
    let shell = super::inertia::V2ShellData {
        page_title,
        active_nav: if home { "home" } else { "library" },
        active_shelf_id: None,
        active_book_id: None,
        active_chapter_id: None,
        active_page_id: None,
        breadcrumbs: vec![
            json!({
                "label": "Library",
                "url": req.app.location("/books"),
                "crumb_kind": "",
                "current": false,
                "navigable": true,
            }),
            json!({
                "label": if is_shelves { "Shelves" } else { "Books" },
                "url": req.app.location(path),
                "crumb_kind": "",
                "current": true,
                "navigable": true,
            }),
        ],
        new_url,
        new_label,
        edit_url: None,
        page_headings: Vec::new(),
        export_pdf_url: None,
        page_id: None,
        screen: super::inertia::V2Screen::Library {
            initial_tab: active_tab.to_owned(),
            initial_view: initial_view.to_owned(),
            is_home: home,
        },
    };
    super::inertia::render_shell(req, path, shell).await
}

async fn render_v2_container(
    req: &mut WebRequest<'_>,
    kind: EntityType,
    row: &Entity,
    parent: Option<&Entity>,
    path: &str,
    data: &Value,
) -> Result<Response> {
    let now = jiff::ZonedDateTime::now();
    let (author_name, _, _, _) = v2_author_info(req, row).await?;
    let updated_relative = v2_relative_time(row, &now, &req.ctx.locale);
    let reference_count = ReferenceStore::new(&req.app.repo)
        .incoming_count(req.actor()?, row.key)
        .await?
        .max(0);
    let references_url = req.app.location(&format!("{path}/references"));
    let mirror = req.app.repo.visible_mirror_source(req.actor()?, row.key).await?;
    let mirrored = mirror.is_some();
    match kind {
        Shelf => {
            let shelf = &data["shelf"];
            let view_mode = if data["view"].as_str() == Some("grid") {
                "grid"
            } else {
                "table"
            };
            let books: Vec<Value> = data["sorted_visible_shelf_books"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .map(|b| {
                            let id = b["id"].as_u64().unwrap_or(0);
                            let name = b["name"].as_str().unwrap_or_default();
                            let cover_url = b["cover_url"]
                                .as_str()
                                .and_then(|p| super::inertia::safe_image_url(req.app, p))
                                .unwrap_or_default();
                            let rel = b["updated_at_relative"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("recently");
                            json!({
                                "id": id,
                                "name": name,
                                "monogram": super::inertia::initials(name),
                                "description": b["excerpt"].as_str().unwrap_or_default(),
                                "url": req.app.location(b["url"].as_str().unwrap_or_default()),
                                "cover_url": cover_url,
                                "hue": super::inertia::hue_class(id),
                                "updated_relative": rel,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let can_create_book = access(req, row, Permission::BookCreate).await?
                && access(req, row, Permission::Update).await?;
            let can_edit = access(req, row, Permission::BookshelfUpdate).await?;
            let can_delete = access(req, row, Permission::BookshelfDelete).await?;
            let can_permissions = access(req, row, Permission::RestrictionsManage).await?;
            let is_favourite = if req.actor()?.is_guest() {
                false
            } else {
                oxshelf_core::collaboration::Favourites::new(&req.app.repo)
                    .contains(req.actor()?, row.key)
                    .await?
            };
            let shell = super::inertia::V2ShellData {
                page_title: row.name.clone(),
                active_nav: "library",
                active_shelf_id: Some(row.key.id),
                active_book_id: None,
                active_chapter_id: None,
                active_page_id: None,
                breadcrumbs: vec![
                    json!({ "label": "Library", "url": req.app.location("/books"), "crumb_kind": "", "current": false, "navigable": true }),
                    json!({ "label": "Shelves", "url": req.app.location("/shelves"), "crumb_kind": "", "current": false, "navigable": true }),
                    json!({ "label": row.name, "url": req.app.location(path), "crumb_kind": "shelf", "current": true, "navigable": true }),
                ],
                new_url: can_create_book.then(|| req.app.location(&format!("{path}/create-book"))),
                new_label: "New book".to_owned(),
                edit_url: can_edit.then(|| req.app.location(&format!("{path}/edit"))),
                page_headings: Vec::new(),
                export_pdf_url: None,
                page_id: None,
                screen: super::inertia::V2Screen::Shelf(json!({
                    "id": row.key.id,
                    "name": row.name,
                    "description": shelf["description"].as_str().unwrap_or_default(),
                    "cover_url": shelf["cover_url"].as_str().and_then(|p| super::inertia::safe_image_url(req.app, p)).unwrap_or_default(),
                    "author_name": author_name,
                    "updated_relative": updated_relative,
                    "tags": v2_tag_badges(req, shelf.get("tags")),
                    "reference_count": reference_count,
                    "references_url": references_url,
                    "view_mode": view_mode,
                    "table_url": req.app.location(&format!("{path}?view=list")),
                    "grid_url": req.app.location(&format!("{path}?view=grid")),
                    "is_favourite": is_favourite,
                    "can_edit": can_edit,
                    "edit_url": req.app.location(&format!("{path}/edit")),
                    "can_permissions": can_permissions,
                    "permissions_url": req.app.location(&format!("{path}/permissions")),
                    "can_copy": req.actor()?.has(Permission::BookshelfCreateAll) || req.actor()?.has(Permission::BookshelfCreateOwn),
                    "copy_url": req.app.location(&format!("{path}/copy")),
                    "can_delete": can_delete,
                    "delete_url": req.app.location(&format!("{path}/delete")),
                    "books": books,
                })),
            };
            super::inertia::render_shell(req, path, shell).await
        }
        Book => {
            let book = &data["book"];
            let parent_shelf = v2_book_parent_shelf(req, row.key.id).await?;
            let mut breadcrumbs = vec![json!({
                "label": "Library",
                "url": req.app.location("/books"),
                "crumb_kind": "",
                "current": false,
                "navigable": true,
            })];
            if let Some((_, ref sname, ref surl)) = parent_shelf {
                breadcrumbs.push(json!({
                    "label": sname,
                    "url": surl,
                    "crumb_kind": "shelf",
                    "current": false,
                    "navigable": true,
                }));
            }
            breadcrumbs.push(json!({
                "label": row.name,
                "url": req.app.location(path),
                "crumb_kind": "book",
                "current": true,
                "navigable": true,
            }));
            let items: Vec<Value> = data["book_children"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .map(|item| {
                            let kind_str = item["type"].as_str().unwrap_or("page");
                            let draft = item["draft"].as_bool().unwrap_or(false);
                            let rel = item["updated_at_relative"]
                                .as_str()
                                .unwrap_or_default();
                            let page_count = item["visible_pages"]
                                .as_array()
                                .map(Vec::len);
                            json!({
                                "kind": kind_str,
                                "kind_label": if kind_str == "chapter" { "Chapter" } else if draft { "Draft" } else { "Page" },
                                "name": item["name"].as_str().unwrap_or_default(),
                                "excerpt": item["excerpt"].as_str().unwrap_or_default(),
                                "page_count": page_count,
                                "url": req.app.location(item["url"].as_str().unwrap_or_default()),
                                "navigable": !draft,
                                "updated_relative": rel,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let can_create_page = !mirrored && access(req, row, Permission::PageCreate).await?;
            let can_create_chapter = !mirrored && access(req, row, Permission::ChapterCreate).await?;
            let can_edit = access(req, row, Permission::BookUpdate).await?;
            let can_delete = access(req, row, Permission::BookDelete).await?;
            let can_permissions = access(req, row, Permission::RestrictionsManage).await?;
            let can_export = req.actor()?.has(Permission::ContentExport);
            let is_favourite = if req.actor()?.is_guest() {
                false
            } else {
                oxshelf_core::collaboration::Favourites::new(&req.app.repo)
                    .contains(req.actor()?, row.key)
                    .await?
            };
            let shell = super::inertia::V2ShellData {
                page_title: row.name.clone(),
                active_nav: "",
                active_shelf_id: parent_shelf.as_ref().map(|(id, _, _)| *id),
                active_book_id: Some(row.key.id),
                active_chapter_id: None,
                active_page_id: None,
                breadcrumbs,
                new_url: can_create_page.then(|| req.app.location(&format!("{path}/create-page"))),
                new_label: "New page".to_owned(),
                edit_url: can_edit.then(|| req.app.location(&format!("{path}/edit"))),
                page_headings: Vec::new(),
                export_pdf_url: Some(req.app.location(&format!("{path}/export/pdf"))),
                page_id: None,
                screen: super::inertia::V2Screen::Book(json!({
                    "id": row.key.id,
                    "name": row.name,
                    "description": book["description"].as_str().unwrap_or_default(),
                    "cover_url": book["cover_url"].as_str().and_then(|p| super::inertia::safe_image_url(req.app, p)).unwrap_or_default(),
                    "author_name": author_name,
                    "updated_relative": updated_relative,
                    "tags": v2_tag_badges(req, book.get("tags")),
                    "reference_count": reference_count,
                    "references_url": references_url,
                    "is_favourite": is_favourite,
                    "can_create_page": can_create_page,
                    "create_page_url": req.app.location(&format!("{path}/create-page")),
                    "can_create_chapter": can_create_chapter,
                    "create_chapter_url": req.app.location(&format!("{path}/create-chapter")),
                    "can_edit": can_edit,
                    "edit_url": req.app.location(&format!("{path}/edit")),
                    "sort_url": (!mirrored).then(|| req.app.location(&format!("{path}/sort"))),
                    "can_copy": req.actor()?.has(Permission::BookCreateAll) || req.actor()?.has(Permission::BookCreateOwn),
                    "copy_url": req.app.location(&format!("{path}/copy")),
                    "can_permissions": can_permissions,
                    "permissions_url": req.app.location(&format!("{path}/permissions")),
                    "can_delete": can_delete,
                    "delete_url": req.app.location(&format!("{path}/delete")),
                    "can_export": can_export,
                    "export_pdf_url": req.app.location(&format!("{path}/export/pdf")),
                    "export_md_url": req.app.location(&format!("{path}/export/markdown")),
                    "export_html_url": req.app.location(&format!("{path}/export/html")),
                    "export_txt_url": req.app.location(&format!("{path}/export/plaintext")),
                    "export_zip_url": req.app.location(&format!("{path}/export/zip")),
                    "items": items,
                })),
            };
            super::inertia::render_shell(req, path, shell).await
        }
        Chapter => {
            let chapter = &data["chapter"];
            let book = parent.ok_or_else(missing)?;
            let parent_shelf = v2_book_parent_shelf(req, book.key.id).await?;
            let mut breadcrumbs = Vec::new();
            if let Some((_, ref sname, ref surl)) = parent_shelf {
                breadcrumbs.push(json!({
                    "label": sname,
                    "url": surl,
                    "crumb_kind": "shelf",
                    "current": false,
                    "navigable": true,
                }));
            }
            breadcrumbs.push(json!({
                "label": book.name,
                "url": req.app.location(&book_url(&book.slug)),
                "crumb_kind": "book",
                "current": false,
                "navigable": true,
            }));
            breadcrumbs.push(json!({
                "label": row.name,
                "url": req.app.location(path),
                "crumb_kind": "chapter",
                "current": true,
                "navigable": true,
            }));
            let pages: Vec<Value> = data["pages"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .map(|p| {
                            let draft = p["draft"].as_bool().unwrap_or(false);
                            let rel = p["updated_at_relative"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("recently");
                            json!({
                                "name": p["name"].as_str().unwrap_or_default(),
                                "url": req.app.location(p["url"].as_str().unwrap_or_default()),
                                "navigable": !draft,
                                "updated_relative": rel,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let can_create_page = !mirrored && access(req, row, Permission::PageCreate).await?;
            let can_edit = !mirrored && access(req, row, Permission::ChapterUpdate).await?;
            let can_delete = !mirrored && access(req, row, Permission::ChapterDelete).await?;
            let can_permissions = access(req, row, Permission::RestrictionsManage).await?;
            let can_export = req.actor()?.has(Permission::ContentExport);
            let is_favourite = if req.actor()?.is_guest() {
                false
            } else {
                oxshelf_core::collaboration::Favourites::new(&req.app.repo)
                    .contains(req.actor()?, row.key)
                    .await?
            };
            let shell = super::inertia::V2ShellData {
                page_title: row.name.clone(),
                active_nav: "",
                active_shelf_id: parent_shelf.as_ref().map(|(id, _, _)| *id),
                active_book_id: Some(book.key.id),
                active_chapter_id: Some(row.key.id),
                active_page_id: None,
                breadcrumbs,
                new_url: can_create_page.then(|| req.app.location(&format!("{path}/create-page"))),
                new_label: "New page".to_owned(),
                edit_url: can_edit.then(|| req.app.location(&format!("{path}/edit"))),
                page_headings: Vec::new(),
                export_pdf_url: Some(req.app.location(&format!("{path}/export/pdf"))),
                page_id: None,
                screen: super::inertia::V2Screen::Chapter(json!({
                    "id": row.key.id,
                    "name": row.name,
                    "description": chapter["description"].as_str().unwrap_or_default(),
                    "author_name": author_name,
                    "updated_relative": updated_relative,
                    "tags": v2_tag_badges(req, chapter.get("tags")),
                    "reference_count": reference_count,
                    "references_url": references_url,
                    "is_favourite": is_favourite,
                    "can_create_page": can_create_page,
                    "create_page_url": req.app.location(&format!("{path}/create-page")),
                    "can_edit": can_edit,
                    "edit_url": req.app.location(&format!("{path}/edit")),
                    "can_copy": !mirrored && (req.actor()?.has(Permission::ChapterCreateAll) || req.actor()?.has(Permission::ChapterCreateOwn)),
                    "mirror": mirror.map(|(path, url)| json!({"path": path, "url": url})),
                    "copy_url": req.app.location(&format!("{path}/copy")),
                    "can_move": can_edit && can_delete,
                    "move_url": req.app.location(&format!("{path}/move")),
                    "can_permissions": can_permissions,
                    "permissions_url": req.app.location(&format!("{path}/permissions")),
                    "can_delete": can_delete,
                    "delete_url": req.app.location(&format!("{path}/delete")),
                    "can_export": can_export,
                    "export_pdf_url": req.app.location(&format!("{path}/export/pdf")),
                    "export_md_url": req.app.location(&format!("{path}/export/markdown")),
                    "export_html_url": req.app.location(&format!("{path}/export/html")),
                    "export_txt_url": req.app.location(&format!("{path}/export/plaintext")),
                    "export_zip_url": req.app.location(&format!("{path}/export/zip")),
                    "pages": pages,
                })),
            };
            super::inertia::render_shell(req, path, shell).await
        }
        PageKind => Err(missing()),
    }
}

async fn render_v2_page(
    req: &mut WebRequest<'_>,
    path: &str,
    page: &Page,
    book: &Entity,
    is_home: bool,
    data: Value,
) -> Result<Response> {
    let repo = &req.app.repo;
    let actor = req.actor()?;
    let now = jiff::ZonedDateTime::now();
    let (author_name, author_initials, author_hue, author_avatar) = v2_author_info(req, &page.entity).await?;
    let updated_relative = v2_relative_time(&page.entity, &now, &req.ctx.locale);
    let parent_shelf = v2_book_parent_shelf(req, book.key.id).await?;

    let mut breadcrumbs = Vec::new();
    if let Some((_, ref sname, ref surl)) = parent_shelf {
        breadcrumbs.push(json!({
            "label": sname,
            "url": surl,
            "crumb_kind": "shelf",
            "current": false,
            "navigable": true,
        }));
    }
    breadcrumbs.push(json!({
        "label": book.name,
        "url": req.app.location(&book_url(&book.slug)),
        "crumb_kind": "book",
        "current": false,
        "navigable": true,
    }));
    let chapter_id = data["chapter"]
        .get("id")
        .and_then(Value::as_u64)
        .filter(|id| *id != 0);
    if chapter_id.is_some() {
        breadcrumbs.push(json!({
            "label": data["chapter"]["name"].as_str().unwrap_or_default(),
            "url": req.app.location(data["chapter"]["url"].as_str().unwrap_or_default()),
            "crumb_kind": "chapter",
            "current": false,
            "navigable": true,
        }));
    }
    let ancestors = repo
        .page_ancestors(actor, page.entity.key.id)
        .await?
        .ok_or_else(missing)?;
    for parent in &ancestors {
        breadcrumbs.push(json!({
            "label": parent.name,
            "url": req.app.location(&url(parent, &book.slug, false)),
            "crumb_kind": "page",
            "current": false,
            "navigable": true,
        }));
    }
    breadcrumbs.push(json!({
        "label": page.entity.name,
        "url": req.app.location(path),
        "crumb_kind": "",
        "current": true,
        "navigable": true,
    }));

    let backlinks = v2_backlinks(req, page.entity.key).await?;
    let children = repo
        .sub_pages(actor, page.entity.key.id, false)
        .await?
        .unwrap_or_default();
    let ids: Vec<_> = children.iter().map(|child| child.key.id).collect();
    let extensions = repo.page_extensions_batch(&ids).await?;
    let sub_pages: Vec<_> = children
        .iter()
        .map(|child| {
            let status = extensions.get(&child.key.id).and_then(|ext| ext.workflow_status);
            json!({
                "id": child.key.id,
                "name": child.name,
                "url": req.app.location(&url(child, &book.slug, false)),
                "status": status.map(|value| value.as_str()),
                "status_label": status.map(graph::status_label).unwrap_or_default(),
            })
        })
        .collect();
    let mirror = &data["mirror"];
    let mirrored = !mirror.is_null();
    let mut new_sub_page_url = String::new();
    if !mirrored
        && ancestors.len() < usize::from(oxshelf_core::knowledge_graph::MAX_SUBPAGE_DEPTH)
        && access(req, &page.entity, Permission::PageUpdate).await?
    {
        let parent = if let Some(id) = page.entity.chapter_id.filter(|id| *id != 0) {
            repo.visible_graph_entity(actor, EntityKey::new(id, Chapter))
                .await?
        } else {
            Some(book.clone())
        };
        if let Some(parent) = parent
            && access(req, &parent, Permission::PageCreate).await?
        {
            let base = url(&parent, &book.slug, false);
            new_sub_page_url = req
                .app
                .location(&format!("{base}/create-page?parent_page={}", page.entity.key.id));
        }
    }
    let (html, headings, toc_id_prefix) = v2_prose_with_drawer_prefix(req, page, &data).await?;

    let attachment_service = AttachmentService::new(repo, &req.app.media_storage).for_page_manager();
    let page_id = page.entity.key.id;
    let can_manage_media = if mirrored || actor.is_guest() {
        false
    } else {
        match attachment_service.can_edit_page(actor, page_id).await {
            Ok(can_edit) => can_edit,
            Err(oxshelf_core::DomainError::NotFound) => false,
            Err(error) => return Err(error.into()),
        }
    };
    let attachment_page = bounded_list_page(req.query.text("attachments_page"));
    let (attachments, attachments_more, can_read_media) = if can_manage_media {
        (Vec::new(), false, true)
    } else {
        match reader_attachments(req, page_id, attachment_page).await {
            Ok((rows, more)) => (rows, more, true),
            Err(Failure::Status(StatusCode::NOT_FOUND)) => (Vec::new(), false, false),
            Err(error) => return Err(error),
        }
    };
    let disabled = SettingsRepo::new(repo).get("app-disable-comments").await?;
    let comments_enabled = can_read_media
        && match disabled {
            Value::Bool(value) => !value,
            Value::String(value) => matches!(value.as_str(), "" | "0"),
            Value::Number(value) => value.as_f64() == Some(0.0),
            Value::Array(value) => value.is_empty(),
            Value::Object(value) => value.is_empty(),
            Value::Null => true,
        };
    let page_base_path = url(&page.entity, &book.slug, false);
    let attachment_link = |page| {
        req.app.location(&format!(
            "{page_base_path}?attachments_page={page}#ox-reader-attachments"
        ))
    };
    let reference_count = backlinks.len();
    let references_url = req.app.location(&format!("{page_base_path}/references"));
    let can_edit = !mirrored && access(req, &page.entity, Permission::PageUpdate).await?;
    let can_create_page = !mirrored
        && repo.visible_mirror_source(actor, book.key).await?.is_none()
        && access(req, book, Permission::PageCreate).await?;
    let shell = super::inertia::V2ShellData {
        page_title: if is_home {
            String::new()
        } else {
            page.entity.name.clone()
        },
        active_nav: if is_home { "home" } else { "" },
        active_shelf_id: parent_shelf.as_ref().map(|(id, _, _)| *id),
        active_book_id: Some(book.key.id),
        active_chapter_id: chapter_id,
        active_page_id: Some(page.entity.key.id),
        breadcrumbs,
        new_url: can_create_page.then(|| req.app.location(&format!("{}/create-page", book_url(&book.slug)))),
        new_label: "New page".to_owned(),
        edit_url: can_edit.then(|| req.app.location(&format!("{page_base_path}/edit"))),
        page_headings: headings.clone(),
        export_pdf_url: Some(req.app.location(&format!("{page_base_path}/export/pdf"))),
        page_id: Some(page.entity.key.id),
        screen: super::inertia::V2Screen::Page(json!({
            "id": page.entity.key.id,
            "name": page.entity.name,
            "html": html,
            "mirror": mirror,
            "sub_pages": sub_pages,
            "new_sub_page_url": new_sub_page_url,
            "graph_url": req.app.location(&format!("/ajax/graph/page/{}?hops=2", page.entity.key.id)),
            "author_name": author_name,
            "author_initials": author_initials,
            "author_hue": author_hue,
            "author_avatar": author_avatar,
            "updated_relative": updated_relative,
            "tags": v2_tag_badges(req, data.get("tags")),
            "headings": headings,
            "toc_id_prefix": toc_id_prefix,
            "backlinks": backlinks,
            "reference_count": reference_count,
            "references_url": references_url,
            "attachments": attachments,
            "reader_attachments": can_read_media && (!attachments.is_empty() || attachment_page > 1 || attachments_more),
            "attachment_endpoint": req.app.location(&format!("/ajax/pages/{page_id}/attachments")),
            "attachments_prev": if attachment_page > 1 { attachment_link(attachment_page - 1) } else { String::new() },
            "attachments_next": if attachments_more { attachment_link(attachment_page + 1) } else { String::new() },
            "can_manage_media": can_manage_media,
            "comments_enabled": comments_enabled,
        })),
    };
    super::inertia::render_shell(req, path, shell).await
}

async fn render_v2_recently_updated(
    req: &mut WebRequest<'_>,
    entities: Vec<Value>,
    pager: Value,
) -> Result<Response> {
    let current_page = page_number(req);
    let prev_url = pager
        .get("previous")
        .and_then(Value::as_str)
        .map(|p| req.app.location(p))
        .unwrap_or_default();
    let next_url = pager
        .get("next")
        .and_then(Value::as_str)
        .map(|p| req.app.location(p))
        .unwrap_or_default();
    let has_pagination = !prev_url.is_empty() || !next_url.is_empty();
    let pages: Vec<Value> = entities
        .into_iter()
        .map(|item| {
            let rel = item["updated_at_relative"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("recently");
            json!({
                "name": item["name"].as_str().unwrap_or_default(),
                "excerpt": item["excerpt"].as_str().unwrap_or_default(),
                "url": req.app.location(item["url"].as_str().unwrap_or_default()),
                "updated_relative": rel,
            })
        })
        .collect();
    let shell = super::inertia::V2ShellData {
        page_title: "Recently Updated Pages".to_owned(),
        active_nav: "recent",
        active_shelf_id: None,
        active_book_id: None,
        active_chapter_id: None,
        active_page_id: None,
        breadcrumbs: vec![json!({
            "label": "Recently updated",
            "url": req.app.location("/pages/recently-updated"),
            "crumb_kind": "",
            "current": true,
            "navigable": true,
        })],
        new_url: None,
        new_label: String::new(),
        edit_url: None,
        page_headings: Vec::new(),
        export_pdf_url: None,
        page_id: None,
        screen: super::inertia::V2Screen::RecentlyUpdated(json!({
            "pages": pages,
            "page": current_page,
            "has_pagination": has_pagination,
            "prev_url": prev_url,
            "next_url": next_url,
        })),
    };
    super::inertia::render_shell(req, "/pages/recently-updated", shell).await
}

pub(super) async fn v2_backlinks(req: &WebRequest<'_>, key: EntityKey) -> Result<Vec<Value>> {
    let mut backlinks = Vec::new();
    for (src, book_slug) in ReferenceStore::new(&req.app.repo)
        .incoming(req.actor()?, key)
        .await?
    {
        let bslug = book_slug.unwrap_or_default();
        backlinks.push(json!({
            "id": src.key.id,
            "kind": graph::kind_name(src.key.kind),
            "name": src.name,
            "book_name": bslug,
            "url": req.app.location(&url(&src, &bslug, false)),
        }));
    }
    Ok(backlinks)
}

pub(super) async fn v2_prose(
    req: &WebRequest<'_>,
    page: &Page,
    data: &Value,
) -> Result<(String, Vec<Value>)> {
    let (html, headings, _) = v2_prose_with_drawer_prefix(req, page, data).await?;
    Ok((html, headings))
}

async fn v2_prose_with_drawer_prefix(
    req: &WebRequest<'_>,
    page: &Page,
    data: &Value,
) -> Result<(String, Vec<Value>, String)> {
    v2_prose_for_actor(
        req.app,
        req.actor()?,
        page,
        data["html"].as_str().unwrap_or_default(),
    )
    .await
}

pub(super) async fn v2_page_headings_for_anchor_resolution(
    app: &WebApp,
    actor: &oxshelf_core::auth::UserContext,
    page: &Page,
) -> Result<Vec<Value>> {
    v2_page_headings_for_actor_inner(app, actor, page, false).await
}

async fn v2_page_headings_for_actor_inner(
    app: &WebApp,
    actor: &oxshelf_core::auth::UserContext,
    page: &Page,
    resolve_heading_anchors: bool,
) -> Result<Vec<Value>> {
    let rendered = if page.html.contains("{{@") {
        PageIncludeParser::new(&app.repo, actor).render(page).await?
    } else {
        ContentOptions::default().prepare(&page.html)?.1
    };
    let (_, headings, _) =
        v2_prose_for_actor_inner(app, actor, page, &rendered, resolve_heading_anchors).await?;
    Ok(headings)
}

fn unique_toc_prefix(ids: &std::collections::HashSet<String>) -> String {
    let collides = |prefix: &str| {
        ["tab-1", "tab-2", "panel-1", "panel-2"]
            .iter()
            .any(|part| ids.contains(&format!("{prefix}-{part}")))
    };
    if !collides("ox-toc-drawer") {
        return "ox-toc-drawer".to_owned();
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("ox-toc-drawer-{suffix}");
        if !collides(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

async fn v2_prose_for_actor(
    app: &WebApp,
    actor: &oxshelf_core::auth::UserContext,
    page: &Page,
    raw_html: &str,
) -> Result<(String, Vec<Value>, String)> {
    v2_prose_for_actor_inner(app, actor, page, raw_html, true).await
}

async fn v2_prose_for_actor_inner(
    app: &WebApp,
    actor: &oxshelf_core::auth::UserContext,
    page: &Page,
    raw_html: &str,
    resolve_heading_anchors: bool,
) -> Result<(String, Vec<Value>, String)> {
    let html =
        graph::page_prose_for_actor_with_anchors(app, actor, page, raw_html, resolve_heading_anchors).await?;
    let doc = dom_query::Document::fragment(html.as_str());
    let mut ids = std::collections::HashSet::new();
    let mut reserved_non_heading_ids = std::collections::HashSet::new();
    for node in doc.select("[id]").nodes() {
        let Some(id) = node.attr("id").filter(|id| !id.is_empty()) else {
            continue;
        };
        let id = id.to_string();
        let is_heading = node.node_name().is_some_and(|name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
            )
        });
        if !is_heading {
            reserved_non_heading_ids.insert(id.clone());
        }
        ids.insert(id);
    }
    let mut index = 0;
    let mut seen_heading_ids = std::collections::HashSet::new();
    for node in doc.select("h1,h2,h3,h4,h5,h6").nodes() {
        if let Some(existing) = node.attr("id").filter(|id| !id.is_empty())
            && !reserved_non_heading_ids.contains(existing.as_ref())
            && seen_heading_ids.insert(existing.to_string())
        {
            continue;
        }
        let id = loop {
            index += 1;
            let id = format!("ox-heading-{index}");
            if ids.insert(id.clone()) {
                seen_heading_ids.insert(id.clone());
                break id;
            }
        };
        node.set_attr("id", &id);
    }
    let toc_prefix = unique_toc_prefix(&ids);
    oxshelf_core::entities::restore_initial_line_feeds(&doc);
    let html = doc.html_root().inner_html().to_string();
    let rows = serde_json::to_value(page_headings(&html)).map_err(|_| Failure::Internal)?;
    Ok((html, v2_headings(&rows), toc_prefix))
}

fn v2_headings(rows: &Value) -> Vec<Value> {
    rows.as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|h| {
                    let link = h.get("link").and_then(Value::as_str)?;
                    let id = link.strip_prefix('#').unwrap_or(link);
                    let text = h.get("text").and_then(Value::as_str)?.trim();
                    if id.is_empty() || text.is_empty() {
                        return None;
                    }
                    Some(json!({
                        "id": id,
                        "text": text,
                        "level": h.get("level").and_then(Value::as_u64).unwrap_or(1),
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}
