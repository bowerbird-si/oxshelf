//! Live Wave 1B slice. Server tests require their TEST_*_URL (missing is a failure).
//! Every test creates and removes an isolated namespace. Run the full matrix with
//! `cargo test -p oxshelf-core --test multi_db -- --include-ignored`.

use std::{
    env, io,
    panic::{AssertUnwindSafe, resume_unwind},
};

use futures_util::FutureExt;
use oxshelf_core::{
    DomainError,
    db::{DbBackend, DbConn, DbKind, DbPool, DbRow, JobLease, PageContent, Sql},
    schema::{self, Baseline, TablePrefix},
};
use sqlx::AssertSqlSafe;
use tokio::sync::Barrier;
use url::Url;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

enum Case {
    Install,
    Identity,
    Page,
    Code,
    Jobs,
}

struct Namespace {
    kind: DbKind,
    url: Url,
    cleanup: Option<(DbPool, String)>,
    _temp: Option<tempfile::TempDir>,
}

impl Namespace {
    async fn create(kind: DbKind) -> TestResult<Self> {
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

    async fn run(&self, case: Case) -> TestResult {
        // Independent pools guarantee that contenders never borrow the same physical
        // connection, even if the operations complete in the same scheduler tick.
        let first = DbPool::connect(self.kind, self.url.as_str(), 4).await?;
        let second = DbPool::connect(self.kind, self.url.as_str(), 4).await?;
        let result = AssertUnwindSafe(async {
            let prefix = TablePrefix::new("oxv2_")?;
            if !matches!(case, Case::Install) {
                assert_eq!(schema::migrate_db(&first, &prefix).await?, Baseline::Installed);
            }
            match case {
                Case::Install => installation(&first, &second, &prefix).await,
                Case::Identity => exact_identity(&first, &prefix).await,
                Case::Page => page_writers(&first, &second, &prefix).await,
                Case::Code => code_consumers(&first, &second, &prefix).await,
                Case::Jobs => job_workers(&first, &second, &prefix).await,
            }
        })
        .catch_unwind()
        .await;
        close(&first).await;
        close(&second).await;
        result.unwrap_or_else(|panic| resume_unwind(panic))
    }

    async fn clean(self) -> TestResult {
        if let Some((pool, sql)) = self.cleanup {
            let result = pool.acquire().await?.execute(Sql::new(AssertSqlSafe(sql))).await;
            close(&pool).await;
            result?;
        }
        Ok(())
    }
}

async fn close(pool: &DbPool) {
    match pool.backend() {
        DbBackend::MySql(p) | DbBackend::MariaDb(p) => p.close().await,
        DbBackend::Postgres(p) => p.close().await,
        DbBackend::Sqlite(p) => p.close().await,
    }
}

async fn run(kind: DbKind, case: Case) -> TestResult {
    let isolated = Namespace::create(kind).await?;
    let result = AssertUnwindSafe(isolated.run(case)).catch_unwind().await;
    let cleanup = isolated.clean().await;
    result.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleanup
}

fn sql(query: String) -> Sql<'static> {
    Sql::new(AssertSqlSafe(query))
}

async fn row(conn: &mut DbConn, query: Sql<'_>) -> TestResult<DbRow> {
    Ok(conn
        .fetch_optional(query)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?)
}

