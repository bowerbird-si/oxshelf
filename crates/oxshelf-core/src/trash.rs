//! Recycle bin operations for the four entity types.

use crate::db::{DbConn, QueryBuilder};
use crate::{
    DomainError, DomainResult,
    activity::{ActivityDetail, ActivityType},
    auth::UserContext,
    hooks::EntityEvent,
    models::{Entity, EntityKey, EntityType},
    permissions::{JointPermissionBuilder, Permission, PermissionApplicator},
    repository::Repository,
    settings::{SettingsRepo, integer},
};
use sqlx::AssertSqlSafe;
use std::collections::HashMap;
use time::OffsetDateTime;

/// A soft-deletion record. Cascaded children do not get new records.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Deletion {
    /// Recycle bin record ID.
    pub id: u32,
    /// Actor who deleted the root entity, if still available.
    pub deleted_by: Option<u32>,
    /// Entity ID within its type.
    pub deletable_id: u64,
    /// Entity morph type.
    #[sqlx(try_from = "String")]
    pub deletable_type: EntityType,
    /// Deletion time.
    pub created_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(Deletion {
    id,
    deleted_by,
    deletable_id,
    deletable_type => (try_from = String),
    created_at,
});

impl Deletion {
    /// Returns the composite key of the deleted entity.
    pub fn key(&self) -> EntityKey {
        EntityKey::new(self.deletable_id, self.deletable_type)
    }
}

/// Detailed breakdown of one recycle-bin deletion for restore/destroy views.
#[derive(Clone, Debug)]
pub struct DeletionSummary {
    /// The deleted root entity, if still present.
    pub entity: Option<Entity>,
    /// Child chapters deleted beneath a book.
    pub chapters: Vec<Entity>,
    /// Child pages deleted beneath a book, chapter, or parent page.
    pub pages: Vec<Entity>,
    /// Immediate parent book, chapter, or page, if any.
    pub parent: Option<Entity>,
    /// Deletion record for the trashed parent, if the parent itself is in the recycle bin.
    pub parent_deletion: Option<Deletion>,
}

/// Manages the database side of the recycle bin. Media filesystem removal is deferred to the media adapter.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
/// use oxshelf_core::trash::TrashCan;
/// let deletions = TrashCan::new(repo).list_deletions(admin).await?;
/// # Ok(())
/// # }
/// ```
pub struct TrashCan<'a>(&'a Repository);

impl<'a> TrashCan<'a> {
    /// Associates the recycle bin with a repository namespace.
    pub fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Sends a shelf to the recycle bin without deleting its books.
    pub async fn soft_destroy_shelf(&self, actor: &UserContext, id: u64) -> DomainResult<u32> {
        self.soft_destroy(actor, EntityKey::new(id, EntityType::Shelf))
            .await
    }

    /// Sends a book and its children to the recycle bin.
    pub async fn soft_destroy_book(&self, actor: &UserContext, id: u64) -> DomainResult<u32> {
        self.soft_destroy(actor, EntityKey::new(id, EntityType::Book))
            .await
    }

    /// Sends a chapter and its pages to the recycle bin.
    pub async fn soft_destroy_chapter(&self, actor: &UserContext, id: u64) -> DomainResult<u32> {
        self.soft_destroy(actor, EntityKey::new(id, EntityType::Chapter))
            .await
    }

    /// Sends one page to the recycle bin.
    pub async fn soft_destroy_page(&self, actor: &UserContext, id: u64) -> DomainResult<u32> {
        self.soft_destroy(actor, EntityKey::new(id, EntityType::Page))
            .await
    }

