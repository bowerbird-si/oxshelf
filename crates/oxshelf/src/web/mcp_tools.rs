use oxshelf_core::{
    DomainResult,
    api_content::{ContentList, CoveredContainer, api_timestamp},
    collaboration::{Comment, CommentChange, CommentRepo, Tag, TagRepo},
    entities::{ContainerPatch, FieldUpdate},
    models::{Entity, EntityKey, EntityType, EntityType::*, Page},
    revisions::{PageInput, content_editor},
    search::{SearchOptions, SearchRunner, SearchScope},
    trash::TrashCan,
};

use super::*;

#[derive(Clone, Copy)]
enum Action {
    Search,
    List(EntityType),
    Get(EntityType),
    Create(EntityType),
    Update(EntityType),
    Delete(EntityType),
    Tags,
    UpdateTags,
    Comments,
    CreateComment,
    UpdateComment,
    DeleteComment,
    Revisions,
    Revision,
    Restore,
}

#[derive(Clone, Copy)]
enum Kind {
    Id,
    U32,
    Offset,
    Limit,
    Text(usize),
    Flag,
    Entity,
    Tags,
}

const ID: Kind = Kind::Id;
const OFFSET: Kind = Kind::Offset;
const LIMIT: Kind = Kind::Limit;
const NAME: Kind = Kind::Text(255);
const DESCRIPTION: Kind = Kind::Text(2000);
const BODY: Kind = Kind::Text(2 * 1024 * 1024);
const SUMMARY: Kind = Kind::Text(180);
const COUNTER: Kind = Kind::U32;
const BOOL: Kind = Kind::Flag;

impl Kind {
    fn schema(self) -> Value {
        match self {
            Self::Id => json!({"type":"integer","minimum":1}),
            Self::U32 => json!({"type":"integer","minimum":0,"maximum":u32::MAX}),
            Self::Offset => json!({"type":"integer","minimum":0,"maximum":u32::MAX,"default":0}),
            Self::Limit => json!({"type":"integer","minimum":1,"maximum":50,"default":20}),
            Self::Text(max) => json!({"type":"string","maxLength":max}),
            Self::Flag => json!({"type":"boolean"}),
            Self::Entity => json!({"type":"string","enum":["bookshelf","book","chapter","page"]}),
            Self::Tags => json!({"type":"array","maxItems":50,"items":{
                "type":"object","additionalProperties":false,"required":["name"],
                "properties":{"name":{"type":"string","minLength":1,"maxLength":255},"value":{"type":"string","maxLength":255}}
            }}),
        }
    }

    fn accepts(self, value: &Value) -> bool {
        match self {
            Self::Id => value.as_u64().is_some_and(|id| id > 0),
            Self::U32 | Self::Offset => value.as_u64().is_some_and(|n| u32::try_from(n).is_ok()),
            Self::Limit => value.as_u64().is_some_and(|n| n > 0),
            Self::Text(max) => value.as_str().is_some_and(|s| s.chars().count() <= max),
            Self::Flag => value.is_boolean(),
            Self::Entity => value
                .as_str()
                .is_some_and(|s| matches!(s, "bookshelf" | "book" | "chapter" | "page")),
            Self::Tags => value.as_array().is_some_and(|tags| {
                tags.len() <= 50
                    && tags.iter().all(|tag| {
                        tag.as_object().is_some_and(|fields| {
                            fields.keys().all(|key| matches!(key.as_str(), "name" | "value"))
                                && fields.get("name").and_then(Value::as_str).is_some_and(|name| {
                                    !name.trim().is_empty() && name.chars().count() <= 255
                                })
                                && fields
                                    .get("value")
                                    .is_none_or(|value| Kind::Text(255).accepts(value))
                        })
                    })
            }),
        }
    }
}

pub(super) struct Tool {
    name: &'static str,
    description: &'static str,
    action: Action,
    required: &'static [(&'static str, Kind)],
    optional: &'static [(&'static str, Kind)],
}

