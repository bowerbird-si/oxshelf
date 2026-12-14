//! Offline BookStack/OxShelf database cutover, verification, and interrupted-import recovery.
//!
//! ```no_run
//! # async fn example() -> Result<(), oxshelf_core::db::cutover::Error> {
//! use oxshelf_core::{db::cutover::{Mode, cutover}, schema::TablePrefix};
//! let prefix = TablePrefix::default();
//! let report = cutover(Some(("sqlite://old.db", &prefix)), ("sqlite://new.db", &prefix),
//!                      Mode::VerifyOnly, &Default::default()).await?;
//! assert_eq!(report["matched"], true);
//! # Ok(())
//! # }
//! ```

mod objects;
mod rows;

pub(crate) use objects::{reject_schema_collisions, verify_schema_unique_keys};

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    str::FromStr,
};

use super::{
    DbConn, DbKind, DbPool, Sql,
    pool::{Native, Session},
};
use crate::{
    permissions::JointPermissionBuilder,
    references::{CrossLinkParser, ReferenceStore},
    repository::Repository,
    schema::{self, TablePrefix},
    search::SearchIndex,
};
use rows::{Endpoints, Fingerprint};
use serde_json::{Value, json};
use sqlx::{
    AssertSqlSafe,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};

const MARKER: &str = "oxshelf_cutover_in_progress_v1";
const ADDITIVE: &[&str] = &[
    "oxshelf_migrations",
    "mcp_oauth_clients",
    "mcp_grants",
    "mcp_authorization_requests",
    "mcp_authorization_codes",
    "mcp_tokens",
    "mcp_revision_attributions",
    "mcp_activity_attributions",
    "mcp_grant_identities",
    "oxshelf_page_extensions",
    "oxshelf_page_ancestors",
    "oxshelf_wikilinks",
    "oxshelf_revision_docs",
    "oxshelf_draft_generations",
    "oxshelf_page_embeddings",
    "oxshelf_webhook_secrets",
    "oxshelf_webhook_deliveries",
    "oxshelf_watch_digest_events",
];
const GRAPH_TABLES: &[&str] = &[
    "oxshelf_page_extensions",
    "oxshelf_page_ancestors",
    "oxshelf_wikilinks",
];
const GRAPH_BATCH: &str = crate::mcp::schema::KNOWLEDGE_GRAPH;
const DOC_TABLES: &[&str] = &["oxshelf_revision_docs", "oxshelf_draft_generations"];
const BLOCK_DOCS: &str = crate::mcp::schema::BLOCK_DOCS;
const EMBEDDING_TABLES: &[&str] = &["oxshelf_page_embeddings"];
const PAGE_EMBEDDINGS: &str = crate::mcp::schema::PAGE_EMBEDDINGS;
const WAVE5_TABLES: &[&str] = &[
    "oxshelf_webhook_secrets",
    "oxshelf_webhook_deliveries",
    "oxshelf_watch_digest_events",
];
const WEBHOOK_SIGNING_DIGESTS: &str = crate::mcp::schema::WEBHOOK_SIGNING_DIGESTS;
const WAVE2_EXT_COLUMNS: &[&str] = &[
    "page_id",
    "parent_page_id",
    "workflow_status",
    "frontmatter",
    "updated_at",
    "status_updated_at",
    "status_updated_by",
];
const STATUS_AUDIT: &str = crate::mcp::schema::STATUS_AUDIT;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    BookStack,
    LegacyOxShelf,
    Wave2,
    Wave3,
    Wave4,
    OxShelf,
}
const SEMANTIC: &[(&str, &[&str])] = &[
    (
        "joint_permissions",
        &["role_id", "entity_type", "entity_id", "status", "owner_id"],
    ),
    ("references", &["from_id", "from_type", "to_id", "to_type"]),
    ("search_terms", &["term", "entity_type", "entity_id", "score"]),
];

/// What to do with the target namespace.
///
/// ```
/// use oxshelf_core::db::cutover::Mode;
/// assert_ne!(Mode::VerifyOnly, Mode::AbortCleanup);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Copy and rebuild into an empty namespace. Confirmation is mandatory.
    ///
    /// ```
    /// use oxshelf_core::db::cutover::Mode;
    /// let _ = Mode::Copy { confirm_offline_source: true, verify: true };
    /// ```
    Copy {
        /// Assert that writers and workers are stopped and coordinated backups were taken.
        ///
        /// ```
        /// let _ = oxshelf_core::db::cutover::Mode::Copy { confirm_offline_source: true, verify: false };
        /// ```
        confirm_offline_source: bool,
        /// Also compare rebuilt indexes before accepting the target. Authoritative row verification is automatic.
        ///
        /// ```
        /// let _ = oxshelf_core::db::cutover::Mode::Copy { confirm_offline_source: true, verify: true };
        /// ```
        verify: bool,
    },
    /// Compare two offline namespaces without modifying either one.
    ///
    /// ```
    /// let _ = oxshelf_core::db::cutover::Mode::VerifyOnly;
    /// ```
    VerifyOnly,
    /// Remove only OxShelf tables belonging to a marked, unfinished target.
    ///
    /// ```
    /// let _ = oxshelf_core::db::cutover::Mode::AbortCleanup;
    /// ```
    AbortCleanup,
}

