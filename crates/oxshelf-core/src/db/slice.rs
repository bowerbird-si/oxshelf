use sqlx::AssertSqlSafe;

use super::{DbConn, DbKind, DbPool, DbRow, DbTx, Sql};
use crate::{DomainError, DomainResult, schema::TablePrefix};

/// Prepared page content for the v2 storage slice.
///
/// Render and purify from an authenticated editor input before constructing this
/// value. This storage operation does not replace the v1 editing pipeline.
///
/// ```
/// use oxshelf_core::db::PageContent;
/// let content = PageContent { html: "<p>Example</p>", text: "Example", markdown: "Example" };
/// assert_eq!(content.text, "Example");
/// ```
pub struct PageContent<'a> {
    /// Purified HTML.
    ///
    /// ```
    /// let page = oxshelf_core::db::PageContent { html: "<p>Hi</p>", text: "Hi", markdown: "Hi" };
    /// assert_eq!(page.html, "<p>Hi</p>");
    /// ```
    pub html: &'a str,
    /// Plain text corresponding to the rendered HTML.
    ///
    /// ```
    /// let page = oxshelf_core::db::PageContent { html: "<p>Hi</p>", text: "Hi", markdown: "Hi" };
    /// assert_eq!(page.text, "Hi");
    /// ```
    pub text: &'a str,
    /// Markdown source, or empty for a non-Markdown editor.
    ///
    /// ```
    /// let page = oxshelf_core::db::PageContent { html: "<p>Hi</p>", text: "Hi", markdown: "Hi" };
    /// assert_eq!(page.markdown, "Hi");
    /// ```
    pub markdown: &'a str,
}

/// A committed job reservation. Delivery happens after the reservation commits.
///
/// Use the reservation timestamp and attempt together to fence later completion
/// against a worker that lost the lease.
///
/// ```
/// # fn example(lease: oxshelf_core::db::JobLease) {
/// let _owner = (lease.id, lease.reserved_at, lease.attempts);
/// # }
/// ```
#[derive(Debug, PartialEq, Eq)]
pub struct JobLease {
    /// Queue row ID.
    ///
    /// ```
    /// # fn example(lease: oxshelf_core::db::JobLease) {
    /// let _ = lease.id;
    /// # }
    /// ```
    pub id: i64,
    /// Original job payload.
    ///
    /// ```
    /// # fn example(lease: oxshelf_core::db::JobLease) {
    /// let _ = lease.payload;
    /// # }
    /// ```
    pub payload: String,
    /// Attempt counter after reservation, saturated at BookStack's 255 limit.
    ///
    /// ```
    /// # fn example(lease: oxshelf_core::db::JobLease) {
    /// assert!(lease.attempts > 0);
    /// # }
    /// ```
    pub attempts: u8,
    /// Reservation time in Unix seconds, from the database clock.
    ///
    /// ```
    /// # fn example(lease: oxshelf_core::db::JobLease) {
    /// assert!(lease.reserved_at > 0);
    /// # }
    /// ```
    pub reserved_at: i64,
}

