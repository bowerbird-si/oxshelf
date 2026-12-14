//! Fresh-install SQL and read-only recognition of the pinned BookStack baseline.

use sqlx::pool::PoolConnection;
use sqlx::{AssertSqlSafe, Connection, MySql, MySqlConnection, MySqlPool};
use std::collections::BTreeSet;

use crate::db::{DbBackend, DbKind, DbPool};

mod native;

/// BookStack tag used to produce the baseline.
///
/// ```
/// assert_eq!(oxshelf_core::schema::BOOKSTACK_TAG, "v26.09.3");
/// ```
pub const BOOKSTACK_TAG: &str = "v26.09.3";
/// Exact upstream Git commit used to produce the baseline.
///
/// ```
/// assert_eq!(oxshelf_core::schema::BOOKSTACK_COMMIT.len(), 40);
/// ```
pub const BOOKSTACK_COMMIT: &str = "bf680915b6dbaf93eee5234ec72dc33bc5abafbf";

const DDL: &str = include_str!("../migrations/01-schema.sql");
const SEED: &str = include_str!("../migrations/02-seed.sql");
const LEDGER: &str = include_str!("../migrations/bookstack-ledger.txt");
const MARKER: &str = "__PREFIX__";
const MAX_PREFIXED_IDENTIFIER: usize = "permission_role_permission_id_foreign".len();

/// Invalid `DB_TABLE_PREFIX`. The untrusted setting is not included in the error.
///
/// ```
/// assert!(oxshelf_core::schema::TablePrefix::new("bad-prefix").is_err());
/// ```
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("DB_TABLE_PREFIX must contain only ASCII letters, digits or underscores and fit MySQL identifiers")]
#[non_exhaustive]
pub struct InvalidPrefix;

/// A validated literal prefix for BookStack table names.
///
/// ```
/// use oxshelf_core::schema::TablePrefix;
/// assert_eq!(TablePrefix::new("wiki_")?.as_str(), "wiki_");
/// assert!(TablePrefix::new("wiki`").is_err());
/// # Ok::<(), oxshelf_core::schema::InvalidPrefix>(())
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TablePrefix(String);

impl TablePrefix {
    /// Validates a prefix before it can enter any identifier.
    ///
    /// ```
    /// assert!(oxshelf_core::schema::TablePrefix::new("wiki_").is_ok());
    /// ```
    pub fn new(prefix: &str) -> Result<Self, InvalidPrefix> {
        if prefix.len() + MAX_PREFIXED_IDENTIFIER > 64
            || !prefix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(InvalidPrefix);
        }
        Ok(Self(prefix.to_owned()))
    }

    /// Returns the literal prefix.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::schema::TablePrefix::default().as_str(), "");
    /// ```
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Quotes one literal table name, including this prefix, for the selected dialect.
    /// Embedded identifier delimiters are escaped. Pass an unqualified base name.
    ///
    /// ```
    /// use oxshelf_core::{db::DbKind, schema::TablePrefix};
    /// let prefix = TablePrefix::new("wiki_")?;
    /// assert_eq!(prefix.quoted_table(DbKind::MariaDb, "references"), "`wiki_references`");
    /// assert_eq!(prefix.quoted_table(DbKind::Postgres, "refs\"quoted"), "\"wiki_refs\"\"quoted\"");
    /// # Ok::<(), oxshelf_core::schema::InvalidPrefix>(())
    /// ```
    pub fn quoted_table(&self, kind: DbKind, name: &str) -> String {
        let quote = if kind.mysql_family() { "`" } else { "\"" };
        let escaped = name.replace(quote, if kind.mysql_family() { "``" } else { "\"\"" });
        format!("{quote}{}{escaped}{quote}", self.0)
    }

    pub(crate) fn table(&self, name: &str) -> String {
        format!("`{}{name}`", self.0)
    }
}

/// Database engine whose DDL semantics the MySQL-family baseline follows.
///
/// ```
/// use oxshelf_core::schema::Engine;
/// assert_ne!(Engine::MySql, Engine::MariaDb);
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Engine {
    /// MySQL, which drops legacy literal text defaults in BookStack's non-strict mode.
    ///
    /// ```
    /// let _ = oxshelf_core::schema::Engine::MySql;
    /// ```
    MySql,
    /// MariaDB, which retains the literal text defaults.
    ///
    /// ```
    /// let _ = oxshelf_core::schema::Engine::MariaDb;
    /// ```
    MariaDb,
}

