use super::{Args, Console, Context, Result, invalid, rebuild};
use futures_util::TryStreamExt;
use oxshelf_core::{
    access::mfa::{AppKeyEncrypter, MfaMethod, OXSHELF_MFA_V1_PREFIX},
    config::StorageMode,
    schema,
    theming::active_theme_path,
};
use serde::Serialize;
use sqlx::AssertSqlSafe;
use std::collections::BTreeSet;

#[derive(Default, Serialize)]
struct MfaAudit {
    legacy_rows: u64,
    v1_rows: u64,
    unreadable_rows: u64,
    app_key_configured: bool,
    all_legacy_decryptable: bool,
}

struct BaselineAudit {
    tables: BTreeSet<String>,
    baseline_table_count: usize,
    migration_count: usize,
    ledger_matches: bool,
    binary_collation: bool,
    version: String,
    required_mcp_collation: Option<&'static str>,
    mcp_collation_available: bool,
}

impl BaselineAudit {
    fn compatible(&self) -> bool {
        self.baseline_table_count == schema::table_names().count()
            && self.ledger_matches
            && self.binary_collation
            && self.required_mcp_collation.is_some()
            && self.mcp_collation_available
    }
}

async fn baseline(ctx: &Context<'_>) -> Result<BaselineAudit> {
    let prefix = ctx.config.table_prefix().as_str();
    let tables: BTreeSet<String> = sqlx::query_scalar(
        "SELECT table_name FROM information_schema.tables WHERE table_schema=DATABASE() AND table_type='BASE TABLE'"
    ).fetch_all(ctx.mysql_pool()?).await?.into_iter().collect();
    let baseline_table_count = schema::table_names()
        .filter(|name| tables.contains(&format!("{prefix}{name}")))
        .count();
    let (migration_count, ledger_matches) = if tables.contains(&format!("{prefix}migrations")) {
        let table = ctx.table("migrations");
        let ledger: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!("SELECT migration FROM {table}")))
            .fetch_all(ctx.mysql_pool()?)
            .await?;
        let expected: BTreeSet<_> = schema::migration_names().collect();
        let actual: BTreeSet<_> = ledger.iter().map(String::as_str).collect();
        (ledger.len(), actual == expected && actual.len() == ledger.len())
    } else {
        (0, false)
    };
    let collation: Option<String> = sqlx::query_scalar(
        "SELECT collation_name FROM information_schema.columns WHERE
         table_schema=DATABASE() AND table_name=? AND column_name='external_auth_id'",
    )
    .bind(format!("{prefix}users"))
    .fetch_optional(ctx.mysql_pool()?)
    .await?
    .flatten();
    let (version, required_mcp_collation, mcp_collation_available) =
        schema::check_oauth_database(&mut *ctx.mysql_pool()?.acquire().await?).await?;
    Ok(BaselineAudit {
        tables,
        baseline_table_count,
        migration_count,
        ledger_matches,
        binary_collation: collation.as_deref() == Some("utf8mb4_bin"),
        version,
        required_mcp_collation,
        mcp_collation_available,
    })
}

async fn apply_baseline(ctx: &Context<'_>, baseline: &BaselineAudit) -> Result<()> {
    if !baseline.compatible() {
        return Err(invalid(
            "BookStack baseline does not match: verify engine version (MySQL 8.0+ or MariaDB 10.6+), MCP binary collation, table prefix, migration ledger and users.external_auth_id collation",
        ));
    }
    schema::migrate_oxshelf(ctx.mysql_pool()?, ctx.config.table_prefix()).await?;
    Ok(())
}

async fn mfa_audit(ctx: &Context<'_>, present: bool) -> Result<MfaAudit> {
    let encrypter = ctx.config.app_key().map(AppKeyEncrypter::new);
    let mut report = MfaAudit {
        app_key_configured: encrypter.is_some(),
        all_legacy_decryptable: true,
        ..Default::default()
    };
    if !present {
        return Ok(report);
    }
    let table = ctx.table("mfa_values");
    let mut rows = sqlx::query_as::<_, (i32, String, String)>(AssertSqlSafe(format!(
        "SELECT user_id,method,value FROM {table}"
    )))
    .fetch(ctx.mysql_pool()?);
    while let Some((user, method, value)) = rows.try_next().await? {
        let legacy = !value.starts_with(OXSHELF_MFA_V1_PREFIX);
        if legacy {
            report.legacy_rows += 1;
        } else {
            report.v1_rows += 1;
        }
        let readable = encrypter
            .as_ref()
            .zip(u32::try_from(user).ok())
            .is_some_and(|(key, user)| match MfaMethod::parse(&method) {
                Some(MfaMethod::Totp) => key.decrypt_totp(user, &value).is_ok(),
                Some(MfaMethod::BackupCodes) => key.decrypt_backup_codes(user, &value).is_ok(),
                None => false,
            });
        if !readable {
            report.unreadable_rows += 1;
            if legacy {
                report.all_legacy_decryptable = false;
            }
        }
    }
    Ok(report)
}

