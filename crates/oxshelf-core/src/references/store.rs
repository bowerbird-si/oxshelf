use super::{CrossLinkParser, links::Target};
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    config::OxShelfConfig,
    entities::ContentOptions,
    hooks::{DomainHook, DomainTransaction, EntityEvent, HookFuture},
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
    schema::TablePrefix,
};
use sqlx::{AssertSqlSafe, MySql, MySqlConnection, QueryBuilder};
use std::collections::{HashMap, HashSet};

/// Reads and regenerates the graph of outgoing entity references.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
/// let sources = oxshelf_core::references::ReferenceStore::new(repo).incoming(viewer, key).await?;
/// # Ok(())
/// # }
/// ```
pub struct ReferenceStore<'a>(&'a Repository);

impl<'a> ReferenceStore<'a> {
    /// Creates a reference store for a repository namespace.
    pub fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Returns only published, visible sources of backlinks to a visible target.
    pub async fn incoming(
        &self,
        viewer: &UserContext,
        target: EntityKey,
    ) -> DomainResult<Vec<(Entity, Option<String>)>> {
        let row = self
            .0
            .visible_entity(viewer, target)
            .await?
            .ok_or(DomainError::NotFound)?;
        if let Some(book_id) = row.book_id
            && self.0.visible_book(viewer, book_id).await?.is_none()
        {
            return Err(DomainError::NotFound);
        }
        if target.kind == EntityType::Page
            && self
                .0
                .resolve_link(viewer, target.id)
                .await?
                .is_none_or(|link| link.page.draft)
        {
            return Err(DomainError::NotFound);
        }
        let repo = self.0;
        let e = repo.prefix.table("entities");
        let p = repo.prefix.table("entity_page_data");
        let r = repo.prefix.table("references");
        let mut q = QueryBuilder::new(format!(
            "SELECT e.*,b.slug AS book_slug FROM {e} e
             LEFT JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
             LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
             WHERE e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=0)
             AND EXISTS (SELECT 1 FROM {r} r WHERE r.from_id=e.id AND r.from_type=e.type AND r.to_id="
        ));
        q.push_bind(target.id)
            .push(" AND r.to_type=")
            .push_bind(target.kind.as_str())
            .push(")");
        let permissions = PermissionApplicator::new(repo, viewer);
        permissions.restrict_navigation_sql(&mut q);
        permissions.restrict_drafts_sql(&mut q);
        q.push(" ORDER BY e.name,e.id,e.type");
        #[derive(sqlx::FromRow)]
        struct Source {
            #[sqlx(flatten)]
            entity: Entity,
            book_slug: Option<String>,
        }
        let sources: Vec<Source> = q.build_query_as().fetch_all(&repo.pool).await?;
        Ok(sources
            .into_iter()
            .map(|source| (source.entity, source.book_slug))
            .collect())
    }

    /// Rebuilds the entire reference graph atomically. Requires settings management permission.
    pub async fn regenerate(&self, viewer: &UserContext, parser: &CrossLinkParser) -> DomainResult<()> {
        if viewer.is_guest() || !viewer.has(Permission::SettingsManage) {
            return Err(DomainError::Forbidden);
        }
        let prefix = &self.0.prefix;
        let mut tx = self.0.begin_domain_transaction().await?;
        let r = prefix.table("references");
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {r}")))
            .execute(tx.conn())
            .await?;
        for key in published_keys(tx.conn(), prefix).await? {
            refresh(tx.conn(), prefix, key, parser).await?;
        }
        self.0
            .record_activity_on(
                tx.conn(),
                viewer.id(),
                "maintenance_action_run",
                (0, ""),
                "regenerate-references",
            )
            .await?;
        tx.commit().await
    }
}

pub(crate) async fn published_keys(
    db: &mut MySqlConnection,
    prefix: &TablePrefix,
) -> DomainResult<Vec<EntityKey>> {
    let (e, p) = (prefix.table("entities"), prefix.table("entity_page_data"));
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT e.id,e.type FROM {e} e LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
         WHERE e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=0) ORDER BY e.id,e.type"
    )))
    .fetch_all(db)
    .await?)
}

