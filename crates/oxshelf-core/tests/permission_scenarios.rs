//! BookStack v26.09.3 permission scenario fixtures, adapted under MIT (see NOTICE).
//!
//! Use `OXSHELF_PERMISSION_TEST_ENGINE` to select `mysql`, `mariadb`,
//! `postgres`, or `sqlite`. Server URLs use the same environment variables as
//! the Phase 1 suite. Without a selection, the suite uses MySQL when
//! `TEST_MYSQL_URL` is set and a fresh file-backed SQLite database otherwise.

#[path = "permission_scenarios/cases.rs"]
mod cases;
#[path = "common/cleanup.rs"]
mod cleanup;
#[path = "common/multi_engine.rs"]
mod multi_engine;
#[allow(dead_code)]
#[path = "common/mysql.rs"]
mod mysql;
#[path = "permission_scenarios/probe.rs"]
mod probe;

use std::{collections::BTreeMap, sync::OnceLock};

use std::panic::{AssertUnwindSafe, resume_unwind};

use futures_util::FutureExt;
use multi_engine::{Namespace, close};
use oxshelf_core::{
    db::{DbKind, DbPool, Sql},
    repository::Repository,
    schema::{TablePrefix, migrate_db},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Fixture {
    repo: Repository,
    pool: DbPool,
    prefix: TablePrefix,
}

impl Fixture {
    fn table(&self, name: &str) -> String {
        self.prefix.quoted_table(self.pool.kind(), name)
    }
}

async fn live<T, Fut>(test: T) -> Result
where
    T: FnOnce(Fixture) -> Fut,
    Fut: std::future::Future<Output = Result>,
{
    let kind = match std::env::var("OXSHELF_PERMISSION_TEST_ENGINE").as_deref() {
        Ok(name) => DbKind::from_driver(name).ok_or("invalid OXSHELF_PERMISSION_TEST_ENGINE")?,
        Err(std::env::VarError::NotPresent)
            if std::env::var_os("TEST_MYSQL_URL").is_some()
                || std::env::var_os("OXSHELF_REQUIRE_MYSQL_TESTS").as_deref() == Some("1".as_ref()) =>
        {
            DbKind::MySql
        }
        Err(std::env::VarError::NotPresent) => DbKind::Sqlite,
        Err(error) => return Err(std::io::Error::other(error.to_string()).into()),
    };
    if matches!(kind, DbKind::MySql | DbKind::MariaDb) {
        let key = if kind == DbKind::MariaDb {
            "TEST_MARIADB_URL"
        } else {
            "TEST_MYSQL_URL"
        };
        let url = std::env::var(key).map_err(|_| std::io::Error::other(format!("{key} is required")))?;
        let prefix = mysql::unique_prefix()?;
        let native = sqlx::mysql::MySqlPoolOptions::new()
            .max_connections(4)
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::query(
                        "SET SESSION sql_mode='STRICT_TRANS_TABLES,ONLY_FULL_GROUP_BY,NO_ENGINE_SUBSTITUTION'",
                    )
                    .execute(conn)
                    .await?;
                    Ok(())
                })
            })
            .connect(&url)
            .await?;
        let pool = DbPool::from_mysql(kind, native.clone())?;
        let result = AssertUnwindSafe(async {
            migrate_db(&pool, &prefix).await?;
            test(Fixture {
                repo: Repository::new(pool.clone(), prefix.clone()),
                pool: pool.clone(),
                prefix: prefix.clone(),
            })
            .await
        })
        .catch_unwind()
        .await;
        let cleaned = cleanup::cleanup(&native, &prefix).await;
        close(&pool).await;
        let outcome = result.unwrap_or_else(|panic| resume_unwind(panic));
        cleaned?;
        return outcome;
    }
    let namespace = Namespace::create(kind).await?;
    let result = AssertUnwindSafe(async {
        let pool = DbPool::connect(namespace.kind, namespace.url.as_str(), 4).await?;
        let prefix = TablePrefix::default();
        let result = AssertUnwindSafe(async {
            migrate_db(&pool, &prefix).await?;
            test(Fixture {
                repo: Repository::new(pool.clone(), prefix.clone()),
                pool: pool.clone(),
                prefix,
            })
            .await
        })
        .catch_unwind()
        .await;
        close(&pool).await;
        result.unwrap_or_else(|panic| resume_unwind(panic))
    })
    .catch_unwind()
    .await;
    let cleanup = namespace.clean().await;
    result.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleanup
}
use oxshelf_core::permissions::Permission::{PageViewAll as All, PageViewOwn as Own};
use probe::{
    Mutation::*,
    Observation,
    Owner::*,
    Scenario,
    ScenarioRole::{RoleA, RoleB},
    Scope::{Book as B, Chapter as C, Page as P},
    run,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct ExpectedFixture {
    generated_by: FixtureProvenance,
    scenarios: BTreeMap<String, Observation>,
}

#[derive(Deserialize)]
struct FixtureProvenance {
    generator: String,
    php: String,
    packages: BTreeMap<String, String>,
}

fn expected_fixture() -> Result<&'static ExpectedFixture> {
    static FIXTURE: OnceLock<std::result::Result<ExpectedFixture, String>> = OnceLock::new();
    match FIXTURE.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../conformance/bookstack/permission-scenarios.expected.json"
        ))
        .map_err(|error| error.to_string())
    }) {
        Ok(fixture) => Ok(fixture),
        Err(error) => Err(format!("failed to parse committed PHP permission fixture: {error}").into()),
    }
}

