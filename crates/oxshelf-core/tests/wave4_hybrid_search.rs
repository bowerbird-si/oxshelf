//! Wave 4 integration tests: optional hybrid search (RRF), near-duplicate detection,
//! strict permission-first filtering (zero-delta against hidden 1.0-similarity neighbors),
//! stale job discard, strict HTTP transport / secret scrubbing, and `migrate-db` cutover.

use std::{
    collections::HashMap,
    env, io,
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Instant,
};

#[path = "common/multi_engine.rs"]
mod multi_engine;
use futures_util::FutureExt;
use multi_engine::{Namespace, close};
use oxshelf_core::{
    config::{EmbeddingsProviderKind, OxShelfConfig},
    db::{
        DbKind, DbPool, Sql,
        cutover::{Mode, cutover},
    },
    entities::ContainerInput,
    jobs::JobWorker,
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    references::CrossLinkParser,
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, Baseline, TablePrefix},
    search::{
        DuplicateDetector, DuplicateOptions, EmbedFuture, EmbedPageOutcome, EmbeddingError, EmbeddingIndex,
        EmbeddingIndexHook, EmbeddingProvider, HttpEmbeddingProvider, SearchIndex, SearchOptions,
        SearchRunner, SearchScope, VectorHit, cosine_similarity, fuse_rrf, l2_norm,
    },
    ssr::{SsrError, SsrUrlValidator},
    trash::TrashCan,
    users::UserInput,
};
use oxshelf_mail::ArrayTransport;
use sqlx::AssertSqlSafe;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{Barrier, Notify},
};
use url::Url;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn page_input<'a>(name: &'a str, html: &'a str) -> PageInput<'a> {
    PageInput {
        name: Some(name),
        html: Some(html),
        ..Default::default()
    }
}

/// Deterministic local mock embeddings provider mapping text markers to 4D unit vectors.
struct DeterministicProvider {
    model: String,
    min_similarity: f64,
    calls: AtomicUsize,
    seen_inputs: Mutex<Vec<String>>,
    fail: AtomicBool,
}

impl DeterministicProvider {
    fn new() -> Self {
        Self {
            model: "test-embed-v1".into(),
            min_similarity: 0.25,
            calls: AtomicUsize::new(0),
            seen_inputs: Mutex::new(Vec::new()),
            fail: AtomicBool::new(false),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn reset_calls(&self) {
        self.calls.store(0, Ordering::SeqCst);
    }

    fn seen_inputs(&self) -> Vec<String> {
        self.seen_inputs.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set_fail(&self, fail: bool) {
        self.fail.store(fail, Ordering::SeqCst);
    }

    fn vector_for(text: &str) -> Vec<f32> {
        let lower = text.to_ascii_lowercase();
        if lower.contains("adversarial_clone") || lower.contains("dup_cluster_alpha") {
            return vec![1.0, 0.0, 0.0, 0.0];
        }
        if lower.contains("lexical_only_orthogonal") {
            return vec![0.0, 1.0, 0.0, 0.0];
        }
        if lower.contains("hybrid_boost") {
            return vec![0.8, 0.6, 0.0, 0.0];
        }
        if lower.contains("failover")
            || lower.contains("disaster recovery")
            || lower.contains("quantum_query")
        {
            return vec![1.0, 0.0, 0.0, 0.0];
        }
        if lower.contains("include_secret_sentinel") {
            return vec![0.0, 0.0, 1.0, 0.0];
        }
        vec![0.0, 0.0, 0.0, 1.0]
    }
}

impl EmbeddingProvider for DeterministicProvider {
    fn model(&self) -> &str {
        &self.model
    }

    fn configured_dimensions(&self) -> Option<usize> {
        Some(4)
    }

    fn min_similarity(&self) -> f64 {
        self.min_similarity
    }

    fn embed_batch<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err(EmbeddingError::InvalidResponse("simulated outage"));
            }
            {
                let mut seen = self.seen_inputs.lock().unwrap_or_else(|e| e.into_inner());
                seen.extend(inputs.iter().cloned());
            }
            Ok(inputs.iter().map(|s| Self::vector_for(s)).collect())
        })
    }
}

/// Provider that pauses mid-flight so a test can mutate or delete the page concurrently.
struct BarrierProvider {
    entered: Arc<Notify>,
    release: Arc<Barrier>,
}

impl EmbeddingProvider for BarrierProvider {
    fn model(&self) -> &str {
        "test-embed-v1"
    }

    fn configured_dimensions(&self) -> Option<usize> {
        Some(4)
    }

    fn embed_batch<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.wait().await;
            Ok(inputs.iter().map(|_| vec![0.0, 0.0, 1.0, 0.0]).collect())
        })
    }
}

struct IsolatedPgVector {
    url: Url,
    cleanup_pool: DbPool,
    drop_sql: String,
}

impl IsolatedPgVector {
    async fn create() -> TestResult<Self> {
        let raw =
            env::var("TEST_PGVECTOR_URL").map_err(|_| io::Error::other("TEST_PGVECTOR_URL is required"))?;
        let mut url = Url::parse(&raw)?;
        let cleanup_pool = DbPool::connect(DbKind::Postgres, url.as_str(), 2).await?;
        let namespace = format!("oxv4_{}", ulid::Ulid::new().to_string().to_ascii_lowercase());
        url.query_pairs_mut()
            .append_pair("options[search_path]", &namespace);
        cleanup_pool
            .acquire()
            .await?
            .execute(Sql::new(AssertSqlSafe(format!("CREATE SCHEMA {namespace}"))))
            .await?;
        Ok(Self {
            url,
            cleanup_pool,
            drop_sql: format!("DROP SCHEMA {namespace} CASCADE"),
        })
    }

    async fn clean(self) -> TestResult {
        let res = self
            .cleanup_pool
            .acquire()
            .await?
            .execute(Sql::new(AssertSqlSafe(self.drop_sql)))
            .await;
        close(&self.cleanup_pool).await;
        res?;
        Ok(())
    }
}

type SnapshotRow = (u64, String, Option<String>, Option<String>, Option<i64>);

#[derive(Debug, PartialEq)]
struct SearchSnapshot {
    total: i64,
    rows: Vec<SnapshotRow>,
}

fn snapshot_search(page: &oxshelf_core::search::SearchPage) -> SearchSnapshot {
    SearchSnapshot {
        total: page.total,
        rows: page
            .results
            .iter()
            .map(|r| {
                let quantized = r.score.map(|s| (s * 1_000_000.0).round() as i64);
                (
                    r.entity.key.id,
                    r.entity.key.kind.as_str().to_owned(),
                    r.matched_anchor.clone(),
                    r.matched_heading.clone(),
                    quantized,
                )
            })
            .collect(),
    }
}

