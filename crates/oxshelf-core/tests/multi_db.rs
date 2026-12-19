//! Live Wave 1B slice. Server tests require their TEST_*_URL (missing is a failure).
//! Every test creates and removes an isolated namespace. Run the full matrix with
//! `cargo test -p oxshelf-core --test multi_db -- --include-ignored`.

use std::panic::{AssertUnwindSafe, resume_unwind};

#[path = "common/multi_engine.rs"]
mod multi_engine;
use multi_engine::{Namespace, close};

use futures_util::FutureExt;
use laravel_rust_image::Image;
use oxshelf_core::{
    DomainError,
    access::{RegistrationService, social::SocialAccountRepo},
    api_admin::AdminListing,
    api_tokens::{ApiAuthError, ApiTokenRepo},
    auth::AccountToken,
    collaboration::{Favourites, Tag, TagRepo},
    config::OxShelfConfig,
    db::{DbConn, DbKind, DbPool, DbRow, JobLease, PageContent, Sql},
    entities::{ContainerInput, SlugHistory},
    exports::{ExportFormat, ExportFormatter},
    media::{GalleryFilter, ImageService, MediaStorage, PageImageKind},
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionApplicator, PermissionsUpdater},
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, Baseline, TablePrefix},
    search::{SearchOptions, SearchRunner, SearchScope},
    users::UserInput,
};
use sqlx::AssertSqlSafe;
use tokio::sync::Barrier;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

enum Case {
    Install,
    Identity,
    Page,
    Code,
    Jobs,
    Editors,
    Substrings,
    NumericTags,
    AdminFilters,
    Slugs,
    NullOrdering,
    NavBatches,
}

impl Namespace {
    async fn run(&self, case: Case) -> TestResult {
        // Independent pools guarantee that contenders never borrow the same physical
        // connection, even if the operations complete in the same scheduler tick.
        let first = DbPool::connect(self.kind, self.url.as_str(), 4).await?;
        let second = DbPool::connect(self.kind, self.url.as_str(), 4).await?;
        let result = AssertUnwindSafe(async {
            let prefix = self.prefix("oxv2_")?;
            if !matches!(case, Case::Install) {
                assert_eq!(schema::migrate_db(&first, &prefix).await?, Baseline::Installed);
            }
            match case {
                Case::Install => installation(&first, &second, &prefix).await,
                Case::Identity => exact_identity(&first, &prefix, self.url.as_str()).await,
                Case::Page => page_writers(&first, &second, &prefix).await,
                Case::Code => code_consumers(&first, &second, &prefix).await,
                Case::Jobs => job_workers(&first, &second, &prefix).await,
                Case::Editors => active_editors(&first, &prefix).await,
                Case::Substrings => substrings(&first, &prefix).await,
                Case::NumericTags => numeric_tags(&first, &prefix).await,
                Case::AdminFilters => admin_filters(&first, &prefix).await,
                Case::Slugs => canonical_slugs(&first, &prefix).await,
                Case::NullOrdering => null_ordering(&first, &prefix).await,
                Case::NavBatches => navigable_batches(&first, &prefix).await,
            }
        })
        .catch_unwind()
        .await;
        close(&first).await;
        close(&second).await;
        result.unwrap_or_else(|panic| resume_unwind(panic))
    }
}

async fn run(kind: DbKind, case: Case) -> TestResult {
    let isolated = Namespace::create_with_prefix(kind).await?;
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
    drop(db);
    mirror_schema_upgrade(first, prefix).await?;
    Ok(())
}

const MIRROR_BATCH: &str = "2026_12_19_000001_create_markdown_mirror_tables";

