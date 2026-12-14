use std::collections::BTreeSet;

use sqlx::AssertSqlSafe;

use super::{Baseline, LEDGER, MARKER, MigrationError, SEED, TablePrefix};
use crate::db::{DbConn, DbKind, DbPool, DbTx, Sql, postgres_lock};

const POSTGRES_DDL: &str = include_str!("../../migrations/01-schema-postgres.sql");
const SQLITE_DDL: &str = include_str!("../../migrations/01-schema-sqlite.sql");
const POSTGRES_ADDITIVE: &str = include_str!("../../migrations/03-oxshelf-postgres.sql");
const SQLITE_ADDITIVE: &str = include_str!("../../migrations/03-oxshelf-sqlite.sql");

pub(super) fn baseline_ddl(kind: DbKind) -> &'static str {
    if kind == DbKind::Postgres {
        POSTGRES_DDL
    } else {
        SQLITE_DDL
    }
}

pub(super) async fn create_unseeded(db: &mut DbConn, prefix: &TablePrefix) -> sqlx::Result<()> {
    create_ledger(db, prefix).await?;
    db.run_ddl(additive_ddl(db.kind()).replace(MARKER, prefix.as_str()))
        .await
}

pub(super) fn additive_ddl(kind: DbKind) -> &'static str {
    if kind == DbKind::Postgres {
        POSTGRES_ADDITIVE
    } else {
        SQLITE_ADDITIVE
    }
}

pub(super) async fn migrate(
    pool: &DbPool,
    prefix: &TablePrefix,
    allow_cutover_marker: bool,
) -> Result<Baseline, MigrationError> {
    let kind = pool.kind();
    let mut tx = pool.begin_write().await?;
    if kind == DbKind::Postgres {
        postgres_lock(&mut tx, prefix, "baseline").await?;
    }
    let table_query = if kind == DbKind::Postgres {
        "SELECT table_name FROM information_schema.tables WHERE table_schema=current_schema() AND table_type='BASE TABLE'"
    } else {
        "SELECT name FROM main.sqlite_schema WHERE type='table'"
    };
    let tables: BTreeSet<String> = tx
        .fetch_all(Sql::new(table_query))
        .await?
        .iter()
        .map(|row| row.text(0).map(str::to_owned))
        .collect::<sqlx::Result<_>>()?;
    if !allow_cutover_marker
        && tables.contains(&format!("{}{}", prefix.as_str(), super::CUTOVER_MARKER))
    {
        return Err(MigrationError::Incompatible);
    }
    let existing = super::table_names()
        .filter(|table| tables.contains(&format!("{}{table}", prefix.as_str())))
        .count();
    let ledger_name = prefix.quoted_table(kind, "migrations");
    let additive_name = format!("{}oxshelf_migrations", prefix.as_str());
    let result = if existing == 0 && !tables.contains(&additive_name) {
        crate::db::cutover::reject_schema_collisions(&mut tx, prefix).await?;
        tx.run_ddl(baseline_ddl(kind).replace(MARKER, prefix.as_str()))
            .await?;
        seed(&mut tx, prefix).await?;
        for migration in LEDGER.lines() {
            tx.execute(
                Sql::new(AssertSqlSafe(format!(
                    "INSERT INTO {ledger_name} (migration,batch) VALUES (?,1)"
                )))
                .bind(migration),
            )
            .await?;
        }
        Baseline::Installed
    } else {
        if existing != super::table_names().count() {
            return Err(MigrationError::Incompatible);
        }
        let ledger = tx
            .fetch_all(Sql::new(AssertSqlSafe(format!(
                "SELECT migration FROM {ledger_name}"
            ))))
            .await?;
        let names = ledger
            .iter()
            .map(|row| row.text(0).map(str::to_owned))
            .collect::<sqlx::Result<Vec<_>>>()?;
        if !super::validate_ledger_exact(&names, LEDGER.lines()) {
            return Err(MigrationError::Incompatible);
        }
        Baseline::Existing
    };
    additive(&mut tx, prefix, tables.contains(&additive_name)).await?;
    crate::db::cutover::verify_schema_unique_keys(&mut tx, prefix).await?;
    tx.commit().await?;
    if kind == DbKind::Postgres {
        let _ = crate::search::sync_pgvector_from_portable(pool, prefix).await?;
    }
    Ok(result)
}

