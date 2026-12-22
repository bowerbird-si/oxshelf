use super::{CrossLinkParser, links::Target};
use crate::db::{DbConn, QueryBuilder};
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    config::OxShelfConfig,
    entities::ContentOptions,
    hooks::{DomainHook, DomainTransaction, EntityEvent, HookFuture},
    models::{Entity, EntityKey, EntityType},
    permissions::Permission,
    repository::Repository,
    schema::TablePrefix,
};
use sqlx::AssertSqlSafe;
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
    ///
    /// ```no_run
    /// # async fn example(store: &oxshelf_core::references::ReferenceStore<'_>, actor: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let backlinks = store.incoming(actor, key).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn incoming(
        &self,
        viewer: &UserContext,
        target: EntityKey,
    ) -> DomainResult<Vec<(Entity, Option<String>)>> {
        let mut tx = self.0.begin_domain().await?;
        self.require_target(&mut tx, viewer, target).await?;
        let mut q = self.incoming_query("SELECT e.*,b.slug AS book_slug", viewer, target);
        q.push(" ORDER BY e.name,e.id,e.type");
        #[derive(sqlx::FromRow)]
        struct Source {
            #[sqlx(flatten)]
            entity: Entity,
            book_slug: Option<String>,
        }
        crate::db::row_projection!(Source {
            entity => (flatten),
            book_slug,
        });
        let sources: Vec<Source> = q.build_query_as().fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(sources
            .into_iter()
            .map(|source| (source.entity, source.book_slug))
            .collect())
    }

    /// Counts published, visible sources of backlinks to a visible target.
    ///
    /// ```no_run
    /// # async fn count(store: &oxshelf_core::references::ReferenceStore<'_>, viewer: &oxshelf_core::auth::UserContext, target: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let count = store.incoming_count(viewer, target).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn incoming_count(&self, viewer: &UserContext, target: EntityKey) -> DomainResult<i64> {
        let mut tx = self.0.begin_domain().await?;
        self.require_target(&mut tx, viewer, target).await?;
        let mut q = self.incoming_query("SELECT COUNT(*)", viewer, target);
        let count = q.build_query_scalar().fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(count)
    }

    async fn require_target(
        &self,
        db: &mut DbConn,
        viewer: &UserContext,
        target: EntityKey,
    ) -> DomainResult<()> {
        self.0
            .graph_entity_on(db, viewer, target)
            .await?
            .map(|_| ())
            .ok_or(DomainError::NotFound)
    }

    fn incoming_query(&self, select: &str, viewer: &UserContext, target: EntityKey) -> QueryBuilder {
        let mut q = QueryBuilder::new("");
        if target.kind == EntityType::Page {
            self.0.projected_wiki_cte(&mut q, viewer, target, false);
            q.push(" ");
        }
        q.push(select);
        self.0.graph_visible_from(&mut q, viewer);
        let refs = self.0.table("references");
        q.push(format!(
            " AND (EXISTS (SELECT 1 FROM {refs} r WHERE r.from_id=e.id AND r.from_type=e.type AND r.to_id="
        ))
        .push_bind(target.id)
        .push(" AND r.to_type=")
        .push_bind(target.kind.as_str())
        .push(")");
        if target.kind == EntityType::Page {
            q.push(" OR (e.type='page' AND EXISTS (SELECT 1 FROM projected_wiki w WHERE w.from_page_id=e.id AND w.target_id=")
                .push_bind(target.id)
                .push("))");
        }
        q.push(")");
        q
    }

    /// Rebuilds the reference graph in short transactions. Requires settings management permission.
    pub async fn regenerate(&self, viewer: &UserContext, parser: &CrossLinkParser) -> DomainResult<()> {
        if viewer.is_guest() || !viewer.has(Permission::SettingsManage) {
            return Err(DomainError::Forbidden);
        }
        self.rebuild_graph(parser).await?;
        let mut cursor = None;
        loop {
            let mut tx = self.0.begin_domain_transaction().await?;
            let batch = entity_batch(tx.conn(), &self.0.prefix, cursor, 100).await?;
            for &key in &batch {
                crate::knowledge_graph::wikilinks::rebuild_source(tx.conn(), &self.0.prefix, key).await?;
            }
            tx.commit().await?;
            cursor = batch.last().copied();
            if batch.len() < 100 {
                break;
            }
        }
        let mut tx = self.0.begin_domain_transaction().await?;
        let activity = self
            .0
            .record_activity_on(
                tx.conn(),
                viewer.id(),
                "maintenance_action_run",
                (0, ""),
                "regenerate-references",
            )
            .await?;
        tx.commit_with_activities([&activity]).await?;
        Ok(())
    }
    // Offline cutover must not append a maintenance activity to the copied history.
    pub(crate) async fn rebuild_graph(&self, parser: &CrossLinkParser) -> DomainResult<()> {
        let mut cursor = None;
        loop {
            let mut tx = self.0.begin_domain_transaction().await?;
            let batch = entity_batch(tx.conn(), &self.0.prefix, cursor, 100).await?;
            for &key in &batch {
                refresh(tx.conn(), &self.0.prefix, key, parser).await?;
            }
            tx.commit().await?;
            cursor = batch.last().copied();
            if batch.len() < 100 {
                break;
            }
        }
        let table = self.0.table("references");
        prune_orphans(self.0, &table, "from_id", "from_type").await?;
        prune_orphans(self.0, &table, "to_id", "to_type").await?;
        Ok(())
    }
}