impl DbPool {
    /// Looks up the internal OAuth client ID using exact bytes.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool, prefix: &oxshelf_core::schema::TablePrefix) -> sqlx::Result<()> {
    /// let client = pool.oauth_client_id(prefix, "https://client.example/oauth.json").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn oauth_client_id(
        &self,
        prefix: &TablePrefix,
        client_id: &str,
    ) -> sqlx::Result<Option<String>> {
        let kind = self.kind();
        let table = prefix.quoted_table(kind, "mcp_oauth_clients");
        self.acquire()
            .await?
            .fetch_optional(
                Sql::new(AssertSqlSafe(format!(
                    "SELECT id FROM {table} WHERE client_id = ?"
                )))
                .bind(client_id),
            )
            .await?
            .map(|row| row.text(0).map(str::to_owned))
            .transpose()
    }

    /// Updates a published page as a current admin, under the domain lock.
    ///
    /// This vertical slice checks admin membership in the same transaction as the
    /// edit. The full BookStack permission and editor pipelines remain in v1.
    /// On revision conflict nothing is written. On success the content, entity
    /// metadata, and version snapshot commit together.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool, prefix: &oxshelf_core::schema::TablePrefix) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::db::PageContent;
    /// let content = PageContent { html: "<p>Hi</p>", text: "Hi", markdown: "Hi" };
    /// let new_revision = pool.update_page_as_admin(prefix, 1, 42, 3, &content).await?;
    /// assert_eq!(new_revision, 4);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_page_as_admin(
        &self,
        prefix: &TablePrefix,
        actor: u32,
        page_id: i64,
        expected_revision: u32,
        content: &PageContent<'_>,
    ) -> DomainResult<u32> {
        let kind = self.kind();
        let roles = prefix.quoted_table(kind, "roles");
        let user_roles = prefix.quoted_table(kind, "role_user");
        let admin_exact = kind.exact_text("r.system_name");
        let mut tx = self.begin_domain(prefix).await?;
        if tx
            .fetch_optional(
                Sql::new(AssertSqlSafe(format!(
                    "SELECT 1 FROM {user_roles} ru JOIN {roles} r ON r.id=ru.role_id
             WHERE ru.user_id=? AND {admin_exact}='admin' LIMIT 1"
                )))
                .bind(i64::from(actor)),
            )
            .await?
            .is_none()
        {
            return Err(DomainError::Forbidden);
        }

        let pages = prefix.quoted_table(kind, "entity_page_data");
        let entities = prefix.quoted_table(kind, "entities");
        let revisions = prefix.quoted_table(kind, "page_revisions");
        let row = tx.fetch_optional(Sql::new(AssertSqlSafe(format!(
            "SELECT p.revision_count,e.updated_at FROM {pages} p JOIN {entities} e ON e.id=p.page_id AND e.type='page'
             WHERE p.page_id=? AND NOT p.draft AND e.deleted_at IS NULL"
        ))).bind(page_id)).await?.ok_or(DomainError::NotFound)?;
        let actual = u32::try_from(row.integer(0)?).map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
        if expected_revision != actual {
            return Err(DomainError::RevisionConflict {
                expected: expected_revision,
                actual,
                updated_at: row.timestamp(1)?,
            });
        }
        let next = actual
            .checked_add(1)
            .filter(|v| i32::try_from(*v).is_ok())
            .ok_or(DomainError::Invalid("revision limit exceeded"))?;
        tx.execute(
            Sql::new(AssertSqlSafe(format!(
                "UPDATE {pages} SET revision_count=?, html=?, text=?, markdown=? WHERE page_id=?"
            )))
            .bind(i64::from(next))
            .bind(content.html)
            .bind(content.text)
            .bind(content.markdown)
            .bind(page_id),
        )
        .await?;
        tx.execute(
            Sql::new(AssertSqlSafe(format!(
                "UPDATE {entities} SET updated_at=CURRENT_TIMESTAMP, updated_by=? WHERE id=? AND type='page'"
            )))
            .bind(i64::from(actor))
            .bind(page_id),
        )
        .await?;
        crate::revisions::block_doc::invalidate_page_doc(
            &mut tx,
            prefix,
            u64::try_from(page_id).map_err(|_| DomainError::NotFound)?,
        )
        .await?;
        tx.execute(Sql::new(AssertSqlSafe(format!(
            "INSERT INTO {revisions} (page_id,name,html,text,markdown,created_by,created_at,updated_at,slug,book_slug,revision_number)
             SELECT e.id,e.name,p.html,p.text,p.markdown,e.updated_by,e.updated_at,e.updated_at,e.slug,COALESCE(b.slug,''),?
             FROM {entities} e JOIN {pages} p ON p.page_id=e.id
             LEFT JOIN {entities} b ON b.id=e.book_id AND b.type='book'
             WHERE e.id=? AND e.type='page'"
        ))).bind(i64::from(next)).bind(page_id)).await?;
        tx.commit().await?;
        Ok(next)
    }

    /// Claims one ready job or reclaims an expired reservation in the named queue.
    ///
    /// `lease_seconds` must be positive. On server databases, `None` also means
    /// all currently eligible jobs are temporarily locked by other workers.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool, prefix: &oxshelf_core::schema::TablePrefix) -> sqlx::Result<()> {
    /// if let Some(lease) = pool.claim_job(prefix, "oxshelf", 1200).await? {
    ///     assert!(lease.attempts > 0);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub async fn claim_job(
        &self,
        prefix: &TablePrefix,
        queue: &str,
        lease_seconds: u32,
    ) -> sqlx::Result<Option<JobLease>> {
        if lease_seconds == 0 {
            return Err(sqlx::Error::Protocol(
                "job lease duration must be positive".into(),
            ));
        }
        let mut tx = self.begin_write().await?;
        let kind = self.kind();
        let clock = match kind {
            DbKind::MySql | DbKind::MariaDb => "SELECT UNIX_TIMESTAMP()",
            DbKind::Postgres => "SELECT CAST(floor(EXTRACT(EPOCH FROM clock_timestamp())) AS BIGINT)",
            DbKind::Sqlite => "SELECT unixepoch()",
        };
        let now = tx
            .fetch_optional(Sql::new(clock))
            .await?
            .ok_or(sqlx::Error::RowNotFound)?
            .integer(0)?;
        let expired = now - i64::from(lease_seconds);
        let jobs = prefix.quoted_table(kind, "jobs");
        let eligible = "queue=? AND ((reserved_at IS NULL AND available_at<=?) OR reserved_at<=?)
                        ORDER BY COALESCE(reserved_at,available_at),id LIMIT 1";
        let increment = "CASE WHEN attempts < 255 THEN attempts + 1 ELSE 255 END";
        let lease = if kind == DbKind::Sqlite {
            tx.fetch_optional(
                Sql::new(AssertSqlSafe(format!(
                    "UPDATE {jobs} SET reserved_at=?, attempts={increment}
                 WHERE id=(SELECT id FROM {jobs} WHERE {eligible}) RETURNING id,payload,attempts"
                )))
                .bind(now)
                .bind(queue)
                .bind(now)
                .bind(expired),
            )
            .await?
            .map(|row| decode_lease(&row, now))
            .transpose()?
        } else {
            let Some(row) = tx
                .fetch_optional(
                    Sql::new(AssertSqlSafe(format!(
                        "SELECT id,payload,attempts FROM {jobs} WHERE {eligible} FOR UPDATE SKIP LOCKED"
                    )))
                    .bind(queue)
                    .bind(now)
                    .bind(expired),
                )
                .await?
            else {
                tx.commit().await?;
                return Ok(None);
            };
            let mut lease = decode_lease(&row, now)?;
            lease.attempts = lease.attempts.saturating_add(1);
            tx.execute(
                Sql::new(AssertSqlSafe(format!(
                    "UPDATE {jobs} SET reserved_at=?, attempts=? WHERE id=?"
                )))
                .bind(now)
                .bind(i64::from(lease.attempts))
                .bind(lease.id),
            )
            .await?;
            Some(lease)
        };
        tx.commit().await?;
        Ok(lease)
    }
}

