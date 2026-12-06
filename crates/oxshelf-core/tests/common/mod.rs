use std::time::{SystemTime, UNIX_EPOCH};

use oxshelf_core::{
    repository::Repository,
    schema::{TablePrefix, migrate},
};
use sqlx::{AssertSqlSafe, MySqlPool, mysql::MySqlPoolOptions};

pub type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub struct Fixture {
    pub pool: MySqlPool,
    pub repo: Repository,
    prefix: TablePrefix,
}

impl Fixture {
    pub async fn open() -> Result<Option<Self>> {
        let Some(url) = std::env::var_os("TEST_MYSQL_URL") else {
            if std::env::var_os("OXSHELF_REQUIRE_MYSQL_TESTS").as_deref() == Some("1".as_ref()) {
                return Err("TEST_MYSQL_URL is required when OXSHELF_REQUIRE_MYSQL_TESTS=1".into());
            }
            return Ok(None);
        };
        let url = url.into_string().map_err(|_| "TEST_MYSQL_URL is not UTF-8")?;
        let pool = MySqlPoolOptions::new()
            .max_connections(2)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query("SET SESSION sql_mode=?")
                        .bind("STRICT_TRANS_TABLES,ONLY_FULL_GROUP_BY,NO_ENGINE_SUBSTITUTION")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect(&url)
            .await?;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let prefix = TablePrefix::new(&format!("qa{nanos:x}_"))?;
        let repo = Repository::new(pool.clone(), prefix.clone());
        let this = Self { pool, repo, prefix };
        if let Err(err) = migrate(&this.pool, &this.prefix).await {
            this.cleanup().await?;
            return Err(err.into());
        }
        Ok(Some(this))
    }

    pub fn table(&self, name: &'static str) -> String {
        format!("`{}{name}`", self.prefix.as_str())
    }

    pub async fn cleanup(&self) -> Result {
        let mut conn = self.pool.acquire().await?;
        conn.close_on_drop();
        let p = self.prefix.as_str();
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
}

pub async fn live<T, Fut>(test: T) -> Result
where
    T: FnOnce(std::sync::Arc<Fixture>) -> Fut,
    Fut: std::future::Future<Output = Result> + Send + 'static,
{
    let Some(fixture) = Fixture::open().await? else {
        return Ok(());
    };
    let fixture = std::sync::Arc::new(fixture);
    // A panic in an assertion must still drop this fixture's tables.
    let result = tokio::spawn(test(fixture.clone())).await;
    fixture.cleanup().await?;
    result?
}
