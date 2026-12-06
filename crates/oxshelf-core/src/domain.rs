use crate::{
    models::{Entity, EntityKey},
    repository::Repository,
};
use sqlx::{AssertSqlSafe, MySqlConnection};

/// Failure in an OxShelf domain operation.
///
/// ```
/// use oxshelf_core::DomainError;
/// assert_eq!(DomainError::NotFound.to_string(), "record not found");
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DomainError {
    /// Storage failure.
    #[error("database operation failed")]
    Database(#[from] sqlx::Error),
    /// Media storage operation failed.
    #[error("media storage operation failed")]
    Storage,
    /// No matching record, or a record not visible to the caller.
    #[error("record not found")]
    NotFound,
    /// The caller lacks the required permission.
    #[error("permission denied")]
    Forbidden,
    /// Invalid input or an action blocked by a domain invariant.
    #[error("{0}")]
    Invalid(&'static str),
    /// Rejected or unprocessable HTML.
    #[error("HTML purification failed")]
    Html(#[from] laravel_rust_purifier::PurifierError),
    /// Password hashing could not be completed.
    #[error("password hashing failed")]
    Password,
}

/// Result of a domain operation.
pub type DomainResult<T> = Result<T, DomainError>;

impl Repository {
    pub(crate) async fn lock_entity(&self, db: &mut MySqlConnection, key: EntityKey) -> DomainResult<Entity> {
        let table = self.prefix.table("entities");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE id = ? AND type = ? AND deleted_at IS NULL FOR UPDATE"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_optional(db)
        .await?
        .ok_or(DomainError::NotFound)
    }

    pub(crate) async fn record_activity(
        &self,
        db: &mut MySqlConnection,
        actor: u32,
        event: &'static str,
        key: EntityKey,
        detail: &str,
    ) -> sqlx::Result<()> {
        self.record_activity_on(db, actor, event, (key.id, key.kind.as_str()), detail)
            .await
    }

    pub(crate) async fn record_activity_on(
        &self,
        db: &mut MySqlConnection,
        actor: u32,
        event: &'static str,
        target: (u64, &str),
        detail: &str,
    ) -> sqlx::Result<()> {
        let table = self.prefix.table("activities");
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {table} (type, detail, user_id, ip, loggable_id, loggable_type, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, NOW(), NOW())")))
            .bind(event).bind(detail).bind(actor).bind("").bind(target.0).bind(target.1).execute(db).await?;
        Ok(())
    }
}

impl Repository {
    // All hierarchy, membership and grant changes share a lock. BookStack's schema has
    // no unique composite slug constraint, so a read-check-write requires serialization.
    pub(crate) async fn lock_domain(&self, db: &mut MySqlConnection) -> DomainResult<()> {
        let roles = self.prefix.table("roles");
        sqlx::query_scalar::<_, u32>(AssertSqlSafe(format!(
            "SELECT id FROM {roles} WHERE system_name=? FOR UPDATE"
        )))
        .bind("admin")
        .fetch_one(db)
        .await?;
        Ok(())
    }
}
