use super::{like, visible_on};
use crate::db::QueryBuilder;
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    models::{EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
};
use serde::{Deserialize, Serialize};
use sqlx::AssertSqlSafe;
use std::collections::HashMap;

/// A name/value label on a wiki entity.
///
/// ```
/// use oxshelf_core::collaboration::Tag;
/// let label = Tag { name: "Team".into(), value: "Docs".into() };
/// assert_eq!(label.value, "Docs");
/// ```
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, sqlx::FromRow)]
pub struct Tag {
    /// Label name.
    pub name: String,
    /// Optional label text, represented by an empty string when absent.
    #[serde(default)]
    pub value: String,
}
crate::db::row_projection!(Tag { name, value });

/// A label group with visibility-filtered usage counts.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct TagGroup {
    /// Name of the label.
    pub name: String,
    /// Value of the label when grouped by name and value.
    pub value: Option<String>,
    /// Count of distinct values.
    pub values: u64,
    /// Total number of matching labels.
    pub usages: u64,
}
crate::db::row_projection!(TagGroup {
    name,
    value,
    values,
    usages,
});

/// A label group with per-entity-type counts matching BookStack's `/tags` listing.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct TagGroupCounts {
    /// Name of the label.
    pub name: String,
    /// Value of the label when grouped by name and value.
    pub value: Option<String>,
    /// Count of distinct values when grouped by name only.
    pub values: u64,
    /// Total number of matching labels.
    pub usages: u64,
    /// Matching page assignments.
    pub page_count: u64,
    /// Matching chapter assignments.
    pub chapter_count: u64,
    /// Matching book assignments.
    pub book_count: u64,
    /// Matching shelf assignments.
    pub shelf_count: u64,
}
crate::db::row_projection!(TagGroupCounts {
    name,
    value,
    values,
    usages,
    page_count,
    chapter_count,
    book_count,
    shelf_count,
});

/// Reads and replaces labels using the shared entity namespace.
pub struct TagRepo<'a>(&'a Repository);

impl<'a> TagRepo<'a> {
    /// Binds this label adapter to the repository.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Replaces all labels, dispatches TagsSaved, and records the edit atomically.
    pub async fn replace(&self, actor: &UserContext, key: EntityKey, tags: &[Tag]) -> DomainResult<()> {
        let mut tx = self.0.begin_domain_transaction().await?;
        let row = visible_on(self.0, tx.conn(), actor, key).await?;
        PermissionApplicator::new(self.0, actor)
            .require(tx.conn(), &row, Permission::Update)
            .await?;
        tx.replace_tags(key, tags).await?;
        let event = crate::entities::event(key.kind, false);
        let activity = self
            .0
            .record_activity(tx.conn(), actor.id(), event, key, "")
            .await?;
        tx.commit_with_activities([&activity]).await
    }

    /// Returns the ordered labels for an entity the reader can see, including their own drafts.
    pub async fn for_entity(&self, actor: &UserContext, key: EntityKey) -> DomainResult<Vec<Tag>> {
        let table = self.0.table("tags");
        let entities = self.0.table("entities");
        let pages = self.0.table("entity_page_data");
        let mut q = QueryBuilder::new(format!(
            "SELECT r.name,r.value FROM {table} r JOIN {entities} e ON e.id=r.entity_id AND e.type=r.entity_type LEFT JOIN {pages} p ON p.page_id=e.id AND e.type='page' WHERE e.deleted_at IS NULL AND e.id="
        ));
        q.push_bind(key.id)
            .push(" AND e.type=")
            .push_bind(key.kind.as_str());
        let access = PermissionApplicator::new(self.0, actor);
        access.restrict_entity_sql(&mut q);
        access.restrict_drafts_sql(&mut q);
        q.push(" ORDER BY r.\"order\",r.id");
        Ok(q.build_query_as().fetch_all(&self.0.pool).await?)
    }