fn supported_oauth_collation(version: &str) -> Option<&'static str> {
    let mariadb = version.to_ascii_lowercase().contains("mariadb");
    let version = if mariadb {
        version.strip_prefix("5.5.5-").unwrap_or(version)
    } else {
        version
    };
    let mut parts = version.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    match (mariadb, major, minor) {
        (true, major, minor) if (major, minor) >= (10, 6) => Some("utf8mb4_nopad_bin"),
        (false, 8.., _) => Some("utf8mb4_0900_bin"),
        _ => None,
    }
}

/// Checks the server version and the availability of the binary collation required by MCP OAuth.
///
/// Returns the reported version, the required collation (absent for unsupported versions),
/// and whether the server provides that collation. This check is read-only.
///
/// ```no_run
/// # async fn example(db: &mut sqlx::MySqlConnection) -> sqlx::Result<()> {
/// let (version, required, available) = oxshelf_core::schema::check_oauth_database(db).await?;
/// println!("{version}: {required:?} available={available}");
/// # Ok(())
/// # }
/// ```
pub async fn check_oauth_database(
    db: &mut MySqlConnection,
) -> sqlx::Result<(String, Option<&'static str>, bool)> {
    let version: String = sqlx::query_scalar("SELECT VERSION()").fetch_one(&mut *db).await?;
    let required = supported_oauth_collation(&version);
    let available = if let Some(collation) = required {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.COLLATIONS
             WHERE COLLATION_NAME=? AND CHARACTER_SET_NAME='utf8mb4')",
        )
        .bind(collation)
        .fetch_one(db)
        .await?
    } else {
        false
    };
    Ok((version, required, available))
}

/// Renders the 41 `CREATE TABLE IF NOT EXISTS` statements for an engine.
///
/// Use [`migrate`] for guarded creation and transactional seeding.
///
/// ```
/// use oxshelf_core::schema::{Engine, TablePrefix, schema_sql};
/// assert!(schema_sql(&TablePrefix::default(), Engine::MySql).contains("CREATE TABLE"));
/// ```
pub fn schema_sql(prefix: &TablePrefix, engine: Engine) -> String {
    let sql = DDL.replace(MARKER, prefix.as_str());
    match engine {
        Engine::MySql => sql
            .replace("longtext NOT NULL DEFAULT '',", "longtext NOT NULL,")
            .replace("text NOT NULL DEFAULT '',", "text NOT NULL,"),
        Engine::MariaDb => sql,
    }
}

/// Outcome of baseline migration.
///
/// ```
/// use oxshelf_core::schema::Baseline;
/// assert_ne!(Baseline::Installed, Baseline::Existing);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Baseline {
    /// Created and seeded a fresh schema.
    ///
    /// ```
    /// let _ = oxshelf_core::schema::Baseline::Installed;
    /// ```
    Installed,
    /// All baseline tables and baseline ledger entries already existed.
    ///
    /// ```
    /// let _ = oxshelf_core::schema::Baseline::Existing;
    /// ```
    Existing,
}

