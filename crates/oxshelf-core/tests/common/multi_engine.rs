use std::{env, io};

use oxshelf_core::db::{DbBackend, DbKind, DbPool, Sql};
use sqlx::AssertSqlSafe;
use url::Url;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(crate) struct Namespace {
    pub(crate) kind: DbKind,
    pub(crate) url: Url,
    cleanup: Option<(DbPool, String)>,
    _temp: Option<tempfile::TempDir>,
}

impl Namespace {
    pub(crate) async fn create(kind: DbKind) -> TestResult<Self> {
        let key = match kind {
            DbKind::MySql => "TEST_MYSQL_URL",
            DbKind::MariaDb => "TEST_MARIADB_URL",
            DbKind::Postgres => "TEST_POSTGRES_URL",
            DbKind::Sqlite => {
                let temp = tempfile::tempdir()?;
                let url = Url::parse(&format!(
                    "sqlite://{}/wiki.sqlite?mode=rwc",
                    temp.path().display()
                ))?;
                return Ok(Self {
                    kind,
                    url,
                    cleanup: None,
                    _temp: Some(temp),
                });
            }
        };
        let mut url =
            Url::parse(&env::var(key).map_err(|_| io::Error::other(format!("{key} is required")))?)?;
        let pool = DbPool::connect(kind, url.as_str(), 2).await?;
        let namespace = format!("oxv2_{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
        let (create, drop) = if kind == DbKind::Postgres {
            url.query_pairs_mut()
                .append_pair("options[search_path]", &namespace);
            (
                format!("CREATE SCHEMA {namespace}"),
                format!("DROP SCHEMA {namespace} CASCADE"),
            )
        } else {
            url.set_path(&format!("/{namespace}"));
            (
                format!("CREATE DATABASE {namespace}"),
                format!("DROP DATABASE {namespace}"),
            )
        };
        pool.acquire()
            .await?
            .execute(Sql::new(AssertSqlSafe(create)))
            .await?;
        Ok(Self {
            kind,
            url,
            cleanup: Some((pool, drop)),
            _temp: None,
        })
    }

    pub(crate) async fn clean(self) -> TestResult {
        if let Some((pool, sql)) = self.cleanup {
            let result = pool.acquire().await?.execute(Sql::new(AssertSqlSafe(sql))).await;
            close(&pool).await;
            result?;
        }
        Ok(())
    }
}

pub(crate) async fn close(pool: &DbPool) {
    match pool.backend() {
        DbBackend::MySql(p) | DbBackend::MariaDb(p) => p.close().await,
        DbBackend::Postgres(p) => p.close().await,
        DbBackend::Sqlite(p) => p.close().await,
    }
}