async fn count_table(pool: &DbPool, prefix: &TablePrefix, table: &str) -> TestResult<i64> {
    let quoted = prefix.quoted_table(pool.kind(), table);
    let mut conn = pool.acquire().await?;
    let row = conn
        .fetch_optional(Sql::new(AssertSqlSafe(format!("SELECT COUNT(*) FROM {quoted}"))))
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    Ok(row.integer(0)?)
}

async fn run_hybrid_and_security_suite(
    pool: &DbPool,
    prefix: &TablePrefix,
    expect_pgvector: bool,
) -> TestResult {
    assert_eq!(schema::migrate_db(pool, prefix).await?, Baseline::Installed);

    let provider = Arc::new(DeterministicProvider::new());
    let enabled_flag = Arc::new(AtomicBool::new(true));
    let repo = Repository::new(pool.clone(), prefix.clone())
        .with_domain_hook(SearchIndex)
        .with_domain_hook(EmbeddingIndexHook::shared(Arc::clone(&enabled_flag)));

    let admin = repo.user_context(1).await?;

    let reader_role = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Wave4 Reader",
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
    let author_role = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Wave4 Author",
                permissions: &[
                    Permission::BookshelfViewAll,
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                    Permission::PageCreateAll,
                    Permission::PageUpdateAll,
                ],
                ..Default::default()
            },
        )
        .await?;

    let jane_user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "jane-wave4@example.test",
                password: Some("fixture-only password"),
                role_ids: &[reader_role.id],
            },
        )
        .await?;
    let other_user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Other Author",
                email: "other-wave4@example.test",
                password: Some("fixture-only password"),
                role_ids: &[author_role.id],
            },
        )
        .await?;

    let jane = repo.user_context(jane_user.id).await?;
    let other = repo.user_context(other_user.id).await?;

    let public_book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Operations Handbook",
                ..Default::default()
            },
        )
        .await?;
    let public_book_id = public_book.entity.key.id;

    // 1. Semantic-only page (multi-section with #bkmrk-rollback matching disaster recovery).
    let page_semantic = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input(
                "Cluster Maintenance",
                r#"<h2 id="bkmrk-intro">Intro</h2><p>Routine cluster setup.</p><h2 id="bkmrk-rollback">Disaster Recovery</h2><p>Automatic failover procedures for resilient storage.</p>"#,
            ),
        )
        .await?;

    // 2. Hybrid page (matches BOTH lexical "quantum_query" AND semantic vector).
    let page_both = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input(
                "Quantum Rollout Plan",
                r#"<h2 id="bkmrk-plan">Plan</h2><p>quantum_query hybrid_boost playbook.</p>"#,
            ),
        )
        .await?;

    // 3. Lexical-only page (matches "quantum_query" lexically, orthogonal vector -> cosine 0).
    let page_lex_only = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input(
                "Quantum Glossary",
                "<p>quantum_query lexical_only_orthogonal glossary.</p>",
            ),
        )
        .await?;

    // 4. Two visible near-duplicate pages (dup_cluster_alpha).
    let page_dup_a = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input("Backup Runbook A", "<p>dup_cluster_alpha primary runbook.</p>"),
        )
        .await?;
    let page_dup_b = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input("Backup Runbook B", "<p>dup_cluster_alpha duplicate copy.</p>"),
        )
        .await?;

    // 5. Hidden secret page referenced symbolically by a visible page.
    let secret_target = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input(
                "Secret Include Target",
                "<p>include_secret_sentinel confidential payload.</p>",
            ),
        )
        .await?;
    PermissionsUpdater::new(&repo)
        .update_entity_permissions(
            &admin,
            secret_target.entity.key,
            &[EntityPermissionRule {
                role_id: reader_role.id,
                view: false,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;
    let include_html = format!(
        "<p>Public overview {{{{@{}#bkmrk-1}}}} end.</p>",
        secret_target.entity.key.id
    );
    let _page_with_include = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input("Public Summary", &include_html),
        )
        .await?;

    // Drain background embedding jobs via JobWorker.
    let validator = SsrUrlValidator::new("", false);
    let mail = ArrayTransport::default();
    let worker = JobWorker::new(&repo, &validator, &mail)
        .with_embeddings(Some(provider.as_ref() as &dyn EmbeddingProvider));
    let processed = worker.drain(64).await?;
    assert!(
        processed >= 6,
        "expected >= 6 embedding jobs processed, got {processed}"
    );

    // Verify pgvector mirror table is populated on Postgres+pgvector.
    if expect_pgvector {
        let pgv_count = count_table(pool, prefix, "oxshelf_page_embeddings_pgv").await?;
        let portable_count = count_table(pool, prefix, "oxshelf_page_embeddings").await?;
        assert!(pgv_count > 0 && pgv_count == portable_count);
    }

    // Verify symbolic include invariant: page_with_include never embeds secret target's content.
    let seen = provider.seen_inputs();
    assert!(
        !seen
            .iter()
            .any(|s| s.contains("Public Summary") && s.contains("include_secret_sentinel")),
        "symbolic include must never leak referenced page text into embeddings"
    );
    assert!(
        !seen.iter().any(|s| s.contains("{{@")),
        "raw include tags must be blanked before embedding"
    );

    // Baseline hybrid search BEFORE inserting adversarial hidden pages.
    let query = SearchOptions::parse("quantum_query", true);
    let runner =
        SearchRunner::new(&repo, &jane).with_embeddings(Some(provider.as_ref() as &dyn EmbeddingProvider));
    let baseline_p1 = runner.run_offset(&query, SearchScope::All, 0, 3).await?;
    let baseline_p2 = runner.run_offset(&query, SearchScope::All, 3, 3).await?;
    let base_snap_1 = snapshot_search(&baseline_p1);
    let base_snap_2 = snapshot_search(&baseline_p2);

    assert!(baseline_p1.total >= 4);
    let all_ids: Vec<u64> = baseline_p1
        .results
        .iter()
        .chain(baseline_p2.results.iter())
        .map(|r| r.entity.key.id)
        .collect();
    assert_eq!(
        all_ids
            .iter()
            .filter(|&&id| id == page_semantic.entity.key.id)
            .count(),
        1,
        "multi-chunk page must collapse to one page-level RRF entry"
    );
    let sem_hit = baseline_p1
        .results
        .iter()
        .chain(baseline_p2.results.iter())
        .find(|r| r.entity.key.id == page_semantic.entity.key.id)
        .ok_or("semantic-only page must be recalled")?;
    assert_eq!(sem_hit.matched_anchor.as_deref(), Some("bkmrk-rollback"));
    assert_eq!(sem_hit.matched_heading.as_deref(), Some("Disaster Recovery"));
    assert!(sem_hit.score.is_some());
    assert!(
        all_ids.contains(&page_both.entity.key.id) && all_ids.contains(&page_lex_only.entity.key.id),
        "both lexical+semantic and lexical-only visible pages must be returned"
    );
    assert_eq!(
        baseline_p1.results[0].entity.key.id, page_both.entity.key.id,
        "page matching both lexical and semantic must outrank single-branch matches via RRF"
    );

    // Baseline duplicate detector (tight max_pages=4 AND full scan).
    let dup_opts = DuplicateOptions {
        book_id: None,
        threshold: 0.90,
        max_pages: 4,
        limit: 50,
    };
    let baseline_dups = DuplicateDetector::new(&repo, &jane)
        .find(provider.model(), provider.configured_dimensions(), dup_opts)
        .await?;
    let baseline_dups_full = DuplicateDetector::new(&repo, &jane)
        .find(
            provider.model(),
            provider.configured_dimensions(),
            DuplicateOptions {
                threshold: 0.90,
                ..DuplicateOptions::default()
            },
        )
        .await?;
    assert!(
        baseline_dups_full.pairs.iter().any(|p| {
            (p.left.id == page_dup_a.entity.key.id && p.right.id == page_dup_b.entity.key.id)
                || (p.left.id == page_dup_b.entity.key.id && p.right.id == page_dup_a.entity.key.id)
        }),
        "full scan must include visible near-duplicate pair"
    );

    // === INSERT FIVE ADVERSARIAL HIDDEN 1.0-SIMILARITY PAGES ===
    // (a) Role-denied page in the public book
    let hidden_role_page = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input(
                "Hidden Role Quantum Clone",
                r#"<h2 id="bkmrk-secret">Secret</h2><p>quantum_query adversarial_clone</p>"#,
            ),
        )
        .await?;
    PermissionsUpdater::new(&repo)
        .update_entity_permissions(
            &admin,
            hidden_role_page.entity.key,
            &[EntityPermissionRule {
                role_id: reader_role.id,
                view: false,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;

    // (b) Page inside a hidden book
    let hidden_book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Executive Vault",
                ..Default::default()
            },
        )
        .await?;
    PermissionsUpdater::new(&repo)
        .update_entity_permissions(
            &admin,
            hidden_book.entity.key,
            &[EntityPermissionRule {
                role_id: reader_role.id,
                view: false,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;
    let _hidden_book_page = repo
        .create_page(
            &admin,
            hidden_book.entity.key.id,
            None,
            &page_input(
                "Hidden Book Quantum Clone",
                "<p>quantum_query adversarial_clone</p>",
            ),
        )
        .await?;

    // (c) Sub-page whose parent page is hidden from Jane (child itself has no explicit deny!)
    let hidden_parent = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input("Hidden Parent Page", "<p>quantum_query adversarial_clone</p>"),
        )
        .await?;
    let _hidden_subpage = repo
        .create_sub_page(
            &admin,
            (public_book_id, None),
            hidden_parent.entity.key.id,
            &page_input(
                "Inherited Hidden Subpage",
                "<p>quantum_query adversarial_clone</p>",
            ),
            false,
        )
        .await?;
    PermissionsUpdater::new(&repo)
        .update_entity_permissions(
            &admin,
            hidden_parent.entity.key,
            &[EntityPermissionRule {
                role_id: reader_role.id,
                view: false,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;

    // (d) Private draft owned by Other Author (must never leak!)
    let _other_draft = repo.create_draft_page(&other, public_book_id, None).await?;

    // (e) Soft-deleted (trashed) page
    let trashed_page = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input("Trashed Quantum Clone", "<p>quantum_query adversarial_clone</p>"),
        )
        .await?;
    worker.drain(64).await?;
    TrashCan::new(&repo)
        .soft_destroy(&admin, trashed_page.entity.key)
        .await?;
    worker.drain(64).await?;

    let emb_table = prefix.quoted_table(pool.kind(), "oxshelf_page_embeddings");
    let trashed_rows: i64 = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {emb_table} WHERE page_id=?"
    )))
    .bind(trashed_page.entity.key.id)
    .fetch_one(pool)
    .await?;
    assert_eq!(trashed_rows, 0, "soft-deleted page embeddings must be pruned");

    // === ZERO-DELTA ASSERTIONS ===
    let after_p1 = runner.run_offset(&query, SearchScope::All, 0, 3).await?;
    let after_p2 = runner.run_offset(&query, SearchScope::All, 3, 3).await?;
    assert_eq!(
        snapshot_search(&after_p1),
        base_snap_1,
        "hidden 1.0-similarity neighbors MUST produce zero delta on page 1"
    );
    assert_eq!(
        snapshot_search(&after_p2),
        base_snap_2,
        "hidden 1.0-similarity neighbors MUST produce zero delta on page 2"
    );

    let after_dups = DuplicateDetector::new(&repo, &jane)
        .find(provider.model(), provider.configured_dimensions(), dup_opts)
        .await?;
    assert_eq!(
        after_dups.scanned_pages, baseline_dups.scanned_pages,
        "hidden pages must never consume duplicate max_pages scan slots"
    );
    assert_eq!(after_dups.indexed_pages, baseline_dups.indexed_pages);
    assert_eq!(after_dups.total_visible_pages, baseline_dups.total_visible_pages);
    assert_eq!(after_dups.total_pairs, baseline_dups.total_pairs);
    assert_eq!(after_dups.truncated, baseline_dups.truncated);
    let pair_ids = |report: &oxshelf_core::search::DuplicateReport| -> Vec<(u64, u64)> {
        report.pairs.iter().map(|p| (p.left.id, p.right.id)).collect()
    };
    assert_eq!(pair_ids(&after_dups), pair_ids(&baseline_dups));

    let after_dups_full = DuplicateDetector::new(&repo, &jane)
        .find(
            provider.model(),
            provider.configured_dimensions(),
            DuplicateOptions {
                threshold: 0.90,
                ..DuplicateOptions::default()
            },
        )
        .await?;
    assert_eq!(pair_ids(&after_dups_full), pair_ids(&baseline_dups_full));
    assert_eq!(after_dups_full.total_pairs, baseline_dups_full.total_pairs);
    assert_eq!(after_dups_full.indexed_pages, baseline_dups_full.indexed_pages);

    // Hidden book scope returns an empty report without leaking counts.
    let hidden_book_report = DuplicateDetector::new(&repo, &jane)
        .find(
            provider.model(),
            provider.configured_dimensions(),
            DuplicateOptions {
                book_id: Some(hidden_book.entity.key.id),
                ..DuplicateOptions::default()
            },
        )
        .await?;
    assert_eq!(hidden_book_report.total_visible_pages, 0);
    assert!(hidden_book_report.pairs.is_empty());

    // === EMPTY PGVECTOR MIRROR MUST NEVER SILENTLY DROP SEMANTIC RESULTS ===
    if expect_pgvector {
        let pgv_table = prefix.quoted_table(DbKind::Postgres, "oxshelf_page_embeddings_pgv");
        oxshelf_core::db::query(AssertSqlSafe(format!("DELETE FROM {pgv_table}")))
            .execute(pool)
            .await?;
        assert_eq!(count_table(pool, prefix, "oxshelf_page_embeddings_pgv").await?, 0);
        let fallback_pg_p1 = runner.run_offset(&query, SearchScope::All, 0, 3).await?;
        assert_eq!(
            snapshot_search(&fallback_pg_p1),
            base_snap_1,
            "an empty pgvector mirror must fall back to portable rows instead of dropping hits"
        );
        // Re-running migrate_db backfills the mirror atomically!
        assert_eq!(schema::migrate_db(pool, prefix).await?, Baseline::Existing);
        let pgv_count = count_table(pool, prefix, "oxshelf_page_embeddings_pgv").await?;
        let portable_count = count_table(pool, prefix, "oxshelf_page_embeddings").await?;
        assert!(pgv_count > 0 && pgv_count == portable_count);
        let restored_pg_p1 = runner.run_offset(&query, SearchScope::All, 0, 3).await?;
        assert_eq!(snapshot_search(&restored_pg_p1), base_snap_1);
    }

    // === GRACEFUL LEXICAL FALLBACK ON PROVIDER OUTAGE ===
    provider.set_fail(true);
    let fallback = runner.run_offset(&query, SearchScope::All, 0, 10).await?;
    let fallback_ids: Vec<u64> = fallback.results.iter().map(|r| r.entity.key.id).collect();
    assert!(fallback_ids.contains(&page_both.entity.key.id));
    assert!(fallback_ids.contains(&page_lex_only.entity.key.id));
    assert!(!fallback_ids.contains(&page_semantic.entity.key.id));
    provider.set_fail(false);

    // === NON-PAGE TYPE FILTER SKIPS PROVIDER CALL ===
    provider.reset_calls();
    let book_only = SearchOptions::parse("Operations {type:book}", true);
    let book_hits = runner.run_offset(&book_only, SearchScope::All, 0, 10).await?;
    assert_eq!(book_hits.results.len(), 1);
    assert_eq!(
        provider.calls(),
        0,
        "queries excluding pages must not call the embeddings provider"
    );

    // === STALE JOB DISCARD (PRE-FLIGHT & MID-FLIGHT BARRIER) ===
    provider.reset_calls();
    let pre_stale = EmbeddingIndex::embed_page_if_current(
        &repo,
        provider.as_ref(),
        page_semantic.entity.key.id,
        0,
        "stale-hash",
    )
    .await?;
    assert_eq!(pre_stale, EmbedPageOutcome::StaleDiscarded);
    assert_eq!(provider.calls(), 0);

    let fresh_page = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input("Barrier Target", "<p>v1 content</p>"),
        )
        .await?;
    let rev1 = fresh_page.revision_count;
    let hash1 = oxshelf_core::search::page_content_hash("Barrier Target", "<p>v1 content</p>", &[]);

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Barrier::new(2));
    let barrier_provider = Arc::new(BarrierProvider {
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let repo_clone = repo.clone();
    let hash1_clone = hash1.clone();
    let fresh_id = fresh_page.entity.key.id;
    let handle = tokio::spawn(async move {
        EmbeddingIndex::embed_page_if_current(
            &repo_clone,
            barrier_provider.as_ref(),
            fresh_id,
            rev1,
            &hash1_clone,
        )
        .await
    });
    entered.notified().await;
    let updated = repo
        .update_page(
            &admin,
            fresh_id,
            &page_input("Barrier Target", "<p>v2 newer content</p>"),
        )
        .await?;
    assert!(updated.revision_count > rev1);
    release.wait().await;
    let outcome = handle.await??;
    assert_eq!(
        outcome,
        EmbedPageOutcome::StaleDiscarded,
        "mid-flight stale embedding must be discarded instead of overwriting newer revision"
    );

    // Restore-race check: trashing, restoring, and re-embedding a page then running an old
    // job for the pre-restore revision must return StaleDiscarded and preserve live embeddings.
    let del_id = TrashCan::new(&repo)
        .soft_destroy(&admin, fresh_page.entity.key)
        .await?;
    TrashCan::new(&repo).restore_from_deletion(&admin, del_id).await?;
    let restored_summary =
        EmbeddingIndex::reindex_all(&repo, provider.as_ref(), 10, true, |_| Ok(())).await?;
    assert!(restored_summary.pages_embedded >= 1);
    let stale_after_restore =
        EmbeddingIndex::embed_page_if_current(&repo, provider.as_ref(), fresh_id, rev1, &hash1).await?;
    assert_eq!(stale_after_restore, EmbedPageOutcome::StaleDiscarded);
    let restored_rows: i64 = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {emb_table} WHERE page_id=?"
    )))
    .bind(fresh_id)
    .fetch_one(pool)
    .await?;
    assert!(
        restored_rows > 0,
        "stale pre-restore job must never prune live restored page embeddings"
    );

    // Verify disabling the shared toggle prevents future enqueues.
    enabled_flag.store(false, Ordering::SeqCst);
    let _ = worker.drain(64).await?;
    let _no_embed_page = repo
        .create_page(
            &admin,
            public_book_id,
            None,
            &page_input("Unindexed While Disabled", "<p>disabled hook test</p>"),
        )
        .await?;
    let processed_disabled = worker.drain(64).await?;
    assert_eq!(processed_disabled, 0);

    // Reindex helper fills missing pages and skips unchanged on second run.
    let first_reindex = EmbeddingIndex::reindex_all(&repo, provider.as_ref(), 2, false, |_| Ok(())).await?;
    assert!(first_reindex.pages_embedded >= 1);
    let second_reindex = EmbeddingIndex::reindex_all(&repo, provider.as_ref(), 2, false, |_| Ok(())).await?;
    assert_eq!(second_reindex.pages_embedded, 0);
    assert_eq!(second_reindex.pages_skipped, first_reindex.pages_scanned);

    Ok(())
}

