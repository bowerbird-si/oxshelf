//! Integration coverage against a disposable MySQL or MariaDB database.

use oxshelf_core::{
    models::{EntityKey, EntityType},
    repository::Repository,
    schema::{Baseline, MigrationError, TablePrefix, migrate},
};
use sqlx::{AssertSqlSafe, MySqlPool, mysql::MySqlPoolOptions};
use std::time::{SystemTime, UNIX_EPOCH};

#[tokio::test]
async fn baseline_and_repositories() -> Result<(), Box<dyn std::error::Error>> {
    let Some(url) = std::env::var_os("TEST_MYSQL_URL") else {
        return Ok(());
    };
    let url = url.into_string().map_err(|_| "TEST_MYSQL_URL is not UTF-8")?;
    let pool = MySqlPoolOptions::new().max_connections(2).connect(&url).await?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let prefix = TablePrefix::new(&format!("ox{nanos:x}_"))?;
    let result = check(&pool, &prefix).await;
    cleanup(&pool, &prefix).await?;
    result
}

async fn check(pool: &MySqlPool, prefix: &TablePrefix) -> Result<(), Box<dyn std::error::Error>> {
    let p = prefix.as_str();
    assert_eq!(migrate(pool, prefix).await?, Baseline::Installed);
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND LEFT(TABLE_NAME, CHAR_LENGTH(?)) = ?",
    ).bind(p).bind(p).fetch_one(pool).await?;
    assert_eq!(count, 41);
    let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM `{p}migrations`")))
        .fetch_one(pool)
        .await?;
    assert_eq!(count, 103);
    let primary_key: String = sqlx::query_scalar(
        "SELECT GROUP_CONCAT(COLUMN_NAME ORDER BY ORDINAL_POSITION)
         FROM information_schema.KEY_COLUMN_USAGE
         WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND CONSTRAINT_NAME = 'PRIMARY'",
    )
    .bind(format!("{p}joint_permissions"))
    .fetch_one(pool)
    .await?;
    assert_eq!(primary_key, "role_id,entity_type,entity_id");
    let collation: String = sqlx::query_scalar(
        "SELECT COLLATION_NAME FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = 'external_auth_id'",
    )
    .bind(format!("{p}users"))
    .fetch_one(pool)
    .await?;
    assert_eq!(collation, "utf8mb4_bin");

    let repo = Repository::new(pool.clone(), prefix.clone());
    let instance = repo
        .setting("instance-id")
        .await?
        .ok_or("instance id not seeded")?;
    assert_eq!(instance.value.len(), 36);
    assert_eq!(
        repo.role(1).await?.ok_or("admin role not seeded")?.system_name,
        "admin"
    );
    assert!(repo.user(1).await?.is_some());

    for query in [
        format!(
            "INSERT INTO `{p}entities` (id, type, name, slug) VALUES (7, 'book', 'Atlas', 'atlas'), (7, 'page', 'Map', 'map')"
        ),
        format!(
            "INSERT INTO `{p}entity_container_data` (entity_id, entity_type, description, description_html) VALUES (7, 'book', 'A book', '<p>A book</p>')"
        ),
        format!(
            "INSERT INTO `{p}entity_page_data` (page_id, draft, template, revision_count, editor, html, text, markdown) VALUES (7, 0, 0, 0, 'wysiwyg', '<p>Map</p>', 'Map', '')"
        ),
        format!(
            "INSERT INTO `{p}joint_permissions` (role_id, entity_type, entity_id, status) VALUES (1, 'book', 7, 1), (1, 'page', 7, 2)"
        ),
        format!(
            "INSERT INTO `{p}search_terms` (term, entity_type, entity_id, score) VALUES ('atlas', 'book', 7, 10), ('map', 'page', 7, 20)"
        ),
    ] {
        sqlx::query(AssertSqlSafe(query)).execute(pool).await?;
    }

    assert_eq!(repo.book(7).await?.ok_or("book missing")?.entity.name, "Atlas");
    assert_eq!(repo.page(7).await?.ok_or("page missing")?.text, "Map");
    assert!(repo.chapter(7).await?.is_none());
    let page = EntityKey::new(7, EntityType::Page);
    assert_eq!(
        repo.joint_permission(1, page)
            .await?
            .ok_or("permission missing")?
            .status,
        2
    );
    assert_eq!(repo.search_terms(page).await?[0].term, "map");
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE `{p}entities` SET deleted_at = CURRENT_TIMESTAMP WHERE id = 7 AND type = 'page'",
    )))
    .execute(pool)
    .await?;
    assert!(repo.page(7).await?.is_none());
    assert!(repo.entity(page).await?.is_none());

    assert_eq!(migrate(pool, prefix).await?, Baseline::Existing);
    assert_eq!(
        repo.setting("instance-id")
            .await?
            .ok_or("instance id missing")?
            .value,
        instance.value
    );
    assert!(repo.book(7).await?.is_some());
    sqlx::query(AssertSqlSafe(format!("DELETE FROM `{p}migrations` WHERE id = 1")))
        .execute(pool)
        .await?;
    assert!(matches!(
        migrate(pool, prefix).await,
        Err(MigrationError::Incompatible)
    ));
    Ok(())
}

async fn cleanup(pool: &MySqlPool, prefix: &TablePrefix) -> sqlx::Result<()> {
    let mut conn = pool.acquire().await?;
    conn.close_on_drop();
    let p = prefix.as_str();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND LEFT(TABLE_NAME, CHAR_LENGTH(?)) = ?",
    ).bind(p).bind(p).fetch_all(&mut *conn).await?;
    sqlx::query("SET FOREIGN_KEY_CHECKS = 0")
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