async fn mirror_schema_upgrade(pool: &DbPool, prefix: &TablePrefix) -> TestResult {
    let kind = pool.kind();
    let table = |name| prefix.quoted_table(kind, name);
    let mirrors = table("oxshelf_mirrors");
    let entries = table("oxshelf_mirror_entries");
    let ledger = table("oxshelf_migrations");
    let repo = Repository::new(pool.clone(), prefix.clone());
    let admin = repo.user_context(1).await?;
    let book = book(&repo, &admin).await?;
    let mut db = pool.acquire().await?;
    let book_id = i64::try_from(book.id)?;
    let insert = |key: &'static str| {
        sql(format!("INSERT INTO {mirrors} (book_id,id_key) VALUES (?,?)"))
            .bind(book_id)
            .bind(key)
    };
    db.execute(insert("Key ")).await?;
    assert!(db.execute(insert("key")).await.is_err(), "book_id must be unique");
    let mirror = row(
        &mut db,
        sql(format!("SELECT id FROM {mirrors} WHERE id_key=?")).bind("Key "),
    )
    .await?
    .integer(0)?;
    for key in ["key ", "Key"] {
        assert!(
            db.fetch_optional(sql(format!("SELECT id FROM {mirrors} WHERE id_key=?")).bind(key))
                .await?
                .is_none()
        );
    }
    let index = "oxshelf_mirror_ent_mirror_idx";
    let entries_name = format!("{}oxshelf_mirror_entries", prefix.as_str());
    let index_count = match kind {
        DbKind::MySql | DbKind::MariaDb => Sql::new(
            "SELECT COUNT(*) FROM information_schema.statistics
             WHERE table_schema=DATABASE() AND table_name=? AND index_name=? AND column_name='mirror_id'",
        ),
        DbKind::Postgres => Sql::new(
            "SELECT COUNT(*) FROM pg_indexes
             WHERE schemaname=current_schema() AND tablename=? AND indexname=? AND indexdef LIKE '%(mirror_id)'",
        ),
        DbKind::Sqlite => Sql::new(
            "SELECT COUNT(*) FROM pragma_index_list(?) AS i JOIN pragma_index_info(i.name) AS c
             WHERE i.name=? AND c.name='mirror_id'",
        ),
    };
    let index_name = if matches!(kind, DbKind::MySql | DbKind::MariaDb) {
        index.to_owned()
    } else {
        format!("{}{index}", prefix.as_str())
    };
    assert_eq!(
        row(
            &mut db,
            index_count.bind(entries_name.as_str()).bind(index_name.as_str())
        )
        .await?
        .integer(0)?,
        1,
    );
    let identity = "path:".to_owned() + &"x".repeat(995);
    let hash = "a".repeat(64);
    let source_hash = "b".repeat(64);
    let entry = |mirror_id, identity_hash: &str, id| {
        oxshelf_core::db::query(AssertSqlSafe(format!(
        "INSERT INTO {entries} (mirror_id,identity_hash,identity,entity_type,entity_id,source_path,source_hash)
         VALUES (?,?,?,'page',?,?,?)"
    ))).bind(mirror_id).bind(identity_hash).bind(identity.as_str()).bind(id).bind("guide.md").bind(source_hash.as_str())
    };
    entry(mirror, hash.as_str(), 42_i64).execute(&mut db).await?;
    assert!(
        entry(mirror, &"c".repeat(64), 42_i64)
            .execute(&mut db)
            .await
            .is_err(),
        "entity key must be unique"
    );
    assert!(
        entry(mirror, hash.as_str(), 43_i64)
            .execute(&mut db)
            .await
            .is_err(),
        "identity key must be unique"
    );
    assert!(
        entry(mirror, &hash.to_uppercase(), 43_i64)
            .execute(&mut db)
            .await
            .is_err(),
        "identity hash must be lowercase"
    );
    assert!(
        entry(mirror + 1, hash.as_str(), 43_i64)
            .execute(&mut db)
            .await
            .is_err(),
        "entry must reference a mirror"
    );
    assert_eq!(
        row(&mut db, sql(format!("SELECT identity FROM {entries}")))
            .await?
            .text(0)?,
        identity
    );
    drop(db);

    let trash = oxshelf_core::trash::TrashCan::new(&repo);
    let deletion = trash.soft_destroy_book(&admin, book.id).await?;
    let mut db = pool.acquire().await?;
    assert_eq!(
        row(&mut db, sql(format!("SELECT COUNT(*) FROM {mirrors}")))
            .await?
            .integer(0)?,
        1
    );
    drop(db);
    trash.destroy_from_deletion(&admin, deletion).await?;
    let mut db = pool.acquire().await?;
    for table in [&mirrors, &entries] {
        assert_eq!(
            row(&mut db, sql(format!("SELECT COUNT(*) FROM {table}")))
                .await?
                .integer(0)?,
            0
        );
    }

    db.execute(sql(format!("DROP TABLE {entries}"))).await?;
    db.execute(sql(format!("DROP TABLE {mirrors}"))).await?;
    db.execute(sql(format!("DELETE FROM {ledger} WHERE migration=?")).bind(MIRROR_BATCH))
        .await?;
    let ledger_rows = format!("SELECT migration, applied_at FROM {ledger} ORDER BY migration");
    let read = async |db: &mut DbConn| -> TestResult<Vec<(String, time::OffsetDateTime)>> {
        db.fetch_all(sql(ledger_rows.clone()))
            .await?
            .iter()
            .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
            .collect()
    };
    let before = read(&mut db).await?;
    assert_eq!(schema::migrate_db(pool, prefix).await?, Baseline::Existing);
    let after = read(&mut db).await?;
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(&after[..before.len()], before);
    assert_eq!(after.last().ok_or("missing migration")?.0, MIRROR_BATCH);
    assert_eq!(schema::migrate_db(pool, prefix).await?, Baseline::Existing);
    assert_eq!(read(&mut db).await?, after);
    for table in [&mirrors, &entries] {
        db.execute(sql(format!("SELECT 1 FROM {table} WHERE 1=0")))
            .await?;
    }
    db.execute(sql(format!(
        "INSERT INTO {ledger} (migration) VALUES ('unknown_migration')"
    )))
    .await?;
    assert!(schema::migrate_db(pool, prefix).await.is_err());
    Ok(())
}