// The secondary cursor handles imported schemas that reuse IDs across types.
pub(crate) async fn entity_batch(
    db: &mut DbConn,
    prefix: &TablePrefix,
    after: Option<EntityKey>,
    limit: u32,
) -> DomainResult<Vec<EntityKey>> {
    let entities = prefix.quoted_table(db.kind(), "entities");
    let mut q = QueryBuilder::new(format!("SELECT id,type FROM {entities}"));
    if let Some(after) = after {
        q.push(" WHERE id>")
            .push_bind(after.id)
            .push(" OR (id=")
            .push_bind(after.id)
            .push(" AND type>")
            .push_bind(after.kind.as_str())
            .push(")");
    }
    q.push(" ORDER BY id,type LIMIT ").push_bind(limit);
    Ok(q.build_query_as().fetch_all(&mut *db).await?)
}

// Walk immutable auxiliary row IDs. Recheck existence under the writer lock
// before deleting; a concurrent refresh can only insert new row IDs.
pub(crate) async fn prune_orphans(
    repo: &Repository,
    table: &str,
    id: &'static str,
    kind: &'static str,
) -> DomainResult<()> {
    let entities = repo.table("entities");
    let missing =
        format!("NOT EXISTS (SELECT 1 FROM {entities} e WHERE e.id={table}.{id} AND e.type={table}.{kind})");
    let Some(high) =
        crate::db::query_scalar::<Option<u64>>(AssertSqlSafe(format!("SELECT MAX(id) FROM {table}")))
            .fetch_one(&repo.pool)
            .await?
    else {
        return Ok(());
    };
    let mut cursor = 0u64;
    loop {
        let ids: Vec<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE id>? AND id<=? AND {missing} ORDER BY id LIMIT 250"
        )))
        .bind(cursor)
        .bind(high)
        .fetch_all(&repo.pool)
        .await?;
        let Some(&next) = ids.last() else { break };
        let mut tx = repo.begin_domain_transaction().await?;
        let mut q = QueryBuilder::new(format!("DELETE FROM {table} WHERE {missing} AND id IN ("));
        let mut list = q.separated(",");
        for id in ids {
            list.push_bind(id);
        }
        q.push(")").build().execute(tx.conn()).await?;
        tx.commit().await?;
        cursor = next;
    }
    Ok(())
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
crate::db::row_projection!(Content {
    entity => (flatten),
    book_slug,
    html,
    text,
    markdown,
    revision_count,
});

async fn content(db: &mut DbConn, prefix: &TablePrefix, key: EntityKey) -> DomainResult<Option<Content>> {
    let (e, p, c) = (
        prefix.quoted_table(db.kind(), "entities"),
        prefix.quoted_table(db.kind(), "entity_page_data"),
        prefix.quoted_table(db.kind(), "entity_container_data"),
    );
    Ok(crate::db::query_as(AssertSqlSafe(format!(
        "SELECT e.*,b.slug AS book_slug,COALESCE(p.html,c.description_html,'') AS html,
         COALESCE(p.text,c.description,'') AS text,COALESCE(p.markdown,'') AS markdown,p.revision_count
         FROM {e} e LEFT JOIN {e} b ON b.id=e.book_id AND b.type='book'
         LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
         LEFT JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type
         WHERE e.id=? AND e.type=? AND e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=FALSE)"
    )))
    .bind(key.id)
    .bind(key.kind.as_str())
    .fetch_optional(&mut *db)
    .await?)
}

#[derive(sqlx::FromRow)]
struct Candidate {
    #[sqlx(flatten)]
    key: EntityKey,
    is_live: i64,
    has_edge: i64,
}
crate::db::row_projection!(Candidate {
    key => (flatten),
    is_live,
    has_edge,
});