async fn run_matrix(kind: DbKind) -> TestResult {
    let ns = Namespace::create(kind).await?;
    let pool = DbPool::connect(ns.kind, ns.url.as_str(), 4).await?;
    let prefix = TablePrefix::new("oxv4_")?;
    let res = AssertUnwindSafe(run_hybrid_and_security_suite(&pool, &prefix, false))
        .catch_unwind()
        .await;
    close(&pool).await;
    let clean = ns.clean().await;
    res.unwrap_or_else(|p| resume_unwind(p))?;
    clean
}

#[tokio::test]
async fn sqlite_hybrid_search_zero_delta_and_duplicates() -> TestResult {
    run_matrix(DbKind::Sqlite).await
}

#[tokio::test]
#[ignore = "requires live PostgreSQL with pgvector (TEST_PGVECTOR_URL)"]
async fn postgres_pgvector_hybrid_search_zero_delta_and_duplicates() -> TestResult {
    let ns = IsolatedPgVector::create().await?;
    let pool = DbPool::connect(DbKind::Postgres, ns.url.as_str(), 4).await?;
    let prefix = TablePrefix::new("oxv4_")?;
    let res = AssertUnwindSafe(run_hybrid_and_security_suite(&pool, &prefix, true))
        .catch_unwind()
        .await;
    close(&pool).await;
    let clean = ns.clean().await;
    res.unwrap_or_else(|p| resume_unwind(p))?;
    clean
}