/// A cutover error whose display and debug output omit connection secrets and row contents.
///
/// ```
/// fn report(error: &oxshelf_core::db::cutover::Error) {
///     eprintln!("{error}");
/// }
/// ```
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Error(String);

type Result<T> = std::result::Result<T, Error>;

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    fn table(message: &str, table: &str) -> Self {
        Self(format!("{message}: {table}"))
    }
}

impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Self::new("database operation failed during cutover; check connectivity, privileges and schema")
    }
}

fn sql(statement: String) -> Sql<'static> {
    Sql::new(AssertSqlSafe(statement))
}

/// Executes a database-only cutover, returning a JSON report. Check `report["matched"]`
/// in verification modes. A mismatch during a copy removes the rejected target.
///
/// Stop source and target applications/workers and back up the source database, media and
/// configuration together. Keep the target offline until verification succeeds. The parser
/// must use the original app URL and mount to recognize absolute internal links. The source
/// is queried but never altered by this operation. Only cleanup accepts no source endpoint.
///
/// ```no_run
/// # async fn example() -> Result<(), oxshelf_core::db::cutover::Error> {
/// use oxshelf_core::{db::cutover::{Mode, cutover}, schema::TablePrefix};
/// let prefix = TablePrefix::default();
/// let report = cutover(
///     Some(("sqlite://old.db", &prefix)), ("sqlite://new.db?mode=rwc", &prefix),
///     Mode::Copy { confirm_offline_source: true, verify: true }, &Default::default(),
/// ).await?;
/// assert_eq!(report["matched"], true);
/// # Ok(())
/// # }
/// ```
pub async fn cutover(
    from: Option<(&str, &TablePrefix)>,
    to: (&str, &TablePrefix),
    mode: Mode,
    parser: &CrossLinkParser,
) -> Result<Value> {
    if matches!(
        mode,
        Mode::Copy {
            confirm_offline_source: false,
            ..
        }
    ) {
        return Err(Error::new(
            "pass --confirm-offline-source after stopping writers and workers on both ends and taking a coordinated database, media and configuration backup",
        ));
    }
    let source = if mode == Mode::AbortCleanup {
        None
    } else {
        let (url, prefix) = from.ok_or_else(|| Error::new("source database is required"))?;
        Some((connect(url, true, "source").await?, prefix))
    };
    let (url, to_prefix) = to;
    let target = connect(url, mode == Mode::VerifyOnly, "target").await?;
    if mode == Mode::AbortCleanup {
        let (_lock, mut db) = lock(&target, to_prefix).await?;
        let owned = cleanup(&mut db, to_prefix).await?;
        return Ok(json!({"mode": "abort-cleanup", "removed_interrupted_import": owned}));
    }
    let (source, from_prefix) = source.ok_or_else(|| Error::new("source database is required"))?;
    let prefixes = Endpoints {
        from: from_prefix,
        to: to_prefix,
    };
    let mut from = source.acquire().await?;
    if from.kind().mysql_family() {
        from.execute(Sql::new("SET SESSION time_zone='+00:00'")).await?;
    }
    let source_version = classify(&mut from, prefixes.from).await?;
    let tables = authority(source_version);
    if mode == Mode::VerifyOnly {
        let mut to = target.acquire().await?;
        if inventory(&mut to, prefixes.to).await?.contains_key(MARKER) {
            return Err(Error::new(
                "target has an interrupted import; run --abort-cleanup",
            ));
        }
        let source_semantic = semantics(&mut from, prefixes.from).await?;
        return verify(
            &mut from,
            &mut to,
            &prefixes,
            &tables,
            source_version,
            Some(&source_semantic),
            "verify-only",
        )
        .await;
    }

    require_empty(&mut target.acquire().await?, prefixes.to).await?;
    let (_lock, mut to) = lock(&target, prefixes.to).await?;
    require_empty(&mut to, prefixes.to).await?;
    let verify_copy = matches!(mode, Mode::Copy { verify: true, .. });
    let before = watermark(&mut from, prefixes.from, &tables).await?;
    let before_allocators = allocators(&mut from, prefixes.from, &tables).await?;
    let source_semantic = semantics(&mut from, prefixes.from).await?;
    ensure_drained(&mut from, prefixes.from).await?;

    let marker = prefixes.to.quoted_table(to.kind(), MARKER);
    to.run_ddl(format!(
        "CREATE TABLE {marker} (cutover_ownership_v1 INTEGER NOT NULL)"
    ))
    .await?;
    let result = import(
        &mut from,
        &target,
        &mut to,
        &prefixes,
        &tables,
        &before_allocators,
        source_version,
        parser,
    )
    .await;
    let result = async {
        result?;
        let report = verify(
            &mut from,
            &mut to,
            &prefixes,
            &tables,
            source_version,
            verify_copy.then_some(&source_semantic),
            "copy",
        )
        .await?;
        if before != watermark(&mut from, prefixes.from, &tables).await?
            || before_allocators != allocators(&mut from, prefixes.from, &tables).await?
            || source_semantic != semantics(&mut from, prefixes.from).await?
            || source_version != classify(&mut from, prefixes.from).await?
        {
            return Err(Error::new(
                "source-not-quiesced: source data changed during cutover",
            ));
        }
        Ok(report)
    }
    .await;
    match result {
        Ok(mut report) if report["matched"] == false => {
            cleanup(&mut to, prefixes.to).await.map_err(|_| {
                Error::new("verification failed and cleanup did not finish; run --abort-cleanup")
            })?;
            report["target_cleaned"] = true.into();
            Ok(report)
        }
        Ok(report) => {
            to.run_ddl(format!("DROP TABLE {marker}")).await.map_err(|_| {
                Error::new(
                    "could not retire the cutover marker; keep target offline and check target permissions",
                )
            })?;
            Ok(report)
        }
        Err(error) => {
            cleanup(&mut to, prefixes.to).await.map_err(|_| {
                Error::new(format!(
                    "{error}; target cleanup did not finish, run --abort-cleanup"
                ))
            })?;
            Err(error)
        }
    }
}