async fn installation(first: &DbPool, second: &DbPool, prefix: &TablePrefix) -> TestResult {
    let kind = first.kind();
    let mut db = first.acquire().await?;
    let version = if kind == DbKind::Sqlite {
        "SELECT sqlite_version()"
    } else {
        "SELECT version()"
    };
    let version = row(&mut db, Sql::new(version)).await?;
    println!("{kind:?}: {}", version.text(0)?);
    if kind == DbKind::Postgres {
        let installed = row(
            &mut db,
            Sql::new("SELECT COUNT(*) FROM pg_extension WHERE extname <> 'plpgsql'"),
        )
        .await?;
        assert_eq!(installed.integer(0)?, 0, "test requires plain PostgreSQL");
    }
    if kind == DbKind::Sqlite {
        // Hold four physical connections at once, not four checkouts of the same handle.
        let mut extra = Vec::new();
        for _ in 0..3 {
            extra.push(first.acquire().await?);
        }
        for conn in std::iter::once(&mut db).chain(extra.iter_mut()) {
            assert_eq!(row(conn, Sql::new("PRAGMA journal_mode")).await?.text(0)?, "wal");
            for (pragma, expected) in [
                ("PRAGMA foreign_keys", 1),
                ("PRAGMA busy_timeout", 5000),
                ("PRAGMA synchronous", 1),
            ] {
                assert_eq!(row(conn, Sql::new(pragma)).await?.integer(0)?, expected);
            }
        }
    }
    drop(db);
    assert_eq!(schema::migrate_db(first, prefix).await?, Baseline::Installed);
    let mut db = first.acquire().await?;
    for name in schema::table_names() {
        let name = prefix.quoted_table(kind, name);
        db.execute(sql(format!("SELECT 1 FROM {name} WHERE 1=0"))).await?;
    }
    let table = |name| prefix.quoted_table(kind, name);
    let ledger = table("migrations");
    assert_eq!(
        row(&mut db, sql(format!("SELECT COUNT(*) FROM {ledger}")))
            .await?
            .integer(0)?,
        i64::try_from(schema::migration_names().count())?,
    );
    let ledger = table("oxshelf_migrations");
    let (batches, _) = schema::additive_migrations();
    let ledger_sql = format!("SELECT migration FROM {ledger} ORDER BY migration");
    let applied = db.fetch_all(sql(ledger_sql.clone())).await?;
    assert_eq!(applied.len(), batches.len());
    for name in batches {
        assert!(
            applied
                .iter()
                .any(|r| r.text(0).is_ok_and(|value| value == *name))
        );
    }
    let settings = table("settings");
    let config = format!("SELECT value FROM {settings} WHERE setting_key='instance-id'");
    assert_eq!(row(&mut db, sql(config.clone())).await?.text(0)?.len(), 36);
    db.execute(sql(format!(
        "UPDATE {settings} SET value='preserve me' WHERE setting_key='instance-id'"
    )))
    .await?;
    let permissions = table("role_permissions");
    let mcp_id = row(
        &mut db,
        sql(format!("SELECT id FROM {permissions} WHERE name='access-mcp'")),
    )
    .await?
    .integer(0)?;
    assert!(mcp_id > 80, "explicit seed IDs must advance the sequence");
    let pivot = table("permission_role");
    assert_eq!(
        db.execute(sql(format!("DELETE FROM {pivot} WHERE permission_id=?")).bind(mcp_id))
            .await?,
        1
    );
    let (a, b) = tokio::try_join!(
        schema::migrate_db(first, prefix),
        schema::migrate_db(second, prefix)
    )?;
    assert_eq!((a, b), (Baseline::Existing, Baseline::Existing));
    assert_eq!(row(&mut db, sql(config)).await?.text(0)?, "preserve me");
    assert_eq!(
        row(
            &mut db,
            sql(format!("SELECT COUNT(*) FROM {pivot} WHERE permission_id=?")).bind(mcp_id)
        )
        .await?
        .integer(0)?,
        0
    );
    assert_eq!(db.fetch_all(sql(ledger_sql)).await?.len(), applied.len());
    Ok(())
}

async fn exact_identity(pool: &DbPool, prefix: &TablePrefix) -> TestResult {
    let mut db = pool.acquire().await?;
    for (id, name) in [("client1", "tok"), ("client2", "tok "), ("client3", "Tok")] {
        insert_client(&mut db, prefix, id, name).await?;
        assert_eq!(pool.oauth_client_id(prefix, name).await?.as_deref(), Some(id));
    }
    for (id, name) in [("client1", "tok"), ("client2", "tok "), ("client3", "Tok")] {
        assert_eq!(pool.oauth_client_id(prefix, name).await?.as_deref(), Some(id));
    }
    for absent in ["TOK", "tok  ", "Tok "] {
        assert_eq!(pool.oauth_client_id(prefix, absent).await?, None);
    }
    assert!(insert_client(&mut db, prefix, "duplicate", "tok").await.is_err());
    Ok(())
}

async fn insert_client(db: &mut DbConn, prefix: &TablePrefix, id: &str, name: &str) -> sqlx::Result<()> {
    let table = prefix.quoted_table(db.kind(), "mcp_oauth_clients");
    db.execute(sql(format!(
        "INSERT INTO {table}(id,client_id,registration,redirect_uris,family) VALUES (?,?,'metadata','[]','unknown')"
    )).bind(id).bind(name)).await?;
    Ok(())
}