#[tokio::test]
#[ignore = "requires live plain PostgreSQL (TEST_POSTGRES_URL)"]
async fn postgres_plain_hybrid_search_zero_delta_and_duplicates() -> TestResult {
    run_matrix(DbKind::Postgres).await
}

#[tokio::test]
#[ignore = "requires live MySQL (TEST_MYSQL_URL)"]
async fn mysql_hybrid_search_zero_delta_and_duplicates() -> TestResult {
    run_matrix(DbKind::MySql).await
}

#[tokio::test]
#[ignore = "requires live MariaDB (TEST_MARIADB_URL)"]
async fn mariadb_hybrid_search_zero_delta_and_duplicates() -> TestResult {
    run_matrix(DbKind::MariaDb).await
}

/// Starts a single-request mock HTTP/1.1 server and returns `(port, captured_request_future)`.
async fn spawn_mock_http(
    status_line: &'static str,
    extra_headers: &'static str,
    body: Vec<u8>,
) -> TestResult<(u16, tokio::task::JoinHandle<String>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let handle = tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return String::new();
        };
        let mut buf = vec![0u8; 32_768];
        let mut total = 0usize;
        loop {
            let n = stream.read(&mut buf[total..]).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            total += n;
            let text = String::from_utf8_lossy(&buf[..total]);
            if let Some(split) = text.find("\r\n\r\n") {
                let content_len = text[..split]
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if total >= split + 4 + content_len {
                    break;
                }
            }
            if total == buf.len() {
                break;
            }
        }
        let header = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes()).await;
        let _ = stream.write_all(&body).await;
        let _ = stream.shutdown().await;
        String::from_utf8_lossy(&buf[..total]).into_owned()
    });
    Ok((port, handle))
}

