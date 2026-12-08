#[path = "cleanup.rs"]
mod cleanup;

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
    pub async fn connect(url: &str, prefix: TablePrefix) -> Result<Self> {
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
            .connect(url)
            .await?;
        let repo = Repository::new(pool.clone(), prefix.clone());
        Ok(Self { pool, repo, prefix })
    }

    pub async fn install(&self) -> Result {
        if let Err(err) = migrate(&self.pool, &self.prefix).await {
            self.cleanup().await?;
            return Err(err.into());
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub async fn install_oxshelf(&self) -> Result {
        oxshelf_core::schema::migrate_oxshelf(&self.pool, &self.prefix).await?;
        Ok(())
    }

    pub fn table(&self, name: &'static str) -> String {
        format!("`{}{name}`", self.prefix.as_str())
    }

    pub async fn cleanup(&self) -> Result {
        cleanup::cleanup(&self.pool, &self.prefix).await?;
        Ok(())
    }
}