async fn page_writers(first: &DbPool, second: &DbPool, prefix: &TablePrefix) -> TestResult {
    let kind = first.kind();
    let table = |name| prefix.quoted_table(kind, name);
    let entities = table("entities");
    let pages = table("entity_page_data");
    let revisions = table("page_revisions");
    let mut db = first.acquire().await?;
    db.execute(sql(format!(
        "INSERT INTO {entities}(id,type,name,slug) VALUES (10,'book','Book','bk'),(10,'page','Page','pg')"
    )))
    .await?;
    db.execute(sql(format!(
        "UPDATE {entities} SET book_id=10 WHERE id=10 AND type='page'"
    )))
    .await?;
    db.execute(sql(format!(
        "INSERT INTO {pages}(page_id,draft,template,revision_count,editor,html,text,markdown)
         VALUES (10,FALSE,FALSE,0,'markdown','','','')"
    )))
    .await?;

    if kind == DbKind::Sqlite {
        let mut tx = first.begin_write().await?;
        assert_eq!(tx.allocate_sqlite_entity_id(prefix).await?, 11);
        assert_eq!(tx.allocate_sqlite_entity_id(prefix).await?, 12);
        tx.rollback().await?;
    }
    let barrier = Barrier::new(2);
    let write = async |pool: &DbPool, text: &str| -> TestResult<u32> {
        barrier.wait().await;
        let content = PageContent {
            html: text,
            text,
            markdown: text,
        };
        match pool.update_page_as_admin(prefix, 1, 10, 0, &content).await {
            Ok(revision) => {
                assert_eq!(revision, 1);
                Ok(revision)
            }
            Err(DomainError::RevisionConflict {
                expected: 0,
                actual: 1,
                ..
            }) => Ok(pool.update_page_as_admin(prefix, 1, 10, 1, &content).await?),
            Err(e) => Err(e.into()),
        }
    };
    let (a, b) = tokio::join!(write(first, "one"), write(second, "two"));
    let (a, b) = (a?, b?);
    assert!((a == 1 && b == 2) || (a == 2 && b == 1));
    let blocked = PageContent {
        html: "blocked",
        text: "blocked",
        markdown: "blocked",
    };
    assert!(matches!(
        first.update_page_as_admin(prefix, 2, 10, 2, &blocked).await,
        Err(DomainError::Forbidden)
    ));
    let result = row(
        &mut db,
        sql(format!(
            "SELECT revision_count,html,text,markdown FROM {pages} WHERE page_id=10"
        )),
    )
    .await?;
    assert_eq!(result.integer(0)?, 2);
    let (first_text, last_text) = if a == 1 { ("one", "two") } else { ("two", "one") };
    for column in 1..=3 {
        assert_eq!(result.text(column)?, last_text);
    }
    let history = db.fetch_all(sql(format!(
        "SELECT revision_number,markdown,book_slug FROM {revisions} WHERE page_id=10 ORDER BY revision_number"
    ))).await?;
    assert_eq!(history.len(), 2);
    for (revision, content, row) in [(1, first_text, &history[0]), (2, last_text, &history[1])] {
        assert_eq!(row.integer(0)?, revision);
        assert_eq!(row.text(1)?, content);
        assert_eq!(row.text(2)?, "bk");
    }
    Ok(())
}

async fn code_consumers(first: &DbPool, second: &DbPool, prefix: &TablePrefix) -> TestResult {
    let kind = first.kind();
    let grants = prefix.quoted_table(kind, "mcp_grants");
    let codes = prefix.quoted_table(kind, "mcp_authorization_codes");
    let mut db = first.acquire().await?;
    insert_client(&mut db, prefix, "client", "https://example.test/metadata").await?;
    db.execute(sql(format!(
        "INSERT INTO {grants}(id,mcp_oauth_client_id,user_id,scopes,family) VALUES ('grant','client',1,'[]','unknown')"
    ))).await?;
    let seed = |expires| {
        format!(
            "INSERT INTO {codes}(code_hash,mcp_grant_id,redirect_uri,code_challenge,scopes,expires_at)
         VALUES (?,'grant','https://example.test/callback','challenge','[]','{expires}')"
        )
    };
    for n in 0..10 {
        let digest = format!("{n:064x}");
        db.execute(sql(seed("2037-01-01 00:00:00")).bind(digest.as_str()))
            .await?;
        let barrier = Barrier::new(2);
        let consume = async |pool: &DbPool| -> TestResult<bool> {
            barrier.wait().await;
            let mut tx = pool.begin_write().await?;
            let won = tx.consume_oauth_code(prefix, &digest).await?;
            tx.commit().await?;
            Ok(won)
        };
        let (a, b) = tokio::join!(consume(first), consume(second));
        assert_ne!(a?, b?, "round {n} must have exactly one winner");
    }
    let used = row(
        &mut db,
        sql(format!("SELECT COUNT(*) FROM {codes} WHERE used_at IS NOT NULL")),
    )
    .await?;
    assert_eq!(used.integer(0)?, 10);
    let digest = "f".repeat(64);
    db.execute(sql(seed("2001-01-01 00:00:00")).bind(digest.as_str()))
        .await?;
    let mut tx = first.begin_write().await?;
    assert!(!tx.consume_oauth_code(prefix, &digest).await?);
    tx.commit().await?;
    Ok(())
}