async fn exact_identity(pool: &DbPool, prefix: &TablePrefix, url: &str) -> TestResult {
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

    let table = prefix.quoted_table(pool.kind(), "api_tokens");
    let hash = bcrypt::hash("fixture-token-secret", 4)?;
    db.execute(sql(format!(
        "INSERT INTO {table}(name,token_id,secret,user_id,expires_at) VALUES ('Fixture','tok',?,1,'2099-12-31')"
    )).bind(hash.as_str())).await?;
    // Exercise the compatibility constructor on a raw pool that has never
    // gone through DbPool's connection setup or server-family detection.
    let raw = if matches!(pool.kind(), DbKind::MySql | DbKind::MariaDb) {
        Some(sqlx::MySqlPool::connect(url).await?)
    } else {
        None
    };
    let repo = match &raw {
        Some(raw) => Repository::new(raw.clone(), prefix.clone()),
        None => Repository::new(pool.clone(), prefix.clone()),
    };
    let repo = repo.with_auth_options(&OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("APP_URL", "https://example.test"),
        ("BCRYPT_ROUNDS", "4"),
    ])?);
    let api = ApiTokenRepo::new(&repo);
    assert_eq!(
        api.authenticate_header(Some("Token tok:fixture-token-secret"))
            .await?
            .id(),
        1
    );
    for id in ["tok ", "Tok"] {
        let header = format!("Token {id}:fixture-token-secret");
        assert!(matches!(
            api.authenticate_header(Some(&header)).await,
            Err(ApiAuthError::UnknownToken)
        ));
    }
    assert_eq!(repo.api_token("tok").await?.map(|token| token.user_id), Some(1));
    for id in ["tok ", "Tok"] {
        assert!(repo.api_token(id).await?.is_none());
    }
    let oauth = repo.mcp_oauth();
    for (id, name) in [("client1", "tok"), ("client2", "tok "), ("client3", "Tok")] {
        assert_eq!(
            oauth.find_client(name).await?.map(|client| client.id).as_deref(),
            Some(id)
        );
    }
    assert!(oauth.find_client("Tok ").await?.is_none());
    assert!(oauth.connections(1).await?.is_empty());
    let grants = prefix.quoted_table(pool.kind(), "mcp_grants");
    let tokens = prefix.quoted_table(pool.kind(), "mcp_tokens");
    db.execute(sql(format!(
        "INSERT INTO {grants}(id,mcp_oauth_client_id,user_id,scopes,family) VALUES ('grant','client1',1,'[]','unknown')"
    ))).await?;
    let token = "Fixture-oauth-token";
    let digest = laravel_rust_mcp_oauth::protocol::secret::digest(token);
    let now = time::OffsetDateTime::now_utc();
    db.execute(
        sql(format!(
            "INSERT INTO {tokens}(mcp_grant_id,access_hash,access_expires_at) VALUES ('grant',?,?)"
        ))
        .bind(digest.as_str())
        .bind(oxshelf_core::db::DbValue::Timestamp(
            now + time::Duration::days(1),
        )),
    )
    .await?;
    assert_eq!(
        oauth
            .authenticate_access_token(token, now)
            .await?
            .map(|access| access.grant.user_id),
        Some(1)
    );
    for absent in ["fixture-oauth-token", "Fixture-oauth-token "] {
        assert!(oauth.authenticate_access_token(absent, now).await?.is_none());
    }
    account_and_media_identity(&repo, &mut db, prefix, hash.as_str()).await?;
    if let Some(raw) = raw {
        raw.close().await;
    }
    Ok(())
}

async fn account_and_media_identity(
    repo: &Repository,
    db: &mut DbConn,
    prefix: &TablePrefix,
    password_hash: &str,
) -> TestResult {
    let table = |name| prefix.quoted_table(db.kind(), name);
    let users = table("users");
    let social = table("social_accounts");
    let reset = table("password_resets");
    let images = table("images");
    let accounts = [
        (AccountToken::Invite, table("user_invites")),
        (AccountToken::EmailConfirmation, table("email_confirmations")),
    ];
    let token = "A12345678901234567890123";
    let lower = token.to_ascii_lowercase();
    db.execute(
        sql(format!(
            "UPDATE {users} SET password=?,external_auth_id='Subject' WHERE id=1"
        ))
        .bind(password_hash),
    )
    .await?;
    let admin = repo.user_context(1).await?;
    repo.change_password(&admin, "fixture-token-secret", "changed-example-password")
        .await?;
    let updated = row(db, sql(format!("SELECT password FROM {users} WHERE id=1"))).await?;
    assert!(bcrypt::verify("changed-example-password", updated.text(0)?)?);
    let registration = RegistrationService::new(repo);
    assert_eq!(
        registration
            .find_by_external_auth_id("Subject")
            .await?
            .map(|u| u.id),
        Some(1)
    );
    for wrong in ["subject", "Subject "] {
        assert!(registration.find_by_external_auth_id(wrong).await?.is_none());
    }

    db.execute(sql(format!(
        "INSERT INTO {social} (user_id,driver,driver_id,avatar) VALUES (1,'github','Subject','')"
    )))
    .await?;
    let linked = SocialAccountRepo::new(repo);
    assert!(linked.find_by_driver_id("github", "Subject").await?.is_some());
    for wrong in ["subject", "Subject "] {
        assert!(linked.find_by_driver_id("github", wrong).await?.is_none());
    }

    for (kind, table) in accounts {
        db.execute(
            sql(format!(
                "INSERT INTO {table} (user_id,token,created_at) VALUES (1,?,CURRENT_TIMESTAMP)"
            ))
            .bind(token),
        )
        .await?;
        assert_eq!(repo.verify_account_token(kind, token).await?, Some(1));
        assert_eq!(repo.verify_account_token(kind, &lower).await?, None);
    }
    let email = "reset@example.test";
    let reset_hash = bcrypt::hash(token, 4)?;
    db.execute(
        sql(format!(
            "INSERT INTO {reset} (email,token,created_at) VALUES (?,?,CURRENT_TIMESTAMP)"
        ))
        .bind(email)
        .bind(reset_hash.as_str()),
    )
    .await?;
    assert!(repo.verify_password_reset(email, token).await?);
    assert!(!repo.verify_password_reset(email, &lower).await?);

    let config = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("STORAGE_TYPE", "local_secure_restricted"),
    ])?;
    let root = tempfile::tempdir()?;
    let disks = MediaStorage::new(&config, root.path())?;
    let service = ImageService::new(repo, &disks);
    let path = "uploads/images/system/Exact.png";
    let wrong = "uploads/images/system/exact.png";
    let url = "https://example.test/uploads/images/system/Exact.png";
    let local = root.path().join("public/uploads/images/system");
    std::fs::create_dir_all(&local)?;
    let png = Image::create(1, 1)?.to_png()?.into_bytes();
    for file in ["Exact.png", "exact.png"] {
        std::fs::write(local.join(file), &png)?;
    }
    db.execute(
        sql(format!(
            "INSERT INTO {images} (name,path,url,type,created_by) VALUES ('Fixture',?,?,'system',1)"
        ))
        .bind(path)
        .bind(url),
    )
    .await?;
    assert!(service.serve(Some(&admin), path).await.is_ok());
    assert!(matches!(
        service.serve(Some(&admin), wrong).await,
        Err(DomainError::NotFound)
    ));
    service.delete_system_image_by_url(&admin, wrong).await?;
    assert!(service.serve(Some(&admin), path).await.is_ok());
    service.delete_system_image_by_url(&admin, url).await?;
    assert!(matches!(
        service.serve(Some(&admin), path).await,
        Err(DomainError::NotFound)
    ));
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