async fn resolve(
    db: &mut DbConn,
    prefix: &TablePrefix,
    target: Target,
    source: EntityKey,
    permalink_targets: &HashSet<EntityKey>,
) -> DomainResult<Option<EntityKey>> {
    let (e, p) = (
        prefix.quoted_table(db.kind(), "entities"),
        prefix.quoted_table(db.kind(), "entity_page_data"),
    );
    let r = prefix.quoted_table(db.kind(), "references");
    let mut q = QueryBuilder::new(format!(
        "SELECT e.id,e.type,(e.deleted_at IS NULL) AS is_live,
         EXISTS (SELECT 1 FROM {r} r WHERE r.to_id=e.id AND r.to_type=e.type AND r.from_id="
    ));
    q.push_bind(source.id)
        .push(" AND r.from_type=")
        .push_bind(source.kind.as_str())
        .push(format!(
            ") AS has_edge FROM {e} e LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
             WHERE (e.type<>'page' OR p.draft=FALSE) AND "
        ));
    match target {
        Target::Permalink(id) => {
            q.push("e.type='page' AND e.id=").push_bind(id);
            let rows: Vec<Candidate> = q.build_query_as().fetch_all(&mut *db).await?;
            return Ok(rows.into_iter().next().map(|row| row.key));
        }
        Target::Shelf(slug) => {
            q.push("e.type='bookshelf' AND ");
            db.kind().slug_matches(&mut q, "e.slug", &slug);
        }
        Target::Book(slug) => {
            q.push("e.type='book' AND ");
            db.kind().slug_matches(&mut q, "e.slug", &slug);
        }
        Target::Child { book, kind, slug } => {
            q.push("e.type=").push_bind(kind.as_str()).push(" AND ");
            db.kind().slug_matches(&mut q, "e.slug", &slug);
            q.push(format!(
                " AND EXISTS (SELECT 1 FROM {e} b WHERE b.id=e.book_id AND b.type='book' AND "
            ));
            db.kind().slug_matches(&mut q, "b.slug", &book);
            q.push(")");
        }
    }
    // Slugs can be reused while a target is trashed, and restore keeps its slug.
    // Prefer an existing edge that is not already explained by a permalink in the same
    // source, then live targets, then candidates not already claimed by a permalink.
    let candidates: Vec<Candidate> = q.build_query_as().fetch_all(&mut *db).await?;
    Ok(candidates
        .into_iter()
        .min_by_key(|c| {
            let via_permalink = permalink_targets.contains(&c.key);
            let retained_slug_edge = c.has_edge != 0 && !via_permalink;
            (!retained_slug_edge, c.is_live == 0, via_permalink, c.key.id)
        })
        .map(|c| c.key))
}

async fn live_rivals(
    db: &mut DbConn,
    prefix: &TablePrefix,
    target: &Target,
    excluded_entity: EntityKey,
    excluded_book: Option<u64>,
) -> DomainResult<Vec<EntityKey>> {
    let (e, p) = (
        prefix.quoted_table(db.kind(), "entities"),
        prefix.quoted_table(db.kind(), "entity_page_data"),
    );
    let mut q = QueryBuilder::new(format!(
        "SELECT e.id,e.type FROM {e} e LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
         WHERE e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=FALSE) AND "
    ));
    match target {
        Target::Permalink(_) => return Ok(Vec::new()),
        Target::Shelf(slug) => {
            q.push("e.type='bookshelf' AND ");
            db.kind().slug_matches(&mut q, "e.slug", slug);
            q.push(" AND e.id<>").push_bind(excluded_entity.id);
        }
        Target::Book(slug) => {
            q.push("e.type='book' AND ");
            db.kind().slug_matches(&mut q, "e.slug", slug);
            q.push(" AND e.id<>").push_bind(excluded_entity.id);
        }
        Target::Child { book, kind, slug } => {
            q.push("e.type=").push_bind(kind.as_str()).push(" AND ");
            db.kind().slug_matches(&mut q, "e.slug", slug);
            if let Some(book_id) = excluded_book {
                q.push(" AND e.book_id<>").push_bind(book_id);
            } else {
                q.push(" AND e.id<>").push_bind(excluded_entity.id);
            }
            q.push(format!(
                " AND EXISTS (SELECT 1 FROM {e} b WHERE b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL AND "
            ));
            db.kind().slug_matches(&mut q, "b.slug", book);
            q.push(")");
        }
    }
    Ok(q.build_query_as().fetch_all(&mut *db).await?)
}