    /// Discards an unpublished page only at the observed draft generation.
    ///
    /// ```no_run
    /// # async fn example(trash: &oxshelf_core::trash::TrashCan<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let deletion = trash.discard_unpublished(actor, 7, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn discard_unpublished(
        &self,
        actor: &UserContext,
        id: u64,
        generation: u64,
    ) -> DomainResult<u32> {
        self.soft_destroy_checked(actor, EntityKey::new(id, EntityType::Page), Some(generation))
            .await
    }

    /// Sends the specified composite entity to the recycle bin.
    ///
    /// ```no_run
    /// # async fn example(trash: &oxshelf_core::trash::TrashCan<'_>, actor: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let deletion = trash.soft_destroy(actor, key).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn soft_destroy(&self, actor: &UserContext, key: EntityKey) -> DomainResult<u32> {
        self.soft_destroy_checked(actor, key, None).await
    }

    async fn soft_destroy_checked(
        &self,
        actor: &UserContext,
        key: EntityKey,
        generation: Option<u64>,
    ) -> DomainResult<u32> {
        let repo = self.0;
        let mut tx = repo.begin_domain().await?;
        let (id, activity) = self.soft_destroy_on(&mut tx, actor, key, generation).await?;
        repo.commit_with_activities(tx, [&activity]).await?;
        Ok(id)
    }

    pub(crate) async fn soft_destroy_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        key: EntityKey,
        generation: Option<u64>,
    ) -> DomainResult<(u32, crate::activity::ActivityEvent)> {
        let repo = self.0;
        let root = repo.lock_entity(db, key).await?;
        let actor = &repo.user_context_on(db, actor.id()).await?;
        if generation.is_some() && actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let access = PermissionApplicator::new(repo, actor);
        if key.kind == EntityType::Page {
            repo.require_draft_owner(db, actor, &root).await?;
            repo.require_page_hierarchy_on(db, actor, key.id).await?;
        }
        access.require(db, &root, Permission::View).await?;
        access.require(db, &root, Permission::Delete).await?;
        if let Some(generation) = generation {
            repo.check_unpublished_doc_generation_on(db, actor, key.id, generation)
                .await?;
        }
        let tree = self.tree(db, key).await?;
        for row in tree
            .iter()
            .filter(|row| row.key.kind == EntityType::Page && row.key != key && row.deleted_at.is_none())
        {
            // Flat pages in a book/chapter cascade keep BookStack semantics.
            if key.kind != EntityType::Page && repo.page_parent_on(db, row.key.id).await?.is_none() {
                continue;
            }
            repo.require_graph_page_on(db, actor, row.key.id).await?;
            access.require(db, row, Permission::Delete).await?;
        }
        if matches!(key.kind, EntityType::Page | EntityType::Chapter) {
            repo.require_mirror_editable(db, key).await?;
        }
        self.guard_homepage(db, &tree).await?;
        let entities = repo.table("entities");
        for entity in tree.iter().filter(|row| row.deleted_at.is_none()) {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {entities} SET deleted_at=CURRENT_TIMESTAMP,updated_at=CURRENT_TIMESTAMP WHERE id=? AND type=?"
            )))
            .bind(entity.key.id)
            .bind(entity.key.kind.as_str())
            .execute(&mut *db)
            .await?;
        }
        let deletions = repo.table("deletions");
        let id = crate::db::query(AssertSqlSafe(format!("INSERT INTO {deletions} (deletable_type,deletable_id,deleted_by,created_at,updated_at) VALUES (?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")))
            .bind(key.kind.as_str()).bind(key.id).bind(actor.id()).insert_id(&mut *db).await?;
        let event = match key.kind {
            EntityType::Page => "page_delete",
            EntityType::Chapter => "chapter_delete",
            EntityType::Book => "book_delete",
            EntityType::Shelf => "bookshelf_delete",
        };
        let activity = repo.record_activity(db, actor.id(), event, key, "").await?;
        for entity in tree.iter().filter(|row| row.deleted_at.is_none()) {
            repo.emit_entity_event(db, EntityEvent::SoftDeleted(entity.key))
                .await?;
        }
        let id = u32::try_from(id).map_err(|_| DomainError::Invalid("deletion ID exceeds storage range"))?;
        Ok((id, activity))
    }

    async fn guard_homepage(&self, db: &mut DbConn, rows: &[Entity]) -> DomainResult<()> {
        let settings = SettingsRepo(self.0);
        let value = settings.get_on(db, "app-homepage").await?;
        let id = value
            .as_str()
            .and_then(|s| s.split(':').next())
            .and_then(|n| n.parse::<u64>().ok())
            .or_else(|| integer(&value).and_then(|n| u64::try_from(n).ok()));
        if rows
            .iter()
            .any(|e| e.key.kind == EntityType::Page && Some(e.key.id) == id && e.deleted_at.is_none())
        {
            if settings.get_on(db, "app-homepage-type").await? == "page" {
                return Err(DomainError::Invalid("cannot delete the active custom homepage"));
            }
            let table = self.0.table("settings");
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE setting_key=?")))
                .bind("app-homepage")
                .execute(&mut *db)
                .await?;
        }
        Ok(())
    }

    /// Lists pending deletions, newest first. Requires settings management.
    pub async fn list_deletions(&self, actor: &UserContext) -> DomainResult<Vec<Deletion>> {
        actor.require(Permission::SettingsManage)?;
        let deletions = self.0.table("deletions");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {deletions} ORDER BY id DESC"
        )))
        .fetch_all(&self.0.pool)
        .await?)
    }

    /// Loads the deleted entity, its trashed children, and any parent/parent-deletion context.
    ///
    /// ```no_run
    /// # async fn example(trash: &oxshelf_core::trash::TrashCan<'_>, actor: &oxshelf_core::auth::UserContext, deletion: &oxshelf_core::trash::Deletion) -> oxshelf_core::DomainResult<()> {
    /// let summary = trash.deletion_summary(actor, deletion).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn deletion_summary(
        &self,
        actor: &UserContext,
        deletion: &Deletion,
    ) -> DomainResult<DeletionSummary> {
        actor.require(Permission::SettingsManage)?;
        let entities = self.0.table("entities");
        let deletions_table = self.0.table("deletions");
        let key = deletion.key();
        let entity: Option<Entity> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {entities} WHERE id=? AND type=?"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_optional(&self.0.pool)
        .await?;
        let mut chapters = Vec::new();
        let mut pages = Vec::new();
        if let Some(root) = &entity {
            if root.key.kind == EntityType::Book {
                let rows: Vec<Entity> = crate::db::query_as(AssertSqlSafe(format!(
                    "SELECT * FROM {entities} WHERE book_id=? AND type IN ('chapter','page') AND deleted_at IS NOT NULL ORDER BY priority{},id", self.0.kind().asc()
                )))
                .bind(root.key.id)
                .fetch_all(&self.0.pool)
                .await?;
                for row in rows {
                    if row.key.kind == EntityType::Chapter {
                        chapters.push(row);
                    } else {
                        pages.push(row);
                    }
                }
            } else if root.key.kind == EntityType::Chapter {
                pages = crate::db::query_as(AssertSqlSafe(format!(
                    "SELECT * FROM {entities} WHERE chapter_id=? AND type='page' AND deleted_at IS NOT NULL ORDER BY priority{},id", self.0.kind().asc()
                )))
                .bind(root.key.id)
                .fetch_all(&self.0.pool)
                .await?;
            } else if root.key.kind == EntityType::Page {
                let closure = self.0.table("oxshelf_page_ancestors");
                // Match `tree()` so permanent-delete confirmation shows every
                // descendant page that will be destroyed with this page.
                pages = crate::db::query_as(AssertSqlSafe(format!(
                    "SELECT e.* FROM {entities} e JOIN {closure} a ON a.descendant_page_id=e.id \
                     WHERE a.ancestor_page_id=? AND e.type='page' \
                     ORDER BY a.depth{},e.priority{},e.id",
                    self.0.kind().asc(),
                    self.0.kind().asc(),
                )))
                .bind(root.key.id)
                .fetch_all(&self.0.pool)
                .await?;
            }
        }
        let parent_key = match entity.as_ref() {
            Some(root) if root.key.kind == EntityType::Page => {
                let extensions = self.0.table("oxshelf_page_extensions");
                let parent_page: Option<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
                    "SELECT parent_page_id FROM {extensions} WHERE page_id=?"
                )))
                .bind(root.key.id)
                .fetch_optional(&self.0.pool)
                .await?
                .flatten();
                parent_page
                    .map(|id| EntityKey::new(id, EntityType::Page))
                    .or_else(|| Self::parent_key(root))
            }
            Some(root) => Self::parent_key(root),
            None => None,
        };
        let parent: Option<Entity> = match parent_key {
            Some(parent_key) => {
                crate::db::query_as(AssertSqlSafe(format!(
                    "SELECT * FROM {entities} WHERE id=? AND type=?"
                )))
                .bind(parent_key.id)
                .bind(parent_key.kind.as_str())
                .fetch_optional(&self.0.pool)
                .await?
            }
            None => None,
        };
        let parent_deletion = match parent.as_ref().filter(|p| p.deleted_at.is_some()) {
            Some(parent_entity) => {
                crate::db::query_as(AssertSqlSafe(format!(
                    "SELECT * FROM {deletions_table} WHERE deletable_type=? AND deletable_id=? ORDER BY id DESC LIMIT 1"
                )))
                .bind(parent_entity.key.kind.as_str())
                .bind(parent_entity.key.id)
                .fetch_optional(&self.0.pool)
                .await?
            }
            None => None,
        };
        Ok(DeletionSummary {
            entity,
            chapters,
            pages,
            parent,
            parent_deletion,
        })
    }

    /// Loads the recycle-bin summary filtered to the entities that restoring
    /// this deletion will actually restore, skipping independently trashed
    /// sub-pages.
    ///
    /// ```no_run
    /// # async fn example(trash: &oxshelf_core::trash::TrashCan<'_>, actor: &oxshelf_core::auth::UserContext, deletion: &oxshelf_core::trash::Deletion) -> oxshelf_core::DomainResult<()> {
    /// let summary = trash.restore_summary(actor, deletion).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn restore_summary(
        &self,
        actor: &UserContext,
        deletion: &Deletion,
    ) -> DomainResult<DeletionSummary> {
        let mut summary = self.deletion_summary(actor, deletion).await?;
        if deletion.deletable_type == EntityType::Page && !summary.pages.is_empty() {
            let mut conn = self.0.pool.acquire().await?;
            self.skip_independent_page_deletions(&mut conn, deletion.key(), &mut summary.pages)
                .await?;
        }
        Ok(summary)
    }

    /// Counts all trashed entities, including children of trashed books and chapters.
    pub async fn trashed_counts(&self, actor: &UserContext) -> DomainResult<HashMap<EntityType, u64>> {
        actor.require(Permission::SettingsManage)?;
        let entities = self.0.table("entities");
        let rows: Vec<(String, i64)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT type,COUNT(*) FROM {entities} WHERE deleted_at IS NOT NULL GROUP BY type"
        )))
        .fetch_all(&self.0.pool)
        .await?;
        let mut counts = HashMap::from([
            (EntityType::Shelf, 0),
            (EntityType::Book, 0),
            (EntityType::Chapter, 0),
            (EntityType::Page, 0),
        ]);
        for (kind, count) in rows {
            let kind = EntityType::try_from(kind)
                .map_err(|_| DomainError::Invalid("unknown trashed entity type"))?;
            counts.insert(kind, count as u64);
        }
        Ok(counts)
    }

    /// Restores a deletion and its descendants. Refuses when its parent is still trashed.
    pub async fn restore_from_deletion(&self, actor: &UserContext, id: u32) -> DomainResult<usize> {
        self.restore(actor, id, false).await
    }

    /// Restores an API deletion, consuming its record even when the parent is still trashed.
    ///
    /// ```no_run
    /// # async fn example(trash: oxshelf_core::trash::TrashCan<'_>, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let restored = trash.restore_api_deletion(actor, 7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn restore_api_deletion(&self, actor: &UserContext, id: u32) -> DomainResult<usize> {
        self.restore(actor, id, true).await
    }

    async fn restore(&self, actor: &UserContext, id: u32, api: bool) -> DomainResult<usize> {
        actor.require(Permission::SettingsManage)?;
        let repo = self.0;
        let mut tx = repo.begin_domain().await?;
        let actor = repo.user_context_on(&mut tx, actor.id()).await?;
        actor.require(Permission::SettingsManage)?;
        let deletion = self
            .deletion_on(&mut tx, id)
            .await?
            .ok_or(DomainError::NotFound)?;
        let key = deletion.key();
        let mut tree = self.tree(&mut tx, key).await?;
        if key.kind == EntityType::Page {
            repo.require_live_page_parent_on(&mut tx, key.id).await?;
            self.skip_independent_page_deletions(&mut tx, key, &mut tree)
                .await?;
        }
        let root = tree.iter().find(|row| row.key == key);
        let event = if api {
            let detail = Self::deletion_descriptor(&deletion, root);
            let event = repo
                .record_activity_with_ip(
                    &mut tx,
                    actor.id(),
                    ActivityType::RECYCLE_BIN_RESTORE,
                    ActivityDetail::Text(detail),
                    None,
                )
                .await?;
            let parent_trashed = match root.and_then(Self::parent_key) {
                Some(parent) => {
                    let entities = repo.table("entities");
                    crate::db::query_scalar::<bool>(AssertSqlSafe(format!(
                        "SELECT deleted_at IS NOT NULL FROM {entities} WHERE id=? AND type=? FOR UPDATE"
                    )))
                    .bind(parent.id)
                    .bind(parent.kind.as_str())
                    .fetch_optional(&mut *tx)
                    .await?
                    .unwrap_or(false)
                }
                None => false,
            };
            if root.is_none() || parent_trashed {
                let deletions = repo.table("deletions");
                crate::db::query(AssertSqlSafe(format!("DELETE FROM {deletions} WHERE id=?")))
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                repo.commit_with_activities(tx, [&event]).await?;
                return Ok(0);
            }
            Some(event)
        } else {
            let root = root.ok_or(DomainError::NotFound)?;
            if let Some(book) = root.book_id
                && matches!(key.kind, EntityType::Page | EntityType::Chapter)
            {
                match repo
                    .lock_parent(&mut tx, book, root.chapter_id.filter(|id| *id != 0))
                    .await
                {
                    Err(DomainError::NotFound) => {
                        return Err(DomainError::Invalid(
                            "restore the parent before restoring this entity",
                        ));
                    }
                    other => {
                        other?;
                    }
                }
            }
            None
        };
        let entities = repo.table("entities");
        for row in &tree {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {entities} SET deleted_at=NULL,updated_at=CURRENT_TIMESTAMP WHERE id=? AND type=?"
            )))
            .bind(row.key.id)
            .bind(row.key.kind.as_str())
            .execute(&mut *tx)
            .await?;
            self.remove_deletions(&mut tx, row.key).await?;
        }
        JointPermissionBuilder(repo)
            .rebuild(&mut tx, Some(key), None)
            .await?;
        if key.kind == EntityType::Page {
            for child in tree.iter().filter(|row| row.key != key) {
                JointPermissionBuilder(repo)
                    .rebuild(&mut tx, Some(child.key), None)
                    .await?;
            }
        }
        let event = match event {
            Some(event) => event,
            None => {
                repo.record_activity(&mut tx, actor.id(), ActivityType::RECYCLE_BIN_RESTORE, key, "")
                    .await?
            }
        };
        for entity in tree.iter().filter(|row| row.deleted_at.is_some()) {
            repo.emit_entity_event(&mut tx, EntityEvent::Restored(entity.key))
                .await?;
        }
        repo.commit_with_activities(tx, [&event]).await?;
        Ok(tree.len())
    }

    fn parent_key(entity: &Entity) -> Option<EntityKey> {
        if entity.key.kind == EntityType::Page
            && let Some(chapter) = entity.chapter_id.filter(|id| *id != 0)
        {
            return Some(EntityKey::new(chapter, EntityType::Chapter));
        }
        entity.book_id.map(|book| EntityKey::new(book, EntityType::Book))
    }

    fn deletion_descriptor(deletion: &Deletion, entity: Option<&Entity>) -> String {
        match entity {
            Some(entity) => format!(
                "Deletion ({}) for {} ({}) {}",
                deletion.id,
                entity.key.kind.as_str(),
                entity.key.id,
                entity.name,
            ),
            None => format!("Deletion ({})", deletion.id),
        }
    }

    /// Permanently destroys one deletion and its dependent database rows.
    pub async fn destroy_from_deletion(&self, actor: &UserContext, id: u32) -> DomainResult<usize> {
        actor.require(Permission::SettingsManage)?;
        let mut tx = self.0.begin_domain().await?;
        let actor = self.0.user_context_on(&mut tx, actor.id()).await?;
        actor.require(Permission::SettingsManage)?;
        let deletion = self
            .deletion_on(&mut tx, id)
            .await?
            .ok_or(DomainError::NotFound)?;
        let mut tree = self.tree(&mut tx, deletion.key()).await?;
        let root = tree.iter().find(|row| row.key == deletion.key());
        let event = self
            .0
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::RECYCLE_BIN_DESTROY,
                ActivityDetail::Text(Self::deletion_descriptor(&deletion, root)),
                None,
            )
            .await?;
        let count = self.destroy(&mut tx, &deletion, &mut tree).await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(count)
    }

    /// Permanently removes all pending deletions.
    pub async fn empty_recycle_bin(&self, actor: &UserContext) -> DomainResult<usize> {
        actor.require(Permission::SettingsManage)?;
        let mut tx = self.0.begin_domain().await?;
        let actor = self.0.user_context_on(&mut tx, actor.id()).await?;
        actor.require(Permission::SettingsManage)?;
        let table = self.0.table("deletions");
        let deletions: Vec<Deletion> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} ORDER BY id FOR UPDATE"
        )))
        .fetch_all(&mut *tx)
        .await?;
        let mut count = 0;
        for deletion in deletions {
            let mut tree = self.tree(&mut tx, deletion.key()).await?;
            count += self.destroy(&mut tx, &deletion, &mut tree).await?;
        }
        let activity = self
            .0
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::RECYCLE_BIN_EMPTY,
                ActivityDetail::Text(String::new()),
                None,
            )
            .await?;
        self.0.commit_with_activities(tx, [&activity]).await?;
        Ok(count)
    }

    /// Runs configured expiration after an already-authorized entity delete.
    ///
    /// For example, pass zero to remove entries immediately or a negative value to disable expiration.
    pub async fn auto_clear_old(&self, lifetime_days: i32) -> DomainResult<()> {
        if lifetime_days < 0 {
            return Ok(());
        }
        let now = time::OffsetDateTime::now_utc();
        let Some(base) = now.checked_add(time::Duration::seconds(10)) else {
            return Ok(());
        };
        let Some(cutoff) = base.checked_sub(time::Duration::days(i64::from(lifetime_days))) else {
            // An extreme lifetime extends before representable timestamps; no deletion row can expire.
            return Ok(());
        };
        let mut tx = self.0.begin_domain().await?;
        let table = self.0.table("deletions");
        let ids: Vec<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE created_at < ? ORDER BY id FOR UPDATE"
        )))
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await?;
        for id in ids {
            // Destroying a parent can also clear a child's deletion record.
            if let Some(deletion) = self.deletion_on(&mut tx, id).await? {
                let mut tree = self.tree(&mut tx, deletion.key()).await?;
                self.destroy(&mut tx, &deletion, &mut tree).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    async fn deletion_on(&self, db: &mut DbConn, id: u32) -> sqlx::Result<Option<Deletion>> {
        let table = self.0.table("deletions");
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE id=? FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *db)
        .await
    }

    async fn tree(&self, db: &mut DbConn, key: EntityKey) -> sqlx::Result<Vec<Entity>> {
        let entities = self.0.table("entities");
        let mut q = QueryBuilder::new(format!("SELECT * FROM {entities} WHERE (id="));
        q.push_bind(key.id)
            .push(" AND type=")
            .push_bind(key.kind.as_str())
            .push(")");
        if key.kind == EntityType::Book {
            q.push(" OR (book_id=")
                .push_bind(key.id)
                .push(" AND type IN (")
                .push_bind("chapter")
                .push(",")
                .push_bind("page")
                .push("))");
        } else if key.kind == EntityType::Chapter {
            q.push(" OR (chapter_id=")
                .push_bind(key.id)
                .push(" AND type=")
                .push_bind("page")
                .push(")");
        }
        if key.kind == EntityType::Page {
            let closure = self.0.table("oxshelf_page_ancestors");
            q.push(format!(
                " OR (type='page' AND id IN (SELECT descendant_page_id FROM {closure} WHERE ancestor_page_id="
            ))
            .push_bind(key.id)
            .push("))");
        }
        q.push(" ORDER BY id,type FOR UPDATE");
        q.build_query_as().fetch_all(&mut *db).await
    }

    async fn skip_independent_page_deletions(
        &self,
        db: &mut DbConn,
        root: EntityKey,
        tree: &mut Vec<Entity>,
    ) -> sqlx::Result<()> {
        let table = self.0.table("deletions");
        let closure = self.0.table("oxshelf_page_ancestors");
        // An explicitly trashed sub-page and its descendants should not be
        // restored when a later deletion of its parent is restored.
        let skip: Vec<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT a.descendant_page_id FROM {closure} a JOIN {table} d
             ON d.deletable_type='page' AND (d.deletable_id=a.ancestor_page_id OR d.deletable_id=a.descendant_page_id)
             WHERE d.deletable_id<>? AND a.descendant_page_id IN (
                 SELECT descendant_page_id FROM {closure} WHERE ancestor_page_id=?
             )"
        ))).bind(root.id).bind(root.id).fetch_all(db).await?;
        let skip: std::collections::HashSet<_> = skip.into_iter().collect();
        tree.retain(|row| !skip.contains(&row.key.id));
        Ok(())
    }

    async fn destroy(
        &self,
        db: &mut DbConn,
        deletion: &Deletion,
        tree: &mut Vec<Entity>,
    ) -> DomainResult<usize> {
        let key = deletion.key();
        if let Some(root) = tree.iter().find(|row| row.key == key) {
            if root.deleted_at.is_none() {
                return Err(DomainError::Invalid("cannot permanently delete an active entity"));
            }
        } else {
            tree.clear();
        }
        tree.sort_by_key(|row| match row.key.kind {
            EntityType::Page => 0,
            EntityType::Chapter => 1,
            _ => 2,
        });
        for row in tree.iter() {
            self.delete_rows(db, row).await?;
        }
        self.remove_deletions(db, key).await?;
        for row in tree.iter() {
            self.0
                .emit_entity_event(db, EntityEvent::PermanentlyDeleted(row.key))
                .await?;
        }
        Ok(tree.len())
    }

    async fn remove_deletions(&self, db: &mut DbConn, key: EntityKey) -> sqlx::Result<()> {
        self.delete_for_key(db, key, "deletions", "deletable_id", "deletable_type")
            .await
    }

    async fn delete_for_key(
        &self,
        db: &mut DbConn,
        key: EntityKey,
        table: &'static str,
        id: &'static str,
        kind: &'static str,
    ) -> sqlx::Result<()> {
        let table = self.0.table(table);
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE {id}=? AND {kind}=?"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    pub(crate) async fn delete_rows(&self, db: &mut DbConn, entity: &Entity) -> DomainResult<()> {
        let prefix = &self.0.prefix;
        let key = entity.key;
        if key.kind == EntityType::Book {
            crate::mirror::store::delete_mirror(db, prefix, key.id).await?;
        }
        let activities = prefix.quoted_table(db.kind(), "activities");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {activities} SET detail=?,loggable_id=NULL,loggable_type=NULL WHERE loggable_id=? AND loggable_type=?"
        )))
        .bind(&entity.name)
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(&mut *db)
        .await?;
        for (table, id, kind) in [
            ("views", "viewable_id", "viewable_type"),
            ("entity_permissions", "entity_id", "entity_type"),
            ("tags", "entity_id", "entity_type"),
            ("comments", "commentable_id", "commentable_type"),
            ("joint_permissions", "entity_id", "entity_type"),
            ("search_terms", "entity_id", "entity_type"),
            ("deletions", "deletable_id", "deletable_type"),
            ("favourites", "favouritable_id", "favouritable_type"),
            ("watches", "watchable_id", "watchable_type"),
            ("references", "from_id", "from_type"),
            ("references", "to_id", "to_type"),
            ("slug_history", "sluggable_id", "sluggable_type"),
            ("mention_history", "mentionable_id", "mentionable_type"),
        ] {
            self.delete_for_key(db, key, table, id, kind).await?;
        }
        let containers = prefix.quoted_table(db.kind(), "entity_container_data");
        let images = prefix.quoted_table(db.kind(), "images");
        let membership = prefix.quoted_table(db.kind(), "bookshelves_books");

        if key.kind == EntityType::Page {
            // Capture owned attachment file paths before deleting rows and schedule durable
            // storage cleanup within the same transaction so rollbacks never lose files.
            let attachments = prefix.quoted_table(db.kind(), "attachments");
            let attachment_paths: Vec<String> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT path FROM {attachments} WHERE uploaded_to=? AND external=?"
            )))
            .bind(key.id)
            .bind(false)
            .fetch_all(&mut *db)
            .await?;
            for path in attachment_paths {
                if !path.is_empty() {
                    crate::jobs::JobQueue::new(self.0)
                        .enqueue_attachment_cleanup_on(db, path)
                        .await?;
                }
            }
            // The page and revision foreign keys cascade to their v2 sidecars.
            for (table, field) in [
                ("entity_page_data", "page_id"),
                ("page_revisions", "page_id"),
                ("attachments", "uploaded_to"),
            ] {
                let table = prefix.quoted_table(db.kind(), table);
                crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE {field}=?")))
                    .bind(key.id)
                    .execute(&mut *db)
                    .await?;
            }
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {containers} SET default_template_id=NULL WHERE default_template_id=?"
            )))
            .bind(key.id)
            .execute(&mut *db)
            .await?;
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {images} SET uploaded_to=NULL WHERE uploaded_to=? AND type IN (?,?)"
            )))
            .bind(key.id)
            .bind("gallery")
            .bind("drawio")
            .execute(&mut *db)
            .await?;
        } else {
            let image: Option<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT image_id FROM {containers} WHERE entity_id=? AND entity_type=?"
            )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .fetch_optional(&mut *db)
            .await?
            .flatten();
            self.delete_for_key(db, key, "entity_container_data", "entity_id", "entity_type")
                .await?;
            if let Some(id) = image {
                crate::db::query(AssertSqlSafe(format!("DELETE FROM {images} WHERE id=? AND type=? AND NOT EXISTS (SELECT 1 FROM {containers} WHERE image_id=?)")))
                    .bind(id).bind(if key.kind == EntityType::Shelf { "cover_bookshelf" } else { "cover_book" }).bind(id).execute(&mut *db).await?;
            }
            let field = match key.kind {
                EntityType::Book => Some("book_id"),
                EntityType::Shelf => Some("bookshelf_id"),
                _ => None,
            };
            if let Some(field) = field {
                crate::db::query(AssertSqlSafe(format!("DELETE FROM {membership} WHERE {field}=?")))
                    .bind(key.id)
                    .execute(&mut *db)
                    .await?;
            }
        }
        self.delete_for_key(db, key, "entities", "id", "type").await?;
        Ok(())
    }
}

impl TrashCan<'_> {
    /// Resolves an entity recorded in the recycle bin for a settings manager.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, record: &oxshelf_core::trash::Deletion) -> oxshelf_core::DomainResult<()> {
    /// let entity = oxshelf_core::trash::TrashCan::new(repo).deleted_entity(actor, record).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn deleted_entity(
        &self,
        actor: &UserContext,
        record: &Deletion,
    ) -> DomainResult<Option<Entity>> {
        actor.require(Permission::SettingsManage)?;
        let entities = self.0.table("entities");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {entities} WHERE id=? AND type=? AND deleted_at IS NOT NULL"
        )))
        .bind(record.deletable_id)
        .bind(record.deletable_type.as_str())
        .fetch_optional(&self.0.pool)
        .await?)
    }
}
