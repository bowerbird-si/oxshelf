use oxshelf_core::schema::TablePrefix;
use sqlx::{AssertSqlSafe, MySqlPool};

pub(super) async fn cleanup(pool: &MySqlPool, prefix: &TablePrefix) -> sqlx::Result<()> {
    let mut conn = pool.acquire().await?;
    conn.close_on_drop();
    let p = prefix.as_str();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA=DATABASE() AND TABLE_TYPE='BASE TABLE' AND CAST(LEFT(TABLE_NAME, CHAR_LENGTH(?)) AS BINARY)=CAST(? AS BINARY)",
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