#[derive(sqlx::FromRow)]
struct Content {
    #[sqlx(flatten)]
    entity: Entity,
    book_slug: Option<String>,
    html: String,
    text: String,
    markdown: String,
    revision_count: Option<u32>,
}

async fn content(
    db: &mut MySqlConnection,
    prefix: &TablePrefix,
    key: EntityKey,
) -> DomainResult<Option<Content>> {
    let (e, p, c) = (
        prefix.table("entities"),
        prefix.table("entity_page_data"),
        prefix.table("entity_container_data"),
    );
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT e.*,b.slug AS book_slug,COALESCE(p.html,c.description_html,'') AS html,
         COALESCE(p.text,c.description,'') AS text,COALESCE(p.markdown,'') AS markdown,p.revision_count
         FROM {e} e LEFT JOIN {e} b ON b.id=e.book_id AND b.type='book'
         LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
         LEFT JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type
         WHERE e.id=? AND e.type=? AND e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=0)"
    )))
    .bind(key.id)
    .bind(key.kind.as_str())
    .fetch_optional(db)
    .await?)
}

async fn resolve(
    db: &mut MySqlConnection,
    prefix: &TablePrefix,
    target: Target,
) -> DomainResult<Option<EntityKey>> {
    let (e, p) = (prefix.table("entities"), prefix.table("entity_page_data"));
    let mut q = QueryBuilder::new(format!(
        "SELECT e.id,e.type FROM {e} e LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
         WHERE e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=0) AND "
    ));
    match target {
        Target::Permalink(id) => {
            q.push("e.type='page' AND e.id=").push_bind(id);
        }
        Target::Shelf(slug) => {
            q.push("e.type='bookshelf' AND e.slug=").push_bind(slug);
        }
        Target::Book(slug) => {
            q.push("e.type='book' AND e.slug=").push_bind(slug);
        }
        Target::Child { book, kind, slug } => {
            q.push("e.type=").push_bind(kind.as_str()).push(" AND e.slug=").push_bind(slug)
                .push(format!(" AND EXISTS (SELECT 1 FROM {e} b WHERE b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL AND b.slug="))
                .push_bind(book).push(")");
        }
    }
    q.push(" ORDER BY e.id LIMIT 1");
    Ok(q.build_query_as().fetch_optional(db).await?)
}

async fn refresh(
    db: &mut MySqlConnection,
    prefix: &TablePrefix,
    key: EntityKey,
    parser: &CrossLinkParser,
) -> DomainResult<()> {
    let table = prefix.table("references");
    sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM {table} WHERE from_id=? AND from_type=?"
    )))
    .bind(key.id)
    .bind(key.kind.as_str())
    .execute(&mut *db)
    .await?;
    let Some(source) = content(db, prefix, key).await? else {
        return Ok(());
    };
    let paths: HashSet<_> = parser
        .links(&source.html)
        .iter()
        .filter_map(|href| parser.target(href))
        .collect();
    let mut targets = HashSet::new();
    for path in paths {
        if let Some(target) = resolve(db, prefix, path).await? {
            targets.insert(target);
        }
    }
    let rows: Vec<_> = targets.into_iter().collect();
    for chunk in rows.chunks(500) {
        let mut q =
            QueryBuilder::<MySql>::new(format!("INSERT INTO {table} (from_id,from_type,to_id,to_type) "));
        q.push_values(chunk, |mut row, target| {
            row.push_bind(key.id)
                .push_bind(key.kind.as_str())
                .push_bind(target.id)
                .push_bind(target.kind.as_str());
        });
        q.build().execute(&mut *db).await?;
    }
    Ok(())
}

fn path(entity: &Entity, book: Option<&str>) -> Option<Target> {
    Some(match entity.key.kind {
        EntityType::Shelf => Target::Shelf(entity.slug.clone()),
        EntityType::Book => Target::Book(entity.slug.clone()),
        kind => Target::Child {
            book: book?.to_owned(),
            kind,
            slug: entity.slug.clone(),
        },
    })
}

async fn slug(
    db: &mut MySqlConnection,
    prefix: &TablePrefix,
    book: Option<u64>,
) -> DomainResult<Option<String>> {
    let Some(book) = book else {
        return Ok(None);
    };
    let table = prefix.table("entities");
    Ok(sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT slug FROM {table} WHERE id=? AND type='book'"
    )))
    .bind(book)
    .fetch_optional(db)
    .await?)
}

