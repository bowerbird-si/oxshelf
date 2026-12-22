//! Transaction-scoped notifications for derived entity data such as search and references.

use crate::db::DbTx;

use crate::db::DbConn;
use crate::{
    DomainResult,
    models::{Entity, EntityKey},
    repository::Repository,
    schema::TablePrefix,
};
use std::{future::Future, pin::Pin, sync::Arc};

/// An entity change whose writes are visible on the hook's transaction connection.
///
/// ```
/// use oxshelf_core::{hooks::EntityEvent, models::{EntityKey, EntityType}};
/// let key = EntityKey::new(1, EntityType::Page);
/// assert_eq!(EntityEvent::Published(key).key(), key);
/// ```
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum EntityEvent<'a> {
    /// An entity was created, including an unpublished draft or a directly published page.
    Created(EntityKey),
    /// An existing draft was published.
    Published(EntityKey),
    /// An entity was edited (including revision restore). Carries the previous row.
    Updated(&'a Entity),
    /// An entity was reparented. Carries the previous row, including its old slug and parent IDs.
    Moved(&'a Entity),
    /// An entity was moved to the recycle bin.
    SoftDeleted(EntityKey),
    /// An entity was restored from the recycle bin.
    Restored(EntityKey),
    /// An entity was permanently removed.
    PermanentlyDeleted(EntityKey),
    /// An entity's tag set was saved.
    TagsSaved(EntityKey),
}

impl EntityEvent<'_> {
    /// Returns the identity of the affected entity.
    ///
    /// ```
    /// use oxshelf_core::{hooks::EntityEvent, models::{EntityKey, EntityType}};
    /// let key = EntityKey::new(1, EntityType::Book);
    /// assert_eq!(EntityEvent::Created(key).key(), key);
    /// ```
    pub fn key(self) -> EntityKey {
        match self {
            Self::Created(key)
            | Self::Published(key)
            | Self::SoftDeleted(key)
            | Self::Restored(key)
            | Self::PermanentlyDeleted(key)
            | Self::TagsSaved(key) => key,
            Self::Updated(previous) | Self::Moved(previous) => previous.key,
        }
    }
}

/// A hook result that may borrow the event and the transaction's connection.
pub type HookFuture<'a> = Pin<Box<dyn Future<Output = DomainResult<()>> + Send + 'a>>;

/// A trusted adapter for maintaining derived state atomically with entity changes.
///
/// Use the supplied connection for every read and write. Do not start or commit
/// transactions, run implicitly committing statements such as DDL, or perform
/// external I/O. A hook error aborts the operation, including earlier hook writes.
/// Hierarchy changes can emit one event for each affected descendant.
///
/// ```
/// use oxshelf_core::{hooks::{DomainHook, EntityEvent, HookFuture}, schema::TablePrefix};
/// struct Noop;
/// impl DomainHook for Noop {
///     fn on_entity_event<'a>(
///         &'a self, _: &'a mut oxshelf_core::db::DbConn, _: &'a TablePrefix, _: EntityEvent<'a>,
///     ) -> HookFuture<'a> {
///         Box::pin(async { Ok(()) })
///     }
/// }
/// ```
pub trait DomainHook: Send + Sync {
    /// Runs after the operation's writes, before its transaction commits. The default does nothing.
    fn on_entity_event<'a>(
        &'a self,
        _db: &'a mut DbConn,
        _prefix: &'a TablePrefix,
        _event: EntityEvent<'a>,
    ) -> HookFuture<'a> {
        Box::pin(async { Ok(()) })
    }

    /// Runs after a batch of coordinated updates (such as chapter renames or swaps),
    /// carrying the pre-update rows for every entity in the batch.
    ///
    /// The default dispatches [`EntityEvent::Updated`] for each entity in turn.
    fn on_batch_updated<'a>(
        &'a self,
        db: &'a mut DbConn,
        prefix: &'a TablePrefix,
        previous: &'a [Entity],
    ) -> HookFuture<'a> {
        Box::pin(async move {
            for entity in previous {
                self.on_entity_event(db, prefix, EntityEvent::Updated(entity))
                    .await?;
            }
            Ok(())
        })
    }
}

/// A transaction bound to a specific [`Repository`] that already holds its
/// shared domain lock.
///
/// Use [`Repository::begin_domain_transaction`] so callers writing derived or
/// auxiliary entity rows (such as tags) acquire locks in canonical order and
/// always dispatch hooks on the originating repository namespace.
pub struct DomainTransaction<'a> {
    repo: &'a Repository,
    tx: DbTx,
}

