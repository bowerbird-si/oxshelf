//! Cutover rehearsals against the live engine matrix. Missing URL variables fail server tests.
//! Run with `cargo test -p oxshelf-core --test migrate_db -- --include-ignored`.

use std::panic::{AssertUnwindSafe, resume_unwind};

use futures_util::FutureExt;
#[path = "common/multi_engine.rs"]
mod multi_engine;

use multi_engine::{Namespace, close};
use oxshelf_core::{
    config::OxShelfConfig,
    db::{
        DbBackend, DbConn, DbKind, DbPool, DbRow, Sql,
        cutover::{Mode, cutover},
    },
    permissions::JointPermissionBuilder,
    references::{CrossLinkParser, ReferenceStore},
    repository::Repository,
    schema::{self, TablePrefix},
    search::SearchIndex,
};
use sqlx::AssertSqlSafe;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const VERIFIED_COPY: Mode = Mode::Copy {
    confirm_offline_source: true,
    verify: true,
};

struct Site {
    ns: Namespace,
    pool: DbPool,
    prefix: TablePrefix,
}

impl Site {
    async fn create(kind: DbKind, prefix: &str) -> Result<Self> {
        let ns = Namespace::create_with_prefix(kind).await?;
        let pool = DbPool::connect(ns.kind, ns.url.as_str(), 4).await?;
        let prefix = ns.prefix(prefix)?;
        Ok(Self { ns, pool, prefix })
    }

    fn endpoint(&self) -> (&str, &TablePrefix) {
        (self.ns.url.as_str(), &self.prefix)
    }

    fn table(&self, name: &str) -> String {
        self.prefix.quoted_table(self.pool.kind(), name)
    }

    fn repo(&self) -> Repository {
        Repository::new(self.pool.clone(), self.prefix.clone())
    }

    async fn execute(&self, statement: String) -> Result<u64> {
        Ok(self.pool.acquire().await?.execute(sql(statement)).await?)
    }

    async fn query(&self, statement: String) -> Result<Vec<DbRow>> {
        Ok(self.pool.acquire().await?.fetch_all(sql(statement)).await?)
    }

    async fn count(&self, name: &str) -> Result<i64> {
        one(
            &mut self.pool.acquire().await?,
            sql(format!("SELECT COUNT(*) FROM {}", self.table(name))),
        )
        .await?
        .integer(0)
        .map_err(Into::into)
    }

    async fn exists(&self, table: &str) -> Result<bool> {
        let query = match self.pool.kind() {
            DbKind::MySql | DbKind::MariaDb => {
                "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema=DATABASE() AND table_name=?"
            }
            DbKind::Postgres => {
                "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema=current_schema() AND table_name=?"
            }
            DbKind::Sqlite => "SELECT COUNT(*) FROM sqlite_schema WHERE name=?",
        };
        let name = format!("{}{table}", self.prefix.as_str());
        Ok(one(
            &mut self.pool.acquire().await?,
            Sql::new(query).bind(name.as_str()),
        )
        .await?
        .integer(0)?
            != 0)
    }

    async fn clean(self) -> Result {
        close(&self.pool).await;
        self.ns.clean().await
    }
}

fn sql(statement: String) -> Sql<'static> {
    Sql::new(AssertSqlSafe(statement))
}

async fn one(db: &mut DbConn, sql: Sql<'_>) -> Result<DbRow> {
    Ok(db.fetch_optional(sql).await?.ok_or(sqlx::Error::RowNotFound)?)
}

fn parser() -> Result<CrossLinkParser> {
    Ok(CrossLinkParser::from_config(&OxShelfConfig::from_pairs([(
        "APP_URL",
        "https://wiki.example.test/kb",
    )])?))
}