async fn job_workers(first: &DbPool, second: &DbPool, prefix: &TablePrefix) -> TestResult {
    const JOBS: i64 = 20;
    let jobs = prefix.quoted_table(first.kind(), "jobs");
    let mut db = first.acquire().await?;
    for id in 1..=JOBS {
        db.execute(sql(format!(
            "INSERT INTO {jobs}(id,queue,payload,attempts,available_at,created_at) VALUES (?,'test',?,0,1,1)"
        )).bind(id).bind(format!("job-{id}").as_str())).await?;
    }
    let barrier = Barrier::new(2);
    let worker = async |pool: &DbPool| -> TestResult<Vec<JobLease>> {
        let mut claims = Vec::new();
        for _ in 0..JOBS {
            barrier.wait().await;
            if let Some(job) = pool.claim_job(prefix, "test", 1200).await? {
                claims.push(job);
            }
        }
        Ok(claims)
    };
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(120), async {
        tokio::try_join!(worker(first), worker(second))
    })
    .await??;
    let mut all: Vec<_> = a.into_iter().chain(b).collect();
    all.sort_unstable_by_key(|job| job.id);
    assert!(
        all.iter()
            .all(|job| job.attempts == 1 && job.payload == format!("job-{}", job.id))
    );
    assert_eq!(
        all.iter().map(|job| job.id).collect::<Vec<_>>(),
        (1..=JOBS).collect::<Vec<_>>()
    );
    assert!(first.claim_job(prefix, "test", 1200).await?.is_none());

    db.execute(sql(format!("UPDATE {jobs} SET reserved_at=1 WHERE id=1")))
        .await?;
    let barrier = Barrier::new(2);
    let reclaim = async |pool: &DbPool| {
        barrier.wait().await;
        pool.claim_job(prefix, "test", 1200).await
    };
    let (a, b) = tokio::join!(reclaim(first), reclaim(second));
    let (a, b) = (a?, b?);
    assert_ne!(a.is_some(), b.is_some());
    let lease = a.or(b).ok_or(sqlx::Error::RowNotFound)?;
    assert_eq!((lease.id, lease.attempts), (1, 2));
    assert!(lease.reserved_at >= all[0].reserved_at);

    if first.kind() == DbKind::Sqlite {
        // Hold the writer across the busy timeout to exercise the retry path,
        // not just SQLite's built-in waiting on the first attempt.
        db.execute(sql(format!("UPDATE {jobs} SET reserved_at=1 WHERE id=2")))
            .await?;
        let blocker = first.begin_write().await?;
        let wait_and_release = async {
            tokio::time::sleep(std::time::Duration::from_millis(5250)).await;
            blocker.commit().await
        };
        let (claim, ()) = tokio::try_join!(second.claim_job(prefix, "test", 1200), wait_and_release)?;
        let claim = claim.ok_or(sqlx::Error::RowNotFound)?;
        assert_eq!((claim.id, claim.attempts), (2, 2));
    }
    Ok(())
}

macro_rules! engine_tests {
    ($(#[$attr:meta])* $module:ident, $kind:ident) => {
        mod $module {
            use super::*;

            $(#[$attr])*
            #[tokio::test]
            async fn prefixed_install_and_idempotent_rerun() -> TestResult { run(DbKind::$kind, Case::Install).await }

            $(#[$attr])*
            #[tokio::test]
            async fn exact_identity_distinguishes_trailing_space_and_case() -> TestResult { run(DbKind::$kind, Case::Identity).await }

            $(#[$attr])*
            #[tokio::test]
            async fn domain_lock_serializes_page_writers() -> TestResult { run(DbKind::$kind, Case::Page).await }

            $(#[$attr])*
            #[tokio::test]
            async fn authorization_code_has_one_winner() -> TestResult { run(DbKind::$kind, Case::Code).await }

            $(#[$attr])*
            #[tokio::test]
            async fn jobs_have_single_winners_and_expired_leases_reclaim() -> TestResult { run(DbKind::$kind, Case::Jobs).await }
        }
    };
}

engine_tests!(
    #[ignore = "requires TEST_MYSQL_URL"]
    mysql,
    MySql
);
engine_tests!(
    #[ignore = "requires TEST_MARIADB_URL"]
    mariadb,
    MariaDb
);
engine_tests!(
    #[ignore = "requires TEST_POSTGRES_URL"]
    postgres,
    Postgres
);
engine_tests!(sqlite, Sqlite);
