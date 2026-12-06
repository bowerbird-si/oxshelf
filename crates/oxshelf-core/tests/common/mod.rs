mod mysql;

use oxshelf_core::{
    repository::Repository,
    schema::{TablePrefix, migrate},
};
use sqlx::{MySqlPool, mysql::MySqlPoolOptions};

pub type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub struct Fixture {
    pub pool: MySqlPool,
    pub repo: Repository,
    prefix: TablePrefix,
}

impl Fixture {
    pub async fn open() -> Result<Option<Self>> {
        let Some(url) = mysql::test_url()? else {
            return Ok(None);
        };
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
        let prefix = mysql::unique_prefix()?;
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
        mysql::cleanup(&self.pool, &self.prefix).await?;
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
