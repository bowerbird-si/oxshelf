use std::{env, io};

use oxshelf_core::{
    db::{DbBackend, DbKind, DbPool, Sql},
    schema::TablePrefix,
};
use sqlx::AssertSqlSafe;
use url::Url;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

enum Cleanup {
    Namespace(String),
    PrefixedTables(String),
}

pub(crate) struct Namespace {
    pub(crate) kind: DbKind,
    pub(crate) url: Url,
    cleanup: Option<(DbPool, Cleanup)>,
    _temp: Option<tempfile::TempDir>,
}

impl Namespace {
    pub(crate) async fn create(kind: DbKind) -> TestResult<Self> {
        Self::create_inner(kind, false).await
    }

    #[allow(dead_code, reason = "Some suites always use an isolated database.")]
    pub(crate) async fn create_with_prefix(kind: DbKind) -> TestResult<Self> {
        if env::var_os("TEST_MYSQL_SHARED_DATABASE").is_some() {
            Self::create_inner(kind, true).await
        } else {
            Self::create(kind).await
        }
    }

    async fn create_inner(kind: DbKind, shared: bool) -> TestResult<Self> {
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
        // A shared test server can grant access to one disposable database only.
        if shared && matches!(kind, DbKind::MySql | DbKind::MariaDb) {
            let suffix = ulid::Ulid::new().to_string().to_ascii_lowercase();
            return Ok(Self {
                kind,
                url,
                cleanup: Some((pool, Cleanup::PrefixedTables(format!("ox{}_", &suffix[16..])))),
                _temp: None,
            });
        }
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
            cleanup: Some((pool, Cleanup::Namespace(drop))),
            _temp: None,
        })
    }

    #[allow(dead_code, reason = "Some suites always use an isolated database.")]
    pub(crate) fn prefix(&self, default: &str) -> TestResult<TablePrefix> {
        let prefix = match &self.cleanup {
            Some((_, Cleanup::PrefixedTables(prefix))) => prefix,
            _ => default,
        };
        Ok(TablePrefix::new(prefix)?)
    }

    pub(crate) async fn clean(self) -> TestResult {
        if let Some((pool, cleanup)) = self.cleanup {
            let result = match cleanup {
                Cleanup::PrefixedTables(prefix) => clean_shared(&pool, &prefix).await,
                Cleanup::Namespace(sql) => pool
                    .acquire()
                    .await?
                    .execute(Sql::new(AssertSqlSafe(sql)))
                    .await
                    .map(|_| ()),
            };
            close(&pool).await;
            result?;
        }
        Ok(())
    }
}

async fn clean_shared(pool: &DbPool, prefix: &str) -> sqlx::Result<()> {
    let mut db = pool.acquire().await?;
    let rows = db
        .fetch_all(
            Sql::new(
                "SELECT table_name FROM information_schema.tables
         WHERE table_schema=DATABASE() AND table_type='BASE TABLE' AND LEFT(table_name,CHAR_LENGTH(?))=?",
            )
            .bind(prefix)
            .bind(prefix),
        )
        .await?;
    let tables = rows
        .iter()
        .map(|row| {
            row.text(0)
                .map(|name| TablePrefix::default().quoted_table(pool.kind(), name))
        })
        .collect::<sqlx::Result<Vec<_>>>()?;
    if tables.is_empty() {
        return Ok(());
    }
    db.execute(Sql::new("SET FOREIGN_KEY_CHECKS=0")).await?;
    let dropped = db
        .execute(Sql::new(AssertSqlSafe(format!(
            "DROP TABLE {}",
            tables.join(", ")
        ))))
        .await;
    db.execute(Sql::new("SET FOREIGN_KEY_CHECKS=1")).await?;
    dropped.map(|_| ())
}

pub(crate) async fn close(pool: &DbPool) {
    match pool.backend() {
        DbBackend::MySql(p) | DbBackend::MariaDb(p) => p.close().await,
        DbBackend::Postgres(p) => p.close().await,
        DbBackend::Sqlite(p) => p.close().await,
    }
}