    /// Returns ordered labels grouped by entity ID for all supplied navigable entities
    /// (requiring parent-book visibility for chapters and pages, and excluding drafts).
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::{collaboration::TagRepo, models::EntityType};
    /// let by_book = TagRepo::new(repo).for_entities(actor, EntityType::Book, &[1, 2]).await?;
    /// # let _ = by_book;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn for_entities(
        &self,
        actor: &UserContext,
        kind: EntityType,
        entity_ids: &[u64],
    ) -> DomainResult<HashMap<u64, Vec<Tag>>> {
        let mut out: HashMap<u64, Vec<Tag>> = HashMap::new();
        let unique_ids: Vec<u64> = entity_ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique_ids.is_empty() {
            return Ok(out);
        }
        let table = self.0.table("tags");
        let perms = PermissionApplicator::new(self.0, actor);
        for chunk in unique_ids.chunks(500) {
            let mut q = QueryBuilder::new(format!(
                "SELECT r.entity_id,r.name,r.value FROM {table} r WHERE r.entity_type="
            ));
            q.push_bind(kind.as_str()).push(" AND r.entity_id IN (");
            let mut sep = q.separated(",");
            for id in chunk {
                sep.push_bind(*id);
            }
            sep.push_unseparated(")");
            perms.restrict_navigable_entity_relation_sql(&mut q);
            q.push(" ORDER BY r.entity_id ASC,r.\"order\" ASC,r.id ASC");
            let rows: Vec<(u64, String, String)> = q.build_query_as().fetch_all(&self.0.pool).await?;
            for (entity_id, name, value) in rows {
                out.entry(entity_id).or_default().push(Tag { name, value });
            }
        }
        Ok(out)
    }

    /// Lists the 50 visible tag groups from the supplied offset, plus a lookahead row.
    pub async fn list(
        &self,
        actor: &UserContext,
        search: &str,
        name: &str,
        sort_usages: bool,
        descending: bool,
        offset: u64,
    ) -> DomainResult<Vec<TagGroup>> {
        let table = self.0.table("tags");
        let by_value = !name.is_empty() || !search.is_empty();
        let value = if by_value { "r.value" } else { "NULL" };
        let mut q = QueryBuilder::new(format!(
            "SELECT r.name,{value} AS value,COUNT(DISTINCT r.value) AS \"values\",COUNT(*) AS usages FROM {table} r WHERE TRUE"
        ));
        if !name.is_empty() {
            q.push(" AND r.name=").push_bind(name);
        }
        if !search.is_empty() {
            let pattern = format!("%{}%", like(search));
            q.push(" AND (LOWER(r.name) LIKE LOWER(")
                .push_bind(pattern.clone())
                .push(") ESCAPE '!' OR LOWER(r.value) LIKE LOWER(")
                .push_bind(pattern)
                .push(") ESCAPE '!')");
        }
        PermissionApplicator::new(self.0, actor).restrict_entity_relation_sql(&mut q);
        q.push(if by_value {
            " GROUP BY r.name,r.value"
        } else {
            " GROUP BY r.name"
        });
        q.push(" ORDER BY ")
            .push(if sort_usages {
                "usages"
            } else if name.is_empty() {
                "r.name"
            } else {
                "r.value"
            })
            .push(if descending { " DESC" } else { " ASC" })
            .push(",r.name,value LIMIT 51 OFFSET ")
            .push_bind(offset);
        Ok(q.build_query_as().fetch_all(&self.0.pool).await?)
    }

    /// Lists 50 visible tag groups with per-entity-type counts plus a lookahead row.
    pub async fn list_with_counts(
        &self,
        actor: &UserContext,
        search: &str,
        name: &str,
        sort_usages: bool,
        descending: bool,
        offset: u64,
    ) -> DomainResult<Vec<TagGroupCounts>> {
        self.list_with_counts_inner(actor, search, name, sort_usages, descending, offset, false)
            .await
    }

    /// Lists 50 tag groups across navigable entities (requiring parent-book visibility for
    /// chapters and pages) with per-entity-type counts plus a lookahead row.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::collaboration::TagRepo;
    /// let tags = TagRepo::new(repo).list_navigable_with_counts(actor, "", "", true, true, 0).await?;
    /// # let _ = tags;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_navigable_with_counts(
        &self,
        actor: &UserContext,
        search: &str,
        name: &str,
        sort_usages: bool,
        descending: bool,
        offset: u64,
    ) -> DomainResult<Vec<TagGroupCounts>> {
        self.list_with_counts_inner(actor, search, name, sort_usages, descending, offset, true)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn list_with_counts_inner(
        &self,
        actor: &UserContext,
        search: &str,
        name: &str,
        sort_usages: bool,
        descending: bool,
        offset: u64,
        require_parent_book: bool,
    ) -> DomainResult<Vec<TagGroupCounts>> {
        let table = self.0.table("tags");
        let by_value = !name.is_empty() || !search.is_empty();
        let value = if by_value { "r.value" } else { "NULL" };
        let mut q = QueryBuilder::new(format!(
            "SELECT r.name,{value} AS value,\
             COUNT(DISTINCT r.value) AS \"values\",\
             COUNT(*) AS usages,\
             COUNT(CASE WHEN r.entity_type='page' THEN 1 END) AS page_count,\
             COUNT(CASE WHEN r.entity_type='chapter' THEN 1 END) AS chapter_count,\
             COUNT(CASE WHEN r.entity_type='book' THEN 1 END) AS book_count,\
             COUNT(CASE WHEN r.entity_type='bookshelf' THEN 1 END) AS shelf_count \
             FROM {table} r WHERE TRUE"
        ));
        if !name.is_empty() {
            q.push(" AND r.name=").push_bind(name);
        }
        if !search.is_empty() {
            let pattern = format!("%{}%", like(search));
            q.push(" AND (LOWER(r.name) LIKE LOWER(")
                .push_bind(pattern.clone())
                .push(") ESCAPE '!' OR LOWER(r.value) LIKE LOWER(")
                .push_bind(pattern)
                .push(") ESCAPE '!')");
        }
        let perms = PermissionApplicator::new(self.0, actor);
        if require_parent_book {
            perms.restrict_navigable_entity_relation_sql(&mut q);
        } else {
            perms.restrict_entity_relation_sql(&mut q);
        }
        q.push(if by_value {
            " GROUP BY r.name,r.value"
        } else {
            " GROUP BY r.name"
        });
        q.push(" ORDER BY ")
            .push(if sort_usages {
                "usages"
            } else if name.is_empty() {
                "r.name"
            } else {
                "r.value"
            })
            .push(if descending { " DESC" } else { " ASC" })
            .push(",r.name,value LIMIT 51 OFFSET ")
            .push_bind(offset);
        Ok(q.build_query_as().fetch_all(&self.0.pool).await?)
    }

    /// Suggests visible names or nonempty values, by prefix or by frequency without a prefix.
    pub async fn suggest(
        &self,
        actor: &UserContext,
        values: bool,
        search: &str,
        name: &str,
    ) -> DomainResult<Vec<String>> {
        let table = self.0.table("tags");
        let column = if values { "r.value" } else { "r.name" };
        let mut q = QueryBuilder::new(format!("SELECT {column} FROM {table} r WHERE TRUE"));
        if values {
            q.push(" AND r.value<>''");
            if !name.is_empty() {
                q.push(" AND r.name=").push_bind(name);
            }
        }
        if !search.is_empty() {
            q.push(format!(" AND LOWER({column}) LIKE LOWER("))
                .push_bind(format!("{}%", like(search)))
                .push(") ESCAPE '!'");
        }
        PermissionApplicator::new(self.0, actor).restrict_entity_relation_sql(&mut q);
        q.push(format!(" GROUP BY {column} ORDER BY "));
        if search.is_empty() {
            q.push(format!("COUNT(*) DESC,{column} ASC LIMIT 50"));
        } else {
            q.push(column).push(if values { " DESC" } else { " ASC" });
        }
        Ok(q.build_query_scalar().fetch_all(&self.0.pool).await?)
    }
}