#[tokio::test]
async fn config_secret_scrubbing_and_strict_egress_boundaries() -> TestResult {
    let default_cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    assert_eq!(default_cfg.embeddings().provider(), EmbeddingsProviderKind::None);
    assert!(!default_cfg.embeddings().is_enabled());
    assert!(HttpEmbeddingProvider::from_config(default_cfg.embeddings()).is_none());

    let secret = "sk-super-secret-embedding-key-999";
    let cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("ALLOWED_SSR_HOSTS", "hooks.example.test"),
        ("EMBEDDINGS_PROVIDER", "openai_compatible"),
        ("EMBEDDINGS_ENDPOINT", "https://embed.example.test/v1/embeddings"),
        ("EMBEDDINGS_API_KEY", secret),
        ("EMBEDDINGS_MODEL", "text-embedding-3-small"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "true"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "false"),
    ])?;
    assert!(
        cfg.get("EMBEDDINGS_API_KEY").is_none(),
        "EMBEDDINGS_API_KEY must be scrubbed"
    );
    assert!(!format!("{cfg:?}").contains(secret));
    assert!(!format!("{:?}", cfg.embeddings()).contains(secret));
    assert!(
        !cfg.allow_internal_ssr(),
        "EMBEDDINGS_ALLOW_INTERNAL must never widen OXSHELF_ALLOW_INTERNAL_SSR"
    );
    assert_eq!(
        cfg.allowed_ssr_hosts(),
        "hooks.example.test",
        "EMBEDDINGS_ENDPOINT must never widen ALLOWED_SSR_HOSTS"
    );

    let blocked_cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("EMBEDDINGS_PROVIDER", "openai_compatible"),
        ("EMBEDDINGS_ENDPOINT", "http://127.0.0.1:9/v1/embeddings"),
        ("EMBEDDINGS_MODEL", "m"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "false"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "true"),
    ])?;
    let blocked = HttpEmbeddingProvider::from_config(blocked_cfg.embeddings())
        .ok_or("blocked provider should build")?;
    let err = blocked
        .embed_batch(&["hello".into()])
        .await
        .err()
        .ok_or("loopback must be blocked when allow_internal=false")?;
    assert!(matches!(err, EmbeddingError::Transport(SsrError::Address)));

    let insecure_err = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("EMBEDDINGS_PROVIDER", "openai_compatible"),
        ("EMBEDDINGS_ENDPOINT", "http://127.0.0.1:9/v1/embeddings"),
        ("EMBEDDINGS_MODEL", "m"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "true"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "false"),
    ])
    .err()
    .ok_or("plain http must be rejected unless EMBEDDINGS_ALLOW_INSECURE_HTTP=true")?;
    assert_eq!(insecure_err.to_string(), "invalid EMBEDDINGS_ENDPOINT");

    let (port, captured) = spawn_mock_http(
        "200 OK",
        "",
        br#"{"data":[{"index":1,"embedding":[0.0,1.0,0.0]},{"index":0,"embedding":[1.0,0.0,0.0]}]}"#.to_vec(),
    )
    .await?;
    let openai_cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("EMBEDDINGS_PROVIDER", "openai_compatible"),
        (
            "EMBEDDINGS_ENDPOINT",
            &format!("http://127.0.0.1:{port}/v1/embeddings"),
        ),
        ("EMBEDDINGS_API_KEY", secret),
        ("EMBEDDINGS_MODEL", "text-embed-3"),
        ("EMBEDDINGS_DIMENSIONS", "3"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "true"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "true"),
    ])?;
    let openai =
        HttpEmbeddingProvider::from_config(openai_cfg.embeddings()).ok_or("openai provider should build")?;
    let vecs = openai.embed_batch(&["first".into(), "second".into()]).await?;
    assert_eq!(vecs, vec![vec![1.0, 0.0, 0.0], vec![0.0, 1.0, 0.0]]);
    let raw_req = captured.await?;
    assert!(
        raw_req
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {secret}").to_ascii_lowercase()),
        "OpenAI request must send Authorization Bearer header"
    );
    assert!(raw_req.contains(r#""dimensions":3"#));

    let (port, captured) =
        spawn_mock_http("200 OK", "", br#"{"embeddings":[[0.6,0.8],[0.0,1.0]]}"#.to_vec()).await?;
    let ollama_cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("EMBEDDINGS_PROVIDER", "ollama"),
        (
            "EMBEDDINGS_ENDPOINT",
            &format!("http://127.0.0.1:{port}/api/embed"),
        ),
        ("EMBEDDINGS_MODEL", "nomic-embed-text"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "true"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "true"),
    ])?;
    let ollama =
        HttpEmbeddingProvider::from_config(ollama_cfg.embeddings()).ok_or("ollama provider should build")?;
    let vecs = ollama.embed_batch(&["a".into(), "b".into()]).await?;
    assert_eq!(vecs, vec![vec![0.6, 0.8], vec![0.0, 1.0]]);
    let raw_req = captured.await?;
    assert!(raw_req.contains("nomic-embed-text"));

    // Query-string endpoint (e.g., Azure OpenAI ?api-version=...) must pass allowlist matching,
    // deliver the query string to the upstream endpoint, and redact query params in Debug output!
    let query_secret = "query-secret-777";
    let (q_port, q_captured) = spawn_mock_http(
        "200 OK",
        "",
        br#"{"data":[{"index":0,"embedding":[1.0,0.0,0.0]}]}"#.to_vec(),
    )
    .await?;
    let query_cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("EMBEDDINGS_PROVIDER", "openai_compatible"),
        (
            "EMBEDDINGS_ENDPOINT",
            &format!(
                "http://127.0.0.1:{q_port}/openai/deployments/emb/embeddings?api-version=2024-02-01&api-key={query_secret}"
            ),
        ),
        ("EMBEDDINGS_MODEL", "text-embed-3"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "true"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "true"),
    ])?;
    let dbg_str = format!("{:?}", query_cfg.embeddings());
    assert!(
        !dbg_str.contains(query_secret),
        "endpoint query parameters must be redacted in Debug output: {dbg_str}"
    );
    assert!(
        dbg_str.contains("?[REDACTED]"),
        "expected redacted query marker: {dbg_str}"
    );
    let query_provider = HttpEmbeddingProvider::from_config(query_cfg.embeddings())
        .ok_or("query endpoint provider should build")?;
    let q_vecs = query_provider.embed_batch(&["hello".into()]).await?;
    assert_eq!(q_vecs, vec![vec![1.0, 0.0, 0.0]]);
    let q_raw = q_captured.await?;
    assert!(
        q_raw.contains("api-version=2024-02-01"),
        "query parameters must still be forwarded to the configured endpoint"
    );

    // Redirect rejected and Authorization header NEVER sent to redirect target!
    let sink_listener = TcpListener::bind("127.0.0.1:0").await?;
    let sink_port = sink_listener.local_addr()?.port();
    let sink_hits = Arc::new(AtomicUsize::new(0));
    let sink_hits_bg = Arc::clone(&sink_hits);
    let sink_task = tokio::spawn(async move {
        if let Ok(Ok(_)) =
            tokio::time::timeout(std::time::Duration::from_millis(150), sink_listener.accept()).await
        {
            sink_hits_bg.fetch_add(1, Ordering::SeqCst);
        }
    });
    let location = Box::leak(format!("Location: http://127.0.0.1:{sink_port}/steal\r\n").into_boxed_str());
    let (redir_port, _cap) = spawn_mock_http("302 Found", location, Vec::new()).await?;
    let redir_cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("EMBEDDINGS_PROVIDER", "openai_compatible"),
        (
            "EMBEDDINGS_ENDPOINT",
            &format!("http://127.0.0.1:{redir_port}/v1/embeddings"),
        ),
        ("EMBEDDINGS_API_KEY", secret),
        ("EMBEDDINGS_MODEL", "m"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "true"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "true"),
    ])?;
    let redir_provider =
        HttpEmbeddingProvider::from_config(redir_cfg.embeddings()).ok_or("redirect provider should build")?;
    let err = redir_provider
        .embed_batch(&["test".into()])
        .await
        .err()
        .ok_or("redirects must be rejected")?;
    assert!(matches!(err, EmbeddingError::Transport(SsrError::Redirect)));
    // Wait for the bounded observation window to complete before asserting zero hits (no race).
    sink_task.await?;
    assert_eq!(
        sink_hits.load(Ordering::SeqCst),
        0,
        "redirect target must receive zero connections"
    );

    // Oversized response (> 4 MiB) rejected by streaming byte cap.
    let oversized = vec![b' '; 4 * 1024 * 1024 + 64];
    let (big_port, _cap) = spawn_mock_http("200 OK", "", oversized).await?;
    let big_cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("EMBEDDINGS_PROVIDER", "ollama"),
        (
            "EMBEDDINGS_ENDPOINT",
            &format!("http://127.0.0.1:{big_port}/api/embed"),
        ),
        ("EMBEDDINGS_MODEL", "m"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "true"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "true"),
    ])?;
    let big_provider =
        HttpEmbeddingProvider::from_config(big_cfg.embeddings()).ok_or("big provider should build")?;
    let err = big_provider
        .embed_batch(&["test".into()])
        .await
        .err()
        .ok_or("oversized response must be rejected")?;
    assert!(matches!(err, EmbeddingError::Transport(SsrError::TooLarge)));

    // Zero-norm vector rejected cleanly.
    let (bad_port, _cap) =
        spawn_mock_http("200 OK", "", br#"{"embeddings":[[0.0,0.0,0.0]]}"#.to_vec()).await?;
    let bad_cfg = OxShelfConfig::from_pairs([
        ("APP_ENV", "testing"),
        ("EMBEDDINGS_PROVIDER", "ollama"),
        (
            "EMBEDDINGS_ENDPOINT",
            &format!("http://127.0.0.1:{bad_port}/api/embed"),
        ),
        ("EMBEDDINGS_MODEL", "m"),
        ("EMBEDDINGS_ALLOW_INTERNAL", "true"),
        ("EMBEDDINGS_ALLOW_INSECURE_HTTP", "true"),
    ])?;
    let bad_provider =
        HttpEmbeddingProvider::from_config(bad_cfg.embeddings()).ok_or("bad provider should build")?;
    let err = bad_provider
        .embed_batch(&["test".into()])
        .await
        .err()
        .ok_or("zero-norm vector must be rejected")?;
    assert!(matches!(err, EmbeddingError::InvalidVector(_)));

    Ok(())
}