/// Transactional hook for the reference graph and link rewrites.
///
/// ```
/// # fn register(repo: oxshelf_core::repository::Repository) {
/// let repo = repo.with_domain_hook(oxshelf_core::references::ReferenceUpdater::default());
/// # }
/// ```
#[derive(Default)]
pub struct ReferenceUpdater {
    parser: CrossLinkParser,
    content: ContentOptions,
}

impl ReferenceUpdater {
    /// Uses the application URL and revision retention settings for link updates.
    pub fn from_config(config: &OxShelfConfig) -> Self {
        Self {
            parser: CrossLinkParser::from_config(config),
            content: ContentOptions::from_config(config),
        }
    }

    /// Remaps the links between copies after every new entity exists.
    ///
    /// Only copies are rewritten. Links to originals outside the mapping are
    /// preserved. The caller must pass the transaction performing the copy.
    ///
    /// ```no_run
    /// # async fn example(tx: &mut oxshelf_core::hooks::DomainTransaction<'_>, source: oxshelf_core::models::EntityKey, copy: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// oxshelf_core::references::ReferenceUpdater::default().remap_copy(tx, &[(source, copy)]).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn remap_copy(
        &self,
        tx: &mut DomainTransaction<'_>,
        copies: &[(EntityKey, EntityKey)],
    ) -> DomainResult<()> {
        let prefix = tx.prefix().clone();
        let db = tx.conn();
        let mut paths = HashMap::new();
        let mut sources = Vec::new();
        for &(from, to) in copies {
            if from == to || from.kind != to.kind {
                return Err(DomainError::Invalid("invalid copy mapping"));
            }
            let old = content(db, &prefix, from).await?.ok_or(DomainError::NotFound)?;
            let new = content(db, &prefix, to).await?.ok_or(DomainError::NotFound)?;
            if let (Some(a), Some(b)) = (
                path(&old.entity, old.book_slug.as_deref()),
                path(&new.entity, new.book_slug.as_deref()),
            ) {
                paths.insert(a, b);
            }
            if from.kind == EntityType::Page {
                paths.insert(Target::Permalink(from.id), Target::Permalink(to.id));
            }
            sources.push(new);
        }
        for source in sources {
            self.rewrite(db, &prefix, &source, &paths, source.entity.created_by)
                .await?;
            refresh(db, &prefix, source.entity.key, &self.parser).await?;
        }
        Ok(())
    }

    async fn renamed(
        &self,
        db: &mut MySqlConnection,
        prefix: &TablePrefix,
        previous: &Entity,
    ) -> DomainResult<()> {
        let key = previous.key;
        let Some(current) = content(db, prefix, key).await? else {
            return Ok(());
        };
        if current.entity.slug == previous.slug && current.entity.book_id == previous.book_id {
            return Ok(());
        }
        let old_book = slug(db, prefix, previous.book_id).await?;
        let (Some(old), Some(new)) = (
            path(previous, old_book.as_deref()),
            path(&current.entity, current.book_slug.as_deref()),
        ) else {
            return Ok(());
        };
        let mut paths = HashMap::from([(old, new)]);
        let e = prefix.table("entities");
        let r = prefix.table("references");
        let mut q = QueryBuilder::new(format!(
            "SELECT DISTINCT from_id AS id,from_type AS type FROM {r} WHERE (to_type="
        ));
        q.push_bind(key.kind.as_str())
            .push(" AND to_id=")
            .push_bind(key.id)
            .push(")");
        if key.kind == EntityType::Book {
            let children: Vec<Entity> = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {e} WHERE book_id=? AND type IN ('page','chapter') AND deleted_at IS NULL"
            )))
            .bind(key.id)
            .fetch_all(&mut *db)
            .await?;
            for child in children {
                if let (Some(old), Some(new)) = (
                    path(&child, Some(&previous.slug)),
                    path(&child, Some(&current.entity.slug)),
                ) {
                    paths.insert(old, new);
                }
            }
            q.push(format!(" OR EXISTS (SELECT 1 FROM {e} child WHERE child.id=to_id AND child.type=to_type AND child.type IN ('page','chapter') AND child.book_id="))
                .push_bind(key.id).push(")");
        }
        let mut sources: Vec<EntityKey> = q.build_query_as().fetch_all(&mut *db).await?;
        if !sources.contains(&key) {
            sources.push(key);
        }
        for source_key in sources {
            if let Some(source) = content(db, prefix, source_key).await? {
                // Outgoing keys don't change during a rename. Retain the graph
                // while processing a move's subsequent descendant hook events.
                self.rewrite(db, prefix, &source, &paths, current.entity.updated_by)
                    .await?;
            }
        }
        Ok(())
    }

    async fn rewrite(
        &self,
        db: &mut MySqlConnection,
        prefix: &TablePrefix,
        source: &Content,
        paths: &HashMap<Target, Target>,
        actor: Option<u32>,
    ) -> DomainResult<()> {
        let html = self.parser.rewrite_html(&source.html, paths);
        let markdown = self.parser.rewrite_markdown(&source.markdown, paths);
        if html.is_none() && markdown.is_none() {
            return Ok(());
        }
        let html = html.as_deref().unwrap_or(&source.html);
        let id = source.entity.key.id;
        let entities = prefix.table("entities");
        if let Some(count) = source.revision_count {
            let markdown = markdown.as_deref().unwrap_or(&source.markdown);
            let revision = count
                .checked_add(1)
                .and_then(|n| i32::try_from(n).ok())
                .ok_or(DomainError::Invalid("revision limit exceeded"))?;
            let pages = prefix.table("entity_page_data");
            let versions = prefix.table("page_revisions");
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE {pages} SET html=?,markdown=?,revision_count=? WHERE page_id=?"
            )))
            .bind(html)
            .bind(markdown)
            .bind(revision)
            .bind(id)
            .execute(&mut *db)
            .await?;
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {versions} (page_id,name,html,text,created_by,created_at,updated_at,slug,book_slug,type,markdown,summary,revision_number)
                 VALUES (?,?,?,?,?,NOW(),NOW(),?,?,'version',?,'System auto-update of internal links',?)"
            ))).bind(id).bind(&source.entity.name).bind(html).bind(&source.text).bind(actor)
                .bind(&source.entity.slug).bind(source.book_slug.as_deref().unwrap_or_default())
                .bind(markdown).bind(revision).execute(&mut *db).await?;
            if let Some(limit) = self.content.revision_limit {
                sqlx::query(AssertSqlSafe(format!(
                    "DELETE FROM {versions} WHERE id IN (SELECT id FROM
                     (SELECT id FROM {versions} WHERE page_id=? ORDER BY created_at DESC,id DESC LIMIT 10 OFFSET ?) excess)"
                ))).bind(id).bind(limit).execute(&mut *db).await?;
            }
        } else {
            let containers = prefix.table("entity_container_data");
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE {containers} SET description_html=? WHERE entity_id=? AND entity_type=?"
            )))
            .bind(html)
            .bind(id)
            .bind(source.entity.key.kind.as_str())
            .execute(&mut *db)
            .await?;
        }
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {entities} SET updated_at=NOW() WHERE id=? AND type=?"
        )))
        .bind(id)
        .bind(source.entity.key.kind.as_str())
        .execute(db)
        .await?;
        Ok(())
    }
}

impl DomainHook for ReferenceUpdater {
    fn on_entity_event<'a>(
        &'a self,
        db: &'a mut MySqlConnection,
        prefix: &'a TablePrefix,
        event: EntityEvent<'a>,
    ) -> HookFuture<'a> {
        Box::pin(async move {
            let key = event.key();
            match event {
                EntityEvent::Updated(previous) => self.renamed(db, prefix, previous).await?,
                EntityEvent::Moved(previous) => return self.renamed(db, prefix, previous).await,
                EntityEvent::PermanentlyDeleted(_) => {
                    let r = prefix.table("references");
                    sqlx::query(AssertSqlSafe(format!(
                        "DELETE FROM {r} WHERE to_id=? AND to_type=?"
                    )))
                    .bind(key.id)
                    .bind(key.kind.as_str())
                    .execute(&mut *db)
                    .await?;
                }
                EntityEvent::TagsSaved(_) => return Ok(()),
                _ => {}
            }
            refresh(db, prefix, key, &self.parser).await
        })
    }
}
