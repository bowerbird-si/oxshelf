use super::{Args, Console, Context, Result, invalid};
use oxshelf_core::{
    db::{DbConn, DbKind, query},
    schema,
};
use serde_json::Value;
use sqlx::AssertSqlSafe;
use std::io::Write;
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
    let repo = oxshelf_core::repository::Repository::new(ctx.pool.clone(), ctx.config.table_prefix().clone());
    let mut tx = repo.begin_domain_transaction().await?;
    let count = query(AssertSqlSafe(format!("DELETE FROM {table}{condition}")))
        .execute(tx.conn())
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
    ("comments", &["html"]),
];

pub(super) async fn update_url(ctx: &Context<'_>, args: &Args<'_>, console: &mut Console<'_>) -> Result<u8> {
    let [old, new] = args.pos.as_slice() else {
        return Err(invalid("provide an old URL and a new URL"));
    };
    for value in [old, new] {
        if !(value.starts_with("https://") || value.starts_with("http://"))
            || value
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '\\'))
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
    let repo = oxshelf_core::repository::Repository::new(ctx.pool.clone(), ctx.config.table_prefix().clone());
    let mut tx = repo.begin_domain_transaction().await?;
    let (canonical_pages, canonical_revisions) =
        repo.rewrite_canonical_docs_urls_on(tx.conn(), old, new).await?;
    let ext_table = ctx.table("oxshelf_page_extensions");
    let rev_docs_table = ctx.table("oxshelf_revision_docs");
    for (name, columns) in URL_COLUMNS {
        let table = ctx.table(name);
        let skip_canonical = match *name {
            "entity_page_data" => format!(
                " AND NOT EXISTS (SELECT 1 FROM {ext_table} ext WHERE ext.page_id={table}.page_id AND ext.doc IS NOT NULL)"
            ),
            "page_revisions" => format!(
                " AND NOT EXISTS (SELECT 1 FROM {rev_docs_table} rdoc WHERE rdoc.revision_id={table}.id AND rdoc.doc IS NOT NULL)"
            ),
            _ => String::new(),
        };
        for col in *columns {
            let q = match ctx.pool.kind() {
                DbKind::MySql | DbKind::MariaDb => '`',
                DbKind::Postgres | DbKind::Sqlite => '"',
            };
            let column = format!("{q}{col}{q}");
            let contains = match ctx.pool.kind() {
                DbKind::MySql | DbKind::MariaDb => {
                    format!("LOCATE(CAST(? AS BINARY),CAST({column} AS BINARY))")
                }
                DbKind::Postgres => format!("POSITION(? IN {column})"),
                DbKind::Sqlite => format!("INSTR({column},?)"),
            };
            let changed = query(AssertSqlSafe(format!(
                "UPDATE {table} SET {column}=REPLACE({column}, ?, ?) WHERE {contains}>0{skip_canonical}"
            )))
            .bind(old)
            .bind(new)
            .bind(old)
            .execute(tx.conn())
            .await?
            .rows_affected();
            changes.push((name, col, changed));
        }
    }
    changes.push((&"oxshelf_page_extensions", &"doc", canonical_pages));
    changes.push((&"oxshelf_revision_docs", &"doc", canonical_revisions));
    let changed = update_settings(ctx, tx.conn(), old, new).await?;
    tx.commit().await?;
    for (table, col, count) in changes {
        writeln!(console.out, "Updated {count} row(s) in {table}.{col}.")?;
    }
    writeln!(console.out, "Updated {changed} setting(s).")?;
    if ctx.config.url(&[])?.as_str().trim_end_matches('/') != new.trim_end_matches('/') {
        writeln!(
            console.err,
            "APP_URL differs from the replacement URL. Update it before serving the site."
        )?;
    }
    Ok(0)
}

async fn update_settings(ctx: &Context<'_>, tx: &mut DbConn, old: &str, new: &str) -> Result<u64> {
    let table = ctx.table("settings");
    let select = format!(
        "SELECT setting_key, value, type FROM {table}
         WHERE (? IS NULL OR setting_key > ?) ORDER BY setting_key LIMIT 100 FOR UPDATE"
    );
    let update_json = format!("UPDATE {table} SET value=? WHERE setting_key=?");
    let update_plain = format!("UPDATE {table} SET value=REPLACE(value, ?, ?) WHERE setting_key=?");
    let mut last = None::<String>;
    let mut changed = 0;
    loop {
        let rows = query(AssertSqlSafe(select.as_str()))
            .bind(last.as_deref())
            .bind(last.as_deref())
            .fetch_all(&mut *tx)
            .await?;
        if rows.is_empty() {
            return Ok(changed);
        }
        for row in rows {
            let key: String = row.try_get(0)?;
            let value: String = row.try_get(1)?;
            let kind: String = row.try_get(2)?;
            match serde_json::from_str::<Value>(&value) {
                Ok(mut json) => {
                    if replace_json_strings(&mut json, old, new) {
                        changed += query(AssertSqlSafe(update_json.as_str()))
                            .bind(serde_json::to_string(&json)?)
                            .bind(&key)
                            .execute(&mut *tx)
                            .await?
                            .rows_affected();
                    }
                }
                Err(_) if kind == "array" => {
                    return Err(invalid("invalid JSON in an array setting; no URLs were updated"));
                }
                Err(_) if value.contains(old) => {
                    changed += query(AssertSqlSafe(update_plain.as_str()))
                        .bind(old)
                        .bind(new)
                        .bind(&key)
                        .execute(&mut *tx)
                        .await?
                        .rows_affected();
                }
                Err(_) => {}
            }
            last = Some(key);
        }
    }
}

fn replace_json_strings(value: &mut Value, old: &str, new: &str) -> bool {
    match value {
        Value::String(value) if old != new && value.contains(old) => {
            *value = value.replace(old, new);
            true
        }
        Value::Array(values) => replace_json_children(values.iter_mut(), old, new),
        Value::Object(values) => replace_json_children(values.values_mut(), old, new),
        _ => false,
    }
}

fn replace_json_children<'a>(values: impl Iterator<Item = &'a mut Value>, old: &str, new: &str) -> bool {
    let mut changed = false;
    for value in values {
        changed |= replace_json_strings(value, old, new);
    }
    changed
}

fn quote(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}

pub(super) async fn encoding_sql(ctx: &Context<'_>, out: &mut (dyn Write + Send)) -> Result<()> {
    let name: String = sqlx::query_scalar("SELECT DATABASE()")
        .fetch_one(ctx.mysql_pool()?)
        .await?;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name FROM information_schema.tables
         WHERE table_schema=DATABASE() AND table_type='BASE TABLE' ORDER BY table_name",
    )
    .fetch_all(ctx.mysql_pool()?)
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