#[tokio::test]
async fn sqlite_to_sqlite_cutover_preserves_embeddings() -> TestResult {
    let src_ns = Namespace::create(DbKind::Sqlite).await?;
    let dst_ns = Namespace::create(DbKind::Sqlite).await?;
    let src_pool = DbPool::connect(DbKind::Sqlite, src_ns.url.as_str(), 4).await?;
    let src_prefix = TablePrefix::new("src_")?;
    let dst_prefix = TablePrefix::new("dst_")?;
    schema::migrate_db(&src_pool, &src_prefix).await?;

    let provider = DeterministicProvider::new();
    let repo = Repository::new(src_pool.clone(), src_prefix.clone()).with_domain_hook(SearchIndex);
    let admin = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Cutover Book",
                ..Default::default()
            },
        )
        .await?;
    let _page = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &page_input(
                "Cutover Page",
                r#"<h2 id="bkmrk-dr">Disaster Recovery</h2><p>failover guide</p>"#,
            ),
        )
        .await?;
    let summary = EmbeddingIndex::reindex_all(&repo, &provider, 25, true, |_| Ok(())).await?;
    assert_eq!(summary.pages_embedded, 1);
    close(&src_pool).await;

    let parser = CrossLinkParser::from_config(&OxShelfConfig::from_pairs([(
        "APP_URL",
        "https://wiki.example.test",
    )])?);
    let report = cutover(
        Some((src_ns.url.as_str(), &src_prefix)),
        (dst_ns.url.as_str(), &dst_prefix),
        Mode::Copy {
            confirm_offline_source: true,
            verify: true,
        },
        &parser,
    )
    .await?;
    assert!(report.is_object(), "expected cutover report JSON: {report}");

    let dst_pool = DbPool::connect(DbKind::Sqlite, dst_ns.url.as_str(), 4).await?;
    assert_eq!(
        count_table(&dst_pool, &dst_prefix, "oxshelf_page_embeddings").await?,
        1
    );
    let dst_repo = Repository::new(dst_pool.clone(), dst_prefix);
    let dst_admin = dst_repo.user_context(1).await?;
    let hits = SearchRunner::new(&dst_repo, &dst_admin)
        .with_embeddings(Some(&provider))
        .run_offset(
            &SearchOptions::parse("quantum_query", true),
            SearchScope::All,
            0,
            5,
        )
        .await?;
    assert_eq!(hits.results.len(), 1);
    assert_eq!(hits.results[0].matched_anchor.as_deref(), Some("bkmrk-dr"));
    close(&dst_pool).await;
    Ok(())
}