async fn seed(tx: &mut DbTx, prefix: &TablePrefix) -> sqlx::Result<()> {
    let kind = tx.kind();
    // The pinned seed only uses backticks for identifiers. Its two flag columns are
    // BOOLEAN on PostgreSQL, and its UUID expression has a native spelling per engine.
    let seed = SEED.replace('`', "\"").replace(MARKER, prefix.as_str());
    let seed = if kind == DbKind::Postgres {
        seed.lines()
            .map(|line| {
                if line.contains("CURRENT_TIMESTAMP")
                    && (line.ends_with(", '', 0),") || line.ends_with(", '', 0);"))
                {
                    line.replace(", '', 0)", ", '', FALSE)")
                } else if line.contains("example.test") {
                    line.replace("CURRENT_TIMESTAMP, 1, 0", "CURRENT_TIMESTAMP, TRUE, 0")
                } else {
                    line.replace("UUID()", "gen_random_uuid()")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        seed.replace("UUID()", "(lower(hex(randomblob(4)) || '-' || hex(randomblob(2)) || '-4' ||
          substr(hex(randomblob(2)), 2) || '-8' || substr(hex(randomblob(2)), 2) || '-' || hex(randomblob(6))))")
    };
    tx.run_ddl(seed).await?;
    if kind == DbKind::Postgres {
        // Only these three identities receive explicit IDs in the pinned seed.
        // Every other identity starts empty with its original next value.
        for table in ["roles", "role_permissions", "users"] {
            let quoted = prefix.quoted_table(kind, table);
            tx.execute(
                Sql::new(AssertSqlSafe(format!(
                    "SELECT setval(pg_get_serial_sequence(?, 'id'), (SELECT MAX(id) FROM {quoted}))"
                )))
                .bind(quoted.as_str()),
            )
            .await?;
        }
    }
    Ok(())
}

async fn additive(tx: &mut DbTx, prefix: &TablePrefix, exists: bool) -> Result<(), MigrationError> {
    let kind = tx.kind();
    let ledger = prefix.quoted_table(kind, "oxshelf_migrations");
    let applied = if exists {
        tx.fetch_all(Sql::new(AssertSqlSafe(format!("SELECT migration FROM {ledger}"))))
            .await?
    } else {
        create_ledger(tx, prefix).await?;
        Vec::new()
    };
    let applied_vec = applied
        .iter()
        .map(|row| row.text(0).map(str::to_owned))
        .collect::<sqlx::Result<Vec<_>>>()?;
    let (batches, permission_batch) = super::additive_migrations();
    let allowed: BTreeSet<&str> = batches.iter().copied().collect();
    let applied: BTreeSet<&str> = applied_vec.iter().map(String::as_str).collect();
    if applied.len() != applied_vec.len() || !applied.is_subset(&allowed) {
        return Err(MigrationError::Incompatible);
    }
    let record = format!("INSERT INTO {ledger} (migration) VALUES (?)");
    if !applied.contains(permission_batch) {
        let permissions = prefix.quoted_table(kind, "role_permissions");
        let pivot = prefix.quoted_table(kind, "permission_role");
        tx.execute(Sql::new(AssertSqlSafe(format!(
            "INSERT INTO {permissions} (name,created_at,updated_at)
             VALUES ('access-mcp',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP) ON CONFLICT (name) DO NOTHING"
        ))))
        .await?;
        tx.execute(Sql::new(AssertSqlSafe(format!(
            "INSERT INTO {pivot} (permission_id,role_id)
             SELECT mcp.id, rp.role_id FROM {pivot} rp
             JOIN {permissions} api ON api.id=rp.permission_id
             JOIN {permissions} mcp ON mcp.name='access-mcp'
             WHERE api.name='access-api' ON CONFLICT (permission_id,role_id) DO NOTHING"
        ))))
        .await?;
        tx.execute(Sql::new(AssertSqlSafe(record.as_str())).bind(permission_batch))
            .await?;
    }
    let ddl: Vec<_> = additive_ddl(kind).split("-- batch").collect();
    if ddl.len() != batches.len() - 1 {
        return Err(MigrationError::Database(sqlx::Error::Protocol(
            "invalid additive DDL batch count".into(),
        )));
    }
    for (name, ddl) in batches
        .iter()
        .copied()
        .filter(|name| *name != permission_batch)
        .zip(ddl)
    {
        if !applied.contains(name) {
            let ddl = ddl.replace(MARKER, prefix.as_str());
            if matches!(
                name,
                crate::mcp::schema::STATUS_AUDIT | crate::mcp::schema::BLOCK_DOCS
            ) {
                add_page_extension_columns(tx, prefix, &ddl).await?;
            } else {
                tx.run_ddl(ddl).await?;
            }
            tx.execute(Sql::new(AssertSqlSafe(record.as_str())).bind(name))
                .await?;
        }
    }
    Ok(())
}

// Native DDL is transactional, but the columns may already exist on
// installations that received them in the original graph batch.
async fn add_page_extension_columns(tx: &mut DbTx, prefix: &TablePrefix, ddl: &str) -> sqlx::Result<()> {
    let table = format!("{}oxshelf_page_extensions", prefix.as_str());
    let catalog = if tx.kind() == DbKind::Postgres {
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema=current_schema() AND table_name=?"
    } else {
        "SELECT name FROM pragma_table_info(?, 'main')"
    };
    let rows = tx.fetch_all(Sql::new(catalog).bind(table.as_str())).await?;
    let existing = rows
        .iter()
        .map(|row| row.text(0))
        .collect::<sqlx::Result<BTreeSet<_>>>()?;
    for statement in ddl.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((_, def)) = statement.split_once(" ADD COLUMN ")
            && let Some(column) = def.split_whitespace().next()
            && existing.contains(column)
        {
            continue;
        }
        tx.run_ddl(statement.to_owned()).await?;
    }
    Ok(())
}

async fn create_ledger(db: &mut DbConn, prefix: &TablePrefix) -> sqlx::Result<()> {
    db.run_ddl(ledger_ddl(db.kind(), prefix)).await
}

pub(super) fn ledger_ddl(kind: DbKind, prefix: &TablePrefix) -> String {
    let ledger = prefix.quoted_table(kind, "oxshelf_migrations");
    let timestamp_type = if kind == DbKind::Postgres {
        "TIMESTAMPTZ"
    } else {
        "TEXT"
    };
    let collation = kind.exact_collation();
    let strict = if kind == DbKind::Sqlite { " STRICT" } else { "" };
    format!(
        "CREATE TABLE {ledger} (
             migration TEXT COLLATE {collation} NOT NULL PRIMARY KEY,
             applied_at {timestamp_type} NOT NULL DEFAULT CURRENT_TIMESTAMP){strict}"
    )
}