fn storage_mode(mode: StorageMode) -> &'static str {
    match mode {
        StorageMode::Local => "local",
        StorageMode::LocalSecure => "local_secure",
        StorageMode::LocalSecureRestricted => "local_secure_restricted",
        StorageMode::S3 => "s3",
    }
}

pub(super) async fn run(ctx: &Context<'_>, args: &Args<'_>, console: &mut Console<'_>) -> Result<u8> {
    let apply = args.has("apply");
    if apply && args.has("dry-run") {
        return Err(invalid("--apply and --dry-run are mutually exclusive"));
    }
    if !apply && args.has("rebuild-indexes") {
        return Err(invalid("--rebuild-indexes requires --apply"));
    }
    let prefix = ctx.config.table_prefix().as_str();
    let baseline = baseline(ctx).await?;
    let version = &baseline.version;
    let mfa_report = mfa_audit(ctx, baseline.tables.contains(&format!("{prefix}mfa_values"))).await?;
    if mfa_report.unreadable_rows > 0 {
        writeln!(
            console.err,
            "Warning: {} MFA row(s) could not be verified. Check APP_KEY and investigate before cutover.",
            mfa_report.unreadable_rows
        )?;
    }
    let theme_path = if let Some(path) = args.value("theme-path") {
        Some(ctx.root.join(path))
    } else {
        active_theme_path(ctx.root, ctx.config.get("APP_THEME"))?
    };
    let theme = theme_path
        .as_deref()
        .map(|path| crate::theme_migrate::scan(ctx.root, path));

    if apply {
        apply_baseline(ctx, &baseline).await?;
        if args.has("rebuild-indexes") {
            for index in ["permissions", "references", "search"] {
                rebuild(ctx, index, console.err).await?;
            }
        }
    }

    let (batches, seed) = schema::additive_migrations();
    let present = apply || baseline.tables.contains(&format!("{prefix}oxshelf_migrations"));
    let applied: BTreeSet<String> = if present {
        let ledger = ctx.table("oxshelf_migrations");
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT migration FROM {ledger}")))
            .fetch_all(ctx.mysql_pool()?)
            .await?
            .into_iter()
            .collect()
    } else {
        BTreeSet::new()
    };
    let pending = batches
        .iter()
        .copied()
        .filter(|name| !applied.contains(*name))
        .collect::<Vec<_>>();
    let mut eligible: Vec<(u32, Option<String>)> = Vec::new();
    if !applied.contains(seed)
        && ["permission_role", "role_permissions", "roles"]
            .iter()
            .all(|name| baseline.tables.contains(&format!("{prefix}{name}")))
    {
        let (permissions, pivot, roles) = (
            ctx.table("role_permissions"),
            ctx.table("permission_role"),
            ctx.table("roles"),
        );
        eligible = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT DISTINCT r.id,r.display_name FROM {roles} r JOIN {pivot} p ON p.role_id=r.id
             JOIN {permissions} a ON a.id=p.permission_id WHERE a.name='access-api' ORDER BY r.id"
        )))
        .fetch_all(ctx.mysql_pool()?)
        .await?;
    }
    let eligible = eligible
        .into_iter()
        .map(|(id, name)| serde_json::json!({"id": id, "name": name}))
        .collect::<Vec<_>>();
    let restricted = ctx.config.image_storage() == StorageMode::LocalSecureRestricted;
    let restricted_image_rows: Option<i64> = if restricted
        && baseline.tables.contains(&format!("{prefix}images"))
    {
        let images = ctx.table("images");
        Some(
                sqlx::query_scalar(AssertSqlSafe(format!(
                    "SELECT COUNT(*) FROM {images} WHERE type IN ('gallery','drawio','cover_book','cover_bookshelf')"
                )))
                .fetch_one(ctx.mysql_pool()?)
                .await?,
            )
    } else if restricted {
        None
    } else {
        Some(0)
    };
    let directory_ready =
        oxshelf_core::theming::confined_directory(&ctx.root.join("storage/uploads/images")).is_ok();
    let report = serde_json::json!({
        "mode": if apply { "apply" } else { "dry-run" },
        "engine_version": version, "table_prefix": prefix,
        "baseline": {
            "compatible": baseline.compatible(), "table_count": baseline.baseline_table_count,
            "expected_table_count": schema::table_names().count(), "migration_count": baseline.migration_count,
            "expected_migration_count": schema::migration_names().count(), "ledger_matches": baseline.ledger_matches,
            "external_auth_id_utf8mb4_bin": baseline.binary_collation,
            "required_mcp_collation": baseline.required_mcp_collation,
            "mcp_collation_available": baseline.mcp_collation_available,
        },
        "mfa_values": mfa_report,
        "oxshelf_migrations": { "ledger_present": present, "applied": applied, "pending": pending, "access_mcp_seed_roles": eligible },
        "storage": { "default": ctx.config.get("STORAGE_TYPE").unwrap_or("local"), "images": storage_mode(ctx.config.image_storage()),
            "attachments": storage_mode(ctx.config.attachment_storage()), "restricted_directory_ready": directory_ready,
            "restricted_image_rows": restricted_image_rows },
        "theme_preflight": theme,
    });
    if args.has("json") {
        serde_json::to_writer_pretty(&mut console.out, &report)?;
        writeln!(console.out)?;
    } else {
        writeln!(
            console.out,
            "BookStack upgrade report ({})",
            if apply { "apply" } else { "dry-run, no changes" }
        )?;
        writeln!(console.out, "Database {version}, table prefix {prefix:?}.")?;
        writeln!(
            console.out,
            "Baseline: {} of {} tables, {} of {} migrations. Exact ledger: {}. Binary external IDs: {}.",
            baseline.baseline_table_count,
            schema::table_names().count(),
            baseline.migration_count,
            schema::migration_names().count(),
            baseline.ledger_matches,
            baseline.binary_collation
        )?;
        writeln!(
            console.out,
            "Required MCP collation: {:?}. Available: {}.",
            baseline.required_mcp_collation, baseline.mcp_collation_available
        )?;
        writeln!(
            console.out,
            "MFA: {} legacy, {} v1, {} unreadable. APP_KEY configured: {}. All legacy decryptable: {}.",
            mfa_report.legacy_rows,
            mfa_report.v1_rows,
            mfa_report.unreadable_rows,
            mfa_report.app_key_configured,
            mfa_report.all_legacy_decryptable
        )?;
        writeln!(
            console.out,
            "Additive migrations: {} applied, {} pending. Roles eligible for access-mcp seeding: {eligible:?}.",
            applied.len(),
            pending.len()
        )?;
        writeln!(
            console.out,
            "Storage: images {}, attachments {}. Restricted directory ready: {directory_ready}. Restricted image rows: {restricted_image_rows:?}.",
            storage_mode(ctx.config.image_storage()),
            storage_mode(ctx.config.attachment_storage())
        )?;
        if let Some(theme) = theme {
            writeln!(
                console.out,
                "Theme preflight: {} blocker(s), {} diagnostic(s).",
                theme.blockers,
                theme.diagnostics.len()
            )?;
        }
    }
    Ok(0)
}