async fn require_empty(db: &mut DbConn, prefix: &TablePrefix) -> Result<()> {
    objects::reject_collisions(db, prefix).await?;
    if !inventory(db, prefix).await?.is_empty() {
        return Err(Error::new(
            "target namespace is not empty; use another namespace or run --abort-cleanup for a marked interrupted import",
        ));
    }
    Ok(())
}

async fn connect(url: &str, read_only: bool, side: &str) -> Result<DbPool> {
    let kind = match url.split_once(':').map(|(scheme, _)| scheme) {
        Some("mysql") => DbKind::MySql,
        Some("postgres" | "postgresql") => DbKind::Postgres,
        Some("sqlite") => DbKind::Sqlite,
        _ => return Err(Error::new(format!("invalid {side} database URL scheme"))),
    };
    let redacted = |_| Error::new(format!("could not connect to {side} database (URL redacted)"));
    if kind == DbKind::Sqlite {
        // Do not change journal mode while merely inspecting an existing file.
        let mut options = SqliteConnectOptions::from_str(url)
            .map_err(redacted)?
            .foreign_keys(true)
            .with_regexp()
            .busy_timeout(std::time::Duration::from_secs(5));
        if read_only {
            options = options.read_only(true).create_if_missing(false);
        }
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .map_err(redacted)?;
        return Ok(DbPool::from_cutover_sqlite(pool));
    }
    DbPool::connect(kind, url, 4).await.map_err(redacted)
}

fn owned_tables() -> impl DoubleEndedIterator<Item = &'static str> {
    schema::table_names().chain(ADDITIVE.iter().copied()).chain([
        "oxshelf_page_embeddings_pgv",
        "oxshelf_entity_sequence",
        MARKER,
    ])
}

fn authority(source: Source) -> Vec<&'static str> {
    schema::table_names()
        .filter(|table| !SEMANTIC.iter().any(|(name, _)| name == table))
        .chain(ADDITIVE.iter().copied().filter(|table| match source {
            Source::OxShelf => true,
            Source::Wave4 => !WAVE5_TABLES.contains(table),
            Source::Wave3 => !WAVE5_TABLES.contains(table) && !EMBEDDING_TABLES.contains(table),
            Source::Wave2 => {
                !WAVE5_TABLES.contains(table)
                    && !EMBEDDING_TABLES.contains(table)
                    && !DOC_TABLES.contains(table)
            }
            Source::LegacyOxShelf => {
                !WAVE5_TABLES.contains(table)
                    && !EMBEDDING_TABLES.contains(table)
                    && !DOC_TABLES.contains(table)
                    && !GRAPH_TABLES.contains(table)
            }
            Source::BookStack => false,
        }))
        .collect()
}

fn copy_columns(source: Source, table: &str) -> &'static [&'static str] {
    if source == Source::Wave2 && table == "oxshelf_page_extensions" {
        WAVE2_EXT_COLUMNS
    } else {
        &[]
    }
}

fn source_kind(source: Source) -> &'static str {
    if source == Source::BookStack {
        "bookstack"
    } else {
        "oxshelf"
    }
}