/// Baseline install or preflight failed.
///
/// ```
/// let error = oxshelf_core::schema::MigrationError::Incompatible;
/// assert!(error.to_string().contains("incompatible BookStack baseline"));
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MigrationError {
    /// The namespace contains some BookStack tables, but not a complete baseline.
    ///
    /// ```
    /// let _ = oxshelf_core::schema::MigrationError::Incompatible;
    /// ```
    #[error("incomplete or incompatible BookStack baseline; restore a snapshot or use an empty database")]
    Incompatible,
    /// A concurrent installer did not release its lock in time.
    ///
    /// ```
    /// let _ = oxshelf_core::schema::MigrationError::Locked;
    /// ```
    #[error("timed out acquiring the OxShelf baseline lock")]
    Locked,
    /// The database returned an error.
    ///
    /// ```
    /// let _ = oxshelf_core::schema::MigrationError::from(sqlx::Error::PoolClosed);
    /// ```
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

pub(crate) const CUTOVER_MARKER: &str = "oxshelf_cutover_in_progress_v1";

pub(crate) fn validate_ledger_exact(
    applied: &[String],
    expected: impl IntoIterator<Item = &'static str>,
) -> bool {
    let expected: BTreeSet<&'static str> = expected.into_iter().collect();
    let actual: BTreeSet<&str> = applied.iter().map(String::as_str).collect();
    actual.len() == applied.len() && actual == expected
}

/// Installs a fresh baseline or recognizes an already migrated BookStack database.
///
/// Holds a MySQL advisory lock on a dedicated connection. DDL auto-commits on
/// both database engines. If the install is interrupted before seed commit,
/// restore the database or use an empty namespace. Existing databases are
/// recognized by table presence and migration ledger, not altered or upgraded.
///
/// ```no_run
/// # async fn example(pool: &sqlx::MySqlPool) -> Result<(), oxshelf_core::schema::MigrationError> {
/// use oxshelf_core::schema::{TablePrefix, migrate};
/// migrate(pool, &TablePrefix::default()).await?;
/// # Ok(())
/// # }
/// ```
pub async fn migrate(pool: &MySqlPool, prefix: &TablePrefix) -> Result<Baseline, MigrationError> {
    let mut conn = migration_lock(pool, prefix).await?;
    migrate_locked(&mut conn, prefix, false).await
}

/// Applies OxShelf-only additions without changing the BookStack migration ledger.
///
/// Run after [migrate] on the same pool and prefix.
///
/// ```no_run
/// # async fn example(pool: &sqlx::MySqlPool) -> Result<(), oxshelf_core::schema::MigrationError> {
/// use oxshelf_core::schema::{TablePrefix, migrate, migrate_oxshelf};
/// let prefix = TablePrefix::default();
/// migrate(pool, &prefix).await?;
/// migrate_oxshelf(pool, &prefix).await
/// # }
/// ```
pub async fn migrate_oxshelf(pool: &MySqlPool, prefix: &TablePrefix) -> Result<(), MigrationError> {
    let mut conn = migration_lock(pool, prefix).await?;
    reject_cutover_marker_mysql(&mut conn, prefix).await?;
    crate::mcp::schema::migrate(&mut conn, prefix).await?;
    Ok(())
}

/// Installs or recognizes the baseline and applies the OxShelf additive ledger.
/// Installs are serialized per namespace on server databases and per file on SQLite.
/// Existing BookStack rows and already-recorded grants are left alone.
///
/// ```no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use oxshelf_core::{db::{DbKind, DbPool}, schema::{migrate_db, TablePrefix}};
/// let pool = DbPool::connect(DbKind::Sqlite, "sqlite://wiki.db?mode=rwc", 4).await?;
/// migrate_db(&pool, &TablePrefix::new("wiki_")?).await?;
/// # Ok(())
/// # }
/// ```
pub async fn migrate_db(pool: &DbPool, prefix: &TablePrefix) -> Result<Baseline, MigrationError> {
    migrate_db_inner(pool, prefix, false).await
}

pub(crate) async fn migrate_db_for_cutover(
    pool: &DbPool,
    prefix: &TablePrefix,
) -> Result<Baseline, MigrationError> {
    migrate_db_inner(pool, prefix, true).await
}

async fn migrate_db_inner(
    pool: &DbPool,
    prefix: &TablePrefix,
    allow_cutover_marker: bool,
) -> Result<Baseline, MigrationError> {
    match pool.backend() {
        DbBackend::MySql(pool) | DbBackend::MariaDb(pool) => {
            let mut conn = migration_lock(pool, prefix).await?;
            let result = migrate_locked(&mut conn, prefix, allow_cutover_marker).await?;
            crate::mcp::schema::migrate(&mut conn, prefix).await?;
            Ok(result)
        }
        DbBackend::Postgres(_) | DbBackend::Sqlite(_) => {
            native::migrate(pool, prefix, allow_cutover_marker).await
        }
    }
}

async fn reject_cutover_marker_mysql(
    conn: &mut MySqlConnection,
    prefix: &TablePrefix,
) -> Result<(), MigrationError> {
    let marker = format!("{}{CUTOVER_MARKER}", prefix.as_str());
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM information_schema.TABLES
         WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?)",
    )
    .bind(marker)
    .fetch_one(&mut *conn)
    .await?;
    if exists {
        return Err(MigrationError::Incompatible);
    }
    Ok(())
}

