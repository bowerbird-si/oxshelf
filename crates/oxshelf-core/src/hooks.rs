//! Transaction-scoped notifications for derived entity data such as search and references.

use crate::{
    DomainResult,
    models::{Entity, EntityKey},
    repository::Repository,
    schema::TablePrefix,
};
use sqlx::{MySql, MySqlConnection, Transaction};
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
///         &'a self, _: &'a mut sqlx::MySqlConnection, _: &'a TablePrefix, _: EntityEvent<'a>,
///     ) -> HookFuture<'a> {
///         Box::pin(async { Ok(()) })
///     }
/// }
/// ```
pub trait DomainHook: Send + Sync {
    /// Runs after the operation's writes, before its transaction commits. The default does nothing.
    fn on_entity_event<'a>(
        &'a self,
        _db: &'a mut MySqlConnection,
        _prefix: &'a TablePrefix,
        _event: EntityEvent<'a>,
    ) -> HookFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// A transaction that already holds the repository's shared domain lock.
///
/// Use [`Repository::begin_domain_transaction`] so callers writing derived or
/// auxiliary entity rows (such as tags) acquire locks in the same canonical
/// order as entity mutations before firing lifecycle hooks.
pub struct DomainTransaction<'a>(Transaction<'a, MySql>);

impl DomainTransaction<'_> {
    /// Returns the underlying transaction connection for reads and writes.
    pub fn conn(&mut self) -> &mut MySqlConnection {
        &mut self.0
    }

    /// Commits the transaction.
    pub async fn commit(self) -> DomainResult<()> {
        self.0.commit().await?;
        Ok(())
    }

    /// Rolls back the transaction.
    pub async fn rollback(self) -> DomainResult<()> {
        self.0.rollback().await?;
        Ok(())
    }
}

impl Repository {
    /// Appends a hook. Hooks run in registration order. A repository with no hooks is a no-op.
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

    /// Begins a transaction and acquires the shared domain lock in canonical order.
    ///
    /// Callers writing auxiliary entity data (such as tags) must use this entry
    /// point before executing writes and calling [`Repository::notify_tags_saved`].
    ///
    /// ```no_run
    /// # async fn save_tags(repo: &oxshelf_core::repository::Repository, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let mut tx = repo.begin_domain_transaction().await?;
    /// // Write tag rows using tx.conn(), then notify hooks before commit:
    /// repo.notify_tags_saved(&mut tx, key).await?;
    /// tx.commit().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn begin_domain_transaction(&self) -> DomainResult<DomainTransaction<'_>> {
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        Ok(DomainTransaction(tx))
    }

    /// Notifies registered hooks after a tag writer saves an entity's tags.
    ///
    /// Requires a [`DomainTransaction`] created by [`Repository::begin_domain_transaction`]
    /// so the shared domain lock is held before any tag writes or hook callbacks run.
    ///
    /// ```no_run
    /// # async fn notify(repo: &oxshelf_core::repository::Repository, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let mut tx = repo.begin_domain_transaction().await?;
    /// // After saving tags on tx.conn():
    /// repo.notify_tags_saved(&mut tx, key).await?;
    /// tx.commit().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn notify_tags_saved(
        &self,
        tx: &mut DomainTransaction<'_>,
        key: EntityKey,
    ) -> DomainResult<()> {
        self.emit_entity_event(tx.conn(), EntityEvent::TagsSaved(key))
            .await
    }

    pub(crate) async fn emit_entity_event(
        &self,
        db: &mut MySqlConnection,
        event: EntityEvent<'_>,
    ) -> DomainResult<()> {
        for hook in self.domain_hooks.iter() {
            hook.on_entity_event(db, &self.prefix, event).await?;
        }
        Ok(())
    }
}
