//! Manual and rule-driven ordering of books.
mod operations;
mod rules;

pub use operations::SortRuleOperation;
pub use rules::{SortRule, SortRules};

use crate::db::DbConn;
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    hooks::EntityEvent,
    models::{Entity, EntityKey, EntityType},
    permissions::{JointPermissionBuilder, Permission, PermissionApplicator},
    repository::Repository,
};
use sqlx::AssertSqlSafe;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// One requested position in a manual book sort.
///
/// ```
/// use oxshelf_core::{models::{EntityKey, EntityType}, sorting::SortItem};
/// let item = SortItem { key: EntityKey::new(5, EntityType::Page), book: 2, chapter: None, position: 1 };
/// assert_eq!(item.book, 2);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct SortItem {
    /// Page or chapter to reorder or move.
    pub key: EntityKey,
    /// Destination book ID.
    pub book: u64,
    /// Destination chapter for pages, if any.
    pub chapter: Option<u64>,
    /// New priority within the destination parent.
    pub position: u32,
}

/// Transactional book sorting and auto-sort assignment.
pub struct BookSorter<'a>(&'a Repository);

impl<'a> BookSorter<'a> {
    /// Binds the sorter to a repository.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Applies allowed map items, then optionally sets and runs the book's auto-sort rule.
    ///
    /// `auto_sort` is absent to keep the current assignment and zero to clear it.
    /// Rejects duplicate entity keys before applying the map.
    /// Returns IDs of books whose order or rule assignment changed.
    pub async fn update(
        &self,
        actor: &UserContext,
        book: u64,
        items: &[SortItem],
        auto_sort: Option<u32>,
    ) -> DomainResult<Vec<u64>> {
        let mut keys = HashSet::new();
        if items.iter().any(|item| !keys.insert(item.key)) {
            return Err(DomainError::Invalid("duplicate entity in sort tree"));
        }
        let repo = self.0;
        let mut tx = repo.begin_domain_transaction().await?;
        let key = EntityKey::new(book, EntityType::Book);
        let header = repo.lock_entity(tx.conn(), key).await?;
        let access = PermissionApplicator::new(repo, actor);
        if !access.check_on(tx.conn(), &header, Permission::View).await? {
            return Err(DomainError::NotFound);
        }
        access.require(tx.conn(), &header, Permission::Update).await?;
        let mut books = BTreeSet::new();
        let mut changes = Vec::new();
        for kind in [EntityType::Chapter, EntityType::Page] {
            for item in items.iter().filter(|item| item.key.kind == kind) {
                if let Some(source) = self.apply(tx.conn(), actor, item, &mut changes).await? {
                    books.extend([source, item.book]);
                }
            }
        }
        for &id in &books {
            JointPermissionBuilder::new(repo)
                .rebuild(tx.conn(), Some(EntityKey::new(id, EntityType::Book)), None)
                .await?;
        }
        if let Some(rule_id) = auto_sort {
            repo.require_mirror_editable(tx.conn(), key).await?;
            let rule = rules::rule_on(repo, tx.conn(), rule_id).await?;
            let containers = repo.table("entity_container_data");
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {containers} SET sort_rule_id=? WHERE entity_type='book' AND entity_id=?"
            )))
            .bind(rule.as_ref().map(|rule| rule.id))
            .bind(book)
            .execute(tx.conn())
            .await?;
            if let Some(rule) = rule {
                changes.extend(
                    self.auto_sort_changes(tx.conn(), book, &rule.operations())
                        .await?
                        .into_iter()
                        .map(|before| (before, false)),
                );
            }
            repo.emit_entity_event(tx.conn(), EntityEvent::Updated(&header))
                .await?;
            books.insert(book);
        }
        // A chapter move can also touch pages explicitly present in the map.
        // Dispatch once per key, with the original snapshot and final DB placement.
        let mut seen = HashSet::new();
        for (before, moved) in &changes {
            if seen.insert(before.key) {
                if *moved {
                    repo.emit_entity_event(tx.conn(), EntityEvent::Moved(before))
                        .await?;
                }
                repo.emit_entity_event(tx.conn(), EntityEvent::Updated(before))
                    .await?;
            }
        }
        let mut activities = Vec::new();
        for &id in &books {
            activities.push(
                repo.record_activity(
                    tx.conn(),
                    actor.id(),
                    "book_sort",
                    EntityKey::new(id, EntityType::Book),
                    "",
                )
                .await?,
            );
        }
        tx.commit_with_activities(&activities).await?;
        Ok(books.into_iter().collect())
    }

    async fn apply(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        item: &SortItem,
        changes: &mut Vec<(Entity, bool)>,
    ) -> DomainResult<Option<u64>> {
        let repo = self.0;
        let access = PermissionApplicator::new(repo, actor);
        let chapter = item.chapter.filter(|id| *id != 0);
        if item.key.kind == EntityType::Chapter && chapter.is_some() {
            return Ok(None);
        }
        let Some(row) = existing(repo, db, item.key).await? else {
            return Ok(None);
        };
        let Some(source) = row.book_id else {
            return Ok(None);
        };
        let current_chapter = row.chapter_id.filter(|id| *id != 0);
        let moved = source != item.book || current_chapter != chapter;
        if !moved && row.priority == Some(item.position) {
            return Ok(None);
        }
        if row.key.kind == EntityType::Page {
            if repo.page_on(db, row.key.id).await?.draft {
                return Ok(None);
            }
            match repo.require_page_hierarchy_on(db, actor, row.key.id).await {
                Err(crate::DomainError::NotFound) => return Ok(None),
                result => result?,
            }
        }

        let Some(new_book) = existing(repo, db, EntityKey::new(item.book, EntityType::Book)).await? else {
            return Ok(None);
        };
        let Some(old_parent) = existing(repo, db, parent_key(source, current_chapter)).await? else {
            return Ok(None);
        };
        let new_parent = if let Some(chapter) = chapter {
            let Some(chapter) = existing(repo, db, EntityKey::new(chapter, EntityType::Chapter)).await?
            else {
                return Ok(None);
            };
            if chapter.book_id != Some(item.book) {
                return Ok(None);
            }
            chapter
        } else {
            new_book.clone()
        };
        if !access.check_on(db, &new_book, Permission::View).await? {
            return Ok(None);
        }
        for entity in [&row, &old_parent, &new_parent] {
            if !access.check_on(db, entity, Permission::View).await?
                || !access.check_on(db, entity, Permission::Update).await?
            {
                return Ok(None);
            }
        }
        if moved {
            let create = if row.key.kind == EntityType::Chapter {
                Permission::ChapterCreate
            } else {
                Permission::PageCreate
            };
            if !access.check_on(db, &row, Permission::Delete).await?
                || !access.check_on(db, &new_parent, create).await?
            {
                return Ok(None);
            }
            let children = if row.key.kind == EntityType::Chapter {
                let Some(children) = repo
                    .authorized_chapter_move_pages(db, actor, row.key.id, &new_book)
                    .await?
                else {
                    return Ok(None);
                };
                children
            } else {
                match repo.prepare_page_subtree_move(db, actor, &row, item.book).await {
                    Ok(children) => children,
                    Err(crate::DomainError::Forbidden) => return Ok(None),
                    Err(error) => return Err(error),
                }
            };
            repo.require_mirror_editable(db, row.key).await?;
            repo.require_mirror_destination(db, item.book, new_parent.key)
                .await?;
            let destination_chapter = if row.key.kind == EntityType::Chapter {
                Some(row.key.id)
            } else {
                chapter
            };
            repo.move_row(db, actor, &row, item.book, chapter, Some(item.position))
                .await?;
            for child in children {
                repo.move_row(db, actor, &child, item.book, destination_chapter, child.priority)
                    .await?;
                changes.push((child, true));
            }
        } else {
            self.priority(db, &row, item.position).await?;
        }
        changes.push((row, moved));
        Ok(Some(source))
    }

    async fn priority(&self, db: &mut DbConn, row: &Entity, position: u32) -> DomainResult<()> {
        self.0.require_mirror_editable(db, row.key).await?;
        let table = self.0.table("entities");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET priority=? WHERE id=? AND type=?"
        )))
        .bind(position)
        .bind(row.key.id)
        .bind(row.key.kind.as_str())
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    pub(crate) async fn run_assigned_on(
        &self,
        db: &mut DbConn,
        book: Option<u64>,
        skip_events: &[EntityKey],
    ) -> DomainResult<()> {
        let Some(book) = book else {
            return Ok(());
        };
        let containers = self.0.table("entity_container_data");
        let table = self.0.table("sort_rules");
        let sequence: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT r.sequence FROM {containers} c JOIN {table} r ON r.id=c.sort_rule_id WHERE c.entity_type='book' AND c.entity_id=?"
        ))).bind(book).fetch_optional(&mut *db).await?;
        if let Some(sequence) = sequence {
            let operations: Vec<_> = sequence
                .split(',')
                .filter_map(|value| value.parse().ok())
                .collect();
            self.auto_sort_excluding(db, book, &operations, skip_events)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn auto_sort(
        &self,
        db: &mut DbConn,
        book: u64,
        sequence: &[SortRuleOperation],
    ) -> DomainResult<()> {
        self.auto_sort_excluding(db, book, sequence, &[]).await
    }

    async fn auto_sort_excluding(
        &self,
        db: &mut DbConn,
        book: u64,
        sequence: &[SortRuleOperation],
        skip_events: &[EntityKey],
    ) -> DomainResult<()> {
        for row in self.auto_sort_changes(db, book, sequence).await? {
            if !skip_events.contains(&row.key) {
                self.0.emit_entity_event(db, EntityEvent::Updated(&row)).await?;
            }
        }
        Ok(())
    }

    async fn auto_sort_changes(
        &self,
        db: &mut DbConn,
        book: u64,
        sequence: &[SortRuleOperation],
    ) -> DomainResult<Vec<Entity>> {
        let mut changed = Vec::new();
        if sequence.is_empty() {
            return Ok(changed);
        }
        let entities = self.0.table("entities");
        let pages = self.0.table("entity_page_data");
        let rows: Vec<Entity> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT e.* FROM {entities} e LEFT JOIN {pages} p ON p.page_id=e.id WHERE e.book_id=? AND e.deleted_at IS NULL AND (e.type='chapter' OR (e.type='page' AND p.draft=FALSE)) ORDER BY e.type DESC,e.priority{},e.id", self.0.kind().asc()
        )))
        .bind(book).fetch_all(&mut *db).await?;
        let mut groups = BTreeMap::<u64, Vec<Entity>>::new();
        for row in rows {
            groups.entry(row.chapter_id.unwrap_or(0)).or_default().push(row);
        }
        for mut group in groups.into_values() {
            operations::sort(&mut group, sequence);
            for (i, row) in group.into_iter().enumerate() {
                let priority =
                    u32::try_from(i + 1).map_err(|_| DomainError::Invalid("sort group too large"))?;
                if row.priority != Some(priority) {
                    self.priority(db, &row, priority).await?;
                    changed.push(row);
                }
            }
        }
        Ok(changed)
    }
}

fn parent_key(book: u64, chapter: Option<u64>) -> EntityKey {
    chapter.map_or(EntityKey::new(book, EntityType::Book), |id| {
        EntityKey::new(id, EntityType::Chapter)
    })
}

async fn existing(repo: &Repository, db: &mut DbConn, key: EntityKey) -> DomainResult<Option<Entity>> {
    match repo.lock_entity(db, key).await {
        Ok(entity) => Ok(Some(entity)),
        Err(DomainError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}