macro_rules! tools {
    ($($name:ident: $action:expr, $description:literal, [$($required:ident : $kind:expr),*], [$($optional:ident : $optional_kind:expr),*];)*) => {
        static TOOLS: &[Tool] = &[$(Tool {
            name: stringify!($name), description: $description, action: $action,
            required: &[$((stringify!($required), $kind)),*], optional: &[$((stringify!($optional), $optional_kind)),*],
        }),*];
    };
}

tools! {
    search_wiki: Action::Search, "Search visible wiki content, using BookStack search syntax.", [query: Kind::Text(4096)], [limit: LIMIT, offset: OFFSET];
    list_shelves: Action::List(Shelf), "List visible shelves.", [], [limit: LIMIT, offset: OFFSET];
    get_shelf: Action::Get(Shelf), "Read a visible shelf.", [id: ID], [];
    list_books: Action::List(Book), "List visible books.", [], [limit: LIMIT, offset: OFFSET];
    get_book: Action::Get(Book), "Read a visible book.", [id: ID], [];
    list_chapters: Action::List(Chapter), "List visible chapters, optionally in one book.", [], [book_id: ID, limit: LIMIT, offset: OFFSET];
    get_chapter: Action::Get(Chapter), "Read a visible chapter.", [id: ID], [];
    list_pages: Action::List(Page), "List visible pages, optionally in one book or chapter.", [], [book_id: ID, chapter_id: ID, limit: LIMIT, offset: OFFSET];
    get_page: Action::Get(Page), "Read a visible page and its current revision_count.", [id: ID], [];
    list_tags: Action::Tags, "List visible tag groups, optionally filtered by name or search text.", [], [name: NAME, query: Kind::Text(255), offset: OFFSET, limit: LIMIT];
    list_comments: Action::Comments, "List comments on a visible published page.", [page_id: ID], [limit: LIMIT, offset: OFFSET];
    list_page_revisions: Action::Revisions, "List published revision headers on a visible page. Requires RevisionViewAll.", [page_id: ID], [limit: LIMIT, offset: OFFSET];
    get_page_revision: Action::Revision, "Read a published page revision and any MCP attribution. Requires RevisionViewAll.", [page_id: ID, revision_id: ID], [];
    create_shelf: Action::Create(Shelf), "Create a shelf.", [name: NAME], [description_html: DESCRIPTION];
    update_shelf: Action::Update(Shelf), "Update a shelf's name or description.", [id: ID], [name: NAME, description_html: DESCRIPTION];
    create_book: Action::Create(Book), "Create a book.", [name: NAME], [description_html: DESCRIPTION];
    update_book: Action::Update(Book), "Update a book's name or description.", [id: ID], [name: NAME, description_html: DESCRIPTION];
    create_chapter: Action::Create(Chapter), "Create a chapter in a book.", [book_id: ID, name: NAME], [description_html: DESCRIPTION];
    update_chapter: Action::Update(Chapter), "Update a chapter's name or description.", [id: ID], [name: NAME, description_html: DESCRIPTION];
    create_page: Action::Create(Page), "Publish a page. Supply book_id or chapter_id, and html or markdown.", [name: NAME], [book_id: ID, chapter_id: ID, html: BODY, markdown: BODY, summary: SUMMARY];
    update_page: Action::Update(Page), "Edit a page only if expected_revision_count matches the current get_page result.", [id: ID, expected_revision_count: COUNTER], [name: NAME, html: BODY, markdown: BODY, summary: SUMMARY];
    restore_page_revision: Action::Restore, "Restore a published version as a new revision. Requires page update and RevisionViewAll.", [page_id: ID, revision_id: ID, expected_revision_count: COUNTER], [];
    create_comment: Action::CreateComment, "Comment on a published page. reply_to is the parent comment's local_id.", [page_id: ID, html: BODY], [reply_to: ID];
    update_comment: Action::UpdateComment, "Edit a comment or set its archive state.", [id: ID], [html: BODY, archived: BOOL];
    update_entity_tags: Action::UpdateTags, "Replace all tags on a visible, editable entity. An empty list clears them.", [id: ID, entity_type: Kind::Entity, tags: Kind::Tags], [];
    delete_shelf: Action::Delete(Shelf), "Move a shelf to the recycle bin.", [id: ID], [];
    delete_book: Action::Delete(Book), "Move a book and its contents to the recycle bin.", [id: ID], [];
    delete_chapter: Action::Delete(Chapter), "Move a chapter and its contents to the recycle bin.", [id: ID], [];
    delete_page: Action::Delete(Page), "Move a page to the recycle bin.", [id: ID], [];
    delete_comment: Action::DeleteComment, "Delete a comment.", [id: ID], [];
}

