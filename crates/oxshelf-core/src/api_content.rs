//! Permission-scoped database projections for the content REST API.

use crate::db::{DbRow, QueryBuilder};
use crate::{
    DomainResult,
    auth::UserContext,
    config::OxShelfConfig,
    listing::{ListingPage, ListingQuery, ListingSpec},
    models::{Entity, EntityKey, EntityType},
    permissions::PermissionApplicator,
    repository::Repository,
};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;

/// Resource families supported by the content listing query.
///
/// ```
/// use oxshelf_core::{api_content::ContentList, models::EntityType};
/// let _books = ContentList::Entity(EntityType::Book);
/// ```
#[derive(Clone, Copy)]
pub enum ContentList {
    /// Shelf, book, chapter or page.
    Entity(EntityType),
    /// Attachments on visible published pages or the actor’s own drafts.
    Attachment,
    /// Gallery images and drawings.
    Image,
    /// Comments on published pages.
    Comment,
}

/// Formats a BookStack API timestamp with six fractional digits in UTC.
///
/// ```
/// use oxshelf_core::api_content::api_timestamp;
/// assert_eq!(api_timestamp(time::OffsetDateTime::UNIX_EPOCH), "1970-01-01T00:00:00.000000Z");
/// ```
pub fn api_timestamp(date: OffsetDateTime) -> String {
    let date = date.to_offset(time::UtcOffset::UTC);
    format!(
        "{}T{:02}:{:02}:{:02}.{:06}Z",
        date.date(),
        date.hour(),
        date.minute(),
        date.second(),
        date.microsecond()
    )
}

type Fields = &'static [(&'static str, &'static str)];

macro_rules! fields {
    ($($alias:ident.$column:ident),* $(,)?) => {
        &[$((stringify!($column), stringify!($alias.$column))),*]
    };
}

const CONTAINERS: Fields = fields![
    e.id,
    e.name,
    e.slug,
    c.description,
    e.created_at,
    e.updated_at,
    e.created_by,
    e.updated_by,
    e.owned_by
];
const CHAPTERS: Fields = fields![
    e.id,
    e.book_id,
    e.name,
    e.slug,
    c.description,
    e.priority,
    e.created_at,
    e.updated_at,
    e.created_by,
    e.updated_by,
    e.owned_by
];
const PAGES: Fields = &[
    ("id", "e.id"),
    ("book_id", "e.book_id"),
    ("chapter_id", "NULLIF(e.chapter_id,0)"),
    ("name", "e.name"),
    ("slug", "e.slug"),
    ("priority", "e.priority"),
    ("draft", "p.draft"),
    ("template", "p.template"),
    ("created_at", "e.created_at"),
    ("updated_at", "e.updated_at"),
    ("created_by", "e.created_by"),
    ("updated_by", "e.updated_by"),
    ("owned_by", "e.owned_by"),
];
const CHAPTER_EXTRA: Fields = &[("book_slug", "b.slug")];
const PAGE_EXTRA: Fields = &[
    ("book_slug", "b.slug"),
    ("revision_count", "p.revision_count"),
    ("editor", "p.editor"),
];
const ATTACHMENTS: Fields = &[
    ("id", "r.id"),
    ("name", "r.name"),
    ("extension", "r.extension"),
    ("uploaded_to", "r.uploaded_to"),
    ("external", "r.external"),
    ("order", "r.\"order\""),
    ("created_at", "r.created_at"),
    ("updated_at", "r.updated_at"),
    ("created_by", "r.created_by"),
    ("updated_by", "r.updated_by"),
];
const IMAGES: Fields = fields![r.id,r.name,r.url,r.path,r.type,r.uploaded_to,r.created_by,r.updated_by,r.created_at,r.updated_at];
const COMMENTS: Fields = fields![
    r.id,
    r.commentable_id,
    r.commentable_type,
    r.parent_id,
    r.local_id,
    r.content_ref,
    r.created_by,
    r.updated_by,
    r.created_at,
    r.updated_at
];
const COVERS: Fields = &[
    ("cover_id", "i.id"),
    ("cover_name", "i.name"),
    ("cover_url", "i.url"),
];