fn decode_lease(row: &DbRow, reserved_at: i64) -> sqlx::Result<JobLease> {
    let attempts = u8::try_from(row.integer(2)?).map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
    Ok(JobLease {
        id: row.integer(0)?,
        payload: row.text(1)?.to_owned(),
        attempts,
        reserved_at,
    })
}

impl DbTx {
    /// Marks a previously validated OAuth authorization code as used, exactly once.
    ///
    /// Call after validating client, redirect, resource, and PKCE. Store the
    /// resulting tokens and commit in this same transaction. An expired,
    /// missing, or previously used code returns `false`.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool, prefix: &oxshelf_core::schema::TablePrefix, validated_hash: &str) -> sqlx::Result<()> {
    /// let mut tx = pool.begin_write().await?;
    /// if tx.consume_oauth_code(prefix, validated_hash).await? {
    ///     // Persist the token exchange on tx before committing.
    /// }
    /// tx.rollback().await
    /// # }
    /// ```
    pub async fn consume_oauth_code(&mut self, prefix: &TablePrefix, code_hash: &str) -> sqlx::Result<bool> {
        let kind = self.kind();
        let codes = prefix.quoted_table(kind, "mcp_authorization_codes");
        let exact = kind.exact_text("code_hash");
        let parameter = if kind.mysql_family() {
            "CAST(? AS BINARY)"
        } else {
            "?"
        };
        let (now, unexpired) = match kind {
            DbKind::MySql | DbKind::MariaDb => ("CURRENT_TIMESTAMP(6)", "expires_at>CURRENT_TIMESTAMP(6)"),
            DbKind::Postgres => ("clock_timestamp()", "expires_at>clock_timestamp()"),
            DbKind::Sqlite => ("CURRENT_TIMESTAMP", "julianday(expires_at)>julianday('now')"),
        };
        Ok(self.execute(Sql::new(AssertSqlSafe(format!(
            "UPDATE {codes} SET used_at={now} WHERE code_hash=? AND {exact}={parameter} AND used_at IS NULL AND {unexpired}"
        ))).bind(code_hash).bind(code_hash)).await? == 1)
    }

