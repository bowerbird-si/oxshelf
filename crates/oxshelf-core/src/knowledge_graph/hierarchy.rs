use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    db::{DbConn, query, query_as, query_scalar},
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
};
use sqlx::AssertSqlSafe;

/// Maximum number of parent-page edges above a page.
///
/// ```
/// assert_eq!(oxshelf_core::knowledge_graph::MAX_SUBPAGE_DEPTH, 16);
/// ```
pub const MAX_SUBPAGE_DEPTH: u16 = 16;

impl Repository {
    /// Attaches a published page subtree to a published page in the same chapter
    /// or at the same book level. Pass `None` to detach it.
    ///
    /// To change books or chapters, move the subtree before attaching it.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// repo.set_page_parent(actor, 7, Some(11)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn set_page_parent(
        &self,
        actor: &UserContext,
        page: u64,
        parent: Option<u64>,
    ) -> DomainResult<()> {
        let mut tx = self.begin_domain().await?;
        let source = self
            .lock_entity(&mut tx, EntityKey::new(page, EntityType::Page))
            .await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(&mut tx, &source, Permission::Update).await?;
        if self.graph_entity_on(&mut tx, actor, source.key).await?.is_none() {
            return Err(DomainError::NotFound);
        }
        if let Some(parent) = parent {
            self.validate_sub_page_parent_on(
                &mut tx,
                actor,
                source.book_id.ok_or(DomainError::NotFound)?,
                normalized_chapter(&source),
                parent,
            )
            .await?;
        }
        let changed = self.page_parent_on(&mut tx, page).await? != parent;
        if changed {
            self.require_subtree_reparent_on(&mut tx, actor, page).await?;
        }
        self.require_mirror_editable(&mut tx, source.key).await?;
        if changed {
            self.reparent_page_on(&mut tx, page, parent).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn require_subtree_reparent_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: u64,
    ) -> DomainResult<()> {
        let descendants = self.page_descendants_on(db, page).await?;
        if !self.can_reparent_all(db, actor, &descendants).await? {
            return Err(DomainError::Forbidden);
        }
        Ok(())
    }

    pub(crate) async fn validate_sub_page_parent_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        book: u64,
        chapter: Option<u64>,
        parent: u64,
    ) -> DomainResult<Entity> {
        let target = self
            .graph_entity_on(db, actor, EntityKey::new(parent, EntityType::Page))
            .await?
            .ok_or(DomainError::Invalid("parent must be a visible published page"))?;
        if target.book_id != Some(book) || normalized_chapter(&target) != chapter {
            return Err(DomainError::Invalid(
                "parent must be in the same book and chapter",
            ));
        }
        PermissionApplicator::new(self, actor)
            .require(db, &target, Permission::PageUpdate)
            .await?;
        self.require_mirror_editable(db, target.key).await?;
        Ok(target)
    }

    /// Moves a subtree to a book or chapter, detaching its root from any old
    /// page parent. Descendants stay attached to the root.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// repo.move_page(actor, 7, 3, None).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn move_page(
        &self,
        actor: &UserContext,
        page: u64,
        book: u64,
        chapter: Option<u64>,
    ) -> DomainResult<Entity> {
        self.move_entity(actor, EntityKey::new(page, EntityType::Page), book, chapter)
            .await
    }

    /// Moves a published page and its descendants beneath a page in any
    /// book or chapter. An invalid combined depth rolls back the entire move.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// repo.move_page_under(actor, 7, 11).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn move_page_under(&self, actor: &UserContext, page: u64, parent: u64) -> DomainResult<Entity> {
        let mut tx = self.begin_domain().await?;
        let key = EntityKey::new(page, EntityType::Page);
        self.graph_entity_on(&mut tx, actor, key)
            .await?
            .ok_or(DomainError::NotFound)?;
        let target = self
            .graph_entity_on(&mut tx, actor, EntityKey::new(parent, EntityType::Page))
            .await?
            .ok_or(DomainError::Invalid("parent must be a visible published page"))?;
        let access = PermissionApplicator::new(self, actor);
        access.require(&mut tx, &target, Permission::PageUpdate).await?;
        let book = target
            .book_id
            .ok_or(DomainError::Invalid("parent page has no book"))?;
        let (moved, activity) = self
            .move_entity_on(&mut tx, actor, key, book, normalized_chapter(&target))
            .await?;
        if activity.is_none() {
            // Moving within the current container can leave the root unchanged.
            // There is still a subtree authorization check before attaching it.
            self.require_subtree_reparent_on(&mut tx, actor, page).await?;
        }
        self.reparent_page_on(&mut tx, page, Some(parent)).await?;
        self.commit_with_activities(tx, activity.iter()).await?;
        Ok(moved)
    }

    pub(crate) async fn page_descendants_on(&self, db: &mut DbConn, page: u64) -> sqlx::Result<Vec<Entity>> {
        let entities = self.table("entities");
        let closure = self.table("oxshelf_page_ancestors");
        query_as(AssertSqlSafe(format!(
            "SELECT e.* FROM {closure} a JOIN {entities} e ON e.id=a.descendant_page_id AND e.type='page'
             WHERE a.ancestor_page_id=? ORDER BY a.depth,e.id"
        )))
        .bind(page)
        .fetch_all(db)
        .await
    }

    pub(crate) async fn page_parent_on(&self, db: &mut DbConn, page: u64) -> sqlx::Result<Option<u64>> {
        let extensions = self.table("oxshelf_page_extensions");
        Ok(query_scalar(AssertSqlSafe(format!(
            "SELECT parent_page_id FROM {extensions} WHERE page_id=?"
        )))
        .bind(page)
        .fetch_optional(db)
        .await?
        .flatten())
    }

    pub(crate) async fn reparent_page_on(
        &self,
        db: &mut DbConn,
        page: u64,
        parent: Option<u64>,
    ) -> DomainResult<()> {
        if self.page_parent_on(db, page).await? == parent {
            return Ok(());
        }
        let closure = self.table("oxshelf_page_ancestors");
        let mut subtree: Vec<(u64, u16)> = query_as(AssertSqlSafe(format!(
            "SELECT descendant_page_id,depth FROM {closure} WHERE ancestor_page_id=? ORDER BY depth,descendant_page_id"
        ))).bind(page).fetch_all(&mut *db).await?;
        subtree.insert(0, (page, 0));
        let mut ancestors: Vec<(u64, u16)> = Vec::new();
        if let Some(parent) = parent {
            if subtree.iter().any(|&(child, _)| child == parent) {
                return Err(DomainError::Invalid("a page cannot be its own ancestor"));
            }
            ancestors = query_as(AssertSqlSafe(format!(
                "SELECT ancestor_page_id,depth FROM {closure} WHERE descendant_page_id=? ORDER BY depth"
            )))
            .bind(parent)
            .fetch_all(&mut *db)
            .await?;
            let height = ancestors.last().map_or(0, |row| row.1) + 1;
            if height + subtree.last().map_or(0, |row| row.1) > MAX_SUBPAGE_DEPTH {
                return Err(DomainError::Invalid("maximum sub-page depth is 16"));
            }
            for (_, depth) in &mut ancestors {
                *depth += 1;
            }
            ancestors.push((parent, 1));
        }
        self.ensure_page_extension(db, page).await?;
        let extensions = self.table("oxshelf_page_extensions");
        query(AssertSqlSafe(format!(
            "UPDATE {extensions} SET parent_page_id=?, updated_at=CURRENT_TIMESTAMP WHERE page_id=?"
        )))
        .bind(parent)
        .bind(page)
        .execute(&mut *db)
        .await?;

        // Rows within the subtree have depth <= the distance from its root.
        for (descendant, distance) in subtree {
            query(AssertSqlSafe(format!(
                "DELETE FROM {closure} WHERE descendant_page_id=? AND depth>?"
            )))
            .bind(descendant)
            .bind(distance)
            .execute(&mut *db)
            .await?;
            for &(ancestor, height) in &ancestors {
                query(AssertSqlSafe(format!(
                    "INSERT INTO {closure} (ancestor_page_id,descendant_page_id,depth) VALUES (?,?,?)"
                )))
                .bind(ancestor)
                .bind(descendant)
                .bind(height + distance)
                .execute(&mut *db)
                .await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn require_live_page_parent_on(&self, db: &mut DbConn, page: u64) -> DomainResult<()> {
        let Some(parent) = self.page_parent_on(db, page).await? else {
            return Ok(());
        };
        match self
            .lock_entity(db, EntityKey::new(parent, EntityType::Page))
            .await
        {
            Err(DomainError::NotFound) => Err(DomainError::Invalid(
                "restore the parent page before restoring its sub-page",
            )),
            other => other.map(|_| ()),
        }
    }
}

fn normalized_chapter(entity: &Entity) -> Option<u64> {
    entity.chapter_id.filter(|id| *id != 0)
}