// Include collisions with views. The only objects this command can drop are
// base tables in its allowlist and current schema. Never use DROP ... CASCADE.
async fn inventory(db: &mut DbConn, prefix: &TablePrefix) -> Result<BTreeMap<&'static str, bool>> {
    let kind = db.kind();
    let query = match kind {
        DbKind::MySql | DbKind::MariaDb => {
            "SELECT table_name,table_type FROM information_schema.tables WHERE table_schema=DATABASE()"
        }
        DbKind::Postgres => {
            "SELECT c.relname::text, CASE WHEN c.relkind='r' THEN 'BASE TABLE' ELSE 'OTHER' END
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname=current_schema()"
        }
        DbKind::Sqlite => {
            "SELECT name, CASE WHEN type='table' THEN 'BASE TABLE' ELSE 'OTHER' END
             FROM main.sqlite_schema WHERE type IN ('table', 'view', 'index')"
        }
    };
    let names = db.fetch_all(Sql::new(query)).await?;
    let mut out = BTreeMap::new();
    for row in &names {
        let actual = row.text(0)?;
        for name in owned_tables() {
            let expected = format!("{}{name}", prefix.as_str());
            if actual == expected || (kind != DbKind::Postgres && actual.eq_ignore_ascii_case(&expected)) {
                out.insert(name, row.text(1)? == "BASE TABLE" && actual == expected);
            }
        }
        let actual = if kind == DbKind::Postgres {
            actual.to_owned()
        } else {
            actual.to_ascii_lowercase()
        };
        let prefix = if kind == DbKind::Postgres {
            prefix.as_str().to_owned()
        } else {
            prefix.as_str().to_ascii_lowercase()
        };
        if let Some(suffix) = actual.strip_prefix(&prefix)
            && (suffix.starts_with("mcp_") || suffix.starts_with("oxshelf_"))
            && !owned_tables().any(|name| name == suffix)
            && row.text(1)? == "BASE TABLE"
        {
            return Err(Error::new("unrecognized OxShelf table in namespace"));
        }
    }
    Ok(out)
}

async fn lock(pool: &DbPool, prefix: &TablePrefix) -> Result<(Option<File>, DbConn)> {
    let mut db = pool.acquire().await?;
    let kind = db.kind();
    let file = match &mut db.session {
        Session::Sqlite(_) => {
            let row = db
                .fetch_optional(Sql::new(
                    "SELECT file FROM pragma_database_list WHERE name='main'",
                ))
                .await?
                .ok_or_else(|| Error::new("SQLite target must use a database file"))?;
            let path = row.text(0)?;
            if path.is_empty() {
                return Err(Error::new("SQLite target must use a database file"));
            }
            // Lock a persistent sidecar rather than reopening the database inode,
            // which can interfere with SQLite's per-process POSIX pager locks.
            let mut path = std::fs::canonicalize(path)
                .map_err(|_| Error::new("could not resolve SQLite target for cutover locking"))?
                .into_os_string();
            path.push(".oxshelf-cutover.lock");
            let mut options = OpenOptions::new();
            options.read(true).write(true).create(true).truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options
                    .mode(0o600)
                    .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
            }
            let file = options
                .open(path)
                .map_err(|_| Error::new("could not open SQLite target for cutover locking"))?;
            file.try_lock()
                .map_err(|_| Error::new("SQLite target is already locked for cutover"))?;
            Some(file)
        }
        Session::MySql(Native::Connection(conn)) => {
            conn.close_on_drop();
            let lower = prefix.as_str().to_ascii_lowercase();
            let row = db
                .fetch_optional(
                    Sql::new(
                        "SELECT COALESCE(GET_LOCK(SHA2(CONCAT(DATABASE(), ':oxshelf:cutover:', ?),256),0),0)",
                    )
                    .bind(lower.as_str()),
                )
                .await?;
            check_lock(row)?;
            db.execute(Sql::new("SET SESSION time_zone='+00:00'")).await?;
            None
        }
        Session::Postgres(Native::Connection(conn)) => {
            conn.close_on_drop();
            let row = db.fetch_optional(Sql::new(
                "SELECT CASE WHEN pg_try_advisory_lock(hashtextextended(current_schema() || ':oxshelf:cutover:' || ?,0))
                 THEN 1 ELSE 0 END"
            ).bind(prefix.as_str())).await?;
            check_lock(row)?;
            None
        }
        _ => return Err(Error::new(format!("cannot lock {kind:?} target for cutover"))),
    };
    Ok((file, db))
}

fn check_lock(row: Option<super::DbRow>) -> Result<()> {
    if row.is_some_and(|row| row.integer(0).ok() == Some(1)) {
        Ok(())
    } else {
        Err(Error::new(
            "target namespace is already locked for cutover or has no default schema",
        ))
    }
}

