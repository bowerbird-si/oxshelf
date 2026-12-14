//! Permission-filtered near-duplicate page detection over stored page embeddings.

use std::collections::HashMap;

use serde::Serialize;

use super::{
    SearchRunner,
    embeddings::{decode_f32_le, pgvector_mirror_ready},
};
use crate::{
    DomainResult,
    auth::UserContext,
    db::QueryBuilder,
    models::{EntityKey, EntityType},
    permissions::PermissionApplicator,
    repository::Repository,
};

/// Bounded scan options for [`DuplicateDetector::find`].
///
/// ```
/// use oxshelf_core::search::DuplicateOptions;
/// let opts = DuplicateOptions::default();
/// assert!((opts.threshold - 0.85).abs() < 1e-9);
/// assert_eq!(opts.max_pages, 500);
/// ```
#[derive(Clone, Copy, Debug)]
pub struct DuplicateOptions {
    /// Optional book scope. Hidden books yield an empty report.
    pub book_id: Option<u64>,
    /// Minimum page-centroid cosine similarity (`0.50..=0.9999`, default `0.85`).
    pub threshold: f64,
    /// Maximum number of visible embedded pages scanned (`2..=1000`, default `500`).
    pub max_pages: usize,
    /// Maximum number of pairs returned (`1..=200`, default `50`).
    pub limit: usize,
}

impl Default for DuplicateOptions {
    fn default() -> Self {
        Self {
            book_id: None,
            threshold: 0.85,
            max_pages: 500,
            limit: 50,
        }
    }
}

/// Summary metadata for one visible page in a near-duplicate pair.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DuplicatePageSummary {
    /// Page ID.
    pub id: u64,
    /// Page title.
    pub name: String,
    /// Page URL slug.
    pub slug: String,
    /// Parent book ID.
    pub book_id: u64,
    /// Parent book URL slug.
    pub book_slug: String,
    /// Parent book title.
    pub book_name: String,
    /// Visible parent chapter title, if any.
    pub chapter_name: Option<String>,
    /// Last updated timestamp formatted as UTC ISO-8601 when available.
    pub updated_at: Option<String>,
}

/// One near-duplicate pair of visible pages with `left.id < right.id`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DuplicatePair {
    /// Lower-ID page in the pair.
    pub left: DuplicatePageSummary,
    /// Higher-ID page in the pair.
    pub right: DuplicatePageSummary,
    /// Exact cosine similarity between the pages' current-revision chunk centroids (`0.0..=1.0`).
    pub similarity: f64,
}

/// Result of a bounded, permission-filtered near-duplicate scan.
#[derive(Clone, Debug, Default, Serialize)]
pub struct DuplicateReport {
    /// Ranked pairs above `threshold`, truncated to `limit`.
    pub pairs: Vec<DuplicatePair>,
    /// Number of visible embedded pages included in the pairwise scan (`<= max_pages`).
    pub scanned_pages: usize,
    /// Total visible pages in scope that have current-revision embeddings for the active model.
    pub indexed_pages: usize,
    /// Total visible published pages in scope.
    pub total_visible_pages: usize,
    /// Total pairs above `threshold` within the scanned set before `limit` truncation.
    pub total_pairs: usize,
    /// Whether `indexed_pages > scanned_pages` or `total_pairs > pairs.len()`.
    pub truncated: bool,
}

/// Detects near-duplicate visible pages without ever reading embeddings for hidden pages.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
/// use oxshelf_core::search::{DuplicateDetector, DuplicateOptions};
/// let report = DuplicateDetector::new(repo, viewer).find("demo-model", None, DuplicateOptions::default()).await?;
/// println!("found {} pairs", report.pairs.len());
/// # Ok(())
/// # }
/// ```
pub struct DuplicateDetector<'a> {
    repo: &'a Repository,
    viewer: &'a UserContext,
}

impl<'a> DuplicateDetector<'a> {
    /// Creates a near-duplicate detector scoped strictly to `viewer`'s navigable pages.
    pub const fn new(repo: &'a Repository, viewer: &'a UserContext) -> Self {
        Self { repo, viewer }
    }