#[test]
fn committed_php_permission_fixture_has_35_scenarios_and_provenance() -> Result {
    let fixture = expected_fixture()?;
    assert_eq!(fixture.scenarios.len(), 35);
    assert_eq!(
        fixture.generated_by.generator,
        "conformance/bookstack/regenerate-baseline.sh"
    );
    assert!(fixture.generated_by.php.starts_with("8.4."));
    assert_eq!(
        fixture
            .generated_by
            .packages
            .get("bookstackapp/bookstack")
            .map(String::as_str),
        Some(oxshelf_core::schema::BOOKSTACK_TAG.trim_start_matches('v'))
    );
    Ok(())
}

// Each group uses a private, installed baseline. Reset only the tables that
// the scenarios write so the 35 oracle cases do not perform 35 sets of DDL.
async fn reset_scenario(f: &Fixture) -> Result {
    let mut tx = f.pool.begin_domain(&f.prefix).await?;
    for (name, condition) in [
        ("page_revisions", ""),
        ("entity_permissions", ""),
        ("joint_permissions", ""),
        ("entity_page_data", ""),
        ("entity_container_data", ""),
        ("entities", ""),
        ("activities", ""),
        ("users", " WHERE id>2"),
        ("roles", " WHERE id>4"),
    ] {
        let table = f.table(name);
        tx.execute(Sql::new(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table}{condition}"
        ))))
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn check_case(f: &Fixture, case_id: &str, scenario: Scenario) -> Result {
    let expected = expected_fixture()?
        .scenarios
        .get(case_id)
        .ok_or_else(|| format!("missing committed PHP fixture case {case_id}"))?;
    let has_second = scenario.second.is_some();
    let report = run(&f.repo, &f.pool, &f.prefix, scenario)
        .await
        .map_err(|error| format!("{case_id}: {error}"))?;
    assert_eq!(
        report.func_view, expected.func_view,
        "{case_id}: direct check vs PHP fixture"
    );
    assert_eq!(
        report.query_view, expected.query_view,
        "{case_id}: SQL visibility vs PHP fixture"
    );
    assert_eq!(
        report.expected_visible, expected.expected_visible,
        "{case_id}: expected visibility vs PHP fixture"
    );
    assert_eq!(
        report.joint_statuses, expected.joint_statuses,
        "{case_id}: joint_statuses vs PHP fixture"
    );
    assert_eq!(
        report.joint_statuses.len(),
        5 + usize::from(has_second),
        "{case_id}: joint role count"
    );
    assert_eq!(
        report.joint_statuses.first(),
        Some(&("Admin".to_owned(), 3, true)),
        "{case_id}: Admin status"
    );
    println!("{case_id}: conformed");
    Ok(())
}