async fn book(repo: &Repository, admin: &oxshelf_core::auth::UserContext) -> TestResult<EntityKey> {
    Ok(repo
        .create_book(
            admin,
            &ContainerInput {
                name: "My Book",
                ..Default::default()
            },
        )
        .await?
        .entity
        .key)
}

async fn page(
    repo: &Repository,
    admin: &oxshelf_core::auth::UserContext,
    book: EntityKey,
    name: &str,
) -> TestResult<EntityKey> {
    Ok(repo
        .create_page(
            admin,
            book.id,
            None,
            &PageInput {
                name: Some(name),
                html: Some("<p>Published page</p>"),
                ..Default::default()
            },
        )
        .await?
        .entity
        .key)
}

async fn active_editors(pool: &DbPool, prefix: &TablePrefix) -> TestResult {
    use oxshelf_core::db::DbValue;
    use time::{Duration, OffsetDateTime};

    let repo = Repository::new(pool.clone(), prefix.clone());
    let admin = repo.user_context(1).await?;
    let user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Other Editor",
                email: "editor@example.test",
                role_ids: &[1],
                password: None,
            },
        )
        .await?;
    let other = repo.user_context(user.id).await?;
    let book = book(&repo, &admin).await?;
    let page = page(&repo, &admin, book, "Published Page").await?;
    let mut db = pool.acquire().await?;
    let entities = prefix.quoted_table(pool.kind(), "entities");
    let revisions = prefix.quoted_table(pool.kind(), "page_revisions");
    let now = OffsetDateTime::now_utc();
    db.execute(
        sql(format!(
            "UPDATE {entities} SET updated_at=? WHERE id=? AND type='page'"
        ))
        .bind(DbValue::Timestamp(now - Duration::hours(2)))
        .bind(i64::try_from(page.id)?),
    )
    .await?;
    assert_eq!(repo.active_page_editors(&admin, page.id).await?, (0, None));
    let input = |name| PageInput {
        name: Some(name),
        ..Default::default()
    };
    repo.save_draft(&admin, page.id, &input("My draft")).await?;
    repo.save_draft(&other, page.id, &input("Other draft")).await?;
    repo.save_draft(&other, page.id, &input("Updated draft")).await?;
    assert_eq!(
        repo.active_page_editors(&admin, page.id).await?,
        (1, Some("Other Editor".to_owned()))
    );
    assert_eq!(
        repo.user_draft(&other, page.id)
            .await?
            .ok_or("missing autosave")?
            .name,
        "Updated draft"
    );
    assert_eq!(
        repo.visible_entity(&admin, page)
            .await?
            .ok_or("missing page")?
            .name,
        "Published Page"
    );
    db.execute(
        sql(format!(
            "UPDATE {revisions} SET updated_at=? WHERE page_id=? AND created_by=? AND type='update_draft'"
        ))
        .bind(DbValue::Timestamp(now - Duration::minutes(61)))
        .bind(i64::try_from(page.id)?)
        .bind(i64::from(other.id())),
    )
    .await?;
    assert_eq!(repo.active_page_editors(&admin, page.id).await?, (0, None));
    Ok(())
}