async fn cleanup(db: &mut DbConn, prefix: &TablePrefix) -> Result<bool> {
    let tables = inventory(db, prefix).await?;
    if tables.get(MARKER) != Some(&true) {
        if tables.is_empty() {
            return Ok(false);
        }
        return Err(Error::new("refusing cleanup of an unmarked namespace"));
    }
    if db.kind() == DbKind::Sqlite {
        // SQLite's DROP TABLE performs an implicit DELETE, which can cascade
        // through foreign keys even without a DROP ... CASCADE clause.
        let references = db
            .fetch_all(Sql::new(
                "SELECT s.name, fk.\"table\" FROM main.sqlite_schema s
             JOIN pragma_foreign_key_list(s.name, 'main') fk WHERE s.type='table'",
            ))
            .await?;
        let is_owned = |name: &str| {
            tables.iter().any(|(t, is_table)| {
                *is_table && name.eq_ignore_ascii_case(&format!("{}{t}", prefix.as_str()))
            })
        };
        for row in &references {
            if !is_owned(row.text(0)?) && is_owned(row.text(1)?) {
                return Err(Error::new(
                    "refusing cleanup because an unrelated SQLite table references the target namespace",
                ));
            }
        }
    }
    let kind = db.kind();
    let marker = prefix.quoted_table(kind, MARKER);
    db.execute(sql(format!(
        "SELECT cutover_ownership_v1 FROM {marker} WHERE 1=0"
    )))
    .await
    .map_err(|_| Error::new("refusing cleanup with an invalid cutover ownership marker"))?;
    // Reverse the foreign-key dependency order and drop the marker last. If
    // interrupted, a subsequent cleanup can safely finish the remaining drops.
    for table in owned_tables().rev().filter(|&t| t != MARKER).chain([MARKER]) {
        if tables.get(table) == Some(&true) {
            let table = prefix.quoted_table(kind, table);
            db.run_ddl(format!("DROP TABLE {table}")).await?;
        }
    }
    Ok(true)
}

async fn ledger(db: &mut DbConn, prefix: &TablePrefix, table: &str) -> Result<Vec<String>> {
    let name = prefix.quoted_table(db.kind(), table);
    db.fetch_all(sql(format!("SELECT migration FROM {name}")))
        .await?
        .iter()
        .map(|row| row.text(0).map(str::to_owned).map_err(Error::from))
        .collect()
}

async fn classify(db: &mut DbConn, prefix: &TablePrefix) -> Result<Source> {
    let tables = inventory(db, prefix).await?;
    if tables.contains_key(MARKER) || schema::table_names().any(|t| tables.get(t) != Some(&true)) {
        return Err(Error::new(
            "source is not a complete BookStack v26.09.3 namespace",
        ));
    }
    check_source_ledger(db, prefix, "migrations", schema::migration_names()).await?;
    if !tables.contains_key("oxshelf_migrations") {
        if ADDITIVE.iter().any(|t| tables.contains_key(t)) {
            return Err(Error::new(
                "source contains OxShelf tables without an OxShelf migration ledger",
            ));
        }
        return Ok(Source::BookStack);
    }
    let (batches, _) = schema::additive_migrations();
    let applied = ledger(db, prefix, "oxshelf_migrations").await?;
    let graph = applied.iter().any(|name| name == GRAPH_BATCH);
    let docs = applied.iter().any(|name| name == BLOCK_DOCS);
    let embeddings = applied.iter().any(|name| name == PAGE_EMBEDDINGS);
    let wave5 = applied.iter().any(|name| name == WEBHOOK_SIGNING_DIGESTS);
    if (docs && !graph)
        || (embeddings && !docs)
        || (wave5 && !embeddings)
        || ADDITIVE.iter().any(|t| {
            if (GRAPH_TABLES.contains(t) && !graph)
                || (DOC_TABLES.contains(t) && !docs)
                || (EMBEDDING_TABLES.contains(t) && !embeddings)
                || (WAVE5_TABLES.contains(t) && !wave5)
            {
                tables.contains_key(t)
            } else {
                tables.get(t) != Some(&true)
            }
        })
    {
        return Err(Error::new("source has an incomplete OxShelf additive schema"));
    }
    check_source_ledger(
        db,
        prefix,
        "oxshelf_migrations",
        batches
            .iter()
            .copied()
            .filter(|name| graph || !matches!(*name, GRAPH_BATCH | STATUS_AUDIT))
            .filter(|name| docs || *name != BLOCK_DOCS)
            .filter(|name| embeddings || *name != PAGE_EMBEDDINGS)
            .filter(|name| wave5 || *name != WEBHOOK_SIGNING_DIGESTS),
    )
    .await?;
    if docs {
        let mut excluded: Vec<&str> = Vec::new();
        if !embeddings {
            excluded.extend_from_slice(EMBEDDING_TABLES);
        }
        if !wave5 {
            excluded.extend_from_slice(WAVE5_TABLES);
        }
        objects::verify_required_columns_excluding(db, prefix, &excluded).await?;
    }
    Ok(if wave5 {
        Source::OxShelf
    } else if embeddings {
        Source::Wave4
    } else if docs {
        Source::Wave3
    } else if graph {
        Source::Wave2
    } else {
        Source::LegacyOxShelf
    })
}

