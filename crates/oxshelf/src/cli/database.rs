use super::{Args, Console, Context, Result, invalid};
use oxshelf_core::schema;
use sqlx::AssertSqlSafe;
use std::{fmt::Write as _, io::Write};
use url::Url;

pub(super) async fn clear(
    ctx: &Context<'_>,
    command: &str,
    all: bool,
    out: &mut (dyn Write + Send),
) -> Result<()> {
    let (name, condition) = match command {
        "bookstack:clear-activity" => ("activities", ""),
        "bookstack:clear-views" => ("views", ""),
        "bookstack:clear-revisions" if all => ("page_revisions", " WHERE type IN ('version','update_draft')"),
        "bookstack:clear-revisions" => ("page_revisions", " WHERE type='version'"),
        _ => return Err(invalid("unknown clear operation")),
    };
    let table = ctx.table(name);
    let mut tx = ctx.pool.begin().await?;
    let count = sqlx::query(AssertSqlSafe(format!("DELETE FROM {table}{condition}")))
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    writeln!(out, "Removed {count} row(s) from {name}.")?;
    Ok(())
}

const URL_COLUMNS: &[(&str, &[&str])] = &[
    ("attachments", &["path"]),
    ("entity_page_data", &["html", "text", "markdown"]),
    ("entity_container_data", &["description_html"]),
    ("page_revisions", &["html", "text", "markdown"]),
    ("images", &["url"]),
    ("settings", &["value"]),
    ("comments", &["html"]),
];

pub(super) async fn update_url(ctx: &Context<'_>, args: &Args<'_>, console: &mut Console<'_>) -> Result<u8> {
    let [old, new] = args.pos.as_slice() else {
        return Err(invalid("provide an old URL and a new URL"));
    };
    for value in [old, new] {
        if !(value.starts_with("https://") || value.starts_with("http://"))
            || value.chars().any(|c| c.is_control() || c.is_whitespace())
            || Url::parse(value).is_err()
        {
            return Err(invalid(
                "both arguments must be full URLs beginning with http:// or https://",
            ));
        }
    }
    if !console.confirm(args, "Replace the old URL throughout this database? [y/N]")?
        || !console.confirm(args, "Have you made a database backup? [y/N]")?
    {
        return Ok(1);
    }
    let mut changes = Vec::new();
    let mut tx = ctx.pool.begin().await?;
    for (name, columns) in URL_COLUMNS {
        let table = ctx.table(name);
        for col in *columns {
            let changed = sqlx::query(AssertSqlSafe(format!(
                "UPDATE {table} SET `{col}`=REPLACE(`{col}`, ?, ?) WHERE LOCATE(CAST(? AS BINARY), CAST(`{col}` AS BINARY)) > 0"
            )))
            .bind(old)
            .bind(new)
            .bind(old)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            changes.push((name, col, changed));
        }
    }
    let table = ctx.table("settings");
    let old_json = php_json_fragment(old)?;
    let new_json = php_json_fragment(new)?;
    let changed = sqlx::query(AssertSqlSafe(format!(
        "UPDATE {table} SET value=REPLACE(value, ?, ?) WHERE LOCATE(CAST(? AS BINARY), CAST(value AS BINARY)) > 0"
    )))
    .bind(&old_json)
    .bind(new_json)
    .bind(&old_json)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    for (table, col, count) in changes {
        writeln!(console.out, "Updated {count} row(s) in {table}.{col}.")?;
    }
    writeln!(console.out, "Updated {changed} JSON-escaped setting(s).")?;
    if ctx.config.url(&[])?.as_str().trim_end_matches('/') != new.trim_end_matches('/') {
        writeln!(
            console.err,
            "APP_URL differs from the replacement URL. Update it before serving the site."
        )?;
    }
    Ok(0)
}

fn php_json_fragment(value: &str) -> Result<String> {
    let encoded = serde_json::to_string(value)?;
    let mut output = String::new();
    for unit in encoded
        .strip_prefix('"')
        .and_then(|body| body.strip_suffix('"'))
        .unwrap_or_default()
        .encode_utf16()
    {
        match unit {
            47 => output.push_str("\\/"),
            0..=127 => output.push(char::from(unit as u8)),
            _ => write!(output, "\\u{unit:04x}")?,
        }
    }
    Ok(output)
}

fn quote(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}

pub(super) async fn encoding_sql(ctx: &Context<'_>, out: &mut (dyn Write + Send)) -> Result<()> {
    let name: String = sqlx::query_scalar("SELECT DATABASE()")
        .fetch_one(ctx.pool)
        .await?;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name FROM information_schema.tables
         WHERE table_schema=DATABASE() AND table_type='BASE TABLE' ORDER BY table_name",
    )
    .fetch_all(ctx.pool)
    .await?;
    let database = quote(&name);
    let prefix = ctx.config.table_prefix().as_str();
    let baseline: std::collections::BTreeSet<_> = schema::table_names().collect();
    writeln!(
        out,
        "ALTER DATABASE {database} CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;\nUSE {database};"
    )?;
    for name in tables {
        let Some(unprefixed) = name.strip_prefix(prefix) else {
            continue;
        };
        if !baseline.contains(unprefixed) {
            continue;
        }
        let table = quote(&name);
        writeln!(
            out,
            "ALTER TABLE {table} CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;"
        )?;
        if unprefixed == "users" {
            writeln!(
                out,
                "ALTER TABLE {table} MODIFY COLUMN external_auth_id varchar(191) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL DEFAULT '';"
            )?;
        }
    }
    Ok(())
}