async fn substrings(pool: &DbPool, prefix: &TablePrefix) -> TestResult {
    let kind = pool.kind();
    let repo = Repository::new(pool.clone(), prefix.clone());
    let admin = repo.user_context(1).await?;
    assert_eq!(
        repo.users_for_picker(&admin, "dMi")
            .await?
            .iter()
            .map(|u| u.id)
            .collect::<Vec<_>>(),
        [1]
    );
    assert!(repo.users_for_picker(&admin, "%_").await?.is_empty());

    let book = book(&repo, &admin).await?;
    let page = page(&repo, &admin, book, "My Page").await?;
    for name in ["Template 50%_A", "Template 50%_B", "Template 50XX"] {
        repo.create_page(
            &admin,
            book.id,
            None,
            &PageInput {
                name: Some(name),
                template: Some(true),
                html: Some("<p>Template</p>"),
                ..Default::default()
            },
        )
        .await?;
    }
    let (page_two, total) = repo.editor_templates(&admin, "template 50%_", 2, 1).await?;
    assert_eq!(total, 2);
    assert_eq!(
        page_two.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
        ["Template 50%_B"]
    );

    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    let root = tempfile::tempdir()?;
    let disks = MediaStorage::new(&config, root.path())?;
    let images = ImageService::new(&repo, &disks);
    let mut db = pool.acquire().await?;
    let table = prefix.quoted_table(kind, "images");
    let url = "https://example.test/50%_image.png";
    for (name, path, url) in [
        ("Café [Progress] 50%_Image", "uploads/images/gallery/one.png", url),
        (
            "Progress 50XXImage",
            "uploads/images/gallery/two.png",
            "https://example.test/other.png",
        ),
    ] {
        db.execute(
            sql(format!(
                "INSERT INTO {table} (name,path,url,type,uploaded_to,created_by) VALUES (?,?,?,'gallery',?,1)"
            ))
            .bind(name)
            .bind(path)
            .bind(url)
            .bind(i64::try_from(page.id)?),
        )
        .await?;
    }
    let filter = |search| GalleryFilter {
        page: 1,
        uploaded_to: None,
        filter_type: None,
        search: Some(search),
    };
    let (matches, _) = images
        .list(&admin, PageImageKind::Gallery, filter("50%_Image"))
        .await?;
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].url, url);
    for search in ["50%_image", "CAFÉ [pROGRESS]"] {
        let (same, _) = images
            .list(&admin, PageImageKind::Gallery, filter(search))
            .await?;
        assert_eq!(same.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(), [url]);
    }
    let (accent_matches, _) = images
        .list(&admin, PageImageKind::Gallery, filter("CAFE"))
        .await?;
    if matches!(kind, DbKind::MySql | DbKind::MariaDb) {
        assert_eq!(
            accent_matches.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
            [url]
        );
    } else {
        assert!(accent_matches.is_empty());
    }
    let pages = prefix.quoted_table(kind, "entity_page_data");
    let set = format!("UPDATE {pages} SET html=? WHERE page_id=?");
    db.execute(
        sql(set.clone())
            .bind(r#"<img src="https://example.test/50XXimage.png">"#)
            .bind(i64::try_from(page.id)?),
    )
    .await?;
    assert!(images.usage(&admin, &matches[0]).await?.is_empty());
    let html = format!(r#"<img src="{url}">"#);
    db.execute(sql(set).bind(html.as_str()).bind(i64::try_from(page.id)?))
        .await?;
    assert_eq!(
        images
            .usage(&admin, &matches[0])
            .await?
            .iter()
            .map(|e| e.key)
            .collect::<Vec<_>>(),
        [page]
    );
    Ok(())
}

async fn numeric_tags(pool: &DbPool, prefix: &TablePrefix) -> TestResult {
    let repo = Repository::new(pool.clone(), prefix.clone());
    let admin = repo.user_context(1).await?;
    let book = book(&repo, &admin).await?;
    let high = page(&repo, &admin, book, "Priority 10").await?;
    let low = page(&repo, &admin, book, "Priority 2").await?;
    let text = page(&repo, &admin, book, "Priority label").await?;
    let mut db = pool.acquire().await?;
    let tags = prefix.quoted_table(pool.kind(), "tags");
    let order = TablePrefix::default().quoted_table(pool.kind(), "order");
    for (key, value) in [(high, "10"), (low, "2"), (text, "high")] {
        db.execute(sql(format!("INSERT INTO {tags} (entity_id,entity_type,name,value,{order}) VALUES (?,'page','priority',?,0)"))
            .bind(i64::try_from(key.id)?).bind(value)).await?;
    }
    for (query, expected) in [
        ("[priority>5]", high),
        ("[priority<5]", low),
        ("[priority>=10]", high),
        ("[priority<=2]", low),
        ("[priority=10]", high),
        ("[priority!=10]", low),
        ("[priority=high]", text),
    ] {
        let result = SearchRunner::new(&repo, &admin)
            .run(
                &SearchOptions::parse(query, true),
                SearchScope::Book(book.id),
                1,
                10,
            )
            .await?;
        assert_eq!(
            result.results.iter().map(|r| r.entity.key).collect::<Vec<_>>(),
            [expected],
            "{query}"
        );
    }
    let mut expected = Vec::new();
    let mut fraction = None;
    for (value, matches) in [
        ("1e2", true),
        ("+2e+4", true),
        ("1.5E-3", false),
        ("1.7976931348623157e308", true),
        ("9e999", false),
        ("-9e999", false),
        ("9.9e308", false),
        ("1.7976931348623159e308", false),
        ("1e9999", false),
        ("Infinity", false),
        ("NaN", false),
        ("100\n", false),
    ] {
        let title = format!("Numeric edge case {:?}", value);
        let key = page(&repo, &admin, book, &title).await?;
        db.execute(sql(format!("INSERT INTO {tags} (entity_id,entity_type,name,value,{order}) VALUES (?,'page','priority',?,0)"))
            .bind(i64::try_from(key.id)?).bind(value)).await?;
        if value == "1.5E-3" {
            fraction = Some(key);
        }
        if matches {
            expected.push(key.id);
        }
    }
    let runner = SearchRunner::new(&repo, &admin);
    let result = runner
        .run(
            &SearchOptions::parse("[priority>50]", true),
            SearchScope::Book(book.id),
            1,
            10,
        )
        .await?;
    let mut actual = result.results.iter().map(|r| r.entity.key.id).collect::<Vec<_>>();
    actual.sort_unstable();
    assert_eq!(actual, expected);
    let result = runner
        .run(
            &SearchOptions::parse("[priority<0]", true),
            SearchScope::Book(book.id),
            1,
            10,
        )
        .await?;
    assert!(result.results.is_empty());
    let result = runner
        .run(
            &SearchOptions::parse("[priority=0.0015]", true),
            SearchScope::Book(book.id),
            1,
            10,
        )
        .await?;
    assert_eq!(result.results.first().map(|r| r.entity.key), fraction);
    assert_eq!(result.total, 1);

    let mut zeros = Vec::new();
    for (title, value) in [
        ("Zero with a large exponent", "0e1000"),
        ("Negative zero with a large exponent", "-0.0e9999"),
        (
            "Fractional zero with a very large exponent",
            "+.00e+99999999999999999999",
        ),
        ("Positive underflow with four-digit exponent", "1e-1000"),
        ("Negative underflow with large exponent", "-2.5e-9999"),
        ("Fractional underflow with padded exponent", "+.5e-0001000"),
    ] {
        let key = page(&repo, &admin, book, title).await?;
        db.execute(sql(format!("INSERT INTO {tags} (entity_id,entity_type,name,value,{order}) VALUES (?,'page','priority',?,0)"))
            .bind(i64::try_from(key.id)?).bind(value)).await?;
        zeros.push(key.id);
    }
    let overflow = page(&repo, &admin, book, "Overflow with four-digit exponent").await?;
    db.execute(sql(format!("INSERT INTO {tags} (entity_id,entity_type,name,value,{order}) VALUES (?,'page','priority','1e+1000',0)"))
        .bind(i64::try_from(overflow.id)?)).await?;
    for query in [
        "[priority=0]",
        "[priority=1e-1000]",
        "[priority<0.0015]",
        "[priority>-1] [priority<0.0015]",
    ] {
        let result = runner
            .run(
                &SearchOptions::parse(query, true),
                SearchScope::Book(book.id),
                1,
                10,
            )
            .await?;
        let mut actual = result.results.iter().map(|r| r.entity.key.id).collect::<Vec<_>>();
        actual.sort_unstable();
        assert_eq!(actual, zeros, "{query}");
    }
    Ok(())
}

async fn admin_filters(pool: &DbPool, prefix: &TablePrefix) -> TestResult {
    use oxshelf_core::db::DbValue;
    let repo = Repository::new(pool.clone(), prefix.clone());
    let admin = repo.user_context(1).await?;
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    let ts = time::macros::datetime!(2024-06-01 10:30:00 UTC);
    let mut db = pool.acquire().await?;
    for listing in [AdminListing::Users, AdminListing::Roles] {
        let table = prefix.quoted_table(
            pool.kind(),
            match listing {
                AdminListing::Users => "users",
                _ => "roles",
            },
        );
        db.execute(
            sql(format!(
                "UPDATE {table} SET external_auth_id='oidc-sub-abc',created_at=? WHERE id=1"
            ))
            .bind(DbValue::Timestamp(ts)),
        )
        .await?;
        for (operator, timestamp, total) in [
            ("filter[created_at]", "2024-06-01T10:30:00Z", 1),
            ("filter[created_at]", "2024-06-01T12:30:00+02:00", 1),
            ("filter[created_at]", "2024-06-01T04:30:00-06:00", 1),
            ("filter[created_at:gt]", "2024-06-01T12:29:59+02:00", 1),
            ("filter[created_at:gt]", "2024-06-01T12:30:00+02:00", 0),
        ] {
            let result = repo
                .admin_api_listing(
                    &admin,
                    &config,
                    listing,
                    [
                        ("filter[external_auth_id]", "oidc-sub-abc"),
                        (operator, timestamp),
                    ],
                )
                .await?;
            assert_eq!(result.total, total, "{operator} {timestamp}");
            if total == 1 {
                assert_eq!(result.data[0]["id"], 1);
            }
        }
    }
    Ok(())
}

async fn canonical_slugs(pool: &DbPool, prefix: &TablePrefix) -> TestResult {
    let repo = Repository::new(pool.clone(), prefix.clone());
    let admin = repo.user_context(1).await?;
    let book = book(&repo, &admin).await?;
    let page = page(&repo, &admin, book, "My Page").await?;
    for (key, slug, parent) in [(book, "My-Book", None), (page, "My-Page", Some(book.id))] {
        let result = repo
            .visible_by_slug(&admin, key.kind, slug, parent)
            .await?
            .ok_or("missing canonical slug")?;
        assert_eq!(result.key, key);
    }
    let history = prefix.quoted_table(pool.kind(), "slug_history");
    pool.acquire().await?.execute(sql(format!(
        "INSERT INTO {history} (sluggable_type,sluggable_id,slug,parent_slug) VALUES ('page',?,'old-page','old-book')"
    )).bind(i64::try_from(page.id)?)).await?;
    assert_eq!(
        SlugHistory::new(&repo)
            .lookup_entity_id_using_slugs(&admin, EntityType::Page, "Old-Page", Some("Old-Book"))
            .await?,
        Some(page.id)
    );
    let chapter = repo
        .create_chapter(
            &admin,
            book.id,
            &ContainerInput {
                name: "My Chapter",
                ..Default::default()
            },
        )
        .await?
        .entity
        .key;
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    let root = tempfile::tempdir()?;
    let disk = MediaStorage::new(&config, root.path())?;
    let export = ExportFormatter::new(&repo, &admin, &disk, &config);
    for (expected, slug, title) in [
        (page, "My-Page", "My Page"),
        (chapter, "My-Chapter", "My Chapter"),
    ] {
        let key = export
            .key_for_slugs("My-BoOk", Some((expected.kind, slug)))
            .await?;
        assert_eq!(key, expected);
        let doc = export.load(key, ExportFormat::Plaintext).await?;
        assert!(export.text(&doc).await?.contains(title));
    }
    Ok(())
}

async fn null_ordering(pool: &DbPool, prefix: &TablePrefix) -> TestResult {
    let repo = Repository::new(pool.clone(), prefix.clone());
    let admin = repo.user_context(1).await?;
    let book = book(&repo, &admin).await?;
    let viewed = page(&repo, &admin, book, "Viewed and commented").await?;
    let unviewed = page(&repo, &admin, book, "Unviewed and uncommented").await?;
    let undated = page(&repo, &admin, book, "Commented without a timestamp").await?;
    let mut db = pool.acquire().await?;
    let views = prefix.quoted_table(pool.kind(), "views");
    db.execute(
        sql(format!(
            "INSERT INTO {views} (user_id,viewable_id,viewable_type,views) VALUES (1,?,'page',2)"
        ))
        .bind(i64::try_from(viewed.id)?),
    )
    .await?;
    let comments = prefix.quoted_table(pool.kind(), "comments");
    db.execute(
        sql(format!(
            "INSERT INTO {comments} (commentable_id,commentable_type,content_ref,archived,created_at)
        VALUES (?,'page','',FALSE,CURRENT_TIMESTAMP)"
        ))
        .bind(i64::try_from(viewed.id)?),
    )
    .await?;
    db.execute(
        sql(format!(
            "INSERT INTO {comments} (commentable_id,commentable_type,content_ref,archived,created_at)
            VALUES (?,'page','',FALSE,NULL)"
        ))
        .bind(i64::try_from(undated.id)?),
    )
    .await?;
    let favourites = Favourites::new(&repo);
    favourites.set(&admin, viewed, true).await?;
    favourites.set(&admin, unviewed, true).await?;
    assert_eq!(
        favourites
            .list(&admin, 0)
            .await?
            .iter()
            .map(|e| e.entity.key)
            .collect::<Vec<_>>(),
        [viewed, unviewed]
    );
    assert_eq!(
        favourites
            .list(&admin, 1)
            .await?
            .iter()
            .map(|e| e.entity.key)
            .collect::<Vec<_>>(),
        [unviewed]
    );
    let search = SearchRunner::new(&repo, &admin);
    let options = SearchOptions::parse("{sort_by:last_commented}", true);
    // BookStack excludes uncommented pages from this sort. An undated
    // comment still qualifies, but sorts below a dated comment.
    for (number, expected) in [(1, viewed), (2, undated)] {
        let result = search
            .run(&options, SearchScope::Book(book.id), number, 1)
            .await?;
        assert_eq!(result.total, 2);
        assert_eq!(result.results[0].entity.key, expected);
    }
    let chapter = repo
        .create_chapter(
            &admin,
            book.id,
            &ContainerInput {
                name: "Priority chapter",
                ..Default::default()
            },
        )
        .await?
        .entity
        .key;
    let child_a = repo
        .create_page(
            &admin,
            book.id,
            Some(chapter.id),
            &PageInput {
                name: Some("Has priority"),
                html: Some("<p>Child</p>"),
                ..Default::default()
            },
        )
        .await?
        .entity
        .key;
    let child_b = repo
        .create_page(
            &admin,
            book.id,
            Some(chapter.id),
            &PageInput {
                name: Some("Missing priority"),
                html: Some("<p>Child</p>"),
                ..Default::default()
            },
        )
        .await?
        .entity
        .key;
    let entities = prefix.quoted_table(pool.kind(), "entities");
    for (key, priority) in [
        (viewed, "0"),
        (unviewed, "NULL"),
        (child_a, "0"),
        (child_b, "NULL"),
    ] {
        db.execute(
            sql(format!(
                "UPDATE {entities} SET priority={priority} WHERE id=? AND type=?"
            ))
            .bind(i64::try_from(key.id)?)
            .bind(key.kind.as_str()),
        )
        .await?;
    }
    let empty = SearchOptions::parse("", true);
    for (scope, pair) in [
        (SearchScope::BookSiblings(book.id), [unviewed, viewed]),
        (SearchScope::Chapter(chapter.id), [child_b, child_a]),
    ] {
        let result = search.run(&empty, scope, 1, 10).await?;
        assert_eq!(
            result
                .results
                .iter()
                .map(|r| r.entity.key)
                .filter(|key| pair.contains(key))
                .collect::<Vec<_>>(),
            pair
        );
    }
    Ok(())
}

async fn navigable_batches(pool: &DbPool, prefix: &TablePrefix) -> TestResult {
    let repo = Repository::new(pool.clone(), prefix.clone());
    let admin = repo.user_context(1).await?;
    let role = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Limited Reader",
                permissions: &[
                    Permission::BookshelfViewAll,
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                ],
                ..Default::default()
            },
        )
        .await?;
    let reader_user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "jane-nav-batch@example.test",
                password: Some("password123456"),
                role_ids: &[role.id],
            },
        )
        .await?;
    let shelf = repo
        .create_shelf(
            &admin,
            &ContainerInput {
                name: "Core Shelf",
                ..Default::default()
            },
        )
        .await?;
    let visible_book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Visible Book",
                tags: Some(vec![Tag {
                    name: "public".into(),
                    value: "v2".into(),
                }]),
                ..Default::default()
            },
        )
        .await?;
    let hidden_book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Hidden Book",
                ..Default::default()
            },
        )
        .await?;
    repo.attach_shelf_book(&admin, shelf.entity.key.id, visible_book.entity.key.id)
        .await?;
    repo.attach_shelf_book(&admin, shelf.entity.key.id, hidden_book.entity.key.id)
        .await?;
    repo.create_page(
        &admin,
        visible_book.entity.key.id,
        None,
        &PageInput {
            name: Some("Published Page"),
            html: Some("<p>Live</p>"),
            tags: Some(vec![Tag {
                name: "ops".into(),
                value: String::new(),
            }]),
            ..Default::default()
        },
    )
    .await?;
    let _draft = repo
        .create_draft_page(&admin, visible_book.entity.key.id, None)
        .await?;
    let hidden_page = repo
        .create_page(
            &admin,
            hidden_book.entity.key.id,
            None,
            &PageInput {
                name: Some("Hidden Book Page"),
                html: Some("<p>Secret</p>"),
                tags: Some(vec![Tag {
                    name: "secret-tag".into(),
                    value: "hidden".into(),
                }]),
                ..Default::default()
            },
        )
        .await?;
    PermissionsUpdater::new(&repo)
        .update_entity_permissions(
            &admin,
            hidden_book.entity.key,
            &[
                EntityPermissionRule {
                    role_id: 1,
                    view: true,
                    create: true,
                    update: true,
                    delete: true,
                },
                EntityPermissionRule {
                    role_id: 0,
                    view: false,
                    create: false,
                    update: false,
                    delete: false,
                },
            ],
            None,
        )
        .await?;
    // Grant direct view on hidden_page while parent hidden_book remains denied.
    PermissionsUpdater::new(&repo)
        .update_entity_permissions(
            &admin,
            hidden_page.entity.key,
            &[EntityPermissionRule {
                role_id: role.id,
                view: true,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;

    let reader = repo.user_context(reader_user.id).await?;
    let links = repo
        .visible_shelf_book_links(&reader, &[shelf.entity.key.id, shelf.entity.key.id])
        .await?;
    assert_eq!(
        links.get(&shelf.entity.key.id),
        Some(&vec![visible_book.entity.key.id]),
        "visible_shelf_book_links must return deduplicated visible book IDs only"
    );

    let counts = repo
        .visible_book_published_page_counts(&reader, &[visible_book.entity.key.id, hidden_book.entity.key.id])
        .await?;
    assert_eq!(counts.get(&visible_book.entity.key.id), Some(&1));
    assert_eq!(counts.get(&hidden_book.entity.key.id), None);

    let tags_repo = TagRepo::new(&repo);
    let book_tags = tags_repo
        .for_entities(&reader, EntityType::Book, &[visible_book.entity.key.id])
        .await?;
    assert_eq!(
        book_tags.get(&visible_book.entity.key.id),
        Some(&vec![Tag {
            name: "public".into(),
            value: "v2".into(),
        }])
    );

    let nav_tags = tags_repo
        .list_navigable_with_counts(&reader, "", "", true, true, 0)
        .await?;
    assert!(nav_tags.iter().any(|t| t.name == "public" && t.book_count == 1));
    assert!(nav_tags.iter().any(|t| t.name == "ops" && t.page_count == 1));
    assert!(
        !nav_tags.iter().any(|t| t.name == "secret-tag"),
        "navigable tag counts must exclude pages whose parent book is hidden"
    );

    let batch = PermissionApplicator::new(&repo, &reader)
        .check_ownable_user_access_batch(
            &[visible_book.entity.clone(), hidden_book.entity.clone()],
            &[Permission::BookView, Permission::BookUpdate],
        )
        .await?;
    assert_eq!(batch.get(&visible_book.entity.key), Some(&vec![true, false]));
    assert_eq!(batch.get(&hidden_book.entity.key), Some(&vec![false, false]));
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

            $(#[$attr])*
            #[tokio::test]
            async fn published_page_autosaves_report_only_recent_editors() -> TestResult { run(DbKind::$kind, Case::Editors).await }

            $(#[$attr])*
            #[tokio::test]
            async fn picker_and_gallery_use_literal_substrings() -> TestResult { run(DbKind::$kind, Case::Substrings).await }

            $(#[$attr])*
            #[tokio::test]
            async fn numeric_tag_comparisons_ignore_text_values() -> TestResult { run(DbKind::$kind, Case::NumericTags).await }

            $(#[$attr])*
            #[tokio::test]
            async fn admin_filters_compare_external_ids_and_utc_instants() -> TestResult { run(DbKind::$kind, Case::AdminFilters).await }

            $(#[$attr])*
            #[tokio::test]
            async fn canonical_and_historical_slugs_are_case_insensitive() -> TestResult { run(DbKind::$kind, Case::Slugs).await }

            $(#[$attr])*
            #[tokio::test]
            async fn favourites_and_commented_search_paginate_nulls_last() -> TestResult { run(DbKind::$kind, Case::NullOrdering).await }

            $(#[$attr])*
            #[tokio::test]
            async fn navigable_batches_and_counts_match_across_engines() -> TestResult { run(DbKind::$kind, Case::NavBatches).await }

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