pub(crate) fn normalize_tags(tags: &[Tag]) -> DomainResult<Vec<(&str, &str)>> {
    let tags: Vec<_> = tags
        .iter()
        .map(|t| (t.name.trim(), t.value.trim()))
        .filter(|(name, _)| !name.is_empty())
        .collect();
    if tags
        .iter()
        .any(|(name, value)| name.chars().count() > 191 || value.chars().count() > 191)
    {
        return Err(DomainError::Invalid("tag name or value is too long"));
    }
    Ok(tags)
}

// Entity writers already holding the domain lock may write in their own transaction.
pub(crate) async fn write_tags(
    repo: &Repository,
    db: &mut crate::db::DbConn,
    key: EntityKey,
    tags: &[Tag],
) -> DomainResult<()> {
    let tags = normalize_tags(tags)?;
    let table = repo.table("tags");
    crate::db::query(AssertSqlSafe(format!(
        "DELETE FROM {table} WHERE entity_id=? AND entity_type=?"
    )))
    .bind(key.id)
    .bind(key.kind.as_str())
    .execute(&mut *db)
    .await?;
    for (i, chunk) in tags.chunks(500).enumerate() {
        let mut q = QueryBuilder::new(format!(
            "INSERT INTO {table} (entity_id,entity_type,name,value,\"order\",created_at,updated_at) "
        ));
        q.push_values(chunk.iter().enumerate(), |mut row, (j, (name, value))| {
            row.push_bind(key.id)
                .push_bind(key.kind.as_str())
                .push_bind(*name)
                .push_bind(*value)
                .push_bind((i * 500 + j) as u64)
                .push("CURRENT_TIMESTAMP")
                .push("CURRENT_TIMESTAMP");
        });
        q.build().execute(&mut *db).await?;
    }
    Ok(())
}

impl Repository {
    pub(crate) async fn save_entity_tags(
        &self,
        db: &mut crate::db::DbConn,
        key: EntityKey,
        tags: Option<&[Tag]>,
    ) -> DomainResult<()> {
        if let Some(tags) = tags {
            write_tags(self, db, key, tags).await?;
            self.emit_entity_event(db, crate::hooks::EntityEvent::TagsSaved(key))
                .await?;
        }
        Ok(())
    }
}
