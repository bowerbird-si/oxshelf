use std::{str::FromStr, time::Duration};

use sqlx::{
    MySql, MySqlPool, PgPool, Postgres, Sqlite, SqlitePool, Transaction,
    mysql::{MySqlConnectOptions, MySqlPoolOptions},
    pool::PoolConnection,
    postgres::{PgConnectOptions, PgPoolOptions},
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};

use super::{DbKind, Sql};
use crate::schema::TablePrefix;

/// The native pool behind a [`DbPool`].
///
/// ```no_run
/// # async fn example(pool: &oxshelf_core::db::DbPool) {
/// use oxshelf_core::db::DbBackend;
/// if let DbBackend::Postgres(pg) = pool.backend() {
///     assert!(!pg.is_closed());
/// }
/// # }
/// ```
#[derive(Clone, Debug)]
pub enum DbBackend {
    /// MySQL 8 pool.
    ///
    /// ```
    /// # fn example(pool: sqlx::MySqlPool) {
    /// let _ = oxshelf_core::db::DbBackend::MySql(pool);
    /// # }
    /// ```
    MySql(MySqlPool),
    /// MariaDB pool, using the MySQL wire protocol.
    ///
    /// ```
    /// # fn example(pool: sqlx::MySqlPool) {
    /// let _ = oxshelf_core::db::DbBackend::MariaDb(pool);
    /// # }
    /// ```
    MariaDb(MySqlPool),
    /// Native PostgreSQL pool.
    ///
    /// ```
    /// # fn example(pool: sqlx::PgPool) {
    /// let _ = oxshelf_core::db::DbBackend::Postgres(pool);
    /// # }
    /// ```
    Postgres(PgPool),
    /// Native SQLite pool.
    ///
    /// ```
    /// # fn example(pool: sqlx::SqlitePool) {
    /// let _ = oxshelf_core::db::DbBackend::Sqlite(pool);
    /// # }
    /// ```
    Sqlite(SqlitePool),
}

/// A cheaply cloneable pool handle with an explicit dialect.
///
/// ```no_run
/// # async fn example() -> sqlx::Result<()> {
/// use oxshelf_core::db::{DbKind, DbPool};
/// let pool = DbPool::connect(DbKind::Sqlite, "sqlite://wiki.db?mode=rwc", 4).await?;
/// assert_eq!(pool.kind(), DbKind::Sqlite);
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct DbPool(DbBackend);

/// A checked-out connection, also used to lend a transaction's session.
///
/// ```no_run
/// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
/// let conn = pool.acquire().await?;
/// assert_eq!(conn.kind(), pool.kind());
/// # Ok(())
/// # }
/// ```
pub struct DbConn {
    kind: DbKind,
    pub(super) session: Session,
}

pub(super) enum Session {
    MySql(Native<MySql>),
    Postgres(Native<Postgres>),
    Sqlite(Native<Sqlite>),
}

pub(super) enum Native<D: sqlx::Database> {
    Connection(PoolConnection<D>),
    Transaction(Transaction<'static, D>),
}

impl<D: sqlx::Database> std::ops::Deref for Native<D> {
    type Target = D::Connection;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Connection(conn) => conn,
            Self::Transaction(tx) => tx,
        }
    }
}

impl<D: sqlx::Database> std::ops::DerefMut for Native<D> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Connection(conn) => conn,
            Self::Transaction(tx) => tx,
        }
    }
}

/// An owned, single-session transaction. Dropping it rolls it back.
///
/// ```no_run
/// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
/// pool.begin_write().await?.commit().await
/// # }
/// ```
pub struct DbTx(DbConn);