#[tokio::test]
async fn wave3_source_without_embeddings_table_cuts_over_cleanly_to_wave4() -> TestResult {
    let src_ns = Namespace::create(DbKind::Sqlite).await?;
    let dst_ns = Namespace::create(DbKind::Sqlite).await?;
    let src_pool = DbPool::connect(DbKind::Sqlite, src_ns.url.as_str(), 4).await?;
    let src_prefix = TablePrefix::new("w3src_")?;
    let dst_prefix = TablePrefix::new("w4dst_")?;
    schema::migrate_db(&src_pool, &src_prefix).await?;

    // Emulate a valid Wave 3 source database (has block docs, does NOT yet have Wave 4/5 tables).
    for tbl in [
        "oxshelf_webhook_secrets",
        "oxshelf_webhook_deliveries",
        "oxshelf_mirror_entries",
        "oxshelf_mirrors",
        "oxshelf_watch_digest_events",
        "oxshelf_page_embeddings",
    ] {
        let q = src_prefix.quoted_table(DbKind::Sqlite, tbl);
        oxshelf_core::db::query(AssertSqlSafe(format!("DROP TABLE {q}")))
            .execute(&src_pool)
            .await?;
    }
    let ledger = src_prefix.quoted_table(DbKind::Sqlite, "oxshelf_migrations");
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "DELETE FROM {ledger} WHERE migration IN ('2026_12_11_000001_create_page_embeddings_table','2026_12_11_000002_add_signed_webhooks_and_digests','2026_12_19_000001_create_markdown_mirror_tables')"
    )))
    .execute(&src_pool)
    .await?;
    close(&src_pool).await;

    let parser = CrossLinkParser::from_config(&OxShelfConfig::from_pairs([(
        "APP_URL",
        "https://wiki.example.test",
    )])?);
    let report = cutover(
        Some((src_ns.url.as_str(), &src_prefix)),
        (dst_ns.url.as_str(), &dst_prefix),
        Mode::Copy {
            confirm_offline_source: true,
            verify: true,
        },
        &parser,
    )
    .await?;
    assert_eq!(report["matched"], true, "Wave 3 cutover report: {report}");
    assert_eq!(report["source"], "oxshelf");
    let dst_pool = DbPool::connect(DbKind::Sqlite, dst_ns.url.as_str(), 4).await?;
    assert_eq!(
        count_table(&dst_pool, &dst_prefix, "oxshelf_page_embeddings").await?,
        0
    );
    close(&dst_pool).await;
    Ok(())
}