fn select(query: &mut QueryBuilder, fields: impl Iterator<Item = &'static (&'static str, &'static str)>) {
    let mut list = query.separated(",");
    for &(name, expression) in fields {
        list.push(expression)
            .push_unseparated(" AS \"")
            .push_unseparated(name)
            .push_unseparated("\"");
    }
}

fn project(
    row: &DbRow,
    fields: impl Iterator<Item = &'static (&'static str, &'static str)>,
) -> sqlx::Result<Value> {
    let mut out = Map::new();
    for &(name, _) in fields {
        let value = match name {
            "created_at" | "updated_at" => {
                json!(row.try_get::<Option<OffsetDateTime>, _>(name)?.map(api_timestamp))
            }
            "draft" | "template" | "external" | "archived" => json!(row.try_get::<bool, _>(name)?),
            "id" | "book_id" | "chapter_id" | "uploaded_to" | "commentable_id" | "entity_id" => {
                json!(row.try_get::<Option<u64>, _>(name)?)
            }
            "created_by" | "updated_by" | "owned_by" | "local_id" | "parent_id" | "priority"
            | "revision_count" => json!(row.try_get::<Option<u32>, _>(name)?),
            "order" => json!(row.try_get::<i32, _>(name)?),
            _ => json!(row.try_get::<Option<String>, _>(name)?),
        };
        out.insert(name.to_owned(), value);
    }
    Ok(Value::Object(out))
}

struct ContentQuery {
    fields: Fields,
    extra: Fields,
    covers: bool,
    from: String,
}

impl ContentList {
    fn query(self, repo: &Repository) -> ContentQuery {
        let e = repo.table("entities");
        let p = repo.table("entity_page_data");
        let c = repo.table("entity_container_data");
        let i = repo.table("images");
        let book = format!("JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL");
        let container = format!("FROM {e} e JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type");
        let page_join = format!("JOIN {e} e ON e.type='page' AND e.deleted_at IS NULL AND e.id=");
        let page_data = format!("JOIN {p} p ON p.page_id=e.id {book}");
        let (fields, extra, covers, from) = match self {
            Self::Entity(kind @ (EntityType::Shelf | EntityType::Book)) => (
                CONTAINERS,
                &[][..],
                true,
                format!(
                    "{container} LEFT JOIN {i} i ON i.id=c.image_id AND i.type=CASE e.type WHEN 'book' THEN 'cover_book' WHEN 'bookshelf' THEN 'cover_bookshelf' END AND i.uploaded_to=e.id WHERE e.deleted_at IS NULL AND e.type='{}'",
                    kind.as_str()
                ),
            ),
            Self::Entity(EntityType::Chapter) => (
                CHAPTERS,
                CHAPTER_EXTRA,
                false,
                format!("{container} {book} WHERE e.deleted_at IS NULL AND e.type='chapter'"),
            ),
            Self::Entity(EntityType::Page) => (
                PAGES,
                PAGE_EXTRA,
                false,
                format!("FROM {e} e {page_data} WHERE e.deleted_at IS NULL AND e.type='page'"),
            ),
            Self::Attachment => {
                let table = repo.table("attachments");
                (
                    ATTACHMENTS,
                    &[][..],
                    false,
                    format!("FROM {table} r {page_join}r.uploaded_to {page_data} WHERE 1=1"),
                )
            }
            Self::Image => (
                IMAGES,
                &[][..],
                false,
                format!(
                    "FROM {i} r {page_join}r.uploaded_to {page_data} WHERE r.type IN ('gallery','drawio')"
                ),
            ),
            Self::Comment => {
                let table = repo.table("comments");
                (
                    COMMENTS,
                    &[][..],
                    false,
                    format!(
                        "FROM {table} r {page_join}r.commentable_id {page_data} WHERE p.draft=FALSE AND r.commentable_type='page'"
                    ),
                )
            }
        };
        ContentQuery {
            fields,
            extra,
            covers,
            from,
        }
    }

    fn visibility(self, access: &PermissionApplicator<'_>, query: &mut QueryBuilder) {
        match self {
            Self::Entity(EntityType::Shelf | EntityType::Book) => access.restrict_entity_sql(query),
            Self::Entity(EntityType::Page) => {
                access.restrict_entity_sql(query);
                access.restrict_drafts_sql(query);
            }
            Self::Entity(EntityType::Chapter) => access.restrict_entity_sql(query),
            Self::Attachment | Self::Image => access.restrict_api_media_page_sql(query),
            Self::Comment => {
                access.restrict_navigation_sql(query);
                access.restrict_page_chapter_sql(query);
            }
        }
    }
}