impl std::ops::Deref for DbTx {
    type Target = DbConn;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for DbTx {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl DbConn {
    /// Returns the dialect for this session.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// assert_eq!(pool.kind(), pool.acquire().await?.kind());
    /// # Ok(())
    /// # }
    /// ```
    pub const fn kind(&self) -> DbKind {
        self.kind
    }
}

impl DbConn {
    pub(crate) async fn run_ddl(&mut self, sql: String) -> sqlx::Result<()> {
        let sql = sqlx::raw_sql(sqlx::AssertSqlSafe(sql));
        match &mut self.session {
            Session::MySql(db) => {
                sql.execute(&mut **db).await?;
            }
            Session::Postgres(db) => {
                sql.execute(&mut **db).await?;
            }
            Session::Sqlite(db) => {
                sql.execute(&mut **db).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn show_create_table_mysql(
        &mut self,
        quoted_table: &str,
    ) -> sqlx::Result<Option<String>> {
        use sqlx::Row;
        let Session::MySql(db) = &mut self.session else {
            return Ok(None);
        };
        let row = sqlx::raw_sql(sqlx::AssertSqlSafe(format!("SHOW CREATE TABLE {quoted_table}")))
            .fetch_optional(&mut **db)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let create_sql = row.try_get::<String, _>(1).or_else(|_| {
            row.try_get::<Vec<u8>, _>(1)
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        })?;
        Ok(Some(create_sql))
    }
}

impl DbTx {
    /// Commits the transaction, releasing its lock if it holds one.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// pool.begin_write().await?.commit().await
    /// # }
    /// ```
    pub async fn commit(self) -> sqlx::Result<()> {
        match self.0.session {
            Session::MySql(Native::Transaction(tx)) => tx.commit().await,
            Session::Postgres(Native::Transaction(tx)) => tx.commit().await,
            Session::Sqlite(Native::Transaction(tx)) => tx.commit().await,
            _ => Err(sqlx::Error::Protocol("invalid transaction state".into())),
        }
    }

    /// Rolls back the transaction explicitly.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// pool.begin_write().await?.rollback().await
    /// # }
    /// ```
    pub async fn rollback(self) -> sqlx::Result<()> {
        match self.0.session {
            Session::MySql(Native::Transaction(tx)) => tx.rollback().await,
            Session::Postgres(Native::Transaction(tx)) => tx.rollback().await,
            Session::Sqlite(Native::Transaction(tx)) => tx.rollback().await,
            _ => Err(sqlx::Error::Protocol("invalid transaction state".into())),
        }
    }
}

impl DbPool {
    pub(super) fn from_cutover_sqlite(pool: SqlitePool) -> Self {
        Self(DbBackend::Sqlite(pool))
    }

    /// Opens a native pool from a SQLx connection URL. Use a file path for SQLite WAL.
    ///
    /// ```no_run
    /// # async fn example() -> sqlx::Result<()> {
    /// use oxshelf_core::db::{DbKind, DbPool};
    /// let pool = DbPool::connect(DbKind::Sqlite, "sqlite://wiki.db?mode=rwc", 4).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn connect(kind: DbKind, url: &str, max_connections: u32) -> sqlx::Result<Self> {
        match kind {
            DbKind::MySql | DbKind::MariaDb => {
                let options = MySqlConnectOptions::from_str(url)?
                    .charset("utf8mb4")
                    .collation("utf8mb4_unicode_ci");
                Self::detect_mysql(
                    MySqlPoolOptions::new()
                        .max_connections(max_connections)
                        .connect_with(options)
                        .await?,
                )
                .await
            }
            DbKind::Postgres => {
                Self::connect_postgres(PgConnectOptions::from_str(url)?, max_connections).await
            }
            DbKind::Sqlite => {
                Self::connect_sqlite(SqliteConnectOptions::from_str(url)?, max_connections).await
            }
        }
    }

    /// Wraps an existing MySQL-family pool without changing its options.
    ///
    /// ```
    /// # fn example(pool: sqlx::MySqlPool) -> sqlx::Result<()> {
    /// use oxshelf_core::db::{DbKind, DbPool};
    /// assert_eq!(DbPool::from_mysql(DbKind::MariaDb, pool)?.kind(), DbKind::MariaDb);
    /// # Ok(())
    /// # }
    /// ```
    pub fn from_mysql(kind: DbKind, pool: MySqlPool) -> sqlx::Result<Self> {
        match kind {
            DbKind::MySql => Ok(Self(DbBackend::MySql(pool))),
            DbKind::MariaDb => Ok(Self(DbBackend::MariaDb(pool))),
            _ => Err(sqlx::Error::Protocol("expected a MySQL-family dialect".into())),
        }
    }

    pub(crate) async fn detect_mysql(pool: MySqlPool) -> sqlx::Result<Self> {
        let version: String = sqlx::query_scalar("SELECT VERSION()").fetch_one(&pool).await?;
        let kind = if version.contains("MariaDB") {
            DbKind::MariaDb
        } else {
            DbKind::MySql
        };
        Self::from_mysql(kind, pool)
    }

    pub(crate) async fn connect_postgres(options: PgConnectOptions, max: u32) -> sqlx::Result<Self> {
        PgPoolOptions::new()
            .max_connections(max)
            .connect_with(options.options([("timezone", "UTC")]))
            .await
            .map(|pool| Self(DbBackend::Postgres(pool)))
    }

    pub(crate) async fn connect_sqlite(options: SqliteConnectOptions, max: u32) -> sqlx::Result<Self> {
        // Connect options are applied by SQLx on every physical connection, including replacements.
        let options = options
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true)
            .with_regexp()
            .busy_timeout(Duration::from_secs(5))
            .synchronous(SqliteSynchronous::Normal);
        SqlitePoolOptions::new()
            .max_connections(max)
            .connect_with(options)
            .await
            .map(|pool| Self(DbBackend::Sqlite(pool)))
    }

    /// Exposes the native pool for features that require a native SQLx type.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) {
    /// if let oxshelf_core::db::DbBackend::Postgres(pg) = pool.backend() {
    ///     pg.close().await;
    /// }
    /// # }
    /// ```
    pub const fn backend(&self) -> &DbBackend {
        &self.0
    }

    /// Returns the configured database dialect.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// assert_eq!(pool.kind(), pool.acquire().await?.kind());
    /// # Ok(())
    /// # }
    /// ```
    pub const fn kind(&self) -> DbKind {
        match self.0 {
            DbBackend::MySql(_) => DbKind::MySql,
            DbBackend::MariaDb(_) => DbKind::MariaDb,
            DbBackend::Postgres(_) => DbKind::Postgres,
            DbBackend::Sqlite(_) => DbKind::Sqlite,
        }
    }

    /// Checks out a connection without starting a transaction.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// let conn = pool.acquire().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn acquire(&self) -> sqlx::Result<DbConn> {
        let session = match &self.0 {
            DbBackend::MySql(p) | DbBackend::MariaDb(p) => {
                Session::MySql(Native::Connection(Box::pin(p.acquire()).await?))
            }
            DbBackend::Postgres(p) => Session::Postgres(Native::Connection(Box::pin(p.acquire()).await?)),
            DbBackend::Sqlite(p) => Session::Sqlite(Native::Connection(Box::pin(p.acquire()).await?)),
        };
        Ok(DbConn {
            kind: self.kind(),
            session,
        })
    }

    // A coherent editor read without the domain lock or row locks.
    pub(crate) async fn begin_snapshot(&self) -> sqlx::Result<DbTx> {
        let session = match &self.0 {
            DbBackend::MySql(pool) | DbBackend::MariaDb(pool) => {
                let mut conn = Box::pin(pool.acquire()).await?;
                // SET TRANSACTION scopes REPEATABLE READ to this single
                // transaction so WITH CONSISTENT SNAPSHOT remains snapshot-
                // isolated even when the server default is READ COMMITTED.
                sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                    .execute(&mut *conn)
                    .await?;
                let tx = Box::pin(Transaction::begin(
                    conn,
                    Some(sqlx::SqlSafeStr::into_sql_str(
                        "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY",
                    )),
                ))
                .await?;
                Session::MySql(Native::Transaction(tx))
            }
            DbBackend::Postgres(pool) => Session::Postgres(Native::Transaction(
                Box::pin(pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")).await?,
            )),
            DbBackend::Sqlite(pool) => Session::Sqlite(Native::Transaction(Box::pin(pool.begin()).await?)),
        };
        Ok(DbTx(DbConn {
            kind: self.kind(),
            session,
        }))
    }

    /// Starts a write transaction. SQLite acquires its writer lock up front.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// let mut tx = pool.begin_write().await?;
    /// tx.fetch_optional(oxshelf_core::db::Sql::new("SELECT 1")).await?;
    /// tx.commit().await
    /// # }
    /// ```
    pub async fn begin_write(&self) -> sqlx::Result<DbTx> {
        let session = match &self.0 {
            DbBackend::MySql(p) | DbBackend::MariaDb(p) => {
                Session::MySql(Native::Transaction(Box::pin(p.begin()).await?))
            }
            DbBackend::Postgres(p) => Session::Postgres(Native::Transaction(Box::pin(p.begin()).await?)),
            DbBackend::Sqlite(p) => Session::Sqlite(Native::Transaction(Box::pin(begin_immediate(p)).await?)),
        };
        Ok(DbTx(DbConn {
            kind: self.kind(),
            session,
        }))
    }

    /// Starts a write transaction serialized with all mutations for the namespace.
    ///
    /// MySQL-family transactions also lock the admin role row used by the v1
    /// repository. PostgreSQL uses a transaction-scoped advisory lock, and SQLite
    /// uses its database-wide writer lock. No session lock can return to the pool.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> Result<(), Box<dyn std::error::Error>> {
    /// let prefix = oxshelf_core::schema::TablePrefix::new("wiki_")?;
    /// pool.begin_domain(&prefix).await?.commit().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn begin_domain(&self, prefix: &TablePrefix) -> sqlx::Result<DbTx> {
        match self.backend() {
            DbBackend::MySql(pool) | DbBackend::MariaDb(pool) => {
                let mut conn = Box::pin(pool.acquire()).await?;
                // Mark before querying so cancellation can't leave a pooled session locked.
                conn.close_on_drop();
                let locked: Option<i64> = sqlx::query_scalar(
                    "SELECT GET_LOCK(SHA2(CONCAT(DATABASE(), ':oxshelf:domain:', ?), 256), 15)",
                )
                .bind(prefix.as_str())
                .fetch_one(&mut *conn)
                .await?;
                if locked != Some(1) {
                    return Err(sqlx::Error::Protocol(
                        "timed out acquiring the OxShelf domain lock".into(),
                    ));
                }
                let roles = prefix.quoted_table(self.kind(), "roles");
                let mut tx = Box::pin(Transaction::begin(conn, None)).await?;
                sqlx::query_scalar::<_, u32>(sqlx::AssertSqlSafe(format!(
                    "SELECT id FROM {roles} WHERE system_name='admin' FOR UPDATE"
                )))
                .fetch_one(&mut *tx)
                .await?;
                Ok(DbTx(DbConn {
                    kind: self.kind(),
                    session: Session::MySql(Native::Transaction(tx)),
                }))
            }
            DbBackend::Postgres(_) => {
                let mut tx = self.begin_write().await?;
                postgres_lock(&mut tx, prefix, "domain").await?;
                Ok(tx)
            }
            DbBackend::Sqlite(_) => self.begin_write().await,
        }
    }
}

pub(crate) async fn postgres_lock(tx: &mut DbConn, prefix: &TablePrefix, purpose: &str) -> sqlx::Result<()> {
    // Advisory locks are database-local. Include the current schema to isolate namespaces.
    tx.execute(Sql::new(
        "SELECT pg_advisory_xact_lock(hashtextextended(current_schema() || ':oxshelf:' || ? || ':' || ?, 0))",
    ).bind(purpose).bind(prefix.as_str())).await?;
    Ok(())
}

async fn begin_immediate(pool: &SqlitePool) -> sqlx::Result<Transaction<'static, Sqlite>> {
    for delay_ms in [10, 25, 50] {
        match pool.begin_with("BEGIN IMMEDIATE").await {
            Err(error) if sqlite_write_busy(&error) => {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            result => return result,
        }
    }
    pool.begin_with("BEGIN IMMEDIATE").await
}

fn sqlite_write_busy(error: &sqlx::Error) -> bool {
    matches!(
        error.as_database_error().and_then(|db| db.code()).and_then(|code| code.parse::<u32>().ok()),
        // Extended SQLite result codes keep the primary result in the low byte.
        Some(code) if matches!(code & 0xff, 5 | 6)
    )
}

impl From<MySqlPool> for DbPool {
    fn from(pool: MySqlPool) -> Self {
        Self(DbBackend::MySql(pool))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::AssertSqlSafe;

    async fn verify_read_committed_snapshot(env_key: &str, kind: DbKind) {
        let url = std::env::var(env_key).expect("database URL required for ignored test");
        let options = MySqlConnectOptions::from_str(&url).expect("valid MySQL URL");
        let raw = MySqlPoolOptions::new()
            .max_connections(4)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(options)
            .await
            .expect("connect pool");
        let table = format!("`snap_rc_{}`", ulid::Ulid::new().to_string().to_ascii_lowercase());
        sqlx::query(AssertSqlSafe(format!(
            "CREATE TABLE {table} (id INT PRIMARY KEY, val INT NOT NULL) ENGINE=InnoDB"
        )))
        .execute(&raw)
        .await
        .expect("create scratch table");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (id, val) VALUES (1, 10)"
        )))
        .execute(&raw)
        .await
        .expect("seed scratch table");

        let single_raw = MySqlPoolOptions::new()
            .max_connections(1)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(MySqlConnectOptions::from_str(&url).expect("valid MySQL URL"))
            .await
            .expect("connect single pool");
        let single = match kind {
            DbKind::MariaDb => DbPool(DbBackend::MariaDb(single_raw.clone())),
            _ => DbPool(DbBackend::MySql(single_raw.clone())),
        };
        let mut snap = single.begin_snapshot().await.expect("begin_snapshot");
        let first: i64 =
            crate::db::query_scalar(AssertSqlSafe(format!("SELECT val FROM {table} WHERE id = 1")))
                .fetch_one(&mut *snap)
                .await
                .expect("first snapshot read");
        assert_eq!(first, 10);

        sqlx::query(AssertSqlSafe(format!("UPDATE {table} SET val = 20 WHERE id = 1")))
            .execute(&raw)
            .await
            .expect("concurrent committed update");

        let second: i64 =
            crate::db::query_scalar(AssertSqlSafe(format!("SELECT val FROM {table} WHERE id = 1")))
                .fetch_one(&mut *snap)
                .await
                .expect("second snapshot read");
        assert_eq!(
            second, 10,
            "begin_snapshot must hold a repeatable-read snapshot under READ COMMITTED"
        );
        snap.commit().await.expect("commit snapshot");

        let after: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT val FROM {table} WHERE id = 1")))
            .fetch_one(&single_raw)
            .await
            .expect("post-commit read");
        assert_eq!(after, 20);

        // Single-connection pool guarantees this checks the exact connection
        // that ran begin_snapshot.
        let iso_var = if kind == DbKind::MariaDb {
            "SELECT @@SESSION.tx_isolation"
        } else {
            "SELECT @@SESSION.transaction_isolation"
        };
        let session_iso: String = sqlx::query_scalar(iso_var)
            .fetch_one(&single_raw)
            .await
            .expect("read session isolation");
        assert_eq!(session_iso, "READ-COMMITTED");
        single_raw.close().await;

        sqlx::query(AssertSqlSafe(format!("DROP TABLE {table}")))
            .execute(&raw)
            .await
            .expect("drop scratch table");
        raw.close().await;
    }

    #[tokio::test]
    #[ignore = "requires TEST_MYSQL_URL"]
    async fn mysql_begin_snapshot_holds_repeatable_read_under_read_committed() {
        verify_read_committed_snapshot("TEST_MYSQL_URL", DbKind::MySql).await;
    }

    #[tokio::test]
    #[ignore = "requires TEST_MARIADB_URL"]
    async fn mariadb_begin_snapshot_holds_repeatable_read_under_read_committed() {
        verify_read_committed_snapshot("TEST_MARIADB_URL", DbKind::MariaDb).await;
    }
}