    /// Scans up to `options.max_pages` visible embedded pages for `model` and returns pairs whose
    /// current-revision page centroids exceed `options.threshold`.
    pub async fn find(
        &self,
        model: &str,
        configured_dims: Option<usize>,
        options: DuplicateOptions,
    ) -> DomainResult<DuplicateReport> {
        let threshold = if options.threshold.is_finite() {
            options.threshold.clamp(0.50, 0.9999)
        } else {
            0.85
        };
        let max_pages = options.max_pages.clamp(2, 1_000);
        let limit = options.limit.clamp(1, 200);

        if let Some(book_id) = options.book_id
            && self
                .repo
                .visible_entity(self.viewer, EntityKey::new(book_id, EntityType::Book))
                .await?
                .is_none()
        {
            return Ok(DuplicateReport::default());
        }

        let runner = SearchRunner::new(self.repo, self.viewer);
        let embeddings = self.repo.table("oxshelf_page_embeddings");

        // Total visible published pages in scope.
        let mut total_q = QueryBuilder::new("SELECT COUNT(*)");
        runner.append_visible_from(&mut total_q);
        total_q.push(" AND e.type='page'");
        if let Some(book_id) = options.book_id {
            total_q.push(" AND e.book_id=").push_bind(book_id);
        }
        let total_visible_pages: i64 = total_q.build_query_scalar().fetch_one(&self.repo.pool).await?;

        // All visible pages that have current-revision embeddings for the active model/dims.
        let mut indexed_q = QueryBuilder::new("SELECT COUNT(*) FROM (SELECT e.id, p.revision_count");
        runner.append_visible_from(&mut indexed_q);
        indexed_q.push(" AND e.type='page'");
        if let Some(book_id) = options.book_id {
            indexed_q.push(" AND e.book_id=").push_bind(book_id);
        }
        indexed_q
            .push(format!(
                ") vis WHERE EXISTS (SELECT 1 FROM {embeddings} c \
                 WHERE c.page_id=vis.id AND c.content_revision=vis.revision_count AND c.model="
            ))
            .push_bind(model);
        if let Some(dims) = configured_dims {
            indexed_q.push(" AND c.dimensions=").push_bind(dims as u32);
        }
        indexed_q.push(")");
        let indexed_pages: i64 = indexed_q.build_query_scalar().fetch_one(&self.repo.pool).await?;

        if indexed_pages < 2 {
            return Ok(DuplicateReport {
                pairs: Vec::new(),
                scanned_pages: indexed_pages.max(0) as usize,
                indexed_pages: indexed_pages.max(0) as usize,
                total_visible_pages: total_visible_pages.max(0) as usize,
                total_pairs: 0,
                truncated: false,
            });
        }

        // Select ONLY the bounded eligible embedded pages (hidden pages never consume a slot).
        let mut eligible_q =
            QueryBuilder::new("SELECT vis.id, vis.revision_count FROM (SELECT e.id, p.revision_count");
        runner.append_visible_from(&mut eligible_q);
        eligible_q.push(" AND e.type='page'");
        if let Some(book_id) = options.book_id {
            eligible_q.push(" AND e.book_id=").push_bind(book_id);
        }
        eligible_q
            .push(format!(
                ") vis WHERE EXISTS (SELECT 1 FROM {embeddings} c \
                 WHERE c.page_id=vis.id AND c.content_revision=vis.revision_count AND c.model="
            ))
            .push_bind(model);
        if let Some(dims) = configured_dims {
            eligible_q.push(" AND c.dimensions=").push_bind(dims as u32);
        }
        eligible_q
            .push(") ORDER BY vis.id ASC LIMIT ")
            .push_bind(max_pages as u64);
        let eligible_pages: Vec<(u64, u32)> = eligible_q.build_query_as().fetch_all(&self.repo.pool).await?;
        let scanned_pages = eligible_pages.len();
        if scanned_pages < 2 {
            return Ok(DuplicateReport {
                pairs: Vec::new(),
                scanned_pages,
                indexed_pages: indexed_pages.max(0) as usize,
                total_visible_pages: total_visible_pages.max(0) as usize,
                total_pairs: 0,
                truncated: false,
            });
        }

        let pgv_schema = pgvector_mirror_ready(&self.repo.pool, &self.repo.prefix).await?;

        let mut scored_pairs: Vec<(u64, u64, f64)> = if let Some(ext_schema) = pgv_schema {
            self.score_pairs_pgvector(&eligible_pages, &ext_schema, model, configured_dims, threshold)
                .await?
        } else {
            self.score_pairs_portable(&eligible_pages, model, configured_dims, threshold)
                .await?
        };

        scored_pairs.sort_by(|a, b| {
            b.2.total_cmp(&a.2)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(&b.1))
        });

        let total_pairs = scored_pairs.len();
        let page_truncated = (indexed_pages.max(0) as usize) > scanned_pages;
        let pair_truncated = total_pairs > limit;
        scored_pairs.truncate(limit);

        let summaries = self.hydrate_summaries(&runner, &scored_pairs).await?;
        let mut pairs = Vec::with_capacity(scored_pairs.len());
        for (left_id, right_id, similarity) in scored_pairs {
            if let (Some(left), Some(right)) = (summaries.get(&left_id), summaries.get(&right_id)) {
                pairs.push(DuplicatePair {
                    left: left.clone(),
                    right: right.clone(),
                    similarity,
                });
            }
        }