impl ContentQuery {
    fn build(&self, count: bool) -> QueryBuilder {
        let mut query = QueryBuilder::new("SELECT ");
        if count {
            query.push("COUNT(*)");
        } else {
            select(
                &mut query,
                self.fields
                    .iter()
                    .chain(self.extra)
                    .chain(if self.covers { COVERS } else { &[] }),
            );
        }
        query.push(" ").push(&self.from);
        query
    }

    fn project(&self, row: &DbRow) -> sqlx::Result<Value> {
        let mut item = project(row, self.fields.iter().chain(self.extra))?;
        if self.covers {
            item["cover"] = match row.try_get::<Option<u32>, _>("cover_id")? {
                Some(id) => {
                    json!({"id": id, "name": row.try_get::<String,_>("cover_name")?, "url": row.try_get::<String,_>("cover_url")?})
                }
                None => Value::Null,
            };
        }
        Ok(item)
    }
}

/// A visible entry in a book's navigation tree, without its body.
#[derive(sqlx::FromRow)]
pub struct BookNode {
    /// Display name, slug and hierarchy of a chapter or page.
    #[sqlx(flatten)]
    pub entity: Entity,
    /// Unpublished state for pages.
    pub draft: Option<bool>,
    /// Template flag for pages.
    pub template: Option<bool>,
}
crate::db::row_projection!(BookNode {
    entity => (flatten),
    draft,
    template,
});

impl Repository {
    /// Returns visible content matching the endpoint's allowlisted SQL filters and paging.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, config: &oxshelf_core::config::OxShelfConfig) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::api_content::ContentList;
    /// let page = repo.api_content_list(actor, config, ContentList::Attachment, [("count","10")]).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn api_content_list<'a>(
        &self,
        actor: &UserContext,
        config: &OxShelfConfig,
        resource: ContentList,
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> DomainResult<ListingPage<Value>> {
        let source = resource.query(self);
        let options = ListingQuery::parse(
            config,
            &ListingSpec {
                fields: source.fields,
                filterable_fields: None,
            },
            pairs,
        );
        let access = PermissionApplicator::new(self, actor);
        let mut count = source.build(true);
        let mut rows = source.build(false);
        for query in [&mut count, &mut rows] {
            resource.visibility(&access, query);
            options.push_filters_for(query, self.kind());
        }
        options.push_page_for(&mut rows, self.kind());
        let mut tx = self.pool.begin_write().await?;
        let total: i64 = count.build_query_scalar().fetch_one(&mut *tx).await?;
        let rows = rows.build().fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let data = rows
            .iter()
            .map(|row| source.project(row))
            .collect::<sqlx::Result<_>>()?;
        Ok(ListingPage {
            data,
            total: total as u64,
        })
    }