pub(super) fn tools() -> impl Iterator<Item = &'static Tool> {
    TOOLS.iter()
}

pub(super) fn find(name: &str) -> Option<&'static Tool> {
    tools().find(|tool| tool.name == name)
}

impl Tool {
    pub(super) const fn scope(&self) -> &'static str {
        match self.action {
            Action::Create(_)
            | Action::Update(_)
            | Action::Restore
            | Action::UpdateTags
            | Action::CreateComment
            | Action::UpdateComment => "mcp:write",
            Action::Delete(_) | Action::DeleteComment => "mcp:delete",
            _ => "mcp:read",
        }
    }

    pub(super) fn schema(&self) -> Value {
        let properties: Map<String, Value> = self
            .required
            .iter()
            .chain(self.optional)
            .map(|(name, kind)| ((*name).into(), kind.schema()))
            .collect();
        let mut input = json!({"type":"object","properties":properties,"additionalProperties":false,
            "required": self.required.iter().map(|(name, _)| *name).collect::<Vec<_>>()});
        if matches!(self.action, Action::Create(Page)) {
            input["allOf"] = json!([
                {"anyOf":[{"required":["book_id"]},{"required":["chapter_id"]}]},
                {"oneOf":[{"required":["html"]},{"required":["markdown"]}]}
            ]);
        } else if matches!(self.action, Action::Update(Page)) {
            input["not"] = json!({"required":["html", "markdown"]});
        } else if matches!(self.action, Action::UpdateComment) {
            input["anyOf"] = json!([{"required":["html"]},{"required":["archived"]}]);
        }
        let read = self.scope() == "mcp:read";
        json!({
            "name": self.name, "description": self.description, "inputSchema": input,
            "annotations": {
                "readOnlyHint": read,
                "destructiveHint": !read && !matches!(self.action, Action::Create(_) | Action::CreateComment),
                "idempotentHint": read,
                "openWorldHint": false
            }
        })
    }

    pub(super) async fn call(
        &self,
        app: &WebApp,
        actor: &UserContext,
        input: Option<&Value>,
    ) -> sqlx::Result<Value> {
        let empty = Map::new();
        let input = match input {
            Some(Value::Object(input)) => Some(input),
            Some(_) => None,
            None => Some(&empty),
        };
        let result = if let Some(fields) = input {
            match self.validate(fields) {
                Ok(()) => self.execute(app, actor, Args(fields)).await,
                Err(error) => Err(error),
            }
        } else {
            Err(DomainError::Invalid("arguments must be a JSON object"))
        };
        let page_id = input.and_then(|fields| fields.get("page_id").or_else(|| fields.get("id")));
        let (data, error) = match result {
            Ok(data) => (data, false),
            Err(DomainError::Database(error)) => return Err(error),
            Err(error) => (error_value(error, page_id), true),
        };
        Ok(json!({
            "content": [{"type":"text","text":data.to_string()}],
            "structuredContent": data,
            "isError": error
        }))
    }

    fn validate(&self, fields: &Map<String, Value>) -> DomainResult<()> {
        if self.required.iter().any(|(name, _)| !fields.contains_key(*name)) {
            return Err(DomainError::Invalid("A required tool argument is missing"));
        }
        for (name, value) in fields {
            if !self
                .required
                .iter()
                .chain(self.optional)
                .any(|(key, kind)| name == key && kind.accepts(value))
            {
                return Err(DomainError::Invalid(
                    "An argument is unknown or has an invalid value",
                ));
            }
        }
        Ok(())
    }

    async fn execute(&self, app: &WebApp, actor: &UserContext, args: Args<'_>) -> DomainResult<Value> {
        let repo = &app.repo;
        match self.action {
            Action::Search => search(app, actor, args).await,
            Action::List(kind) => list(app, actor, kind, args).await,
            Action::Get(kind) => get(repo, actor, EntityKey::new(args.id("id")?, kind)).await,
            Action::Create(Page) => save_page(repo, actor, args, None).await,
            Action::Update(Page) => save_page(repo, actor, args, Some(args.id("id")?)).await,
            Action::Create(kind) => save_container(app, actor, kind, args, None).await,
            Action::Update(kind) => save_container(app, actor, kind, args, Some(args.id("id")?)).await,
            Action::Delete(kind) => {
                let key = EntityKey::new(args.id("id")?, kind);
                visible(repo, actor, key).await?;
                TrashCan::new(repo).soft_destroy(actor, key).await?;
                Ok(json!({"id":key.id,"deleted":true}))
            }
            Action::Tags => {
                let rows = TagRepo::new(repo)
                    .list(
                        actor,
                        args.text("query").unwrap_or_default(),
                        args.text("name").unwrap_or_default(),
                        false,
                        false,
                        args.offset(),
                    )
                    .await?;
                Ok(page_of(rows, args))
            }
            Action::UpdateTags => {
                let kind = EntityType::try_from(args.text("entity_type").unwrap_or_default().to_owned())
                    .map_err(|_| DomainError::Invalid("Invalid entity type"))?;
                let key = EntityKey::new(args.id("id")?, kind);
                let tags: Vec<Tag> = serde_json::from_value(args.0["tags"].clone())
                    .map_err(|_| DomainError::Invalid("Invalid tags"))?;
                TagRepo::new(repo).replace(actor, key, &tags).await?;
                Ok(json!({"id":key.id,"tags":tags}))
            }
            Action::Comments | Action::CreateComment | Action::UpdateComment | Action::DeleteComment => {
                comments(self.action, repo, actor, args).await
            }
            Action::Revisions | Action::Revision | Action::Restore => {
                revisions(self.action, repo, actor, args).await
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Args<'a>(&'a Map<String, Value>);

impl<'a> Args<'a> {
    fn id(self, name: &str) -> DomainResult<u64> {
        self.int(name)
            .ok_or(DomainError::Invalid("An identifier is required"))
    }

    fn int(self, name: &str) -> Option<u64> {
        self.0.get(name).and_then(Value::as_u64)
    }

    fn u32(self, name: &str) -> DomainResult<u32> {
        u32::try_from(self.id(name)?).map_err(|_| DomainError::Invalid("An integer is out of range"))
    }

    fn text(self, name: &str) -> Option<&'a str> {
        self.0.get(name).and_then(Value::as_str)
    }

    fn limit(self) -> u32 {
        self.int("limit").unwrap_or(20).min(50) as u32
    }

    fn offset(self) -> u64 {
        self.int("offset").unwrap_or_default()
    }
}

fn error_value(error: DomainError, page_id: Option<&Value>) -> Value {
    let (code, message) = match error {
        DomainError::RevisionConflict {
            actual, updated_at, ..
        } => {
            return json!({
                "error": "revision_conflict", "message": "Read the current page before attempting another edit.",
                "current_revision_count": actual, "updated_at": updated_at.map(api_timestamp), "page_id": page_id,
            });
        }
        error @ DomainError::MirroredReadOnly { .. } => {
            return json!({"error":"mirrored_read_only","message":error.to_string()});
        }
        DomainError::NotFound => ("not_found", "The requested record is not available."),
        DomainError::Forbidden => (
            "forbidden",
            "The account does not have permission for this operation.",
        ),
        DomainError::Invalid(message) => ("invalid_arguments", message),
        DomainError::Html(_) => ("invalid_content", "The content could not be sanitized."),
        _ => ("operation_failed", "The operation could not be completed."),
    };
    json!({"error":code,"message":message})
}

fn page_of<T: Serialize>(mut rows: Vec<T>, args: Args<'_>) -> Value {
    let limit = args.limit() as usize;
    let more = rows.len() > limit;
    rows.truncate(limit);
    json!({"items":rows, "next_offset":more.then(|| args.offset() + u64::from(args.limit()))})
}

async fn search(app: &WebApp, actor: &UserContext, args: Args<'_>) -> DomainResult<Value> {
    let query = args.text("query").unwrap_or_default();
    if query.trim().is_empty() {
        return Err(DomainError::Invalid("A search query is required"));
    }
    let opts = SearchOptions::parse(query, true);
    let result = SearchRunner::for_api(&app.repo, actor)
        .with_embeddings(app.embedding_provider())
        .run_offset(&opts, SearchScope::All, args.offset(), args.limit())
        .await?;
    let items = result
        .results
        .iter()
        .map(|item| {
            let mut row = entity_json(&item.entity);
            row["excerpt"] = json!(item.excerpt);
            if let Some(ref anchor) = item.matched_anchor {
                row["matched_anchor"] = json!(anchor);
            }
            if let Some(ref heading) = item.matched_heading {
                row["matched_heading"] = json!(heading);
            }
            if let Some(score) = item.score {
                row["score"] = json!(score);
            }
            row
        })
        .collect::<Vec<_>>();
    let next = args.offset() + items.len() as u64;
    Ok(
        json!({"items":items, "total":result.total, "next_offset":(next < result.total as u64).then_some(next)}),
    )
}

async fn list(app: &WebApp, actor: &UserContext, kind: EntityType, args: Args<'_>) -> DomainResult<Value> {
    let count = args.limit().to_string();
    let offset = args.offset().to_string();
    let book = args.int("book_id").map(|id| id.to_string());
    let chapter = args.int("chapter_id").map(|id| id.to_string());
    let mut params = vec![
        ("count", count.as_str()),
        ("offset", offset.as_str()),
        ("sort", "id"),
    ];
    if let Some(book) = book.as_deref() {
        params.push(("filter[book_id]", book));
    }
    if let Some(chapter) = chapter.as_deref() {
        params.push(("filter[chapter_id]", chapter));
    }
    let mut rows = app
        .repo
        .api_content_list(actor, &app.config, ContentList::Entity(kind), params)
        .await?;
    // The REST projection includes the parent book slug regardless of book visibility.
    for row in &mut rows.data {
        if let Some(row) = row.as_object_mut() {
            row.remove("book_slug");
        }
    }
    let next = args.offset() + rows.data.len() as u64;
    Ok(json!({"items":rows.data, "total":rows.total, "next_offset":(next < rows.total).then_some(next)}))
}

async fn visible(repo: &Repository, actor: &UserContext, key: EntityKey) -> DomainResult<Entity> {
    repo.visible_entity(actor, key)
        .await?
        .ok_or(DomainError::NotFound)
}

fn entity_json(e: &Entity) -> Value {
    json!({
        "id":e.key.id,"type":e.key.kind,"name":e.name,"slug":e.slug,"book_id":e.book_id,"chapter_id":e.chapter_id,
        "created_at": e.created_at.map(api_timestamp), "updated_at":e.updated_at.map(api_timestamp),
    })
}

fn page_json(p: &Page) -> Value {
    let mut value = entity_json(&p.entity);
    value["html"] = json!(p.html);
    value["markdown"] = json!(p.markdown);
    value["draft"] = json!(p.draft);
    value["revision_count"] = json!(p.revision_count);
    value
}

async fn get(repo: &Repository, actor: &UserContext, key: EntityKey) -> DomainResult<Value> {
    let (entity, data) = match key.kind {
        Shelf => repo
            .visible_shelf(actor, key.id)
            .await?
            .map(|row| (row.entity, row.data)),
        Book => repo
            .visible_book(actor, key.id)
            .await?
            .map(|row| (row.entity, row.data)),
        Chapter => repo
            .visible_chapter(actor, key.id)
            .await?
            .map(|row| (row.entity, row.data)),
        Page => {
            let mut page = repo
                .visible_page(actor, key.id)
                .await?
                .ok_or(DomainError::NotFound)?;
            page.html = oxshelf_core::references::PageIncludeParser::new(repo, actor)
                .render_api(&page)
                .await?;
            return Ok(page_json(&page));
        }
    }
    .ok_or(DomainError::NotFound)?;
    let mut value = entity_json(&entity);
    value["description"] = json!(data.description);
    value["description_html"] = json!(data.description_html);
    Ok(value)
}

async fn save_container(
    app: &WebApp,
    actor: &UserContext,
    kind: EntityType,
    args: Args<'_>,
    id: Option<u64>,
) -> DomainResult<Value> {
    let repo = &app.repo;
    let patch = ContainerPatch {
        name: args.text("name"),
        description_html: args.text("description_html"),
        ..Default::default()
    };
    if let Some(id) = id {
        visible(repo, actor, EntityKey::new(id, kind)).await?;
    }
    let key = match (kind, id) {
        (Chapter, None) => EntityKey::new(
            repo.api_create_chapter(actor, args.id("book_id")?, &patch, None)
                .await?,
            kind,
        ),
        (Chapter, Some(id)) => repo.api_update_chapter(actor, id, &patch, None, None).await?.key,
        (Shelf | Book, _) => {
            let target = match (kind, id) {
                (_, Some(id)) => CoveredContainer::Update(EntityKey::new(id, kind)),
                (Shelf, None) => CoveredContainer::CreateShelf,
                _ => CoveredContainer::CreateBook,
            };
            repo.api_save_covered_container(
                actor,
                &app.media_storage,
                target,
                &patch,
                None,
                FieldUpdate::Keep,
            )
            .await?
        }
        _ => return Err(DomainError::Invalid("Not a wiki container")),
    };
    Ok(json!({"id":key.id,"type":key.kind}))
}

async fn save_page(
    repo: &Repository,
    actor: &UserContext,
    args: Args<'_>,
    id: Option<u64>,
) -> DomainResult<Value> {
    let (html, markdown) = (args.text("html"), args.text("markdown"));
    if html.is_some() && markdown.is_some() || (id.is_none() && html.is_none() && markdown.is_none()) {
        return Err(DomainError::Invalid("Supply HTML or Markdown, not both"));
    }
    let input = PageInput {
        name: args.text("name"),
        html: html.or_else(|| markdown.filter(|value| value.is_empty())),
        markdown,
        editor: content_editor(markdown, html),
        summary: args.text("summary"),
        expected_revision_count: id.map(|_| args.u32("expected_revision_count")).transpose()?,
        ..Default::default()
    };
    let page = if let Some(id) = id {
        visible(repo, actor, EntityKey::new(id, Page)).await?;
        repo.api_update_page(actor, id, &input, None, None).await?
    } else {
        let chapter_id = args.int("chapter_id");
        let book_id = if let Some(chapter) = chapter_id {
            let parent = visible(repo, actor, EntityKey::new(chapter, Chapter)).await?;
            let book = parent.book_id.ok_or(DomainError::NotFound)?;
            if args.int("book_id").is_some_and(|provided| provided != book) {
                return Err(DomainError::Invalid("Chapter is not in the supplied book"));
            }
            book
        } else {
            args.id("book_id")?
        };
        repo.api_create_page(actor, (book_id, chapter_id), &input, None)
            .await?
    };
    Ok(page_json(&page))
}

fn comment_json(row: &Comment) -> Value {
    json!({"id":row.id,"page_id":row.commentable_id,"local_id":row.local_id,"parent_id":row.parent_id,
        "html":row.safe_html,"archived":row.archived,"author_id":row.author_id,
        "created_at":row.created_at.map(api_timestamp),"updated_at":row.updated_at.map(api_timestamp)})
}

async fn comments(
    action: Action,
    repo: &Repository,
    actor: &UserContext,
    args: Args<'_>,
) -> DomainResult<Value> {
    let comments = CommentRepo::new(repo);
    match action {
        Action::Comments => {
            let rows = comments
                .list_page(actor, args.id("page_id")?, args.limit() + 1, args.offset())
                .await?;
            Ok(page_of(rows.iter().map(comment_json).collect(), args))
        }
        Action::CreateComment => {
            let reply_to = args
                .int("reply_to")
                .map(i64::try_from)
                .transpose()
                .map_err(|_| DomainError::Invalid("reply_to is out of range"))?;
            let row = comments
                .api_create(
                    actor,
                    args.id("page_id")?,
                    args.text("html").unwrap_or_default(),
                    reply_to,
                    "",
                )
                .await?;
            Ok(comment_json(&row))
        }
        Action::UpdateComment => {
            let id = args.u32("id")?;
            let html = args.text("html");
            let archived = args.0.get("archived").and_then(Value::as_bool);
            if html.is_none() && archived.is_none() {
                return Err(DomainError::Invalid("Supply html or archived"));
            }
            let rows = comments
                .change(actor, id, CommentChange::ApiUpdate { html, archived })
                .await?;
            rows.iter()
                .find(|row| row.id == id)
                .map(comment_json)
                .ok_or(DomainError::NotFound)
        }
        Action::DeleteComment => {
            let id = args.u32("id")?;
            comments.change(actor, id, CommentChange::ApiDelete).await?;
            Ok(json!({"id":id,"deleted":true}))
        }
        _ => Err(DomainError::Invalid("Not a comment tool")),
    }
}

async fn revisions(
    action: Action,
    repo: &Repository,
    actor: &UserContext,
    args: Args<'_>,
) -> DomainResult<Value> {
    let page = args.id("page_id")?;
    visible(repo, actor, EntityKey::new(page, Page)).await?;
    if !actor.has(Permission::RevisionViewAll) {
        return Err(DomainError::Forbidden);
    }
    match action {
        Action::Revisions => {
            let rows = repo
                .list_revisions_by_id(actor, page, true, args.limit() + 1, args.offset())
                .await?;
            // The lookahead only drives pagination; do not load its author or attribution.
            let shown = rows.iter().take(args.limit() as usize);
            let attribution = repo
                .revision_attributions(&shown.clone().map(|row| row.id).collect::<Vec<_>>())
                .await?;
            let authors = repo
                .user_names(&shown.filter_map(|row| row.created_by).collect::<Vec<_>>())
                .await?;
            let rows = rows
                .into_iter()
                .map(|row| {
                    let author = row.created_by.and_then(|id| authors.get(&id)).map(String::as_str);
                    json!({
                        "id":row.id,"page_id":page,"name":row.name,"summary":row.summary,
                        "revision_number":row.revision_number,"created_at":row.created_at.map(api_timestamp),
                        "created_by":row.created_by,"author_name":author,
                        "mcp_attribution":revision_attribution_json(attribution.get(&row.id), author),
                    })
                })
                .collect();
            Ok(page_of(rows, args))
        }
        Action::Revision => {
            let row = repo
                .get_revision(actor, page, args.u32("revision_id")?)
                .await?
                .ok_or(DomainError::NotFound)?;
            let author = match row.created_by {
                Some(id) => repo.user(id).await?.map(|user| user.name),
                None => None,
            };
            let attribution = repo.revision_attribution(row.id).await?;
            Ok(
                json!({"id":row.id,"page_id":page,"name":row.name,"html":row.html,"markdown":row.markdown,
                "created_at":row.created_at.map(api_timestamp),"revision_number":row.revision_number,
                "summary":row.summary,"created_by":row.created_by,"author_name":author,
                "mcp_attribution":revision_attribution_json(attribution.as_ref(), author.as_deref())}),
            )
        }
        Action::Restore => {
            let revision = args.u32("revision_id")?;
            let current = repo
                .restore_revision_checked(actor, page, revision, Some(args.u32("expected_revision_count")?))
                .await?;
            Ok(page_json(&current))
        }
        _ => Err(DomainError::Invalid("Not a revision tool")),
    }
}

fn revision_attribution_json(
    attr: Option<&oxshelf_core::mcp::McpAttribution>,
    author: Option<&str>,
) -> Value {
    attr.map_or(Value::Null, |attr| {
        json!({"client_name":attr.client_name,"client_host":attr.client_host,"client_family":attr.client_family,
            "label":attr.format_actor_label(author.unwrap_or("Deleted user"))})
    })
}