    /// Allocates a new ID for SQLite's composite `entities (id,type)` key.
    ///
    /// Insert the entity in this same write transaction. Explicit imported IDs
    /// are respected even when higher than the allocator's current watermark.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool, prefix: &oxshelf_core::schema::TablePrefix) -> sqlx::Result<()> {
    /// let mut tx = pool.begin_write().await?;
    /// let next_id = tx.allocate_sqlite_entity_id(prefix).await?;
    /// assert!(next_id > 0);
    /// tx.rollback().await
    /// # }
    /// ```
    pub async fn allocate_sqlite_entity_id(&mut self, prefix: &TablePrefix) -> sqlx::Result<i64> {
        self.sqlite_entity_id(prefix).await
    }
}

impl DbConn {
    pub(crate) async fn sqlite_entity_id(&mut self, prefix: &TablePrefix) -> sqlx::Result<i64> {
        if self.kind() != DbKind::Sqlite {
            return Err(sqlx::Error::Protocol(
                "use the native entity identity on this database".into(),
            ));
        }
        let sequence = prefix.quoted_table(DbKind::Sqlite, "oxshelf_entity_sequence");
        let entities = prefix.quoted_table(DbKind::Sqlite, "entities");
        let row = self.fetch_optional(Sql::new(AssertSqlSafe(format!(
            "INSERT INTO {sequence} (singleton,last_id) VALUES (1,COALESCE((SELECT MAX(id) FROM {entities}),0)+1)
             ON CONFLICT(singleton) DO UPDATE SET last_id=MAX(last_id+1,excluded.last_id) RETURNING last_id"
        )))).await?.ok_or(sqlx::Error::RowNotFound)?;
        row.integer(0)
    }

    pub(crate) async fn advance_sqlite_entity_sequence(
        &mut self,
        prefix: &TablePrefix,
        floor: u64,
    ) -> sqlx::Result<()> {
        if self.kind() != DbKind::Sqlite || floor == 0 {
            return Ok(());
        }
        let floor = i64::try_from(floor)
            .map_err(|_| sqlx::Error::Protocol("entity sequence floor overflow".into()))?;
        let sequence = prefix.quoted_table(DbKind::Sqlite, "oxshelf_entity_sequence");
        self.execute(
            Sql::new(AssertSqlSafe(format!(
                "INSERT INTO {sequence} (singleton,last_id) VALUES (1,?) \
                 ON CONFLICT(singleton) DO UPDATE SET last_id=MAX(last_id,excluded.last_id)"
            )))
            .bind(floor),
        )
        .await?;
        Ok(())
    }
}