#[tokio::test]
async fn portable_vector_search_crosses_keyset_batch_boundary() -> TestResult {
    let ns = Namespace::create(DbKind::Sqlite).await?;
    let pool = DbPool::connect(DbKind::Sqlite, ns.url.as_str(), 4).await?;
    let prefix = TablePrefix::new("bat_")?;
    schema::migrate_db(&pool, &prefix).await?;

    let repo = Repository::new(pool.clone(), prefix.clone()).with_domain_hook(SearchIndex);
    let admin = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Batch Book",
                ..Default::default()
            },
        )
        .await?;
    // Create 20 pages (> PORTABLE_PAGE_BATCH = 16) so search crosses the page-level keyset
    // batch boundary without ever splitting one page's chunks across snapshots.
    let mut pages = Vec::new();
    for idx in 1..=20 {
        let name = format!("Batch Page {idx:02}");
        let page = repo
            .create_page(
                &admin,
                book.entity.key.id,
                None,
                &page_input(&name, "<p>batch body</p>"),
            )
            .await?;
        pages.push(page);
    }
    let emb = prefix.quoted_table(DbKind::Sqlite, "oxshelf_page_embeddings");
    let weak_bytes: Vec<u8> = [0.0_f32, 1.0, 0.0, 0.0]
        .iter()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let best_bytes: Vec<u8> = [1.0_f32, 0.0, 0.0, 0.0]
        .iter()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let second_bytes: Vec<u8> = [0.8_f32, 0.6, 0.0, 0.0]
        .iter()
        .flat_map(|f| f.to_le_bytes())
        .collect();
    let mut tx = pool.begin_write().await?;
    for (idx, page) in pages.iter().enumerate() {
        let (vec_bytes, anchor, heading) = if idx == 19 {
            (best_bytes.as_slice(), "bkmrk-tail", "Tail Match")
        } else if idx == 0 {
            (second_bytes.as_slice(), "bkmrk-head", "Head Match")
        } else {
            (weak_bytes.as_slice(), "bkmrk-miss", "Miss")
        };
        oxshelf_core::db::query(AssertSqlSafe(format!(
            "INSERT INTO {emb}
             (page_id, chunk_index, content_revision, model, dimensions, heading_id, heading_text, chunk_excerpt, content_hash, vector_f32, vector_norm, updated_at)
             VALUES (?, 0, ?, 'test-embed-v1', 4, ?, ?, 'excerpt', 'h', ?, 1.0, CURRENT_TIMESTAMP)"
        )))
        .bind(page.entity.key.id)
        .bind(page.revision_count)
        .bind(anchor)
        .bind(heading)
        .bind(vec_bytes)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let provider = DeterministicProvider::new();
    let hits = SearchRunner::new(&repo, &admin)
        .with_embeddings(Some(&provider))
        .run_offset(
            &SearchOptions::parse("quantum_query", true),
            SearchScope::All,
            0,
            10,
        )
        .await?;
    assert_eq!(hits.results.len(), 2);
    assert_eq!(hits.results[0].entity.key.id, pages[19].entity.key.id);
    assert_eq!(hits.results[0].matched_anchor.as_deref(), Some("bkmrk-tail"));
    assert_eq!(hits.results[0].matched_heading.as_deref(), Some("Tail Match"));
    assert_eq!(hits.results[1].entity.key.id, pages[0].entity.key.id);
    assert_eq!(hits.results[1].matched_anchor.as_deref(), Some("bkmrk-head"));

    close(&pool).await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires live PostgreSQL with pgvector (TEST_PGVECTOR_URL)"]
async fn sqlite_to_pgvector_cutover_syncs_native_table() -> TestResult {
    let src_ns = Namespace::create(DbKind::Sqlite).await?;
    let dst_ns = IsolatedPgVector::create().await?;
    let res = AssertUnwindSafe(async {
        let src_pool = DbPool::connect(DbKind::Sqlite, src_ns.url.as_str(), 4).await?;
        let src_prefix = TablePrefix::new("src_")?;
        let dst_prefix = TablePrefix::new("dst_")?;
        schema::migrate_db(&src_pool, &src_prefix).await?;

        let provider = DeterministicProvider::new();
        let repo = Repository::new(src_pool.clone(), src_prefix.clone()).with_domain_hook(SearchIndex);
        let admin = repo.user_context(1).await?;
        let book = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "Cutover Book",
                    ..Default::default()
                },
            )
            .await?;
        let _page = repo
            .create_page(
                &admin,
                book.entity.key.id,
                None,
                &page_input(
                    "Cutover PgVector Page",
                    r#"<h2 id="bkmrk-dr">Disaster Recovery</h2><p>failover guide</p>"#,
                ),
            )
            .await?;
        let summary = EmbeddingIndex::reindex_all(&repo, &provider, 25, true, |_| Ok(())).await?;
        assert_eq!(summary.pages_embedded, 1);
        close(&src_pool).await;

        let parser = CrossLinkParser::from_config(&OxShelfConfig::from_pairs([(
            "APP_URL",
            "https://wiki.example.test",
        )])?);
        let report = cutover(
            Some((src_ns.url.as_str(), &src_prefix)),
            (dst_ns.url.as_str(), &dst_prefix),
            Mode::Copy {
                confirm_offline_source: true,
                verify: true,
            },
            &parser,
        )
        .await?;
        assert!(report.is_object(), "expected cutover report JSON: {report}");

        let dst_pool = DbPool::connect(DbKind::Postgres, dst_ns.url.as_str(), 4).await?;
        assert_eq!(
            count_table(&dst_pool, &dst_prefix, "oxshelf_page_embeddings").await?,
            1
        );
        assert_eq!(
            count_table(&dst_pool, &dst_prefix, "oxshelf_page_embeddings_pgv").await?,
            1,
            "cutover into PostgreSQL+pgvector must automatically mirror copied embeddings"
        );
        let dst_repo = Repository::new(dst_pool.clone(), dst_prefix);
        let dst_admin = dst_repo.user_context(1).await?;
        let hits = SearchRunner::new(&dst_repo, &dst_admin)
            .with_embeddings(Some(&provider))
            .run_offset(
                &SearchOptions::parse("quantum_query", true),
                SearchScope::All,
                0,
                5,
            )
            .await?;
        assert_eq!(hits.results.len(), 1);
        assert_eq!(hits.results[0].matched_anchor.as_deref(), Some("bkmrk-dr"));
        close(&dst_pool).await;
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })
    .catch_unwind()
    .await;
    let clean = dst_ns.clean().await;
    res.unwrap_or_else(|p| resume_unwind(p))?;
    clean
}

#[test]
fn local_rrf_and_exact_cosine_microbenchmark() -> TestResult {
    const DIMS: usize = 384;
    const CHUNKS: usize = 1_000;

    let query: Vec<f32> = (0..DIMS).map(|i| if i == 0 { 1.0 } else { 0.01 }).collect();
    let query_norm = l2_norm(&query).ok_or("query norm")?;

    let mut encoded: Vec<(u64, u32, Vec<u8>, f64)> = Vec::with_capacity(CHUNKS);
    for i in 0..CHUNKS {
        let mut v = vec![0.01_f32; DIMS];
        v[0] = (i as f32 + 1.0) / CHUNKS as f32;
        v[(i % (DIMS - 1)) + 1] = 1.0;
        let norm = l2_norm(&v).ok_or("chunk norm")?;
        let page_id = (i / 2 + 1) as u64;
        let chunk_idx = (i % 2) as u32;
        let bytes: Vec<u8> = v.iter().flat_map(|f| f.to_le_bytes()).collect();
        encoded.push((page_id, chunk_idx, bytes, norm));
    }

    let lexical: Vec<EntityKey> = (1..=100).map(|id| EntityKey::new(id, EntityType::Page)).collect();

    let start = Instant::now();
    let mut best: HashMap<u64, VectorHit> = HashMap::new();
    for (page_id, chunk_index, bytes, norm) in &encoded {
        let vec: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&chunk| f32::from_le_bytes(chunk))
            .collect();
        let sim = cosine_similarity(&query, query_norm, &vec, *norm).ok_or("cosine")?;
        let entry = best.entry(*page_id).or_insert_with(|| VectorHit {
            page_id: *page_id,
            chunk_index: *chunk_index,
            heading_id: format!("bkmrk-{chunk_index}"),
            heading_text: String::new(),
            chunk_excerpt: String::new(),
            similarity: sim,
        });
        if sim > entry.similarity {
            entry.similarity = sim;
            entry.chunk_index = *chunk_index;
        }
    }
    let mut ranked: Vec<VectorHit> = best.into_values().collect();
    ranked.sort_by(|a, b| {
        b.similarity
            .total_cmp(&a.similarity)
            .then_with(|| a.page_id.cmp(&b.page_id))
    });
    let fused = fuse_rrf(&lexical, &ranked);
    let elapsed = start.elapsed();

    assert_eq!(fused.len(), 500);
    assert!(fused[0].score >= fused[1].score);
    assert!(
        elapsed.as_secs_f64() < 5.0,
        "local 1k×384 cosine + RRF ranking took unexpectedly long: {elapsed:?}"
    );
    Ok(())
}