    /// Returns the visible shelves containing a particular book.
    pub async fn api_book_shelves(&self, actor: &UserContext, id: u64) -> DomainResult<Vec<Entity>> {
        let e = self.table("entities");
        let m = self.table("bookshelves_books");
        let mut q = QueryBuilder::new(format!(
            "SELECT e.* FROM {m} m JOIN {e} e ON e.id=m.bookshelf_id WHERE e.type='bookshelf' AND e.deleted_at IS NULL AND m.book_id="
        ));
        q.push_bind(id);
        PermissionApplicator::new(self, actor).restrict_entity_sql(&mut q);
        q.push(" ORDER BY e.id");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Returns the parent slug for a child whose visibility was already checked.
    ///
    /// For example, a visible chapter in a hidden book still has a parent slug.
    pub async fn api_parent_book_slug(&self, key: EntityKey) -> DomainResult<String> {
        let e = self.table("entities");
        crate::db::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT b.slug FROM {e} e JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
             WHERE e.id=? AND e.type=? AND e.deleted_at IS NULL"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DomainError::NotFound)
    }

    /// Returns visible book tree metadata without loading any page bodies.
    pub async fn api_book_tree(&self, actor: &UserContext, book: u64) -> DomainResult<Vec<BookNode>> {
        let e = self.table("entities");
        let p = self.table("entity_page_data");
        let mut q = QueryBuilder::new(format!(
            "SELECT e.*,p.draft,p.template FROM {e} e LEFT JOIN {p} p ON p.page_id=e.id AND e.type='page'
             JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
             WHERE e.type IN ('page','chapter') AND e.deleted_at IS NULL AND e.book_id="
        ));
        q.push_bind(book);
        let access = PermissionApplicator::new(self, actor);
        access.restrict_navigation_sql(&mut q);
        access.restrict_drafts_sql(&mut q);
        q.push(" ORDER BY CASE WHEN p.draft THEN -100 ELSE COALESCE(e.priority,0) END,e.type,e.id");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Returns API page metadata for the visible pages in a chapter, including the actor's drafts.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let pages = repo.api_chapter_pages(actor, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn api_chapter_pages(&self, actor: &UserContext, id: u64) -> DomainResult<Vec<Value>> {
        let resource = ContentList::Entity(EntityType::Page);
        let spec = resource.query(self);
        let mut q = spec.build(false);
        q.push(" AND e.chapter_id=").push_bind(id);
        resource.visibility(&PermissionApplicator::new(self, actor), &mut q);
        q.push(" ORDER BY p.draft DESC,e.priority")
            .push(self.kind().asc())
            .push(",e.id");
        Ok(q.build()
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|row| spec.project(row))
            .collect::<sqlx::Result<_>>()?)
    }

    /// Loads the public tag attributes for an already checked entity.
    pub async fn api_entity_tags(&self, actor: &UserContext, key: EntityKey) -> DomainResult<Vec<Value>> {
        let table = self.table("tags");
        let e = self.table("entities");
        let p = self.table("entity_page_data");
        let mut q = QueryBuilder::new(format!(
            "SELECT r.name,r.value,r.\"order\" FROM {table} r JOIN {e} e ON e.id=r.entity_id AND e.type=r.entity_type LEFT JOIN {p} p ON p.page_id=e.id AND e.type='page' WHERE e.deleted_at IS NULL AND e.id="
        ));
        q.push_bind(key.id)
            .push(" AND e.type=")
            .push_bind(key.kind.as_str());
        let access = PermissionApplicator::new(self, actor);
        access.restrict_entity_sql(&mut q);
        access.restrict_drafts_sql(&mut q);
        q.push(" ORDER BY r.\"order\",r.id");
        const TAGS: Fields = fields![r.name, r.value, r.order];
        Ok(q.build()
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|row| project(row, TAGS.iter()))
            .collect::<sqlx::Result<_>>()?)
    }
}

impl Repository {
    /// Creates an API chapter with an optional explicit priority.
    pub async fn api_create_chapter(
        &self,
        actor: &UserContext,
        book: u64,
        input: &ContainerPatch<'_>,
        priority: Option<u32>,
    ) -> DomainResult<u64> {
        self.create_container(
            actor,
            EntityType::Chapter,
            Some(book),
            ContainerWrite::Api(input),
            None,
            priority,
        )
        .await
    }

    /// Updates chapter metadata, location and priority in the same transaction.
    pub async fn api_update_chapter(
        &self,
        actor: &UserContext,
        id: u64,
        input: &ContainerPatch<'_>,
        destination: Option<u64>,
        priority: Option<u32>,
    ) -> DomainResult<Entity> {
        self.update_container_inner(
            actor,
            EntityKey::new(id, EntityType::Chapter),
            ContainerWrite::Api(input),
            None,
            destination,
            priority,
        )
        .await
    }

    /// Publishes an API page at the specified priority, or appends it to its parent.
    pub async fn api_create_page(
        &self,
        actor: &UserContext,
        parent: (u64, Option<u64>),
        input: &crate::revisions::PageInput<'_>,
        priority: Option<u32>,
    ) -> DomainResult<crate::models::Page> {
        self.create_page_with_priority(actor, parent.0, parent.1, input, priority)
            .await
    }

    /// Edits an API page and, when requested, reparents it and sets its priority.
    pub async fn api_update_page(
        &self,
        actor: &UserContext,
        id: u64,
        input: &crate::revisions::PageInput<'_>,
        parent: Option<EntityKey>,
        priority: Option<u32>,
    ) -> DomainResult<crate::models::Page> {
        self.update_page_with_location(actor, id, input, Some((parent, priority)))
            .await
    }
}