macro_rules! tests {
    ($($group:ident { $($name:ident => ($first:expr, $second:expr, $steps:expr, $visible:expr);)+ })+) => {
        $(
            #[tokio::test]
            async fn $group() -> Result {
                live(|f| async move {
                    if matches!(f.pool.kind(), DbKind::MySql | DbKind::MariaDb) {
                        let mut conn = f.pool.acquire().await?;
                        let row = conn.fetch_optional(Sql::new("SELECT @@SESSION.sql_mode"))
                            .await?.ok_or("missing session SQL mode")?;
                        assert!(row.text(0)?.contains("ONLY_FULL_GROUP_BY"));
                    }
                    $(
                        let case_id = concat!(stringify!($group), "::", stringify!($name));
                        check_case(&f, case_id, Scenario {
                            first: $first,
                            second: $second,
                            steps: $steps,
                            visible: $visible,
                        }).await?;
                        reset_scenario(&f).await?;
                    )+
                    Ok(())
                }).await
            }
        )+
    };
}

cases::scenarios!(tests);

#[tokio::test]
async fn overlapping_entity_ids_keep_permissions_and_trash_separate() -> Result {
    use oxshelf_core::{
        entities::ContainerInput,
        models::{EntityKey, EntityType},
        permissions::{EntityPermissionRule, JointPermissionBuilder, PermissionsUpdater},
        trash::TrashCan,
    };
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let book = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Composite book",
                    ..Default::default()
                },
            )
            .await?
            .entity
            .key;
        let page = EntityKey::new(book.id, EntityType::Page);
        let id = i64::try_from(book.id)?;
        let entities = f.table("entities");
        let pages = f.table("entity_page_data");
        let mut tx = f.pool.begin_domain(&f.prefix).await?;
        tx.execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "INSERT INTO {entities} (id,type,name,slug,book_id,created_by,updated_by,owned_by)
             VALUES (?,'page','Composite page','composite-page',?,1,1,1)"
            )))
            .bind(id)
            .bind(id),
        )
        .await?;
        tx.execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "INSERT INTO {pages} (page_id,draft,template,revision_count,editor,html,text,markdown)
             VALUES (?,FALSE,FALSE,0,'wysiwyg','','','')"
            )))
            .bind(id),
        )
        .await?;
        tx.commit().await?;
        JointPermissionBuilder::new(repo).rebuild_for_all().await?;
        assert!(repo.visible_entity(&guest, book).await?.is_some());
        assert!(repo.visible_entity(&guest, page).await?.is_some());
        PermissionsUpdater::new(repo)
            .update_entity_permissions(
                &admin,
                page,
                &[EntityPermissionRule {
                    role_id: 4,
                    view: false,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        assert!(repo.visible_entity(&guest, page).await?.is_none());
        assert!(repo.visible_entity(&guest, book).await?.is_some());
        let trash = TrashCan::new(repo);
        let deletion = trash.soft_destroy_page(&admin, page.id).await?;
        trash.destroy_from_deletion(&admin, deletion).await?;
        assert!(repo.page(page.id).await?.is_none());
        assert!(repo.book(book.id).await?.is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn repository_crud_search_references_revisions_trash_and_collaboration() -> Result {
    use oxshelf_core::{
        collaboration::CommentRepo,
        entities::ContainerInput,
        references::{ReferenceStore, ReferenceUpdater},
        revisions::PageInput,
        search::{SearchIndex, SearchOptions, SearchRunner, SearchScope},
        trash::TrashCan,
    };
    live(|f| async move {
        let repo = f
            .repo
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::default());
        let admin = repo.user_context(1).await?;
        let book = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Storage guide",
                    ..Default::default()
                },
            )
            .await?
            .entity
            .key;
        let target = repo
            .create_page(
                &admin,
                book.id,
                None,
                &PageInput {
                    name: Some("Receipts"),
                    html: Some("<p>archived</p>"),
                    ..Default::default()
                },
            )
            .await?
            .entity
            .key;
        let source = repo
            .create_page(
                &admin,
                book.id,
                None,
                &PageInput {
                    name: Some("Reference"),
                    html: Some("<p><a href=\"/books/storage-guide/page/receipts\">receipt</a></p>"),
                    ..Default::default()
                },
            )
            .await?
            .entity
            .key;
        let incoming = ReferenceStore::new(&repo).incoming(&admin, target).await?;
        assert_eq!(
            incoming.iter().map(|(entity, _)| entity.key).collect::<Vec<_>>(),
            [source]
        );
        let updated = repo
            .update_page(
                &admin,
                target.id,
                &PageInput {
                    html: Some("<p>recommended quarterly reconciliation</p>"),
                    ..Default::default()
                },
            )
            .await?;
        assert!(updated.revision_count > 1);
        let search = SearchRunner::new(&repo, &admin);
        let hits = search
            .run(
                &SearchOptions::parse("reconciliation", true),
                SearchScope::All,
                1,
                18,
            )
            .await?;
        assert_eq!(
            hits.results.first().ok_or("missing search hit")?.entity.key,
            target
        );
        let comment = CommentRepo::new(&repo)
            .create(&admin, target.id, "<p>Reviewed</p>", None, "")
            .await?;
        assert_eq!(comment.local_id, 1);
        let trash = TrashCan::new(&repo);
        let deletion = trash.soft_destroy_page(&admin, target.id).await?;
        assert!(repo.page(target.id).await?.is_none());
        assert!(repo.search_terms(target).await?.is_empty());
        trash.restore_from_deletion(&admin, deletion).await?;
        assert_eq!(
            repo.page(target.id)
                .await?
                .ok_or("missing restored page")?
                .revision_count,
            updated.revision_count
        );
        assert!(!repo.search_terms(target).await?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn repository_mcp_oauth_round_trip() -> Result {
    use oxshelf_core::mcp::{
        McpClientVerdict,
        store::{
            Approval, Authorization, ClientMetadata, CodeExchange, CodeProof, Digest, GrantIdentity,
            PendingAction, TokenPair,
        },
    };
    use time::{Duration, OffsetDateTime};

    live(|f| async move {
        const CALLBACK: &str = "https://agent.example.test/callback";
        let store = f.repo.mcp_oauth();
        let now = OffsetDateTime::now_utc();
        let metadata = ClientMetadata {
            client_id: "storage-client".into(),
            name: Some("Storage client".into()),
            client_uri: None,
            logo_uri: None,
            redirect_uris: vec![CALLBACK.into()],
            family: "other".into(),
        };
        let client = store.insert_dcr_client(&metadata, now).await?;
        assert!(store.find_client("storage-client ").await?.is_none());
        let pending = store
            .insert_pending(
                &client,
                &Authorization {
                    redirect_uri: CALLBACK.into(),
                    code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into(),
                    resource: None,
                    scopes: vec!["mcp:read".into()],
                },
                Some("state"),
                now + Duration::minutes(10),
                now,
            )
            .await?;
        let code = Digest::of("storage-code");
        let approved = store
            .decide_pending(&pending, now, |_, _, _| {
                Ok(PendingAction::<()>::Approve {
                    approval: Approval {
                        user_id: 1,
                        security_epoch: 0,
                        mfa_verified: false,
                        identity: GrantIdentity {
                            client_name: "Storage client".into(),
                            client_host: String::new(),
                            client_verdict: McpClientVerdict::LocalProgram,
                        },
                        family: "other".into(),
                        code_hash: code.clone(),
                        expires_at: now + Duration::minutes(5),
                    },
                    redisplay: None,
                })
            })
            .await?;
        assert!(approved.and_then(|outcome| outcome.approved).is_some());
        let exchanged = store
            .exchange_code(
                &code,
                CodeProof {
                    client_id: &metadata.client_id,
                    redirect_uri: CALLBACK,
                    verifier: "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
                },
                now,
                |_, _, _| {
                    Some(TokenPair {
                        scopes: None,
                        access_hash: Digest::of("storage-access"),
                        access_expires_at: now + Duration::hours(1),
                        refresh: None,
                    })
                },
            )
            .await?;
        assert!(matches!(exchanged, CodeExchange::Issued(_)));
        assert!(
            store
                .authenticate_access_token("storage-access", now)
                .await?
                .is_some()
        );
        Ok(())
    })
    .await
}