impl DomainTransaction<'_> {
    pub(crate) fn prefix(&self) -> &TablePrefix {
        &self.repo.prefix
    }

    /// Returns the underlying transaction connection for reads and writes.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
    /// let mut tx = repo.begin_domain_transaction().await?;
    /// let _ = tx.conn().fetch_optional(oxshelf_core::db::Sql::new("SELECT 1")).await?;
    /// tx.commit().await
    /// # }
    /// ```
    pub fn conn(&mut self) -> &mut DbConn {
        &mut self.tx
    }

    /// Notifies registered hooks on the originating repository after saving an entity's tags.
    ///
    /// Propagate errors and commit only after the notification succeeds.
    ///
    /// ```no_run
    /// # async fn notify(repo: &oxshelf_core::repository::Repository, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let mut tx = repo.begin_domain_transaction().await?;
    /// // After saving tags on tx.conn():
    /// tx.notify_tags_saved(key).await?;
    /// tx.commit().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn notify_tags_saved(&mut self, key: EntityKey) -> DomainResult<()> {
        self.repo
            .emit_entity_event(&mut self.tx, EntityEvent::TagsSaved(key))
            .await
    }

    /// Replaces tags on an already-authorized entity and runs the tag hooks.
    pub async fn replace_tags(
        &mut self,
        key: EntityKey,
        tags: &[crate::collaboration::Tag],
    ) -> DomainResult<()> {
        self.repo.lock_entity(&mut self.tx, key).await?;
        if matches!(
            key.kind,
            crate::models::EntityType::Page | crate::models::EntityType::Chapter
        ) {
            self.repo.require_mirror_editable(&mut self.tx, key).await?;
        }
        crate::collaboration::write_tags(self.repo, &mut self.tx, key, tags).await?;
        self.notify_tags_saved(key).await
    }

    /// Commits the transaction.
    pub async fn commit(self) -> DomainResult<()> {
        self.tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn commit_with_activities<'a>(
        self,
        events: impl IntoIterator<Item = &'a crate::activity::ActivityEvent>,
    ) -> DomainResult<()> {
        self.repo.commit_with_activities(self.tx, events).await
    }

    /// Rolls back the transaction.
    pub async fn rollback(self) -> DomainResult<()> {
        self.tx.rollback().await?;
        Ok(())
    }
}

impl Repository {
    /// Appends a custom hook. Custom hooks run in registration order after built-in maintenance.
    ///
    /// ```
    /// use oxshelf_core::{hooks::DomainHook, repository::Repository};
    /// struct Noop;
    /// impl DomainHook for Noop {}
    /// # fn example(repo: Repository) {
    /// let repo = repo.with_domain_hook(Noop);
    /// # }
    /// ```
    pub fn with_domain_hook(mut self, hook: impl DomainHook + 'static) -> Self {
        Arc::make_mut(&mut self.domain_hooks).push(Arc::new(hook));
        self
    }

    /// Begins a transaction bound to this repository and acquires its shared domain lock.
    ///
    /// Callers writing auxiliary entity data (such as tags) must use this entry
    /// point before executing writes and calling [`DomainTransaction::notify_tags_saved`].
    ///
    /// ```no_run
    /// # async fn save_tags(repo: &oxshelf_core::repository::Repository, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let mut tx = repo.begin_domain_transaction().await?;
    /// // Write tag rows using tx.conn(), then notify hooks before commit:
    /// tx.notify_tags_saved(key).await?;
    /// tx.commit().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn begin_domain_transaction(&self) -> DomainResult<DomainTransaction<'_>> {
        let tx = self.begin_domain().await?;
        Ok(DomainTransaction { repo: self, tx })
    }

    pub(crate) async fn emit_entity_event(
        &self,
        db: &mut DbConn,
        event: EntityEvent<'_>,
    ) -> DomainResult<()> {
        crate::knowledge_graph::wikilinks::on_event(db, &self.prefix, event).await?;
        for hook in self.domain_hooks.iter() {
            hook.on_entity_event(db, &self.prefix, event).await?;
        }
        Ok(())
    }

    pub(crate) async fn emit_batch_updated(&self, db: &mut DbConn, previous: &[Entity]) -> DomainResult<()> {
        for entity in previous {
            crate::knowledge_graph::wikilinks::on_event(db, &self.prefix, EntityEvent::Updated(entity))
                .await?;
        }
        for hook in self.domain_hooks.iter() {
            hook.on_batch_updated(db, &self.prefix, previous).await?;
        }
        Ok(())
    }
}