use crate::{
    DomainError,
    entities::{ContainerPatch, ContainerWrite, FieldUpdate},
    media::{ImageService, MediaStorage, PreparedCover},
};

/// A shelf or book to create or update through the API.
pub enum CoveredContainer {
    /// Create a new bookshelf. Optionally replace its book memberships.
    CreateShelf,
    /// Create a new book.
    CreateBook,
    /// Update an existing shelf or book.
    Update(EntityKey),
}

impl Repository {
    /// Saves container metadata and its cover assignment in one transaction.
    pub async fn api_save_covered_container(
        &self,
        actor: &UserContext,
        disks: &MediaStorage,
        target: CoveredContainer,
        input: &ContainerPatch<'_>,
        books: Option<&[u64]>,
        cover: FieldUpdate<Option<PreparedCover>>,
    ) -> DomainResult<EntityKey> {
        if books.is_some()
            && !matches!(
                target,
                CoveredContainer::CreateShelf
                    | CoveredContainer::Update(EntityKey {
                        kind: EntityType::Shelf,
                        ..
                    })
            )
        {
            return Err(DomainError::Invalid("only shelves support book memberships"));
        }
        let images = ImageService::new(self, disks);
        let mut created = Vec::new();
        let mut commit_attempted = false;
        let result = async {
            let mut tx = self.begin_domain().await?;
            let filtered = if let Some(books) = books {
                let e = self.table("entities");
                let mut visible = std::collections::HashSet::new();
                for chunk in books.chunks(500) {
                    let mut q = QueryBuilder::new(format!(
                        "SELECT e.id FROM {e} e WHERE e.type='book' AND e.deleted_at IS NULL AND e.id IN ("
                    ));
                    {
                        let mut list = q.separated(",");
                        for id in chunk {
                            list.push_bind(id);
                        }
                    }
                    q.push(")");
                    PermissionApplicator::new(self, actor).restrict_entity_sql(&mut q);
                    visible.extend(q.build_query_scalar::<u64>().fetch_all(&mut *tx).await?);
                }
                Some(
                    books
                        .iter()
                        .copied()
                        .filter(|id| visible.contains(id))
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            };
            let books = filtered.as_deref();
            let (key, activities) = match target {
                CoveredContainer::CreateShelf | CoveredContainer::CreateBook => {
                    let kind = if matches!(target, CoveredContainer::CreateShelf) {
                        EntityType::Shelf
                    } else {
                        EntityType::Book
                    };
                    let (id, activity) = self
                        .create_container_on(
                            &mut tx,
                            actor,
                            kind,
                            None,
                            ContainerWrite::Api(input),
                            (books, None),
                        )
                        .await?;
                    (EntityKey::new(id, kind), vec![activity])
                }
                CoveredContainer::Update(key) if matches!(key.kind, EntityType::Shelf | EntityType::Book) => {
                    let (_, activities) = self
                        .update_container_on(
                            &mut tx,
                            actor,
                            key,
                            ContainerWrite::Api(input),
                            books,
                            (None, None),
                        )
                        .await?;
                    (key, activities)
                }
                _ => return Err(DomainError::Invalid("expected a book or shelf")),
            };
            let old = match cover {
                FieldUpdate::Keep => None,
                FieldUpdate::Set(cover) => {
                    images
                        .change_cover_on(&mut tx, actor, key, cover, &mut created)
                        .await?
                }
            };
            commit_attempted = true;
            self.commit_with_activities(tx, &activities).await?;
            Ok((key, old))
        }
        .await;
        match result {
            Ok((key, old)) => {
                if let Some(old) = old {
                    // Cleanup is post-commit, and a shared or ambiguous path is not unlinked.
                    if let Err(error) = images.cleanup_replaced_cover(key, old).await {
                        log::warn!("Failed to clean up replaced cover {old}: {error}");
                    }
                }
                Ok(key)
            }
            Err(error) => {
                if commit_attempted {
                    images.clean_created_after_uncertain_commit(&created).await;
                } else {
                    images.clean_created(&created).await;
                }
                Err(error)
            }
        }
    }
}