async fn seed(site: &Site, upgraded: bool) -> Result {
    if upgraded {
        schema::migrate_db(&site.pool, &site.prefix).await?;
    } else {
        let (DbBackend::MySql(pool) | DbBackend::MariaDb(pool)) = site.pool.backend() else {
            return Err("raw fixture requires a MySQL-family engine".into());
        };
        // This is the captured PHP v26.09.3 DDL/ledger, with no OxShelf migrations applied.
        schema::migrate(pool, &site.prefix).await?;
        assert!(!site.exists("oxshelf_migrations").await?);
    }
    let t = |table| site.table(table);
    let ord = TablePrefix::default().quoted_table(site.pool.kind(), "order");
    let view = TablePrefix::default().quoted_table(site.pool.kind(), "view");
    let col = TablePrefix::default().quoted_table(site.pool.kind(), "create");
    let settings = t("settings");
    let statements = [
        format!("INSERT INTO {} (id,type,name,slug,book_id,created_by,owned_by) VALUES
          (110,'bookshelf','Café shelf','shelf',NULL,1,1),
          (90,'book','Shared book 🪶','shared',NULL,1,1),
          (90,'page','Overlap page 🐈','overlap',90,1,1),
          (93,'page','Restricted page','restricted',90,1,1)", t("entities")),
        format!("INSERT INTO {} (entity_id,entity_type,description,description_html)
          VALUES (110,'bookshelf','',''),(90,'book','Café notebook','<a href=\"/kb/link/90\">Read</a>')", t("entity_container_data")),
        format!("INSERT INTO {} (page_id,draft,template,revision_count,editor,html,text,markdown) VALUES
          (90,FALSE,FALSE,1,'markdown','<a href=\"https://wiki.example.test/kb/books/shared\">Book</a> Body 🐈','Body 🐈',''),
          (93,FALSE,FALSE,0,'wysiwyg','<p>Confidential</p>','Confidential','')", t("entity_page_data")),
        format!("INSERT INTO {} (bookshelf_id,book_id,{ord}) VALUES (110,90,7)", t("bookshelves_books")),
        format!("INSERT INTO {} (entity_id,entity_type,role_id,{view},{col}) VALUES (93,'page',4,FALSE,FALSE)", t("entity_permissions")),
        format!("INSERT INTO {} (id,entity_id,entity_type,name,value,{ord}) VALUES (78,90,'page','Topic','Résumé',0)", t("tags")),
        format!("INSERT INTO {} (name,path,extension,uploaded_to,external,{ord}) VALUES
          ('Résumé','/storage/添付.txt','txt',90,FALSE,0)", t("attachments")),
        format!("INSERT INTO {} (commentable_id,commentable_type,html,content_ref,archived) VALUES
          (90,'page',NULL,'a',FALSE),(90,'page','','b',FALSE)", t("comments")),
        format!("INSERT INTO {} (page_id,name,html,text,slug,book_slug,markdown,revision_number,summary)
          VALUES (90,'Initial','<p>First</p>','First','overlap','shared','',1,NULL)", t("page_revisions")),
        format!("INSERT INTO {} (user_id,method,value) VALUES (1,'totp','fixture-encrypted-value')", t("mfa_values")),
        format!("INSERT INTO {settings} (setting_key,value,type) VALUES ('app-custom-head','<meta name=\"fixture\">','string')"),
        format!("INSERT INTO {} (uuid,connection,queue,payload,exception) VALUES
          ('fixture-failed-job','database','mail','{{}}','failed')", t("failed_jobs")),
        format!("INSERT INTO {} (name,token_id,secret,user_id,expires_at) VALUES
          ('test token','01234567890123456789012345678901','fixture',1,'2030-01-02')", t("api_tokens")),
    ];
    for statement in statements {
        site.execute(statement).await?;
    }

    let repo = site.repo();
    let admin = repo.user_context(1).await?;
    JointPermissionBuilder::new(&repo).rebuild_for_all().await?;
    if upgraded {
        ReferenceStore::new(&repo).regenerate(&admin, &parser()?).await?;
    } else {
        // A stock BookStack namespace has no OxShelf graph tables or hooks.
        site.execute(format!(
            "INSERT INTO {} (from_id,from_type,to_id,to_type)
             VALUES (90,'book',90,'page'),(90,'page',90,'book')",
            t("references")
        ))
        .await?;
    }
    SearchIndex::backfill(&repo).await?;
    assert_eq!(site.count("references").await?, 2);
    assert!(site.count("search_terms").await? > 0);
    assert!(site.count("joint_permissions").await? > 0);
    if upgraded {
        let p = t("role_permissions");
        let g = t("permission_role");
        assert_eq!(site.execute(format!(
            "DELETE FROM {g} WHERE role_id=1 AND permission_id IN (SELECT id FROM {p} WHERE name='access-mcp')"
        )).await?, 1);
        let c = t("mcp_oauth_clients");
        // Exercise real JSON parsing and fractional UTC timestamps.
        for (id, client_id) in [
            ("01J00000000000000000000001", "cid"),
            ("01J00000000000000000000002", "cid "),
        ] {
            let time = time::OffsetDateTime::from_unix_timestamp_nanos(1_767_323_045_123_456_000)?;
            site.pool
                .acquire()
                .await?
                .execute(
                    sql(format!(
                        "INSERT INTO {c} (id,client_id,registration,redirect_uris,family,created_at)
                 VALUES (?,?,'dcr',?,'other',?)"
                    ))
                    .bind(id)
                    .bind(client_id)
                    .bind(oxshelf_core::db::DbValue::Json(&serde_json::json!([
                        "https://example.test/return"
                    ])))
                    .bind(oxshelf_core::db::DbValue::Timestamp(time)),
                )
                .await?;
        }
    }
    Ok(())
}

async fn rehearse(from: &Site, to: &Site, upgraded: bool) -> Result {
    seed(from, upgraded).await?;
    let report = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser()?).await?;
    assert_eq!(report["mismatches"], serde_json::json!([]), "{report}");
    assert_eq!(report["mismatch_count"], 0);
    assert_eq!(report["source"], if upgraded { "oxshelf" } else { "bookstack" });
    assert_eq!(
        report["authoritative"].as_object().map(|m| m.len()),
        Some(if upgraded { 58 } else { 38 })
    );
    for name in ["joint_permissions", "references", "search_terms"] {
        assert_eq!(report["semantic"][name]["matched"], true);
        assert!(
            report["semantic"][name]["target"]["rows"]
                .as_u64()
                .unwrap_or_default()
                > 0
        );
    }
    let again = cutover(Some(from.endpoint()), to.endpoint(), Mode::VerifyOnly, &parser()?).await?;
    assert_eq!(again["matched"], true, "{again}");
    let target_comments = to
        .query(format!(
            "SELECT CASE WHEN html IS NULL THEN 1 ELSE 0 END,html FROM {} ORDER BY id",
            to.table("comments")
        ))
        .await?;
    assert_eq!(target_comments[0].integer(0)?, 1);
    assert_eq!(target_comments[1].integer(0)?, 0);
    assert_eq!(target_comments[1].text(1)?, "");
    let grants = to.query(format!(
        "SELECT g.role_id FROM {} g JOIN {} p ON p.id=g.permission_id WHERE p.name='access-mcp' AND g.role_id=1",
        to.table("permission_role"), to.table("role_permissions")
    )).await?;
    assert_eq!(grants.is_empty(), upgraded);
    if upgraded {
        let repo = to.repo();
        let oauth = repo.mcp_oauth();
        let a = oauth.find_client("cid").await?.ok_or("missing cid")?;
        let b = oauth
            .find_client("cid ")
            .await?
            .ok_or("missing cid with trailing space")?;
        assert_ne!(a.id, b.id);
        assert_eq!(b.client_id, "cid ");
        assert!(oauth.find_client("cid  ").await?.is_none());
    }
    if to.pool.kind() == DbKind::Postgres {
        let tags = to.table("tags");
        let history = to.table("slug_history");
        let populated = to.query(format!(
            "INSERT INTO {tags} (entity_id,entity_type,name,value,\"order\") VALUES (90,'page','new','tag',1) RETURNING id"
        )).await?;
        assert_eq!(populated[0].integer(0)?, 79);
        let empty = to.query(format!(
            "INSERT INTO {history} (sluggable_type,sluggable_id,slug) VALUES ('page',90,'old') RETURNING id"
        )).await?;
        assert_eq!(empty[0].integer(0)?, 1);
    }
    Ok(())
}

async fn pair(from: DbKind, to: DbKind, test: impl AsyncFnOnce(&Site, &Site) -> Result) -> Result {
    let source = Site::create(from, "old_").await?;
    let target = Site::create(to, "new_").await?;
    let result = AssertUnwindSafe(test(&source, &target)).catch_unwind().await;
    let cleanup = (source.clean().await, target.clean().await);
    result.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleanup.0?;
    cleanup.1
}

macro_rules! rehearsal {
    ($name:ident, $from:ident, $to:ident, $upgraded:literal) => {
        #[tokio::test]
        #[ignore = "requires live database test URLs"]
        async fn $name() -> Result {
            pair(DbKind::$from, DbKind::$to, async |from, to| {
                rehearse(from, to, $upgraded).await
            })
            .await
        }
    };
}

rehearsal!(raw_mysql_to_plain_postgres, MySql, Postgres, false);
rehearsal!(raw_mysql_to_file_sqlite, MySql, Sqlite, false);
rehearsal!(upgraded_mysql_to_plain_postgres, MySql, Postgres, true);
rehearsal!(upgraded_mysql_to_file_sqlite, MySql, Sqlite, true);
rehearsal!(raw_mariadb_to_plain_postgres, MariaDb, Postgres, false);
rehearsal!(upgraded_mariadb_to_file_sqlite, MariaDb, Sqlite, true);
rehearsal!(upgraded_plain_postgres_to_mysql, Postgres, MySql, true);
rehearsal!(upgraded_file_sqlite_to_mariadb, Sqlite, MariaDb, true);

const MIRROR_BATCH: &str = "2026_12_19_000001_create_markdown_mirror_tables";

async fn mirror_cutover(from: &Site, to: &Site, has_mirror: bool) -> Result {
    seed(from, true).await?;
    let mirrors = from.table("oxshelf_mirrors");
    let entries = from.table("oxshelf_mirror_entries");
    let identity = format!("path:{}.md", "a".repeat(992));
    if has_mirror {
        from.execute(format!(
            "INSERT INTO {mirrors} (id,book_id,id_key) VALUES (17,90,'id')"
        ))
        .await?;
        let mut db = from.pool.acquire().await?;
        for (id, url) in [(90, Some("https://example.test/guide.md")), (93, None)] {
            oxshelf_core::db::query(AssertSqlSafe(format!(
                "INSERT INTO {entries} (mirror_id,identity_hash,identity,entity_type,entity_id,source_path,source_url,source_hash)
                 VALUES (17,?,?,'page',?,?,?,?)"
            ))).bind(format!("{id:064x}")).bind(identity.as_str()).bind(id).bind("guide.md").bind(url).bind("b".repeat(64)).execute(&mut db).await?;
        }
    } else {
        from.execute(format!("DROP TABLE {entries}")).await?;
        from.execute(format!("DROP TABLE {mirrors}")).await?;
        from.execute(format!(
            "DELETE FROM {} WHERE migration='{MIRROR_BATCH}'",
            from.table("oxshelf_migrations")
        ))
        .await?;
    }

    for mode in [VERIFIED_COPY, Mode::VerifyOnly] {
        let report = cutover(Some(from.endpoint()), to.endpoint(), mode, &parser()?).await?;
        assert_eq!(report["matched"], true, "{report}");
        for (table, count) in [("oxshelf_mirrors", 1), ("oxshelf_mirror_entries", 2)] {
            if has_mirror {
                assert_eq!(report["authoritative"][table]["target"]["rows"], count);
                assert_eq!(report["authoritative"][table]["matched"], true);
                assert_eq!(to.count(table).await?, count);
            } else {
                assert!(report["authoritative"].get(table).is_none());
                assert_eq!(to.count(table).await?, 0);
            }
        }
    }
    let mirror_ledger = to
        .query(format!(
            "SELECT migration FROM {} WHERE migration='{MIRROR_BATCH}'",
            to.table("oxshelf_migrations")
        ))
        .await?;
    assert_eq!(mirror_ledger.len(), 1);
    if to.pool.kind() == DbKind::Postgres {
        let rows = to
            .query(format!(
                "INSERT INTO {} (book_id,id_key) VALUES (2,'id') RETURNING id",
                to.table("oxshelf_mirrors")
            ))
            .await?;
        assert_eq!(rows[0].integer(0)?, if has_mirror { 18 } else { 1 });
    }
    Ok(())
}

#[tokio::test]
async fn pre_mirror_sqlite_to_sqlite() -> Result {
    pair(DbKind::Sqlite, DbKind::Sqlite, async |from, to| {
        mirror_cutover(from, to, false).await
    })
    .await
}

#[tokio::test]
#[ignore = "requires live database test URLs"]
async fn pre_mirror_sqlite_to_postgres() -> Result {
    pair(DbKind::Sqlite, DbKind::Postgres, async |from, to| {
        mirror_cutover(from, to, false).await
    })
    .await
}

#[tokio::test]
#[ignore = "requires live database test URLs"]
async fn post_mirror_sqlite_to_postgres() -> Result {
    pair(DbKind::Sqlite, DbKind::Postgres, async |from, to| {
        mirror_cutover(from, to, true).await
    })
    .await
}

#[tokio::test]
#[ignore = "requires live database test URLs"]
async fn post_mirror_sqlite_to_mariadb() -> Result {
    pair(DbKind::Sqlite, DbKind::MariaDb, async |from, to| {
        mirror_cutover(from, to, true).await
    })
    .await
}

#[tokio::test]
#[ignore = "requires live database test URLs"]
async fn post_mirror_sqlite_to_mysql() -> Result {
    pair(DbKind::Sqlite, DbKind::MySql, async |from, to| {
        mirror_cutover(from, to, true).await
    })
    .await
}

#[tokio::test]
#[ignore = "requires live database test URLs"]
async fn guards_cleanup_and_restart() -> Result {
    pair(DbKind::MySql, DbKind::Sqlite, async |from, to| {
        seed(from, false).await?;
        let parser = parser()?;
        let missing = Mode::Copy {
            confirm_offline_source: false,
            verify: true,
        };
        let error = cutover(Some(from.endpoint()), to.endpoint(), missing, &parser)
            .await
            .err()
            .ok_or("missing confirmation must fail")?;
        assert!(
            error
                .to_string()
                .contains("coordinated database, media and configuration backup")
        );
        assert!(!to.exists("users").await?);
        to.execute(format!("CREATE TABLE {} (kept INTEGER)", to.table("mcp_grants")))
            .await?;
        to.execute(format!("INSERT INTO {} VALUES (1)", to.table("mcp_grants")))
            .await?;
        let error = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser)
            .await
            .err()
            .ok_or("non-empty target must fail")?;
        assert!(error.to_string().contains("not empty"), "{error}");
        assert_eq!(to.count("mcp_grants").await?, 1);
        assert!(
            cutover(None, to.endpoint(), Mode::AbortCleanup, &parser)
                .await
                .is_err()
        );
        assert_eq!(to.count("mcp_grants").await?, 1);
        to.execute(format!("DROP TABLE {}", to.table("mcp_grants")))
            .await?;
        let jobs = from.table("jobs");
        from.execute(format!(
            "INSERT INTO {jobs} (id,queue,payload,attempts,reserved_at,available_at,created_at)
                              VALUES (44,'default','test',1,1,1,1)"
        ))
        .await?;
        let error = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser)
            .await
            .err()
            .ok_or("leased job must fail")?;
        assert!(error.to_string().contains("1 pending or leased jobs"), "{error}");
        assert_eq!(from.count("jobs").await?, 1);
        from.execute(format!("DELETE FROM {jobs} WHERE id=44")).await?;
        let entities = from.table("entities");
        from.execute(format!(
            "INSERT INTO {entities} (id,type,name,slug)
                             VALUES (9223372036854775808,'book','Too large','too-large')"
        ))
        .await?;
        let error = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser)
            .await
            .err()
            .ok_or("range overflow must fail")?;
        assert!(
            error
                .to_string()
                .contains("unsigned value exceeds i64::MAX in entities.id at scan row"),
            "{error}"
        );
        assert_eq!(from.count("entities").await?, 5);
        assert!(!to.exists("entities").await?);
        assert!(!to.exists("oxshelf_cutover_in_progress_v1").await?);
        from.execute(format!("DELETE FROM {entities} WHERE slug='too-large'"))
            .await?;
        // Reset InnoDB's AUTO_INCREMENT counter after removing the temporary i64::MAX+1 test row
        // (InnoDB otherwise retains AUTO_INCREMENT = 9223372036854775809 across DELETE).
        from.execute(format!("ALTER TABLE {entities} AUTO_INCREMENT = 1"))
            .await?;
        let marker = to.table("oxshelf_cutover_in_progress_v1");
        to.execute(format!(
            "CREATE TABLE {marker} (cutover_ownership_v1 INTEGER NOT NULL)"
        ))
        .await?;
        to.execute(format!("CREATE TABLE {} (copied INTEGER)", to.table("entities")))
            .await?;
        to.execute("CREATE TABLE unrelated (must_survive INTEGER)".into())
            .await?;
        let cleanup = cutover(None, to.endpoint(), Mode::AbortCleanup, &parser).await?;
        assert_eq!(cleanup["removed_interrupted_import"], true);
        assert!(!to.exists("entities").await?);
        assert!(!to.exists("oxshelf_cutover_in_progress_v1").await?);
        to.execute("INSERT INTO unrelated VALUES (1)".into()).await?;
        let report = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser).await?;
        assert_eq!(report["matched"], true, "{report}");
        assert_eq!(from.count("entities").await?, 4);
        assert!(!from.exists("oxshelf_migrations").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires live database test URLs"]
async fn detects_in_place_source_mutation_without_timestamp_or_id_change() -> Result {
    pair(DbKind::MySql, DbKind::Sqlite, async |from, to| {
        seed(from, false).await?;
        let cache = from.table("cache");
        let migrations = from.table("migrations");
        from.execute(format!(
            "INSERT INTO {cache} (`key`,value,expiration)
            SELECT CONCAT(a.id,'-',b.id),'original',0 FROM {migrations} a CROSS JOIN {migrations} b"
        ))
        .await?;
        let mutate = async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    if to.exists("oxshelf_cutover_in_progress_v1").await? {
                        let settings = from.table("settings");
                        from.execute(format!(
                            "UPDATE {settings} SET value='online write' WHERE setting_key='app-custom-head'"
                        ))
                        .await?;
                        return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await??;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        };
        let parser = parser()?;
        let (result, writer) = tokio::join!(
            cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser),
            mutate
        );
        writer?;
        let err = result.err().ok_or("mixed source must fail")?;
        assert!(err.to_string().contains("source-not-quiesced"), "{err}");
        assert!(!to.exists("settings").await?);
        assert_eq!(from.count("cache").await?, 103 * 103);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn semantic_mismatch_rejects_copy_and_leaves_source_intact() -> Result {
    pair(DbKind::Sqlite, DbKind::Sqlite, async |from, to| {
        seed(from, true).await?;
        let source_terms = from.count("search_terms").await?;
        let table = from.table("search_terms");
        from.execute(format!(
            "INSERT INTO {table} (term,entity_type,entity_id,score)
                              VALUES ('stale-token','page',90,1)"
        ))
        .await?;
        let report = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser()?).await?;
        assert_eq!(report["mismatches"], serde_json::json!(["search_terms"]));
        assert_eq!(report["target_cleaned"], true);
        assert_eq!(from.count("search_terms").await?, source_terms + 1);
        assert!(!to.exists("search_terms").await?);
        assert!(!to.exists("oxshelf_cutover_in_progress_v1").await?);

        from.execute(format!("DELETE FROM {table} WHERE term='stale-token'"))
            .await?;
        let report = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser()?).await?;
        assert_eq!(report["matched"], true);
        Ok(())
    })
    .await
}

async fn rejects_colliding_and_misattached_unique_indexes(kind: DbKind) -> Result {
    pair(DbKind::Sqlite, kind, async |from, to| {
        seed(from, true).await?;
        let parser = parser()?;
        let verify = async |mode| cutover(Some(from.endpoint()), to.endpoint(), mode, &parser).await;
        let idx = to.table("sessions_id_unique");
        let sessions = to.table("sessions");
        to.execute("CREATE TABLE unrelated (id INTEGER NOT NULL)".to_owned())
            .await?;
        let collision = format!("CREATE UNIQUE INDEX {idx} ON unrelated (id)");
        to.execute(collision.clone()).await?;
        let error = verify(VERIFIED_COPY)
            .await
            .err()
            .ok_or("colliding index accepted")?;
        assert!(error.to_string().contains("sessions_id_unique"), "{error}");
        assert!(!to.exists("sessions").await?);
        assert!(!to.exists("oxshelf_cutover_in_progress_v1").await?);
        let drop = format!("DROP INDEX {idx}");
        to.execute(drop.clone()).await?;

        assert_eq!(verify(VERIFIED_COPY).await?["matched"], true);
        let mut db = to.pool.acquire().await?;
        db.execute(sql(drop.clone())).await?;
        for replacement in [
            collision,
            format!("CREATE INDEX {idx} ON {sessions} (id)"),
            format!("CREATE UNIQUE INDEX {idx} ON {sessions} (user_id)"),
            format!("CREATE UNIQUE INDEX {idx} ON {sessions} (id) WHERE user_id > 0"),
        ] {
            db.execute(sql(replacement.clone()))
                .await
                .map_err(|error| format!("{replacement}: {error}"))?;
            let error = verify(Mode::VerifyOnly)
                .await
                .err()
                .ok_or("invalid unique index accepted")?;
            assert!(error.to_string().contains("sessions_id_unique"), "{error}");
            db.execute(sql(drop.clone())).await?;
        }
        let error = verify(Mode::VerifyOnly)
            .await
            .err()
            .ok_or("missing unique index accepted")?;
        assert!(error.to_string().contains("sessions_id_unique"), "{error}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn sqlite_rejects_colliding_and_misattached_unique_indexes() -> Result {
    rejects_colliding_and_misattached_unique_indexes(DbKind::Sqlite).await
}

#[tokio::test]
#[ignore = "requires TEST_POSTGRES_URL"]
async fn postgres_rejects_colliding_and_misattached_unique_indexes() -> Result {
    rejects_colliding_and_misattached_unique_indexes(DbKind::Postgres).await
}

async fn rejects_changed_email_key(kind: DbKind) -> Result {
    pair(DbKind::Sqlite, kind, async |from, to| {
        seed(from, true).await?;
        let parser = parser()?;
        let verify = async |mode| cutover(Some(from.endpoint()), to.endpoint(), mode, &parser).await;
        assert_eq!(verify(VERIFIED_COPY).await?["matched"], true);
        let users = to.table("users");
        if kind == DbKind::Sqlite {
            let index = to.table("users_email_unique");
            to.execute(format!("DROP INDEX {index}")).await?;
            to.execute(format!("CREATE UNIQUE INDEX {index} ON {users} (email COLLATE BINARY)")).await?;
        } else {
            to.execute(format!("ALTER TABLE {users} DROP INDEX users_email_unique, ADD UNIQUE KEY users_email_unique (email,name(1))")).await?;
        }
        let error = verify(Mode::VerifyOnly).await.err().ok_or("changed email key accepted")?;
        assert!(error.to_string().contains("required unique key") && error.to_string().contains("users_email_unique"), "{error}");
        Ok(())
    }).await
}

async fn rejects_foreign_key_collision(kind: DbKind) -> Result {
    pair(DbKind::Sqlite, kind, async |from, to| {
        seed(from, true).await?;
        let name = format!("{}permission_role_permission_id_foreign", to.prefix.as_str());
        let parent = to.table("unrelated_parent");
        let child = to.table("unrelated");
        to.execute(format!("CREATE TABLE {parent} (id INTEGER PRIMARY KEY) ENGINE=InnoDB")).await?;
        to.execute(format!("CREATE TABLE {child} (id INTEGER, CONSTRAINT {name} FOREIGN KEY (id) REFERENCES {parent}(id)) ENGINE=InnoDB")).await?;
        let error = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser()?)
            .await.err().ok_or("colliding FK accepted")?;
        let message = error.to_string();
        assert!(message.contains("target namespace is not empty") && message.contains(&name), "{error}");
        assert!(!to.exists("users").await?);
        assert!(!to.exists("oxshelf_cutover_in_progress_v1").await?);
        Ok(())
    }).await
}

#[tokio::test]
async fn sqlite_rejects_email_unique_index_with_wrong_collation() -> Result {
    rejects_changed_email_key(DbKind::Sqlite).await
}

#[tokio::test]
#[ignore = "requires TEST_MYSQL_URL"]
async fn mysql_rejects_email_unique_index_with_prefixed_extra_column() -> Result {
    rejects_changed_email_key(DbKind::MySql).await
}

#[tokio::test]
#[ignore = "requires TEST_MARIADB_URL"]
async fn mariadb_rejects_email_unique_index_with_prefixed_extra_column() -> Result {
    rejects_changed_email_key(DbKind::MariaDb).await
}

async fn rejects_changed_column_collation(kind: DbKind) -> Result {
    pair(DbKind::Sqlite, kind, async |from, to| {
        seed(from, true).await?;
        let parser = parser()?;
        let verify = async |mode| cutover(Some(from.endpoint()), to.endpoint(), mode, &parser).await;
        assert_eq!(verify(VERIFIED_COPY).await?["matched"], true);
        assert_eq!(verify(Mode::VerifyOnly).await?["matched"], true);

        let users = to.table("users");
        // Change just the column's collation, leaving the full unique key and rows intact.
        to.execute(format!(
            "ALTER TABLE {users} MODIFY email VARCHAR(191) COLLATE utf8mb4_bin NOT NULL"
        ))
        .await?;
        let error = verify(Mode::VerifyOnly)
            .await
            .err()
            .ok_or("binary email accepted")?;
        assert!(error.to_string().contains("users_email_unique"), "{error}");
        to.execute(format!(
            "ALTER TABLE {users} MODIFY email VARCHAR(191) COLLATE utf8mb4_unicode_ci NOT NULL"
        ))
        .await?;
        assert_eq!(verify(Mode::VerifyOnly).await?["matched"], true);

        // A PAD SPACE binary collation is not equivalent to the pinned NO PAD one.
        let codes = to.table("mcp_authorization_codes");
        to.execute(format!(
            "ALTER TABLE {codes} MODIFY code_hash CHAR(64) COLLATE utf8mb4_bin NOT NULL"
        ))
        .await?;
        let error = verify(Mode::VerifyOnly)
            .await
            .err()
            .ok_or("PAD SPACE code hash accepted")?;
        assert!(error.to_string().contains("mcp_code_hash_unique"), "{error}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_MYSQL_URL"]
async fn mysql_rejects_wrong_collations_on_unique_columns() -> Result {
    rejects_changed_column_collation(DbKind::MySql).await
}

#[tokio::test]
#[ignore = "requires TEST_MARIADB_URL"]
async fn mariadb_rejects_wrong_collations_on_unique_columns() -> Result {
    rejects_changed_column_collation(DbKind::MariaDb).await
}

#[tokio::test]
async fn sqlite_preflight_and_verify_accept_trigger_named_after_target_table() -> Result {
    pair(DbKind::Sqlite, DbKind::Sqlite, async |from, to| {
        seed(from, true).await?;
        to.execute("CREATE TABLE unrelated (id INTEGER NOT NULL)".into())
            .await?;
        let users = to.table("users");
        to.execute(format!(
            "CREATE TRIGGER {users} AFTER INSERT ON unrelated BEGIN UPDATE unrelated SET id=2; END"
        ))
        .await?;
        let parser = parser()?;
        let verify = async |mode| cutover(Some(from.endpoint()), to.endpoint(), mode, &parser).await;
        assert_eq!(verify(VERIFIED_COPY).await?["matched"], true);
        assert_eq!(verify(Mode::VerifyOnly).await?["matched"], true);
        assert_eq!(to.count("users").await?, from.count("users").await?);
        to.execute("INSERT INTO unrelated VALUES (1)".into()).await?;
        assert_eq!(
            to.query("SELECT id FROM unrelated".into()).await?[0].integer(0)?,
            2
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_MYSQL_URL"]
async fn mysql_preflight_rejects_foreign_key_owned_by_unrelated_table() -> Result {
    rejects_foreign_key_collision(DbKind::MySql).await
}

#[tokio::test]
#[ignore = "requires TEST_MARIADB_URL"]
async fn mariadb_preflight_rejects_foreign_key_owned_by_unrelated_table() -> Result {
    rejects_foreign_key_collision(DbKind::MariaDb).await
}

#[tokio::test]
#[ignore = "requires TEST_POSTGRES_URL"]
async fn postgres_preflight_accepts_table_scoped_trigger_on_unrelated_table() -> Result {
    pair(DbKind::Sqlite, DbKind::Postgres, async |from, to| {
        seed(from, true).await?;
        to.execute("CREATE TABLE unrelated (id INTEGER NOT NULL)".into())
            .await?;
        to.execute(
            "CREATE FUNCTION keep_row() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$"
                .into(),
        )
        .await?;
        let trigger = to.table("users");
        to.execute(format!(
            "CREATE TRIGGER {trigger} BEFORE INSERT ON unrelated FOR EACH ROW EXECUTE FUNCTION keep_row()"
        ))
        .await?;
        let result = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser()?).await?;
        assert_eq!(result["matched"], true, "{result}");
        assert!(to.exists("users").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refuses_unknown_migrations_in_either_source_ledger() -> Result {
    pair(DbKind::Sqlite, DbKind::Sqlite, async |from, to| {
        seed(from, true).await?;
        for (ledger, columns, values) in [
            ("migrations", "migration,batch", "'2099_new_batch',99"),
            ("oxshelf_migrations", "migration", "'2099_new_batch'"),
        ] {
            let table = from.table(ledger);
            from.execute(format!("INSERT INTO {table} ({columns}) VALUES ({values})"))
                .await?;
            let error = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser()?)
                .await
                .err()
                .ok_or("unknown migration accepted")?;
            assert!(
                error
                    .to_string()
                    .contains(&format!("unknown applied migrations: {ledger}")),
                "{error}"
            );
            assert!(!to.exists("migrations").await?);
            from.execute(format!("DELETE FROM {table} WHERE migration='2099_new_batch'"))
                .await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn verify_only_detects_changed_scores_and_term_multiplicity() -> Result {
    pair(DbKind::Sqlite, DbKind::Sqlite, async |from, to| {
        seed(from, true).await?;
        let parser = parser()?;
        let check = async |mode| cutover(Some(from.endpoint()), to.endpoint(), mode, &parser).await;
        assert_eq!(check(VERIFIED_COPY).await?["matched"], true);
        let t = to.table("search_terms");
        let row = format!("(SELECT MIN(id) FROM {t})");
        to.execute(format!("UPDATE {t} SET score=score+1 WHERE id={row}"))
            .await?;
        assert_eq!(
            check(Mode::VerifyOnly).await?["mismatches"],
            serde_json::json!(["search_terms"])
        );
        to.execute(format!("UPDATE {t} SET score=score-1 WHERE id={row}"))
            .await?;
        assert_eq!(check(Mode::VerifyOnly).await?["matched"], true);
        to.execute(format!(
            "INSERT INTO {t} (term,entity_type,entity_id,score)
                            SELECT term,entity_type,entity_id,score FROM {t} WHERE id={row}"
        ))
        .await?;
        assert_eq!(
            check(Mode::VerifyOnly).await?["mismatches"],
            serde_json::json!(["search_terms"])
        );
        Ok(())
    })
    .await
}

async fn fresh_migrate_rejects_colliding_unique_index(kind: DbKind) -> Result {
    let site = Site::create(kind, "wiki_").await?;
    let outcome = AssertUnwindSafe(async {
        site.execute("CREATE TABLE unrelated (email TEXT NOT NULL)".into())
            .await?;
        let colliding_index = site.table("users_email_unique");
        site.execute(format!(
            "CREATE UNIQUE INDEX {colliding_index} ON unrelated (email)"
        ))
        .await?;
        let err = schema::migrate_db(&site.pool, &site.prefix)
            .await
            .err()
            .ok_or("fresh migrate accepted colliding unique index")?;
        assert!(
            matches!(err, schema::MigrationError::Incompatible),
            "expected Incompatible, got {err:?}"
        );
        assert!(
            !site.exists("users").await?,
            "rolled-back fresh migrate must not leave users table behind"
        );
        assert!(
            !site.exists("oxshelf_migrations").await?,
            "rolled-back fresh migrate must not leave oxshelf_migrations behind"
        );
        site.execute("INSERT INTO unrelated (email) VALUES ('keep@example.test')".into())
            .await?;
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })
    .catch_unwind()
    .await;
    let clean = site.clean().await;
    match outcome {
        Ok(result) => {
            clean?;
            result
        }
        Err(panic) => {
            let _ = clean;
            resume_unwind(panic);
        }
    }
}

#[tokio::test]
async fn sqlite_fresh_migrate_rejects_colliding_unique_index() -> Result {
    fresh_migrate_rejects_colliding_unique_index(DbKind::Sqlite).await
}

#[tokio::test]
#[ignore = "requires TEST_POSTGRES_URL"]
async fn postgres_fresh_migrate_rejects_colliding_unique_index() -> Result {
    fresh_migrate_rejects_colliding_unique_index(DbKind::Postgres).await
}

#[tokio::test]
#[ignore = "requires TEST_POSTGRES_URL"]
async fn postgres_verify_only_rejects_changed_client_id_collation() -> Result {
    pair(DbKind::Sqlite, DbKind::Postgres, async |from, to| {
        seed(from, true).await?;
        let parser = parser()?;
        let verify = async |mode| cutover(Some(from.endpoint()), to.endpoint(), mode, &parser).await;
        assert_eq!(verify(VERIFIED_COPY).await?["matched"], true);
        assert_eq!(verify(Mode::VerifyOnly).await?["matched"], true);

        let clients = to.table("mcp_oauth_clients");
        to.execute(
            "CREATE COLLATION ci_client (provider = icu, locale = 'und-u-ks-level2', deterministic = false)"
                .into(),
        )
        .await?;
        to.execute(format!(
            "ALTER TABLE {clients} ALTER COLUMN client_id TYPE VARCHAR(512) COLLATE ci_client"
        ))
        .await?;
        let error = verify(Mode::VerifyOnly)
            .await
            .err()
            .ok_or("nondeterministic client_id collation accepted")?;
        assert!(error.to_string().contains("mcp_client_id_unique"), "{error}");

        to.execute(format!(
            "ALTER TABLE {clients} ALTER COLUMN client_id TYPE VARCHAR(512) COLLATE \"default\""
        ))
        .await?;
        let error = verify(Mode::VerifyOnly)
            .await
            .err()
            .ok_or("default client_id collation accepted")?;
        assert!(error.to_string().contains("mcp_client_id_unique"), "{error}");

        to.execute(format!(
            "ALTER TABLE {clients} ALTER COLUMN client_id TYPE VARCHAR(512) COLLATE \"C\""
        ))
        .await?;
        assert_eq!(verify(Mode::VerifyOnly).await?["matched"], true);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn sqlite_mixed_case_prefix_migrates_and_cuts_over() -> Result {
    let from = Site::create(DbKind::Sqlite, "Old_").await?;
    let to = Site::create(DbKind::Sqlite, "Wiki_").await?;
    let outcome = AssertUnwindSafe(async {
        assert_eq!(
            schema::migrate_db(&from.pool, &from.prefix).await?,
            schema::Baseline::Installed
        );
        assert_eq!(
            schema::migrate_db(&from.pool, &from.prefix).await?,
            schema::Baseline::Existing
        );
        let parser = parser()?;
        let copy = cutover(Some(from.endpoint()), to.endpoint(), VERIFIED_COPY, &parser).await?;
        assert_eq!(copy["matched"], true, "{copy}");
        let verified = cutover(Some(from.endpoint()), to.endpoint(), Mode::VerifyOnly, &parser).await?;
        assert_eq!(verified["matched"], true, "{verified}");
        assert_eq!(
            schema::migrate_db(&to.pool, &to.prefix).await?,
            schema::Baseline::Existing
        );
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })
    .catch_unwind()
    .await;
    let c1 = from.clean().await;
    let c2 = to.clean().await;
    match outcome {
        Ok(result) => {
            c1?;
            c2?;
            result
        }
        Err(panic) => {
            let _ = (c1, c2);
            resume_unwind(panic);
        }
    }
}

#[tokio::test]
#[ignore = "requires TEST_POSTGRES_URL"]
async fn postgres_allows_standalone_enum_sharing_planned_index_name() -> Result {
    let site = Site::create(DbKind::Postgres, "wiki_").await?;
    let outcome = AssertUnwindSafe(async {
        let enum_name = site.table("users_email_unique");
        site.execute(format!("CREATE TYPE {enum_name} AS ENUM ('active', 'archived')"))
            .await?;
        assert_eq!(
            schema::migrate_db(&site.pool, &site.prefix).await?,
            schema::Baseline::Installed
        );
        assert_eq!(
            schema::migrate_db(&site.pool, &site.prefix).await?,
            schema::Baseline::Existing
        );
        assert!(site.exists("users").await?);
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })
    .catch_unwind()
    .await;
    let clean = site.clean().await;
    match outcome {
        Ok(result) => {
            clean?;
            result
        }
        Err(panic) => {
            let _ = clean;
            resume_unwind(panic);
        }
    }
}