pub(crate) fn cutover_ddl(kind: DbKind, prefix: &TablePrefix) -> Vec<String> {
    match kind {
        DbKind::MySql | DbKind::MariaDb => std::iter::once(DDL.replace(MARKER, prefix.as_str()))
            .chain(crate::mcp::schema::cutover_ddl(prefix, kind))
            .collect(),
        DbKind::Postgres | DbKind::Sqlite => vec![
            native::baseline_ddl(kind).replace(MARKER, prefix.as_str()),
            native::ledger_ddl(kind, prefix),
            native::additive_ddl(kind).replace(MARKER, prefix.as_str()),
        ],
    }
}

pub(crate) async fn create_cutover_schema(
    db: &mut crate::db::DbConn,
    prefix: &TablePrefix,
    upgraded: bool,
) -> sqlx::Result<()> {
    use crate::db::DbKind;
    let kind = db.kind();
    match kind {
        DbKind::MySql | DbKind::MariaDb => {
            let engine = if kind == DbKind::MySql {
                Engine::MySql
            } else {
                Engine::MariaDb
            };
            // New cutover targets must represent native-engine microseconds.
            // Keep the normal v1-compatible MySQL install DDL unchanged.
            let ddl = schema_sql(prefix, engine)
                .replace(" timestamp ", " timestamp(6) ")
                .replace("current_timestamp()", "current_timestamp(6)");
            db.run_ddl(ddl).await?;
            if upgraded {
                crate::mcp::schema::create_unseeded(db, prefix).await?;
            }
        }
        DbKind::Postgres | DbKind::Sqlite => {
            db.run_ddl(native::baseline_ddl(kind).replace(MARKER, prefix.as_str()))
                .await?;
            if upgraded {
                native::create_unseeded(db, prefix).await?;
            }
        }
    }
    Ok(())
}

async fn migration_lock(
    pool: &MySqlPool,
    prefix: &TablePrefix,
) -> Result<PoolConnection<MySql>, MigrationError> {
    let mut conn = pool.acquire().await?;
    // The server releases the advisory lock when the connection closes, even
    // if this future is cancelled with a transaction in progress.
    conn.close_on_drop();
    let locked: Option<i64> =
        sqlx::query_scalar("SELECT GET_LOCK(SHA2(CONCAT(DATABASE(), ':oxshelf:', ?), 256), 15)")
            .bind(prefix.as_str())
            .fetch_one(&mut *conn)
            .await?;
    if locked != Some(1) {
        return Err(MigrationError::Locked);
    }
    Ok(conn)
}

async fn migrate_locked(
    conn: &mut MySqlConnection,
    prefix: &TablePrefix,
    allow_cutover_marker: bool,
) -> Result<Baseline, MigrationError> {
    let tables: BTreeSet<_> = sqlx::query_scalar::<_, String>(
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE'",
    )
    .fetch_all(&mut *conn).await?
    .into_iter().collect();
    if !allow_cutover_marker && tables.contains(&format!("{}{CUTOVER_MARKER}", prefix.as_str())) {
        return Err(MigrationError::Incompatible);
    }
    let existing = table_names()
        .filter(|name| tables.contains(&format!("{}{name}", prefix.as_str())))
        .count();
    let expected = table_names().count();
    let ledger_name = prefix.table("migrations");
    if existing > 0 {
        if existing != expected {
            return Err(MigrationError::Incompatible);
        }
        let ledger: Vec<String> =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT migration FROM {ledger_name}")))
                .fetch_all(&mut *conn)
                .await?;
        if !validate_ledger_exact(&ledger, LEDGER.lines()) {
            return Err(MigrationError::Incompatible);
        }
        return Ok(Baseline::Existing);
    }

    let version: String = sqlx::query_scalar("SELECT VERSION()")
        .fetch_one(&mut *conn)
        .await?;
    let engine = if version.contains("MariaDB") {
        Engine::MariaDb
    } else {
        Engine::MySql
    };
    let ddl = schema_sql(prefix, engine);
    for sql in statements(&ddl) {
        sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut *conn).await?;
    }
    let seed = SEED.replace(MARKER, prefix.as_str());
    let mut tx = conn.begin().await?;
    for sql in statements(&seed) {
        sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut *tx).await?;
    }
    for migration in LEDGER.lines() {
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {ledger_name} (migration, batch) VALUES (?, 1)"
        )))
        .bind(migration)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Baseline::Installed)
}