async fn check_source_ledger(
    db: &mut DbConn,
    prefix: &TablePrefix,
    table: &str,
    expected: impl Iterator<Item = &'static str>,
) -> Result<()> {
    let applied = ledger(db, prefix, table).await?;
    let expected_vec: Vec<&'static str> = expected.collect();
    let expected_set: BTreeSet<_> = expected_vec.iter().copied().collect();
    let actual: BTreeSet<_> = applied.iter().map(String::as_str).collect();
    if !actual.is_subset(&expected_set) {
        return Err(Error::table(
            "source ledger contains unknown applied migrations",
            table,
        ));
    }
    if !schema::validate_ledger_exact(&applied, expected_vec) {
        return Err(Error::table(
            "source ledger has missing or duplicate migration batches",
            table,
        ));
    }
    Ok(())
}

async fn ensure_drained(db: &mut DbConn, prefix: &TablePrefix) -> Result<()> {
    let table = prefix.quoted_table(db.kind(), "jobs");
    let row = db
        .fetch_optional(sql(format!("SELECT COUNT(*) FROM {table}")))
        .await?
        .ok_or_else(|| Error::new("could not confirm source queue is empty"))?;
    let jobs = row.integer(0)?;
    if jobs != 0 {
        return Err(Error::new(format!(
            "source has {jobs} pending or leased jobs; drain deliveries, stop workers, then retry"
        )));
    }
    Ok(())
}

async fn watermark(db: &mut DbConn, prefix: &TablePrefix, tables: &[&str]) -> Result<Vec<Fingerprint>> {
    let mut state = Vec::new();
    for table in tables {
        state.push(rows::fingerprint(db, prefix, table, &[], "", false).await?);
    }
    Ok(state)
}

type Semantics = BTreeMap<&'static str, Fingerprint>;

async fn semantics(db: &mut DbConn, prefix: &TablePrefix) -> Result<Semantics> {
    let mut state = BTreeMap::new();
    for (table, cols) in SEMANTIC {
        state.insert(
            *table,
            rows::fingerprint(db, prefix, table, cols, "", true).await?,
        );
    }
    Ok(state)
}

type Allocators = BTreeMap<&'static str, u64>;

