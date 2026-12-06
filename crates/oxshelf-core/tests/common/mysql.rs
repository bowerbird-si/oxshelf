use std::sync::atomic::{AtomicU64, Ordering};

use oxshelf_core::schema::TablePrefix;
use sqlx::{AssertSqlSafe, MySqlPool};

pub(super) type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(super) fn test_url() -> Result<Option<String>> {
    let Some(url) = std::env::var_os("TEST_MYSQL_URL") else {
        if std::env::var_os("OXSHELF_REQUIRE_MYSQL_TESTS").as_deref() == Some("1".as_ref()) {
            return Err("TEST_MYSQL_URL is required when OXSHELF_REQUIRE_MYSQL_TESTS=1".into());
        }
        return Ok(None);
    };
    Ok(Some(
        url.into_string().map_err(|_| "TEST_MYSQL_URL is not UTF-8")?,
    ))
}

pub(super) fn unique_prefix() -> Result<TablePrefix> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    // Fixed widths plus the trailing '_' keep namespaces disjoint. The sequence
    // separates threads, the PID separates live processes, and the nonce guards
    // against reusing a namespace after a process exits without cleaning up.
    let sequence = u32::try_from(NEXT.fetch_add(1, Ordering::Relaxed))?;
    let pid = std::process::id();
    let nonce = rand::random::<u32>();
    let prefix = format!("q{pid:08x}{sequence:08x}{nonce:08x}_");
    Ok(TablePrefix::new(&prefix)?)
}

pub(super) async fn cleanup(pool: &MySqlPool, prefix: &TablePrefix) -> sqlx::Result<()> {
    let mut conn = pool.acquire().await?;
    conn.close_on_drop();
    let p = prefix.as_str();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA=DATABASE() AND LEFT(TABLE_NAME, CHAR_LENGTH(?))=?",
    ).bind(p).bind(p).fetch_all(&mut *conn).await?;
    sqlx::query("SET FOREIGN_KEY_CHECKS=0")
        .execute(&mut *conn)
        .await?;
    for table in tables {
        if table.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            sqlx::query(AssertSqlSafe(format!("DROP TABLE `{table}`")))
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}
