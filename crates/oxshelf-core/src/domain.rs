use crate::db::DbConn;
use crate::{
    models::{Entity, EntityKey},
    repository::Repository,
};
use sqlx::AssertSqlSafe;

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
    /// The approving session predates a revocation of the account's sessions.
    #[error("session is no longer current")]
    StaleSession,
    /// One or more creation grants are missing for the planned import.
    #[error("Missing import creation permissions")]
    ImportPermissions(Vec<&'static str>),
    /// Invalid input or an action blocked by a domain invariant.
    #[error("{0}")]
    Invalid(&'static str),
    /// The folder mirror owns the requested content.
    ///
    /// ```
    /// use oxshelf_core::{DomainError, models::EntityType};
    /// let error = DomainError::MirroredReadOnly { kind: EntityType::Page, source_path: "guide.md".into() };
    /// assert_eq!(
    ///     error.to_string(),
    ///     "This page is mirrored from `guide.md` and is read-only. Change the file and run the mirror again."
    /// );
    /// let chapter = DomainError::MirroredReadOnly { kind: EntityType::Chapter, source_path: "setup".into() };
    /// assert!(chapter.to_string().starts_with("This chapter is mirrored from `setup`"));
    /// let book = DomainError::MirroredReadOnly { kind: EntityType::Book, source_path: ".".into() };
    /// assert!(book.to_string().starts_with("This book is mirrored from a folder of Markdown files"));
    /// ```
    #[error("{}", mirrored_read_only(.kind, .source_path))]
    MirroredReadOnly {
        /// The mirrored item that refused the write: a page, a chapter or the claimed book.
        kind: crate::models::EntityType,
        /// Path relative to the mirrored folder (`.` for the book).
        source_path: String,
    },
    /// A page changed after the caller last read it.
    #[error("page revision conflict: expected {expected}, found {actual}")]
    RevisionConflict {
        /// The revision count supplied by the caller.
        expected: u32,
        /// The current revision count, read under the domain lock.
        actual: u32,
        /// The last page update time, read under the same lock.
        updated_at: Option<time::OffsetDateTime>,
    },
    /// The caller's private autosave changed since it was opened.
    ///
    /// ```
    /// let conflict = oxshelf_core::DomainError::DraftGenerationConflict { expected: 0, actual: 2 };
    /// assert_eq!(conflict.to_string(), "draft generation conflict: expected 0, found 2");
    /// ```
    #[error("draft generation conflict: expected {expected}, found {actual}")]
    DraftGenerationConflict {
        /// Generation supplied by the editor.
        expected: u64,
        /// Generation of the live draft.
        actual: u64,
    },
    /// A private draft is based on an older published revision and must be resolved first.
    ///
    /// ```
    /// let conflict = oxshelf_core::DomainError::StaleDraftConflict {
    ///     base_revision: Some(1),
    ///     current_revision: 2,
    ///     draft_generation: 5,
    /// };
    /// assert_eq!(conflict.to_string(), "stale private draft must be discarded before saving or publishing");
    /// ```
    #[error("stale private draft must be discarded before saving or publishing")]
    StaleDraftConflict {
        /// Published revision count the stale private draft was based on, if known.
        base_revision: Option<u32>,
        /// Current published revision count of the page.
        current_revision: u32,
        /// Generation token required to discard the stale private draft.
        draft_generation: u64,
    },
    /// Publishing or saving this edit would discard block-only data or legacy markup without confirmation.
    ///
    /// ```
    /// let err = oxshelf_core::DomainError::ConversionLossConfirmationRequired(vec![
    ///     "Publishing Markdown source will discard embedded drawing scene data.".into(),
    /// ]);
    /// assert_eq!(err.to_string(), "conversion loss confirmation required");
    /// ```
    #[error("conversion loss confirmation required")]
    ConversionLossConfirmationRequired(Vec<String>),
    /// Rejected or unprocessable HTML.
    #[error("HTML purification failed")]
    Html(#[from] laravel_rust_purifier::PurifierError),
    /// The initial account invitation could not be delivered.
    #[error("invitation delivery failed")]
    InviteDelivery,
    /// Password hashing could not be completed.
    #[error("password hashing failed")]
    Password,
}

fn mirrored_read_only(kind: &crate::models::EntityType, source_path: &str) -> String {
    use crate::models::EntityType;
    match kind {
        EntityType::Page => format!(
            "This page is mirrored from `{source_path}` and is read-only. Change the file and run the mirror again."
        ),
        EntityType::Chapter => format!(
            "This chapter is mirrored from `{source_path}` and is read-only. Change the files and run the mirror again."
        ),
        EntityType::Book | EntityType::Shelf => {
            "This book is mirrored from a folder of Markdown files and is read-only. Change the files and run the mirror again.".into()
        }
    }
}

/// Result of a domain operation.
pub type DomainResult<T> = Result<T, DomainError>;

impl Repository {
    pub(crate) async fn lock_entity(&self, db: &mut DbConn, key: EntityKey) -> DomainResult<Entity> {
        let table = self.table("entities");
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE id = ? AND type = ? AND deleted_at IS NULL FOR UPDATE"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_optional(&mut *db)
        .await?
        .ok_or(DomainError::NotFound)
    }

    pub(crate) async fn record_activity(
        &self,
        db: &mut DbConn,
        actor: u32,
        event: &'static str,
        key: EntityKey,
        detail: &str,
    ) -> sqlx::Result<crate::activity::ActivityEvent> {
        let descriptor;
        let detail = if detail.is_empty() {
            let table = self.table("entities");
            let name: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT name FROM {table} WHERE id=? AND type=?"
            )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .fetch_optional(&mut *db)
            .await?;
            descriptor = name
                .map(|name| format!("({}) {name}", key.id))
                .unwrap_or_default();
            &descriptor
        } else {
            detail
        };
        self.record_activity_on(db, actor, event, (key.id, key.kind.as_str()), detail)
            .await
    }

    pub(crate) async fn record_activity_on(
        &self,
        db: &mut DbConn,
        actor: u32,
        event: &'static str,
        target: (u64, &str),
        detail: &str,
    ) -> sqlx::Result<crate::activity::ActivityEvent> {
        self.write_activity(db, actor, event, Some(target), detail, None)
            .await
    }
}

impl Repository {
    // All hierarchy, membership and grant changes share a lock. BookStack's schema has
    // no unique composite slug constraint, so a read-check-write requires serialization.
    pub(crate) async fn lock_domain(&self, db: &mut DbConn) -> sqlx::Result<()> {
        if db.kind() == crate::db::DbKind::Postgres {
            return crate::db::postgres_lock(db, &self.prefix, "domain").await;
        }
        if db.kind() == crate::db::DbKind::Sqlite {
            return Ok(());
        }
        let roles = self.table("roles");
        crate::db::query_scalar::<u32>(AssertSqlSafe(format!(
            "SELECT id FROM {roles} WHERE system_name=? FOR UPDATE"
        )))
        .bind("admin")
        .fetch_one(&mut *db)
        .await?;
        Ok(())
    }
}