fn statements(template: &str) -> impl Iterator<Item = &str> {
    template
        .split(";\n\n")
        .map(str::trim)
        .filter(|sql| !sql.is_empty())
}

/// Lists the migration ledger expected from the pinned BookStack baseline.
///
/// ```
/// assert_eq!(oxshelf_core::schema::migration_names().count(), 103);
/// ```
pub fn migration_names() -> impl Iterator<Item = &'static str> {
    LEDGER.lines()
}

/// Lists the current additive migration batches and the access-MCP seed batch.
///
/// ```
/// let (batches, seed) = oxshelf_core::schema::additive_migrations();
/// assert!(batches.contains(&seed));
/// ```
pub fn additive_migrations() -> (&'static [&'static str], &'static str) {
    crate::mcp::schema::migration_names()
}

/// Lists the tables owned by the pinned BookStack baseline, without the prefix.
///
/// ```
/// assert_eq!(oxshelf_core::schema::table_names().count(), 41);
/// ```
pub fn table_names() -> impl DoubleEndedIterator<Item = &'static str> {
    DDL.lines().filter_map(|line| {
        line.strip_prefix("CREATE TABLE IF NOT EXISTS `__PREFIX__")?
            .split_once('`')
            .map(|(name, _)| name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_table_count_and_key_collations() -> Result<(), InvalidPrefix> {
        assert_eq!(table_names().count(), 41);
        assert!(LEDGER.lines().count() > 100);
        let prefix = TablePrefix::new("kb_")?;
        let ddl = schema_sql(&prefix, Engine::MariaDb);
        assert_eq!(statements(&ddl).count(), 41);
        assert!(ddl.contains("CREATE TABLE IF NOT EXISTS `kb_entities`"));
        assert!(ddl.contains("PRIMARY KEY (`id`,`type`)"));
        assert!(ddl.contains("PRIMARY KEY (`entity_id`,`entity_type`)"));
        assert!(ddl.contains("PRIMARY KEY (`role_id`,`entity_type`,`entity_id`)"));
        assert!(ddl.contains("COLLATE utf8mb4_bin"));
        assert!(!ddl.contains(MARKER));
        let mysql = schema_sql(&prefix, Engine::MySql);
        assert!(ddl.contains("`markdown` longtext NOT NULL DEFAULT '',"));
        assert!(!mysql.contains("`markdown` longtext NOT NULL DEFAULT '',"));
        assert!(!mysql.contains("`last_error` text NOT NULL DEFAULT '',"));
        assert!(TablePrefix::new(&"a".repeat(64)).is_err());
        Ok(())
    }
}

#[cfg(test)]
mod oauth_database_tests {
    use super::supported_oauth_collation;

    #[test]
    fn version_gate_selects_the_engine_specific_binary_collation() {
        for version in [
            "5.7.44-log",
            "10.5.29-MariaDB",
            "5.5.5-10.5.29-MariaDB",
            "unknown",
        ] {
            assert_eq!(supported_oauth_collation(version), None, "{version}");
        }
        for version in ["8.0.36", "8.4.3", "9.0.1"] {
            assert_eq!(supported_oauth_collation(version), Some("utf8mb4_0900_bin"));
        }
        for version in ["10.6.1-MariaDB", "5.5.5-10.6.1-MariaDB", "11.8.2-MariaDB"] {
            assert_eq!(supported_oauth_collation(version), Some("utf8mb4_nopad_bin"));
        }
    }
}