        Ok(DuplicateReport {
            pairs,
            scanned_pages,
            indexed_pages: indexed_pages.max(0) as usize,
            total_visible_pages: total_visible_pages.max(0) as usize,
            total_pairs,
            truncated: page_truncated || pair_truncated,
        })
    }

    async fn score_pairs_pgvector(
        &self,
        eligible_pages: &[(u64, u32)],
        ext_schema: &str,
        model: &str,
        configured_dims: Option<usize>,
        threshold: f64,
    ) -> DomainResult<Vec<(u64, u64, f64)>> {
        let embeddings = self.repo.table("oxshelf_page_embeddings");
        let pgv = self.repo.table("oxshelf_page_embeddings_pgv");
        let mut q = QueryBuilder::new(format!(
            "WITH compatible AS MATERIALIZED ( \
                SELECT c.page_id, c.dimensions, v.embedding \
                FROM {embeddings} c \
                JOIN {pgv} v ON v.page_id=c.page_id AND v.chunk_index=c.chunk_index \
                WHERE c.model="
        ));
        q.push_bind(model);
        if let Some(dims) = configured_dims {
            q.push(" AND c.dimensions=")
                .push_bind(dims as u32)
                .push(format!(" AND {ext_schema}.vector_dims(v.embedding)="))
                .push_bind(dims as i32);
        } else {
            q.push(format!(" AND {ext_schema}.vector_dims(v.embedding)=c.dimensions"));
        }
        q.push(" AND (c.page_id, c.content_revision) IN (");
        let mut sep = q.separated(",");
        for &(page_id, rev) in eligible_pages {
            sep.push("(")
                .push_bind_unseparated(page_id)
                .push_unseparated(",")
                .push_bind_unseparated(rev)
                .push_unseparated(")");
        }
        q.push(format!(
            ") ), centroids AS MATERIALIZED ( \
                SELECT page_id, dimensions, {ext_schema}.avg(embedding) AS centroid \
                FROM compatible \
                GROUP BY page_id, dimensions \
                HAVING {ext_schema}.vector_norm({ext_schema}.avg(embedding)) > 0 \
            ) \
            SELECT page_a, page_b, similarity FROM ( \
                SELECT a.page_id AS page_a, b.page_id AS page_b, \
                 CASE WHEN {ext_schema}.vector_dims(a.centroid) = {ext_schema}.vector_dims(b.centroid) \
                  THEN (1.0 - (a.centroid OPERATOR({ext_schema}.<=>) b.centroid)) \
                  ELSE NULL END AS similarity \
                FROM centroids a \
                JOIN centroids b ON a.page_id < b.page_id AND a.dimensions = b.dimensions \
            ) scored WHERE similarity >= "
        ))
        .push_bind(threshold);

        let rows: Vec<(u64, u64, f64)> = q.build_query_as().fetch_all(&self.repo.pool).await?;
        Ok(rows
            .into_iter()
            .filter(|(_, _, sim)| sim.is_finite() && *sim >= threshold)
            .map(|(a, b, sim)| (a, b, sim.clamp(-1.0, 1.0)))
            .collect())
    }

    async fn score_pairs_portable(
        &self,
        eligible_pages: &[(u64, u32)],
        model: &str,
        configured_dims: Option<usize>,
        threshold: f64,
    ) -> DomainResult<Vec<(u64, u64, f64)>> {
        const PORTABLE_PAGE_BATCH: usize = 16;
        let embeddings = self.repo.table("oxshelf_page_embeddings");
        let mut centroids: Vec<(u64, usize, Vec<f64>)> = Vec::with_capacity(eligible_pages.len());

        // Stream page-aligned batches and normalize each page's centroid immediately so peak
        // memory stays bounded even at 1,000 pages x 64 chunks x 4,096 dimensions.
        for batch in eligible_pages.chunks(PORTABLE_PAGE_BATCH) {
            let rev_by_page: HashMap<u64, u32> = batch.iter().copied().collect();
            let mut q = QueryBuilder::new(format!(
                "SELECT c.page_id, c.content_revision, c.dimensions, c.vector_f32 \
                 FROM {embeddings} c \
                 WHERE c.model="
            ));
            q.push_bind(model);
            if let Some(dims) = configured_dims {
                q.push(" AND c.dimensions=").push_bind(dims as u32);
            }
            q.push(" AND c.page_id IN (");
            let mut sep = q.separated(",");
            for &(page_id, _) in batch {
                sep.push_bind(page_id);
            }
            q.push(") ORDER BY c.page_id ASC, c.chunk_index ASC");

            let rows: Vec<(u64, u32, u32, Vec<u8>)> = q.build_query_as().fetch_all(&self.repo.pool).await?;
            let mut accum: HashMap<(u64, usize), (Vec<f64>, usize)> = HashMap::new();
            for (page_id, content_revision, dims, raw) in rows {
                if rev_by_page.get(&page_id) != Some(&content_revision) {
                    continue;
                }
                let dims = dims as usize;
                let Some(vec) = decode_f32_le(&raw, dims) else {
                    continue;
                };
                let entry = accum
                    .entry((page_id, dims))
                    .or_insert_with(|| (vec![0.0_f64; dims], 0));
                for (sum, &v) in entry.0.iter_mut().zip(vec.iter()) {
                    *sum += f64::from(v);
                }
                entry.1 += 1;
            }
            for ((page_id, dims), (mut sum, count)) in accum {
                if count == 0 {
                    continue;
                }
                let inv = 1.0 / count as f64;
                let mut sq = 0.0_f64;
                for v in &mut sum {
                    *v *= inv;
                    sq += *v * *v;
                }
                let norm = sq.sqrt();
                if !norm.is_finite() || norm <= 0.0 {
                    continue;
                }
                for v in &mut sum {
                    *v /= norm;
                }
                centroids.push((page_id, dims, sum));
            }
        }
        centroids.sort_by_key(|(page_id, dims, _)| (*page_id, *dims));

        let mut pairs = Vec::new();
        for i in 0..centroids.len() {
            let (id_a, dims_a, ref vec_a) = centroids[i];
            for (id_b, dims_b, vec_b) in &centroids[i + 1..] {
                if dims_a != *dims_b || id_a == *id_b {
                    continue;
                }
                let mut dot = 0.0_f64;
                for (&x, &y) in vec_a.iter().zip(vec_b.iter()) {
                    dot += x * y;
                }
                if dot.is_finite() {
                    let sim = dot.clamp(-1.0, 1.0);
                    if sim >= threshold {
                        pairs.push((id_a, *id_b, sim));
                    }
                }
            }
        }
        Ok(pairs)
    }

    async fn hydrate_summaries(
        &self,
        runner: &SearchRunner<'_>,
        scored_pairs: &[(u64, u64, f64)],
    ) -> DomainResult<HashMap<u64, DuplicatePageSummary>> {
        if scored_pairs.is_empty() {
            return Ok(HashMap::new());
        }
        let mut ids: Vec<u64> = scored_pairs.iter().flat_map(|&(a, b, _)| [a, b]).collect();
        ids.sort_unstable();
        ids.dedup();

        let entities = self.repo.table("entities");
        let access = PermissionApplicator::new(self.repo, self.viewer);
        let mut q = QueryBuilder::new(
            "SELECT e.id, e.name, e.slug, e.book_id, \
             COALESCE(b.slug, '') AS book_slug, COALESCE(b.name, '') AS book_name, ",
        );
        q.push(format!(
            "(SELECT visible_ch.name FROM (SELECT e.id, e.name, e.book_id FROM {entities} e \
              WHERE e.type='chapter' AND e.deleted_at IS NULL"
        ));
        access.restrict_entity_sql(&mut q);
        q.push(
            ") visible_ch WHERE visible_ch.id=e.chapter_id AND visible_ch.book_id=e.book_id) AS chapter_name, \
             e.updated_at",
        );
        runner.append_visible_from(&mut q);
        q.push(" AND e.type='page' AND e.id IN (");
        let mut sep = q.separated(",");
        for id in ids {
            sep.push_bind(id);
        }
        q.push(")");

        #[derive(sqlx::FromRow)]
        struct Row {
            id: u64,
            name: String,
            slug: String,
            book_id: Option<u64>,
            book_slug: String,
            book_name: String,
            chapter_name: Option<String>,
            updated_at: Option<time::OffsetDateTime>,
        }
        crate::db::row_projection!(Row {
            id,
            name,
            slug,
            book_id,
            book_slug,
            book_name,
            chapter_name,
            updated_at,
        });
        let rows: Vec<Row> = q.build_query_as().fetch_all(&self.repo.pool).await?;
        let mut map = HashMap::with_capacity(rows.len());
        for row in rows {
            let updated_at = row.updated_at.map(|ts| {
                format!(
                    "{:04}-{:02}-{:02} {:02}:{:02} UTC",
                    ts.year(),
                    u8::from(ts.month()),
                    ts.day(),
                    ts.hour(),
                    ts.minute()
                )
            });
            map.insert(
                row.id,
                DuplicatePageSummary {
                    id: row.id,
                    name: row.name,
                    slug: row.slug,
                    book_id: row.book_id.unwrap_or(0),
                    book_slug: row.book_slug,
                    book_name: row.book_name,
                    chapter_name: row.chapter_name,
                    updated_at,
                },
            );
        }
        Ok(map)
    }
}