#[cfg(test)]
#[path = "../../../oxshelf-core/tests/common/mod.rs"]
mod live_fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use oxshelf_core::config::OxShelfConfig;

    #[tokio::test]
    async fn incompatible_engine_or_collation_never_writes_permission_rows_or_ledger() -> Result<()> {
        live_fixture::live_bookstack(|f| async move {
            let root = tempfile::tempdir()?;
            let users = f.table("users");
            let prefix = users.trim_matches('`').trim_end_matches("users");
            let config = OxShelfConfig::from_pairs([
                ("DB_TABLE_PREFIX", prefix),
                ("APP_URL", "https://wiki.example.test"),
            ])?;
            let pool = oxshelf_core::db::DbPool::from(f.pool.clone());
            let ctx = Context {
                config: &config,
                root: root.path(),
                pool: &pool,
                repo: f.repo.clone(),
            };
            let permissions = f.table("role_permissions");
            let pivot = f.table("permission_role");
            sqlx::query(AssertSqlSafe(format!(
                "INSERT IGNORE INTO {pivot} (role_id,permission_id)
                 SELECT 1,id FROM {permissions} WHERE name='access-api'"
            )))
            .execute(&f.pool)
            .await?;
            let snapshot = || async {
                let rows = sqlx::query_as::<_, (u32, String)>(AssertSqlSafe(format!(
                    "SELECT id,name FROM {permissions} ORDER BY id"
                )))
                .fetch_all(&f.pool)
                .await?;
                let grants = sqlx::query_as::<_, (u32, u32)>(AssertSqlSafe(format!(
                    "SELECT role_id,permission_id FROM {pivot} ORDER BY role_id,permission_id"
                )))
                .fetch_all(&f.pool)
                .await?;
                let ledger: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM information_schema.tables
                     WHERE table_schema=DATABASE() AND table_name=?)",
                )
                .bind(format!("{prefix}oxshelf_migrations"))
                .fetch_one(&f.pool)
                .await?;
                Ok::<_, sqlx::Error>((rows, grants, ledger))
            };
            let before = snapshot().await?;
            assert!(!before.2);
            for missing_collation in [false, true] {
                let mut audit = baseline(&ctx).await?;
                assert!(audit.compatible());
                audit.mcp_collation_available = !missing_collation;
                if !missing_collation {
                    audit.version = "10.5.29-MariaDB".into();
                    audit.required_mcp_collation = None;
                }
                assert!(apply_baseline(&ctx, &audit).await.is_err());
                assert_eq!(snapshot().await?, before);
            }
            Ok(())
        })
        .await
    }
}
