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

/// A checked-out connection with its native driver available for dialect-specific work.
///
/// ```no_run
/// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
/// let conn = pool.acquire().await?;
/// assert_eq!(conn.kind(), pool.kind());
/// # Ok(())
/// # }
/// ```
pub enum DbConn {
    /// A MySQL session.
    ///
    /// ```
    /// # fn example(conn: &oxshelf_core::db::DbConn) {
    /// assert_eq!(matches!(conn, oxshelf_core::db::DbConn::MySql(_)), conn.kind() == oxshelf_core::db::DbKind::MySql);
    /// # }
    /// ```
    MySql(PoolConnection<MySql>),
    /// A MariaDB session.
    ///
    /// ```
    /// # fn example(conn: &oxshelf_core::db::DbConn) {
    /// assert_eq!(matches!(conn, oxshelf_core::db::DbConn::MariaDb(_)), conn.kind() == oxshelf_core::db::DbKind::MariaDb);
    /// # }
    /// ```
    MariaDb(PoolConnection<MySql>),
    /// A PostgreSQL session.
    ///
    /// ```
    /// # fn example(conn: &oxshelf_core::db::DbConn) {
    /// assert_eq!(matches!(conn, oxshelf_core::db::DbConn::Postgres(_)), conn.kind() == oxshelf_core::db::DbKind::Postgres);
    /// # }
    /// ```
    Postgres(PoolConnection<Postgres>),
    /// A SQLite session.
    ///
    /// ```
    /// # fn example(conn: &oxshelf_core::db::DbConn) {
    /// assert_eq!(matches!(conn, oxshelf_core::db::DbConn::Sqlite(_)), conn.kind() == oxshelf_core::db::DbKind::Sqlite);
    /// # }
    /// ```
    Sqlite(PoolConnection<Sqlite>),
}

/// An owned, single-session transaction. Dropping it rolls it back.
///
/// ```no_run
/// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
/// let tx = pool.begin_write().await?;
/// tx.commit().await
/// # }
/// ```
pub enum DbTx {
    /// A MySQL transaction.
    ///
    /// ```
    /// # fn example(tx: &oxshelf_core::db::DbTx) {
    /// assert_eq!(matches!(tx, oxshelf_core::db::DbTx::MySql(_)), tx.kind() == oxshelf_core::db::DbKind::MySql);
    /// # }
    /// ```
    MySql(Transaction<'static, MySql>),
    /// A MariaDB transaction.
    ///
    /// ```
    /// # fn example(tx: &oxshelf_core::db::DbTx) {
    /// assert_eq!(matches!(tx, oxshelf_core::db::DbTx::MariaDb(_)), tx.kind() == oxshelf_core::db::DbKind::MariaDb);
    /// # }
    /// ```
    MariaDb(Transaction<'static, MySql>),
    /// A PostgreSQL transaction.
    ///
    /// ```
    /// # fn example(tx: &oxshelf_core::db::DbTx) {
    /// assert_eq!(matches!(tx, oxshelf_core::db::DbTx::Postgres(_)), tx.kind() == oxshelf_core::db::DbKind::Postgres);
    /// # }
    /// ```
    Postgres(Transaction<'static, Postgres>),
    /// A SQLite transaction.
    ///
    /// ```
    /// # fn example(tx: &oxshelf_core::db::DbTx) {
    /// assert_eq!(matches!(tx, oxshelf_core::db::DbTx::Sqlite(_)), tx.kind() == oxshelf_core::db::DbKind::Sqlite);
    /// # }
    /// ```
    Sqlite(Transaction<'static, Sqlite>),
}

macro_rules! kind {
    () => {
        /// Returns the dialect for this handle.
        ///
        /// ```no_run
        /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
        /// let conn = pool.acquire().await?;
        /// assert_eq!(pool.kind(), conn.kind());
        /// assert_eq!(pool.kind(), pool.begin_write().await?.kind());
        /// # Ok(())
        /// # }
        /// ```
        pub const fn kind(&self) -> DbKind {
            match self {
                Self::MySql(_) => DbKind::MySql,
                Self::MariaDb(_) => DbKind::MariaDb,
                Self::Postgres(_) => DbKind::Postgres,
                Self::Sqlite(_) => DbKind::Sqlite,
            }
        }
    };
}

impl DbConn {
    kind!();
}

impl DbTx {
    kind!();

    pub(crate) async fn run_ddl(&mut self, sql: String) -> sqlx::Result<()> {
        let sql = sqlx::raw_sql(sqlx::AssertSqlSafe(sql));
        match self {
            Self::MySql(tx) | Self::MariaDb(tx) => {
                sql.execute(&mut **tx).await?;
            }
            Self::Postgres(tx) => {
                sql.execute(&mut **tx).await?;
            }
            Self::Sqlite(tx) => {
                sql.execute(&mut **tx).await?;
            }
        }
        Ok(())
    }

    /// Commits the transaction, releasing its lock if it holds one.
    ///
    /// ```no_run
    /// # async fn example(pool: &oxshelf_core::db::DbPool) -> sqlx::Result<()> {
    /// pool.begin_write().await?.commit().await
    /// # }
    /// ```
    pub async fn commit(self) -> sqlx::Result<()> {
        match self {
            Self::MySql(tx) | Self::MariaDb(tx) => tx.commit().await,
            Self::Postgres(tx) => tx.commit().await,
            Self::Sqlite(tx) => tx.commit().await,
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
        match self {
            Self::MySql(tx) | Self::MariaDb(tx) => tx.rollback().await,
            Self::Postgres(tx) => tx.rollback().await,
            Self::Sqlite(tx) => tx.rollback().await,
        }
    }
}

impl DbPool {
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
                Self::from_mysql(
                    kind,
                    MySqlPoolOptions::new()
                        .max_connections(max_connections)
                        .connect_with(options)
                        .await?,
                )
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
        match &self.0 {
            DbBackend::MySql(p) => p.acquire().await.map(DbConn::MySql),
            DbBackend::MariaDb(p) => p.acquire().await.map(DbConn::MariaDb),
            DbBackend::Postgres(p) => p.acquire().await.map(DbConn::Postgres),
            DbBackend::Sqlite(p) => p.acquire().await.map(DbConn::Sqlite),
        }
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
        match &self.0 {
            DbBackend::MySql(p) => p.begin().await.map(DbTx::MySql),
            DbBackend::MariaDb(p) => p.begin().await.map(DbTx::MariaDb),
            DbBackend::Postgres(p) => p.begin().await.map(DbTx::Postgres),
            DbBackend::Sqlite(p) => begin_immediate(p).await.map(DbTx::Sqlite),
        }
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
                let mut conn = pool.acquire().await?;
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
                let mut tx = Transaction::begin(conn, None).await?;
                sqlx::query_scalar::<_, u32>(sqlx::AssertSqlSafe(format!(
                    "SELECT id FROM {roles} WHERE system_name='admin' FOR UPDATE"
                )))
                .fetch_one(&mut *tx)
                .await?;
                Ok(if self.kind() == DbKind::MySql {
                    DbTx::MySql(tx)
                } else {
                    DbTx::MariaDb(tx)
                })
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

pub(crate) async fn postgres_lock(tx: &mut DbTx, prefix: &TablePrefix, purpose: &str) -> sqlx::Result<()> {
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