async fn has_edge_to_any(
    db: &mut DbConn,
    prefix: &TablePrefix,
    source: EntityKey,
    targets: &[EntityKey],
) -> DomainResult<bool> {
    if targets.is_empty() {
        return Ok(false);
    }
    let r = prefix.quoted_table(db.kind(), "references");
    let mut q = QueryBuilder::new(format!("SELECT EXISTS(SELECT 1 FROM {r} WHERE from_id="));
    q.push_bind(source.id)
        .push(" AND from_type=")
        .push_bind(source.kind.as_str())
        .push(" AND (to_id,to_type) IN (");
    let mut sep = q.separated(",");
    for target in targets {
        sep.push("(")
            .push_bind_unseparated(target.id)
            .push_unseparated(",")
            .push_bind_unseparated(target.kind.as_str())
            .push_unseparated(")");
    }
    q.push("))");
    let found: i64 = q.build_query_scalar().fetch_one(&mut *db).await?;
    Ok(found != 0)
}

async fn refresh(
    db: &mut DbConn,
    prefix: &TablePrefix,
    key: EntityKey,
    parser: &CrossLinkParser,
) -> DomainResult<()> {
    let table = prefix.quoted_table(db.kind(), "references");
    let mut targets = HashSet::new();
    if let Some(source) = content(db, prefix, key).await? {
        let mut permalinks = Vec::new();
        let mut slug_targets = Vec::new();
        let paths: HashSet<_> = parser
            .links(&source.html)
            .iter()
            .filter_map(|href| parser.target(href))
            .collect();
        for path in paths {
            match path {
                Target::Permalink(_) => permalinks.push(path),
                other => slug_targets.push(other),
            }
        }
        let mut permalink_targets = HashSet::new();
        for path in permalinks {
            if let Some(target) = resolve(db, prefix, path, key, &permalink_targets).await? {
                permalink_targets.insert(target);
                targets.insert(target);
            }
        }
        for path in slug_targets {
            if let Some(target) = resolve(db, prefix, path, key, &permalink_targets).await? {
                targets.insert(target);
            }
        }
    }
    crate::db::query(AssertSqlSafe(format!(
        "DELETE FROM {table} WHERE from_id=? AND from_type=?"
    )))
    .bind(key.id)
    .bind(key.kind.as_str())
    .execute(&mut *db)
    .await?;
    let rows: Vec<_> = targets.into_iter().collect();
    for chunk in rows.chunks(500) {
        let mut q = QueryBuilder::new(format!("INSERT INTO {table} (from_id,from_type,to_id,to_type) "));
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

fn path(kind: EntityType, slug: String, book: Option<&str>) -> Option<Target> {
    Some(match kind {
        EntityType::Shelf => Target::Shelf(slug),
        EntityType::Book => Target::Book(slug),
        kind => Target::Child {
            book: book?.to_owned(),
            kind,
            slug,
        },
    })
}

async fn copy_path(db: &mut DbConn, prefix: &TablePrefix, key: EntityKey) -> DomainResult<Option<Target>> {
    let entities = prefix.quoted_table(db.kind(), "entities");
    let pages = prefix.quoted_table(db.kind(), "entity_page_data");
    let (slug, book): (String, Option<String>) = crate::db::query_as(AssertSqlSafe(format!(
        "SELECT e.slug,b.slug FROM {entities} e LEFT JOIN {entities} b ON b.id=e.book_id AND b.type='book'
         LEFT JOIN {pages} p ON e.type='page' AND p.page_id=e.id
         WHERE e.id=? AND e.type=? AND e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=FALSE)"
    )))
    .bind(key.id)
    .bind(key.kind.as_str())
    .fetch_optional(&mut *db)
    .await?
    .ok_or(DomainError::NotFound)?;
    Ok(path(key.kind, slug, book.as_deref()))
}

async fn slug(db: &mut DbConn, prefix: &TablePrefix, book: Option<u64>) -> DomainResult<Option<String>> {
    let Some(book) = book else {
        return Ok(None);
    };
    let table = prefix.quoted_table(db.kind(), "entities");
    Ok(crate::db::query_scalar(AssertSqlSafe(format!(
        "SELECT slug FROM {table} WHERE id=? AND type='book'"
    )))
    .bind(book)
    .fetch_optional(&mut *db)
    .await?)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum RewriteOnLimit {
    Skip,
    Error,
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
    embeddings_enabled: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl ReferenceUpdater {
    /// Uses the application URL and revision retention settings for link updates.
    pub fn from_config(config: &OxShelfConfig) -> Self {
        Self {
            parser: CrossLinkParser::from_config(config),
            content: ContentOptions::from_config(config),
            embeddings_enabled: None,
        }
    }

    /// Links this updater to a shared semantic-embeddings toggle so rewritten pages
    /// schedule embedding refreshes atomically whenever embeddings are active.
    ///
    /// ```
    /// use std::sync::{Arc, atomic::AtomicBool};
    /// use oxshelf_core::references::ReferenceUpdater;
    /// let updater = ReferenceUpdater::default().with_embeddings_enabled(Arc::new(AtomicBool::new(true)));
    /// let _ = updater;
    /// ```
    pub fn with_embeddings_enabled(mut self, enabled: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.embeddings_enabled = Some(enabled);
        self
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
        for &(from, to) in copies {
            if from == to || from.kind != to.kind {
                return Err(DomainError::Invalid("invalid copy mapping"));
            }
            if let (Some(a), Some(b)) = (
                copy_path(db, &prefix, from).await?,
                copy_path(db, &prefix, to).await?,
            ) {
                paths.insert(a.identity(), b);
            }
            if from.kind == EntityType::Page {
                paths.insert(Target::Permalink(from.id), Target::Permalink(to.id));
            }
        }
        // Keep only the mapping in memory, even when copying an entire book.
        for &(_, key) in copies {
            {
                let source = content(db, &prefix, key).await?.ok_or(DomainError::NotFound)?;
                self.rewrite(
                    db,
                    &prefix,
                    &source,
                    &paths,
                    source.entity.created_by,
                    RewriteOnLimit::Error,
                )
                .await?;
            }
            refresh(db, &prefix, key, &self.parser).await?;
        }
        Ok(())
    }

    async fn renamed(&self, db: &mut DbConn, prefix: &TablePrefix, previous: &Entity) -> DomainResult<()> {
        let key = previous.key;
        let Some(current) = content(db, prefix, key).await? else {
            return Ok(());
        };
        if current.entity.slug == previous.slug && current.entity.book_id == previous.book_id {
            return Ok(());
        }
        let old_book = slug(db, prefix, previous.book_id).await?;
        let (Some(old), Some(new)) = (
            path(key.kind, previous.slug.clone(), old_book.as_deref()),
            path(
                key.kind,
                current.entity.slug.clone(),
                current.book_slug.as_deref(),
            ),
        ) else {
            return Ok(());
        };
        let mut paths = HashMap::from([(old.identity(), new)]);
        let e = prefix.quoted_table(db.kind(), "entities");
        let r = prefix.quoted_table(db.kind(), "references");
        let mut q = QueryBuilder::new(format!(
            "SELECT DISTINCT from_id AS id,from_type AS type FROM {r} WHERE (to_type="
        ));
        q.push_bind(key.kind.as_str())
            .push(" AND to_id=")
            .push_bind(key.id)
            .push(")");
        if key.kind == EntityType::Book {
            let children: Vec<Entity> = crate::db::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {e} WHERE book_id=? AND type IN ('page','chapter')"
            )))
            .bind(key.id)
            .fetch_all(&mut *db)
            .await?;
            for child in children {
                if let (Some(old), Some(new)) = (
                    path(child.key.kind, child.slug.clone(), Some(&previous.slug)),
                    path(child.key.kind, child.slug.clone(), Some(&current.entity.slug)),
                ) {
                    paths.insert(old.identity(), new);
                }
            }
            q.push(format!(" OR EXISTS (SELECT 1 FROM {e} child WHERE child.id=to_id AND child.type=to_type AND child.type IN ('page','chapter') AND child.book_id="))
                .push_bind(key.id).push(")");
        }
        let mut sources: Vec<EntityKey> = q.build_query_as().fetch_all(&mut *db).await?;
        if !sources.contains(&key) {
            sources.push(key);
        }
        let excluded_book = (key.kind == EntityType::Book).then_some(key.id);
        let mut rivals = HashMap::new();
        for old_id in paths.keys() {
            let found = live_rivals(db, prefix, old_id, key, excluded_book).await?;
            if !found.is_empty() {
                rivals.insert(old_id.clone(), found);
            }
        }
        for source_key in sources {
            // The folder owns these links. A rename elsewhere must not replace
            // the stored rendering or create a revision for a mirrored item.
            if crate::mirror::store::mirrored_source_path(db, prefix, source_key)
                .await?
                .is_some()
            {
                continue;
            }
            if let Some(source) = content(db, prefix, source_key).await? {
                if rivals.is_empty() {
                    // Outgoing keys don't change during a rename. Retain the graph
                    // while processing a move's subsequent descendant hook events.
                    self.rewrite(
                        db,
                        prefix,
                        &source,
                        &paths,
                        current.entity.updated_by,
                        RewriteOnLimit::Skip,
                    )
                    .await?;
                    continue;
                }
                let source_permalinks: HashSet<EntityKey> = self
                    .parser
                    .links(&source.html)
                    .iter()
                    .filter_map(|href| match self.parser.target(href) {
                        Some(Target::Permalink(id)) => Some(EntityKey::new(id, EntityType::Page)),
                        _ => None,
                    })
                    .collect();
                let has_target_permalink = source_permalinks.contains(&key);
                let mut filtered = HashMap::new();
                for (old_id, new_target) in &paths {
                    if let Some(rival_keys) = rivals.get(old_id) {
                        let non_permalink_rivals: Vec<EntityKey> = rival_keys
                            .iter()
                            .copied()
                            .filter(|rival| !source_permalinks.contains(rival))
                            .collect();
                        if has_target_permalink
                            || has_edge_to_any(db, prefix, source_key, &non_permalink_rivals).await?
                        {
                            continue;
                        }
                    }
                    filtered.insert(old_id.clone(), new_target.clone());
                }
                if !filtered.is_empty() {
                    self.rewrite(
                        db,
                        prefix,
                        &source,
                        &filtered,
                        current.entity.updated_by,
                        RewriteOnLimit::Skip,
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }

    async fn renamed_batch(
        &self,
        db: &mut DbConn,
        prefix: &TablePrefix,
        previous: &[Entity],
    ) -> DomainResult<()> {
        let cycle_keys: HashSet<EntityKey> = previous.iter().map(|entity| entity.key).collect();
        let r = prefix.quoted_table(db.kind(), "references");
        type SourceEntry = (EntityKey, Target, Target, Vec<EntityKey>, bool, Option<u32>);
        let mut per_source: HashMap<EntityKey, Vec<SourceEntry>> = HashMap::new();
        for prev in previous {
            let key = prev.key;
            let Some(current) = content(db, prefix, key).await? else {
                continue;
            };
            if current.entity.slug == prev.slug && current.entity.book_id == prev.book_id {
                continue;
            }
            let old_book = slug(db, prefix, prev.book_id).await?;
            let (Some(old), Some(new)) = (
                path(key.kind, prev.slug.clone(), old_book.as_deref()),
                path(
                    key.kind,
                    current.entity.slug.clone(),
                    current.book_slug.as_deref(),
                ),
            ) else {
                continue;
            };
            let old_id = old.identity();
            let mut q = QueryBuilder::new(format!(
                "SELECT DISTINCT from_id AS id,from_type AS type FROM {r} WHERE to_type="
            ));
            q.push_bind(key.kind.as_str())
                .push(" AND to_id=")
                .push_bind(key.id);
            let mut sources: Vec<EntityKey> = q.build_query_as().fetch_all(&mut *db).await?;
            if !sources.contains(&key) {
                sources.push(key);
            }
            // If another live entity now holds `old_id`, slug history cannot fall back
            // to `key` because live slug resolution takes precedence over history.
            // Exclude entities in this simultaneous batch from rival suppression while
            // marking `old_slug_reused` so an oversized rewrite fails the transaction.
            let all_live_rivals = live_rivals(db, prefix, &old_id, key, None).await?;
            let old_slug_reused = !all_live_rivals.is_empty();
            let external_rivals: Vec<EntityKey> = all_live_rivals
                .into_iter()
                .filter(|rival| !cycle_keys.contains(rival))
                .collect();
            for source_key in sources {
                per_source.entry(source_key).or_default().push((
                    key,
                    old_id.clone(),
                    new.clone(),
                    external_rivals.clone(),
                    old_slug_reused,
                    current.entity.updated_by,
                ));
            }
        }
        let mut ordered_sources: Vec<(EntityKey, Vec<SourceEntry>)> = per_source.into_iter().collect();
        ordered_sources.sort_by_key(|(key, _)| (key.id, key.kind.as_str()));
        for (source_key, entries) in ordered_sources {
            if crate::mirror::store::mirrored_source_path(db, prefix, source_key)
                .await?
                .is_some()
            {
                continue;
            }
            let Some(source) = content(db, prefix, source_key).await? else {
                continue;
            };
            let has_rivals = entries.iter().any(|(_, _, _, rivals, _, _)| !rivals.is_empty());
            let source_permalinks: HashSet<EntityKey> = if has_rivals {
                self.parser
                    .links(&source.html)
                    .iter()
                    .filter_map(|href| match self.parser.target(href) {
                        Some(Target::Permalink(id)) => Some(EntityKey::new(id, EntityType::Page)),
                        _ => None,
                    })
                    .collect()
            } else {
                HashSet::new()
            };
            let mut combined = HashMap::new();
            let mut actor = None;
            let mut require_rewrite = false;
            for (target_key, old_id, new_target, rival_keys, old_slug_reused, updated_by) in entries {
                if !rival_keys.is_empty() {
                    let non_permalink_rivals: Vec<EntityKey> = rival_keys
                        .into_iter()
                        .filter(|rival| !source_permalinks.contains(rival))
                        .collect();
                    if source_permalinks.contains(&target_key)
                        || has_edge_to_any(db, prefix, source_key, &non_permalink_rivals).await?
                    {
                        continue;
                    }
                }
                actor = actor.or(updated_by);
                require_rewrite |= old_slug_reused;
                combined.insert(old_id, new_target);
            }
            if !combined.is_empty() {
                let on_limit = if require_rewrite {
                    RewriteOnLimit::Error
                } else {
                    RewriteOnLimit::Skip
                };
                self.rewrite(db, prefix, &source, &combined, actor, on_limit)
                    .await?;
            }
        }
        Ok(())
    }

    async fn rewrite(
        &self,
        db: &mut DbConn,
        prefix: &TablePrefix,
        source: &Content,
        paths: &HashMap<Target, Target>,
        actor: Option<u32>,
        on_limit: RewriteOnLimit,
    ) -> DomainResult<()> {
        let id = source.entity.key.id;
        let entities = prefix.quoted_table(db.kind(), "entities");
        if let Some(count) = source.revision_count {
            let canonical_doc = crate::doc::storage::load_canonical_doc_on_prefix(
                db,
                prefix,
                id,
                &source.html,
                &source.markdown,
            )
            .await?;
            let rewritten_canonical = if let Some(doc) = canonical_doc.as_ref() {
                match crate::doc::rewrite_doc_urls(
                    doc,
                    |href| self.parser.rewrite_href(href, paths),
                    |_| None,
                ) {
                    Ok(Some(updated)) => match crate::doc::render_html_for_rewrite(&updated) {
                        Ok(new_html) => {
                            let new_md = crate::doc::render_markdown(&updated)?;
                            let new_text = crate::doc::render_plain_text(&updated);
                            Some((updated, new_html, new_md, new_text))
                        }
                        Err(DomainError::Html(
                            laravel_rust_purifier::PurifierError::ResourceLimit
                            | laravel_rust_purifier::PurifierError::UnstableFragment,
                        )) if on_limit == RewriteOnLimit::Skip => {
                            // Never store rewritten HTML the reader would refuse;
                            // slug history keeps existing links working on rename.
                            return Ok(());
                        }
                        Err(error) => return Err(error),
                    },
                    Ok(None) => None,
                    Err(_) => {
                        return Err(DomainError::Invalid(
                            "canonical page document could not be rewritten losslessly",
                        ));
                    }
                }
            } else {
                None
            };
            let (new_doc, html_owned, md_owned, text_owned) =
                if let Some((doc, h, m, t)) = rewritten_canonical {
                    (Some(doc), h, m, t)
                } else if canonical_doc.is_some() {
                    // Canonical doc exists and had no matching links to rewrite.
                    return Ok(());
                } else {
                    let html = self.parser.rewrite_html(&source.html, paths);
                    let markdown = self.parser.rewrite_markdown(&source.markdown, paths);
                    if html.is_none() && markdown.is_none() {
                        return Ok(());
                    }
                    let html_owned = if let Some(rewritten) = html {
                        if self.content.filtering {
                            match ContentOptions::sanitize_for_read(&rewritten) {
                                Ok(sanitized) => sanitized,
                                Err(DomainError::Html(
                                    laravel_rust_purifier::PurifierError::ResourceLimit
                                    | laravel_rust_purifier::PurifierError::UnstableFragment,
                                )) if on_limit == RewriteOnLimit::Skip => {
                                    // Never store rewritten HTML the reader would refuse;
                                    // slug history keeps existing links working on rename.
                                    return Ok(());
                                }
                                Err(error) => return Err(error),
                            }
                        } else {
                            rewritten
                        }
                    } else {
                        source.html.clone()
                    };
                    if html_owned == source.html && markdown.is_none() {
                        return Ok(());
                    }
                    (
                        None,
                        html_owned,
                        markdown.unwrap_or_else(|| source.markdown.clone()),
                        source.text.clone(),
                    )
                };
            let revision = count
                .checked_add(1)
                .and_then(|n| i32::try_from(n).ok())
                .ok_or(DomainError::Invalid("revision limit exceeded"))?;
            let pages = prefix.quoted_table(db.kind(), "entity_page_data");
            let versions = prefix.quoted_table(db.kind(), "page_revisions");
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {pages} SET html=?,text=?,markdown=?,revision_count=? WHERE page_id=?"
            )))
            .bind(&html_owned)
            .bind(&text_owned)
            .bind(&md_owned)
            .bind(revision)
            .bind(id)
            .execute(&mut *db)
            .await?;
            if let Some(doc) = new_doc.as_ref() {
                crate::doc::storage::write_canonical_doc_on_prefix(
                    db,
                    prefix,
                    id,
                    doc,
                    &html_owned,
                    &md_owned,
                )
                .await?;
            } else {
                crate::doc::storage::invalidate_page_doc(db, prefix, id).await?;
            }
            let rev_id = crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {versions} (page_id,name,html,text,created_by,created_at,updated_at,slug,book_slug,type,markdown,summary,revision_number)
                 VALUES (?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP,?,?,'version',?,'System auto-update of internal links',?)"
            )))
            .bind(id)
            .bind(&source.entity.name)
            .bind(&html_owned)
            .bind(&text_owned)
            .bind(actor)
            .bind(&source.entity.slug)
            .bind(source.book_slug.as_deref().unwrap_or_default())
            .bind(&md_owned)
            .bind(revision)
            .insert_id(&mut *db)
            .await?;
            if let Some(doc) = new_doc.as_ref() {
                let rev_u32 = u32::try_from(rev_id)
                    .map_err(|_| DomainError::Invalid("revision ID exceeds storage range"))?;
                crate::doc::storage::write_revision_doc_on_prefix(db, prefix, rev_u32, doc).await?;
            }
            if let Some(limit) = self.content.revision_limit {
                crate::db::query(AssertSqlSafe(format!(
                    "DELETE FROM {versions} WHERE id IN (SELECT id FROM
                     (SELECT id FROM {versions} WHERE page_id=? AND type='version' ORDER BY created_at{},id DESC LIMIT 10 OFFSET ?) excess)", db.kind().desc()
                ))).bind(id).bind(limit).execute(&mut *db).await?;
            }
            // Keep semantic embeddings aligned with the bumped page revision inside the same tx.
            let embeddings_enabled = self
                .embeddings_enabled
                .as_ref()
                .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
            crate::search::EmbeddingIndex::schedule_refresh_on_prefix(db, prefix, id, embeddings_enabled)
                .await?;
        } else {
            let Some(rewritten) = self.parser.rewrite_html(&source.html, paths) else {
                return Ok(());
            };
            let html = if self.content.filtering {
                match ContentOptions::sanitize_for_read(&rewritten) {
                    Ok(sanitized) => sanitized,
                    Err(DomainError::Html(
                        laravel_rust_purifier::PurifierError::ResourceLimit
                        | laravel_rust_purifier::PurifierError::UnstableFragment,
                    )) if on_limit == RewriteOnLimit::Skip => {
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
            } else {
                rewritten
            };
            if html == source.html {
                return Ok(());
            }
            let containers = prefix.quoted_table(db.kind(), "entity_container_data");
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {containers} SET description_html=? WHERE entity_id=? AND entity_type=?"
            )))
            .bind(&html)
            .bind(id)
            .bind(source.entity.key.kind.as_str())
            .execute(&mut *db)
            .await?;
        }
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {entities} SET updated_at=CURRENT_TIMESTAMP WHERE id=? AND type=?"
        )))
        .bind(id)
        .bind(source.entity.key.kind.as_str())
        .execute(&mut *db)
        .await?;
        Ok(())
    }
}

impl DomainHook for ReferenceUpdater {
    fn on_entity_event<'a>(
        &'a self,
        db: &'a mut DbConn,
        prefix: &'a TablePrefix,
        event: EntityEvent<'a>,
    ) -> HookFuture<'a> {
        Box::pin(async move {
            let key = event.key();
            match event {
                EntityEvent::Updated(previous) => self.renamed(db, prefix, previous).await?,
                EntityEvent::Moved(previous) => return self.renamed(db, prefix, previous).await,
                EntityEvent::PermanentlyDeleted(_) => {
                    let r = prefix.quoted_table(db.kind(), "references");
                    crate::db::query(AssertSqlSafe(format!(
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

    fn on_batch_updated<'a>(
        &'a self,
        db: &'a mut DbConn,
        prefix: &'a TablePrefix,
        previous: &'a [Entity],
    ) -> HookFuture<'a> {
        Box::pin(async move {
            self.renamed_batch(db, prefix, previous).await?;
            for entity in previous {
                refresh(db, prefix, entity.key, &self.parser).await?;
            }
            Ok(())
        })
    }
}