async fn allocators(db: &mut DbConn, prefix: &TablePrefix, tables: &[&'static str]) -> Result<Allocators> {
    let mut state = BTreeMap::new();
    for &table in tables {
        if let Some(hwm) = rows::allocator_high_water(db, prefix, table).await? {
            state.insert(table, hwm);
        }
    }
    Ok(state)
}

#[allow(clippy::too_many_arguments)]
async fn import(
    from: &mut DbConn,
    target: &DbPool,
    to: &mut DbConn,
    prefixes: &Endpoints<'_>,
    tables: &[&'static str],
    source_allocators: &Allocators,
    source: Source,
    parser: &CrossLinkParser,
) -> Result<()> {
    schema::create_cutover_schema(to, prefixes.to, source != Source::BookStack)
        .await
        .map_err(|_| {
            Error::new("could not create target schema; check target version, privileges and prefix")
        })?;
    let mut tx = target.begin_write().await?;
    if tx.kind().mysql_family() {
        tx.execute(Sql::new(
            "SET SESSION time_zone='+00:00', sql_mode='STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO'",
        ))
        .await?;
    }
    let copied = async {
        for table in tables {
            rows::copy(from, &mut tx, prefixes, table, copy_columns(source, table)).await?;
        }
        // The resolver can use an existing edge to disambiguate a reused slug.
        // Transfer edge keys only, never the derived surrogate IDs.
        rows::copy(from, &mut tx, prefixes, "references", SEMANTIC[1].1).await?;
        if !tx.kind().mysql_family() {
            for table in
                owned_tables().filter(|t| tables.contains(t) || SEMANTIC.iter().any(|(name, _)| name == t))
            {
                let hwm = source_allocators.get(table).copied().unwrap_or(0);
                rows::set_allocator_high_water(&mut tx, prefixes.to, table, hwm).await?;
            }
        }
        Ok::<(), Error>(())
    }
    .await;
    if let Err(error) = copied {
        tx.rollback().await?;
        return Err(error);
    }
    tx.commit().await?;
    if to.kind().mysql_family() {
        // MySQL/MariaDB ALTER TABLE ... AUTO_INCREMENT implicitly commits; apply outside the data tx.
        for table in
            owned_tables().filter(|t| tables.contains(t) || SEMANTIC.iter().any(|(name, _)| name == t))
        {
            let hwm = source_allocators.get(table).copied().unwrap_or(0);
            rows::set_allocator_high_water(to, prefixes.to, table, hwm).await?;
        }
    }
    if source != Source::OxShelf {
        schema::migrate_db_for_cutover(target, prefixes.to)
            .await
            .map_err(|_| {
                Error::new(
                    "could not apply the OxShelf additive migrations to the imported BookStack database",
                )
            })?;
        for table in ADDITIVE {
            let hwm = source_allocators.get(table).copied().unwrap_or(0);
            rows::set_allocator_high_water(to, prefixes.to, table, hwm).await?;
        }
    }
    let repo = Repository::new(target.clone(), prefixes.to.clone());
    JointPermissionBuilder::new(&repo)
        .rebuild_for_all()
        .await
        .map_err(|_| Error::new("could not rebuild target joint permissions"))?;
    ReferenceStore::new(&repo)
        .rebuild_graph(parser)
        .await
        .map_err(|_| Error::new("could not rebuild target references"))?;
    SearchIndex::backfill(&repo)
        .await
        .map_err(|_| Error::new("could not rebuild target search index"))?;
    crate::search::sync_pgvector_from_portable(target, prefixes.to)
        .await
        .map_err(|_| Error::new("could not mirror copied embeddings to pgvector"))?;
    Ok(())
}

async fn permission_id(db: &mut DbConn, prefix: &TablePrefix) -> Result<Option<i64>> {
    let table = prefix.quoted_table(db.kind(), "role_permissions");
    db.fetch_optional(sql(format!("SELECT id FROM {table} WHERE name='access-mcp'")))
        .await?
        .map(|r| r.integer(0).map_err(Error::from))
        .transpose()
}

async fn grant_roles(db: &mut DbConn, prefix: &TablePrefix, permission: &str) -> Result<BTreeSet<i64>> {
    let roles = prefix.quoted_table(db.kind(), "permission_role");
    let permissions = prefix.quoted_table(db.kind(), "role_permissions");
    db.fetch_all(
        sql(format!(
            "SELECT g.role_id FROM {roles} g JOIN {permissions} p ON p.id=g.permission_id WHERE p.name=?"
        ))
        .bind(permission),
    )
    .await?
    .iter()
    .map(|row| row.integer(0).map_err(Error::from))
    .collect()
}

async fn raw_additions_valid(from: &mut DbConn, to: &mut DbConn, prefixes: &Endpoints<'_>) -> Result<bool> {
    let expected = grant_roles(from, prefixes.from, "access-api")
        .await?
        .into_iter()
        .chain(grant_roles(from, prefixes.from, "access-mcp").await?)
        .collect::<BTreeSet<_>>();
    let (batches, _) = schema::additive_migrations();
    let applied = ledger(to, prefixes.to, "oxshelf_migrations").await?;
    if applied.len() != batches.len()
        || !batches.iter().all(|b| applied.iter().any(|a| a == b))
        || permission_id(to, prefixes.to).await?.is_none()
        || grant_roles(to, prefixes.to, "access-mcp").await? != expected
    {
        return Ok(false);
    }
    for table in &ADDITIVE[1..] {
        let quoted = prefixes.to.quoted_table(to.kind(), table);
        if to
            .fetch_optional(sql(format!("SELECT 1 FROM {quoted} LIMIT 1")))
            .await?
            .is_some()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn verify(
    from: &mut DbConn,
    to: &mut DbConn,
    prefixes: &Endpoints<'_>,
    tables: &[&'static str],
    source: Source,
    source_semantic: Option<&Semantics>,
    mode: &str,
) -> Result<Value> {
    objects::verify_required_columns(to, prefixes.to).await?;
    objects::verify_unique_keys(to, prefixes.to).await?;
    let mut authoritative = BTreeMap::new();
    let mut mismatches = Vec::new();
    let (from_id, to_id) = if source != Source::BookStack {
        (None, None)
    } else {
        (
            permission_id(from, prefixes.from).await?,
            permission_id(to, prefixes.to).await?,
        )
    };
    let ignore = |table, id: Option<i64>, is_source: bool| match (table, id) {
        ("oxshelf_migrations", _) if source == Source::LegacyOxShelf && !is_source => {
            format!(
                " WHERE migration NOT IN ('{GRAPH_BATCH}','{STATUS_AUDIT}','{BLOCK_DOCS}','{PAGE_EMBEDDINGS}','{WEBHOOK_SIGNING_DIGESTS}')"
            )
        }
        ("oxshelf_migrations", _) if source == Source::Wave2 && !is_source => {
            format!(
                " WHERE migration NOT IN ('{BLOCK_DOCS}','{PAGE_EMBEDDINGS}','{WEBHOOK_SIGNING_DIGESTS}')"
            )
        }
        ("oxshelf_migrations", _) if source == Source::Wave3 && !is_source => {
            format!(" WHERE migration NOT IN ('{PAGE_EMBEDDINGS}','{WEBHOOK_SIGNING_DIGESTS}')")
        }
        ("oxshelf_migrations", _) if source == Source::Wave4 && !is_source => {
            format!(" WHERE migration <> '{WEBHOOK_SIGNING_DIGESTS}'")
        }
        ("permission_role", Some(id)) => format!(" WHERE permission_id <> {id}"),
        ("role_permissions", Some(id)) if !is_source && from_id.is_none() => format!(" WHERE id <> {id}"),
        _ => String::new(),
    };
    for &table in tables {
        let columns = copy_columns(source, table);
        let src = rows::fingerprint(
            from,
            prefixes.from,
            table,
            columns,
            &ignore(table, from_id, true),
            false,
        )
        .await?;
        let dst = rows::fingerprint(
            to,
            prefixes.to,
            table,
            columns,
            &ignore(table, to_id, false),
            false,
        )
        .await?;
        if src != dst {
            mismatches.push(table);
        }
        authoritative.insert(
            table,
            json!({"matched": src == dst, "source": src, "target": dst}),
        );
    }
    let mut semantic = BTreeMap::new();
    if let Some(source_semantic) = source_semantic {
        let target_semantic = semantics(to, prefixes.to).await?;
        for (&name, src) in source_semantic {
            let dst = &target_semantic[name];
            if src != dst {
                mismatches.push(name);
            }
            semantic.insert(name, json!({"matched": src == dst, "source": src, "target": dst}));
        }
    }
    if matches!(
        source,
        Source::LegacyOxShelf | Source::Wave2 | Source::Wave3 | Source::Wave4
    ) {
        let (batches, _) = schema::additive_migrations();
        let applied = ledger(to, prefixes.to, "oxshelf_migrations").await?;
        if applied.len() != batches.len() || !batches.iter().all(|b| applied.iter().any(|a| a == b)) {
            mismatches.push("oxshelf_additive_upgrade");
        }
        let missing = WAVE5_TABLES
            .iter()
            .copied()
            .chain(
                EMBEDDING_TABLES
                    .iter()
                    .copied()
                    .filter(|_| matches!(source, Source::LegacyOxShelf | Source::Wave2 | Source::Wave3)),
            )
            .chain(
                DOC_TABLES
                    .iter()
                    .copied()
                    .filter(|_| matches!(source, Source::LegacyOxShelf | Source::Wave2)),
            )
            .chain(
                GRAPH_TABLES
                    .iter()
                    .copied()
                    .filter(|_| source == Source::LegacyOxShelf),
            );
        for table in missing {
            let quoted = prefixes.to.quoted_table(to.kind(), table);
            if to
                .fetch_optional(sql(format!("SELECT 1 FROM {quoted} LIMIT 1")))
                .await?
                .is_some()
            {
                mismatches.push(table);
            }
        }
    }
    if source == Source::Wave2 {
        let table = prefixes.to.quoted_table(to.kind(), "oxshelf_page_extensions");
        if to.fetch_optional(sql(format!(
            "SELECT 1 FROM {table} WHERE doc IS NOT NULL OR doc_schema_version IS NOT NULL OR doc_source_hash IS NOT NULL OR draft_generation <> 0 LIMIT 1"
        ))).await?.is_some() {
            mismatches.push("oxshelf_page_extensions");
        }
    }
    let raw_additions = if source != Source::BookStack {
        None
    } else {
        let valid = raw_additions_valid(from, to, prefixes).await?;
        if !valid {
            mismatches.push("bookstack_additive_seed");
        }
        Some(valid)
    };
    let src_allocators = allocators(from, prefixes.from, tables).await?;
    let dst_allocators = allocators(to, prefixes.to, tables).await?;
    let mut allocator_report = BTreeMap::new();
    for (&table, &src_hwm) in &src_allocators {
        let dst_hwm = dst_allocators.get(table).copied().unwrap_or(0);
        let ok = dst_hwm >= src_hwm;
        if !ok && !mismatches.contains(&table) {
            mismatches.push(table);
        }
        allocator_report.insert(
            table,
            json!({"matched": ok, "source": src_hwm, "target": dst_hwm}),
        );
    }
    Ok(json!({
        "mode": mode, "source": source_kind(source), "verified": true,
        "semantic_verified": source_semantic.is_some(),
        "matched": mismatches.is_empty(), "mismatch_count": mismatches.len(), "mismatches": mismatches,
        "authoritative": authoritative, "allocators": allocator_report, "semantic": semantic, "bookstack_additive_seed_matched": raw_additions,
    }))
}
