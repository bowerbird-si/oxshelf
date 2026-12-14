use super::{
    EmbeddingProvider, SearchOptions,
    embeddings::{
        cosine_similarity, decode_f32_le, l2_norm, pgvector_literal, pgvector_mirror_ready,
        validate_batch_vectors,
    },
    options::tag_parts,
};
use crate::db::QueryBuilder;
use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    models::{Entity, EntityKey, EntityType},
    permissions::PermissionApplicator,
    references::blank_include_tags,
    repository::Repository,
};
use sqlx::AssertSqlSafe;
use std::collections::HashMap;

/// A fixed, server-selected search constraint.
///
/// ```
/// use oxshelf_core::search::SearchScope;
/// let scope = SearchScope::Book(1);
/// ```
#[derive(Clone, Copy, Default)]
pub enum SearchScope {
    /// Any visible published entity.
    #[default]
    All,
    /// Pages and chapters in a book.
    Book(u64),
    /// Pages in a chapter.
    Chapter(u64),
    /// Only published page templates.
    Templates,
    /// A fixed entity type in name order.
    SiblingType(EntityType),
    /// Direct children of a book, in priority order.
    BookSiblings(u64),
    /// Visible books within a shelf, in membership order.
    ShelfBooks(u64),
}

/// A tag label and value, with optional search-match flags.
#[derive(serde::Serialize, sqlx::FromRow)]
pub struct SearchTag {
    /// The tag label.
    pub name: String,
    /// The tag value, if provided.
    pub value: String,
    /// Whether the name has a search match.
    #[sqlx(skip)]
    pub highlight_name: bool,
    /// Whether the value has a search match.
    #[sqlx(skip)]
    pub highlight_value: bool,
}
crate::db::row_projection!(SearchTag {
    name,
    value,
    highlight_name => (skip),
    highlight_value => (skip),
});

/// One visible search result with safe formatted previews.
///
/// ```
/// # fn name(result: &oxshelf_core::search::SearchResult) -> &str {
/// &result.entity.name
/// # }
/// ```
#[derive(sqlx::FromRow)]
pub struct SearchResult {
    /// Matching entity metadata.
    #[sqlx(flatten)]
    pub entity: Entity,
    /// Parent book URL slug, where applicable.
    pub book_slug: Option<String>,
    /// Visible book name for breadcrumb previews.
    pub book_name: Option<String>,
    /// Visible chapter name for breadcrumb previews.
    pub chapter_name: Option<String>,
    /// Tags loaded on request for the full search page.
    #[sqlx(skip)]
    pub tags: Vec<SearchTag>,
    /// Escaped name with matched portions highlighted.
    #[sqlx(skip)]
    pub preview_name: String,
    /// Escaped contextual excerpt with matched portions highlighted.
    #[sqlx(skip)]
    pub excerpt: String,
    /// Validated heading anchor ID (`#bkmrk-...`) from the best-matching semantic chunk, if any.
    #[sqlx(skip)]
    pub matched_anchor: Option<String>,
    /// Heading label for [`Self::matched_anchor`], if any.
    #[sqlx(skip)]
    pub matched_heading: Option<String>,
    /// Reciprocal Rank Fusion score when hybrid semantic ranking ran.
    #[sqlx(skip)]
    pub score: Option<f64>,
    #[sqlx(rename = "body")]
    body: String,
}
crate::db::row_projection!(SearchResult {
    entity => (flatten),
    book_slug,
    book_name,
    chapter_name,
    tags => (skip),
    preview_name => (skip),
    excerpt => (skip),
    matched_anchor => (skip),
    matched_heading => (skip),
    score => (skip),
    body => (rename = "body"),
});

/// One page-level semantic vector match after collapsing section chunks to the best section.
///
/// ```
/// use oxshelf_core::search::VectorHit;
/// let hit = VectorHit {
///     page_id: 7,
///     chunk_index: 1,
///     heading_id: "bkmrk-alerts".into(),
///     heading_text: "Alerts".into(),
///     chunk_excerpt: "Pager policy".into(),
///     similarity: 0.91,
/// };
/// assert_eq!(hit.page_id, 7);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct VectorHit {
    /// Matched visible page ID.
    pub page_id: u64,
    /// Best-matching chunk index within the page.
    pub chunk_index: u32,
    /// Optional validated HTML heading anchor ID.
    pub heading_id: String,
    /// Optional plain-text heading label.
    pub heading_text: String,
    /// Bounded plain-text excerpt from the matched chunk.
    pub chunk_excerpt: String,
    /// Exact cosine similarity (`-1.0..=1.0`).
    pub similarity: f64,
}

/// One ranked entity returned by page-level Reciprocal Rank Fusion (`1/(60 + r_lex) + 1/(60 + r_vec)`).
///
/// ```
/// use oxshelf_core::{models::{EntityKey, EntityType}, search::{VectorHit, fuse_rrf}};
/// let lex = [EntityKey::new(1, EntityType::Page), EntityKey::new(2, EntityType::Page)];
/// let vec_hits = [VectorHit {
///     page_id: 2,
///     chunk_index: 0,
///     heading_id: "bkmrk-intro".into(),
///     heading_text: "Intro".into(),
///     chunk_excerpt: "Overview".into(),
///     similarity: 0.95,
/// }];
/// let fused = fuse_rrf(&lex, &vec_hits);
/// assert_eq!(fused[0].key, EntityKey::new(2, EntityType::Page));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct FusedHit {
    /// Matched entity key.
    pub key: EntityKey,
    /// 1-based lexical rank when the entity matched lexically.
    pub lexical_rank: Option<usize>,
    /// 1-based vector rank when the page matched semantically.
    pub vector_rank: Option<usize>,
    /// Best-matching semantic chunk details when the page matched semantically.
    pub vector: Option<VectorHit>,
    /// Page-level Reciprocal Rank Fusion score (`k = 60`).
    pub score: f64,
}

/// Reciprocal Rank Fusion smoothing constant (`1 / (RRF_K + rank)`).
pub const RRF_K: f64 = 60.0;

/// Combines ranked lexical entity keys and already-collapsed page-level vector hits via RRF.
///
/// Deterministic tie-breaking ensures identical ordering across engines and runs.
pub fn fuse_rrf(lexical: &[EntityKey], vector: &[VectorHit]) -> Vec<FusedHit> {
    let mut combined: HashMap<EntityKey, FusedHit> =
        HashMap::with_capacity(lexical.len().saturating_add(vector.len()));
    for (idx, &key) in lexical.iter().enumerate() {
        let rank = idx + 1;
        combined.entry(key).or_insert_with(|| FusedHit {
            key,
            lexical_rank: Some(rank),
            vector_rank: None,
            vector: None,
            score: 1.0 / (RRF_K + rank as f64),
        });
    }
    for (idx, hit) in vector.iter().enumerate() {
        let rank = idx + 1;
        let key = EntityKey::new(hit.page_id, EntityType::Page);
        let contrib = 1.0 / (RRF_K + rank as f64);
        combined
            .entry(key)
            .and_modify(|entry| {
                if entry.vector_rank.is_none() {
                    entry.vector_rank = Some(rank);
                    entry.vector = Some(hit.clone());
                    entry.score += contrib;
                }
            })
            .or_insert_with(|| FusedHit {
                key,
                lexical_rank: None,
                vector_rank: Some(rank),
                vector: Some(hit.clone()),
                score: contrib,
            });
    }
    let mut fused: Vec<FusedHit> = combined.into_values().collect();
    fused.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| {
                let b_sim = b.vector.as_ref().map_or(-2.0, |v| v.similarity);
                let a_sim = a.vector.as_ref().map_or(-2.0, |v| v.similarity);
                b_sim.total_cmp(&a_sim)
            })
            .then_with(|| {
                a.lexical_rank
                    .unwrap_or(usize::MAX)
                    .cmp(&b.lexical_rank.unwrap_or(usize::MAX))
            })
            .then_with(|| a.key.id.cmp(&b.key.id))
            .then_with(|| a.key.kind.as_str().cmp(b.key.kind.as_str()))
    });
    fused
}

/// A page of results with a count across all pages.
///
/// ```
/// # fn count(page: oxshelf_core::search::SearchPage) -> i64 {
/// page.total
/// # }
/// ```
pub struct SearchPage {
    /// Number of visible matches before pagination, or the number returned by suggestions.
    pub total: i64,
    /// Rows in ranked order, limited to the requested page.
    pub results: Vec<SearchResult>,
}

/// Executes permission-filtered searches within a repository.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
/// use oxshelf_core::search::{SearchOptions, SearchRunner, SearchScope};
/// let query = SearchOptions::parse("wiki", !viewer.is_guest());
/// let page = SearchRunner::new(repo, viewer).run(&query, SearchScope::All, 1, 18).await?;
/// # Ok(())
/// # }
/// ```
pub struct SearchRunner<'a> {
    repo: &'a Repository,
    viewer: &'a UserContext,
    api_visibility: bool,
    embeddings: Option<&'a dyn EmbeddingProvider>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Preview {
    Context,
    Ordinary,
    Metadata,
}

impl<'a> SearchRunner<'a> {
    /// Associates the search runner with a repository and its current viewer.
    pub fn new(repo: &'a Repository, viewer: &'a UserContext) -> Self {
        Self {
            repo,
            viewer,
            api_visibility: false,
            embeddings: None,
        }
    }

    /// Uses entity visibility for API search. Unlike navigation search, a flat
    /// page does not additionally require its book to be visible.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::search::{SearchOptions, SearchRunner, SearchScope};
    /// let options = SearchOptions::parse("wiki", !viewer.is_guest());
    /// let matches = SearchRunner::for_api(repo, viewer).run(&options, SearchScope::All, 1, 20).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn for_api(repo: &'a Repository, viewer: &'a UserContext) -> Self {
        Self {
            repo,
            viewer,
            api_visibility: true,
            embeddings: None,
        }
    }

    /// Attaches an optional semantic embeddings provider to enable page-level RRF hybrid search.
    ///
    /// Passing `None` leaves search strictly lexical. When a provider is attached and temporarily
    /// unavailable at query time, search falls back cleanly to lexical ranking.
    ///
    /// ```no_run
    /// # fn example<'a>(repo: &'a oxshelf_core::repository::Repository, viewer: &'a oxshelf_core::auth::UserContext) {
    /// use oxshelf_core::search::SearchRunner;
    /// let _runner = SearchRunner::new(repo, viewer).with_embeddings(None);
    /// # }
    /// ```
    pub fn with_embeddings(mut self, embeddings: Option<&'a dyn EmbeddingProvider>) -> Self {
        self.embeddings = embeddings;
        self
    }

    /// Fetches a count and a single page of visible matches.
    pub async fn run(
        &self,
        options: &SearchOptions,
        scope: SearchScope,
        page: u32,
        count: u32,
    ) -> DomainResult<SearchPage> {
        let count = count.clamp(1, 1000);
        self.run_offset(
            options,
            scope,
            u64::from(page.saturating_sub(1)) * u64::from(count),
            count,
        )
        .await
    }

    /// Fetches visible matches using a row offset rather than a page number.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::search::{SearchOptions, SearchRunner, SearchScope};
    /// let result = SearchRunner::new(repo, actor)
    ///     .run_offset(&SearchOptions::parse("wiki", true), SearchScope::All, 20, 10).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn run_offset(
        &self,
        options: &SearchOptions,
        scope: SearchScope,
        offset: u64,
        count: u32,
    ) -> DomainResult<SearchPage> {
        self.run_inner(options, scope, Some((offset, count)), false, Preview::Context)
            .await
    }

    /// Finds the most viewed entities of the selected types, for the empty entity selector.
    pub async fn popular(&self, options: &SearchOptions) -> DomainResult<SearchPage> {
        self.run_inner(options, SearchScope::All, Some((0, 20)), true, Preview::Ordinary)
            .await
    }

    /// Finds matches with ordinary plain-text excerpts for AJAX listings.
    ///
    /// ```no_run
    /// # async fn read(runner: &oxshelf_core::search::SearchRunner<'_>, query: &oxshelf_core::search::SearchOptions) -> oxshelf_core::DomainResult<()> {
    /// let page = runner.fragment(query, oxshelf_core::search::SearchScope::Book(1)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn fragment(&self, options: &SearchOptions, scope: SearchScope) -> DomainResult<SearchPage> {
        self.run_inner(options, scope, Some((0, 20)), false, Preview::Ordinary)
            .await
    }

    /// Returns ranked suggestions without selecting entity bodies.
    ///
    /// ```no_run
    /// # async fn read(runner: &oxshelf_core::search::SearchRunner<'_>, query: &oxshelf_core::search::SearchOptions) -> oxshelf_core::DomainResult<()> {
    /// let suggestions = runner.suggest(query).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn suggest(&self, options: &SearchOptions) -> DomainResult<SearchPage> {
        self.run_inner(options, SearchScope::All, Some((0, 5)), false, Preview::Metadata)
            .await
    }

    /// Returns the complete ordered, visible sibling list for a published entity.
    ///
    /// ```no_run
    /// # async fn read(runner: &oxshelf_core::search::SearchRunner<'_>, book: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// let books = runner.siblings(book, Some(12)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn siblings(&self, key: EntityKey, shelf: Option<u64>) -> DomainResult<SearchPage> {
        let mut q = QueryBuilder::new("SELECT e.*");
        self.append_visible_from(&mut q);
        q.push(" AND e.id=")
            .push_bind(key.id)
            .push(" AND e.type=")
            .push_bind(key.kind.as_str());
        let row: Entity = q
            .build_query_as()
            .fetch_optional(&self.repo.pool)
            .await?
            .ok_or(DomainError::NotFound)?;
        let options = SearchOptions::default();
        let scope = match key.kind {
            EntityType::Page | EntityType::Chapter => {
                let book = row.book_id.ok_or(DomainError::NotFound)?;
                if let Some(chapter) = row
                    .chapter_id
                    .filter(|id| *id != 0 && key.kind == EntityType::Page)
                {
                    SearchScope::Chapter(chapter)
                } else {
                    SearchScope::BookSiblings(book)
                }
            }
            EntityType::Book => {
                if let Some(shelf) = shelf {
                    let rows = self
                        .run_inner(
                            &options,
                            SearchScope::ShelfBooks(shelf),
                            None,
                            false,
                            Preview::Metadata,
                        )
                        .await?;
                    if rows.results.iter().any(|book| book.entity.key == key) {
                        return Ok(rows);
                    }
                }
                SearchScope::SiblingType(key.kind)
            }
            EntityType::Shelf => SearchScope::SiblingType(key.kind),
        };
        self.run_inner(&options, scope, None, false, Preview::Metadata)
            .await
    }

    /// Loads visible tag previews for the returned results in a single query.
    ///
    /// ```no_run
    /// # async fn example(runner: &oxshelf_core::search::SearchRunner<'_>, page: &mut oxshelf_core::search::SearchPage, options: &oxshelf_core::search::SearchOptions) -> oxshelf_core::DomainResult<()> {
    /// runner.load_tags(page, options).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn load_tags(&self, page: &mut SearchPage, options: &SearchOptions) -> DomainResult<()> {
        if page.results.is_empty() {
            return Ok(());
        }
        let mut q =
            QueryBuilder::new("SELECT visible.id,visible.type,t.name,t.value FROM (SELECT e.id,e.type");
        self.append_visible_from(&mut q);
        q.push(" AND (e.id,e.type) IN (");
        let mut values = q.separated(",");
        for hit in &page.results {
            values
                .push("(")
                .push_bind_unseparated(hit.entity.key.id)
                .push_unseparated(",")
                .push_bind_unseparated(hit.entity.key.kind.as_str())
                .push_unseparated(")");
        }
        let table = self.repo.table("tags");
        q.push(format!(")) visible JOIN {table} t ON t.entity_id=visible.id AND t.entity_type=visible.type ORDER BY t.\"order\",t.id"));
        #[derive(sqlx::FromRow)]
        struct HitTag {
            #[sqlx(flatten)]
            key: EntityKey,
            #[sqlx(flatten)]
            tag: SearchTag,
        }
        crate::db::row_projection!(HitTag {
            key => (flatten),
            tag => (flatten),
        });
        let tags: Vec<HitTag> = q.build_query_as().fetch_all(&self.repo.pool).await?;
        let mut grouped: std::collections::HashMap<EntityKey, Vec<SearchTag>> =
            std::collections::HashMap::new();
        let formatter = SearchResultsFormatter::new(options);
        for HitTag { key, mut tag } in tags {
            if let Some(re) = formatter.0.as_ref() {
                tag.highlight_name = re.is_match(&tag.name);
                tag.highlight_value = re.is_match(&tag.value);
            }
            grouped.entry(key).or_default().push(tag);
        }
        for hit in &mut page.results {
            hit.tags = grouped.remove(&hit.entity.key).unwrap_or_default();
        }
        Ok(())
    }

    /// Records a published entity view for a signed-in viewer.
    ///
    /// The entity row serializes this counter since BookStack's schema has
    /// no unique key for the viewer/entity pair.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext, key: oxshelf_core::models::EntityKey) -> oxshelf_core::DomainResult<()> {
    /// oxshelf_core::search::SearchRunner::new(repo, viewer).record_view(key).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn record_view(&self, key: EntityKey) -> DomainResult<()> {
        if self.viewer.is_guest() {
            return Ok(());
        }
        let e = self.repo.table("entities");
        let mut tx = self.repo.pool.begin_write().await?;
        // Portable row lock to serialize concurrent counter creation.
        let locked: Option<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {e} WHERE id=? AND type=? AND deleted_at IS NULL FOR UPDATE"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let mut visible = QueryBuilder::new("SELECT e.id");
        self.append_visible_from(&mut visible);
        visible
            .push(" AND e.id=")
            .push_bind(key.id)
            .push(" AND e.type=")
            .push_bind(key.kind.as_str());
        if locked.is_none()
            || visible
                .build_query_scalar::<u64>()
                .fetch_optional(&mut *tx)
                .await?
                .is_none()
        {
            return Ok(());
        }
        let v = self.repo.table("views");
        let updated = crate::db::query(AssertSqlSafe(format!(
            "UPDATE {v} SET views=CASE WHEN views<2147483647 THEN views+1 ELSE 2147483647 END,updated_at=CURRENT_TIMESTAMP
             WHERE id=(SELECT selected.id FROM (SELECT id FROM {v} WHERE user_id=? AND viewable_id=? AND viewable_type=? ORDER BY id LIMIT 1) selected)"
        )))
        .bind(self.viewer.id())
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {v} (user_id,viewable_id,viewable_type,views,created_at,updated_at) VALUES (?,?,?,1,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            ))).bind(self.viewer.id()).bind(key.id).bind(key.kind.as_str()).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn run_inner(
        &self,
        options: &SearchOptions,
        scope: SearchScope,
        pagination: Option<(u64, u32)>,
        popular: bool,
        preview: Preview,
    ) -> DomainResult<SearchPage> {
        if let SearchScope::ShelfBooks(shelf) = scope
            && self
                .repo
                .visible_entity(self.viewer, EntityKey::new(shelf, EntityType::Shelf))
                .await?
                .is_none()
        {
            return Ok(SearchPage {
                results: Vec::new(),
                total: 0,
            });
        }
        let terms: Vec<_> = options.terms.iter().map(|term| prefix(term)).collect();
        let weighted = self.adjustments(&terms).await?;
        let now = time::OffsetDateTime::now_utc();
        let now = time::PrimitiveDateTime::new(now.date(), now.time());

        if let Some(provider) = self.embeddings
            && !options.terms.is_empty()
            && !popular
            && sort_filter(options).is_none()
            && scope_includes_pages(scope)
            && options_can_match_pages(options)
            && let Some(hybrid) = self
                .try_run_hybrid(
                    provider, options, scope, &terms, &weighted, pagination, preview, now,
                )
                .await?
        {
            return Ok(hybrid);
        }
        let total = if preview != Preview::Metadata {
            let mut count_query = QueryBuilder::new("SELECT COUNT(*)");
            self.query(&mut count_query, options, scope, &terms, popular, now);
            Some(
                count_query
                    .build_query_scalar()
                    .fetch_one(&self.repo.pool)
                    .await?,
            )
        } else {
            None
        };

        let terms_table = self.repo.table("search_terms");
        let chapter = self.repo.table("entities");
        let access = PermissionApplicator::new(self.repo, self.viewer);
        let mut q = QueryBuilder::new("SELECT e.*,b.slug AS book_slug,");
        if self.api_visibility {
            // The canonical child URL needs the book slug even for a hidden book.
            // Expose the book summary only if the viewer can see the book itself.
            q.push("CASE WHEN b.id IS NOT NULL");
            access.restrict_book_sql(&mut q);
            q.push(" THEN b.name END AS book_name,");
        } else {
            q.push("b.name AS book_name,");
        }
        q.push(format!(
            " (SELECT visible_ch.name FROM (SELECT e.id,e.name,e.book_id FROM {chapter} e WHERE e.type='chapter' AND e.deleted_at IS NULL"
        ));
        access.restrict_entity_sql(&mut q);
        q.push(") visible_ch WHERE visible_ch.id=e.chapter_id AND visible_ch.book_id=e.book_id) AS chapter_name,");
        q.push(match preview {
            Preview::Context => "COALESCE(p.text,c.description,'') AS body",
            Preview::Ordinary => "SUBSTRING(COALESCE(p.text,c.description,''),1,101) AS body",
            Preview::Metadata => "'' AS body",
        });
        if let SearchScope::ShelfBooks(shelf) = scope {
            let membership = self.repo.table("bookshelves_books");
            q.push(format!(
                ",(SELECT MIN(m.\"order\") FROM {membership} m WHERE m.book_id=e.id AND m.bookshelf_id="
            ))
            .push_bind(shelf)
            .push(") AS shelf_order");
        }
        if !weighted.is_empty() {
            q.push(", (SELECT SUM(s.score * CASE");
            for (pattern, multiplier) in &weighted {
                q.push(" WHEN s.term LIKE ")
                    .push_bind(pattern)
                    .push(" ESCAPE '!' THEN ")
                    .push_bind(multiplier);
            }
            q.push(format!(
                " ELSE 0 END) FROM {terms_table} s WHERE s.entity_id=e.id AND s.entity_type=e.type AND ("
            ));
            prefix_conditions(&mut q, &terms);
            q.push(")) AS relevance");
        }
        let sort = sort_filter(options);
        if sort.is_some() {
            let comments = self.repo.table("comments");
            q.push(format!(", (SELECT MAX(cm.created_at) FROM {comments} cm WHERE cm.commentable_id=e.id AND cm.commentable_type=e.type) AS last_commented"));
        }
        if popular {
            let views = self.repo.table("views");
            q.push(format!(", (SELECT SUM(v.views) FROM {views} v WHERE v.viewable_id=e.id AND v.viewable_type=e.type) AS popularity"));
        }
        self.query(&mut q, options, scope, &terms, popular, now);
        q.push(" ORDER BY ");
        let kind = self.repo.kind();
        if !weighted.is_empty() {
            q.push("relevance").push(kind.desc()).push(",");
        }
        if let Some(ascending) = sort {
            q.push("last_commented")
                .push(if ascending { kind.asc() } else { kind.desc() })
                .push(",");
        }
        if popular {
            q.push("popularity").push(kind.desc()).push(",");
        }
        match scope {
            SearchScope::SiblingType(_) => q.push("e.name ASC,"),
            SearchScope::ShelfBooks(_) => q.push("shelf_order").push(kind.asc()).push(","),
            SearchScope::BookSiblings(_) | SearchScope::Chapter(_) if terms.is_empty() => {
                q.push("e.priority").push(kind.asc()).push(",")
            }
            _ => q.push("e.updated_at").push(kind.desc()).push(","),
        };
        q.push("e.id ASC,e.type ASC");
        if let Some((offset, count)) = pagination {
            let count = u64::from(count.clamp(1, 1000));
            q.push(" LIMIT ")
                .push_bind(count)
                .push(" OFFSET ")
                .push_bind(offset);
        }
        let mut results: Vec<SearchResult> = q.build_query_as().fetch_all(&self.repo.pool).await?;
        if preview != Preview::Metadata {
            let formatter = SearchResultsFormatter::new(options);
            for result in &mut results {
                result.excerpt = if preview == Preview::Context {
                    result.preview_name = formatter.excerpt(&result.entity.name, usize::MAX);
                    formatter.excerpt(&blank_include_tags(&result.body), 260)
                } else {
                    ordinary_excerpt(&result.body)
                };
            }
        }
        Ok(SearchPage {
            total: total.unwrap_or(results.len() as i64),
            results,
        })
    }

    pub(super) fn append_visible_from(&self, q: &mut QueryBuilder) {
        let (e, p, c) = (
            self.repo.table("entities"),
            self.repo.table("entity_page_data"),
            self.repo.table("entity_container_data"),
        );
        q.push(format!(
            " FROM {e} e LEFT JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
              LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
              LEFT JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type
              WHERE e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=FALSE)"
        ));
        let permissions = PermissionApplicator::new(self.repo, self.viewer);
        if self.api_visibility {
            permissions.restrict_entity_sql(q);
        } else {
            permissions.restrict_navigation_sql(q);
        }
        permissions.restrict_drafts_sql(q);
    }

    async fn adjustments(&self, terms: &[String]) -> DomainResult<Vec<(String, f64)>> {
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        // Count only terms in the viewer's visible corpus. Hidden documents
        // must not influence the observable ordering of public results.
        let mut q = QueryBuilder::new("SELECT ");
        for (i, pattern) in terms.iter().enumerate() {
            if i > 0 {
                q.push(",");
            }
            q.push("COUNT(CASE WHEN s.term LIKE ")
                .push_bind(pattern)
                .push(" ESCAPE '!'");
            for prior in &terms[..i] {
                q.push(" AND s.term NOT LIKE ")
                    .push_bind(prior)
                    .push(" ESCAPE '!'");
            }
            q.push(" THEN 1 END)");
        }
        let table = self.repo.table("search_terms");
        q.push(" FROM (SELECT e.id,e.type");
        self.append_visible_from(&mut q);
        q.push(format!(
            ") visible JOIN {table} s ON s.entity_id=visible.id AND s.entity_type=visible.type WHERE ("
        ));
        prefix_conditions(&mut q, terms);
        q.push(")");
        let row = q.build().fetch_one(&self.repo.pool).await?;

        let counts = (0..terms.len())
            .map(|i| row.try_get::<i64, _>(i))
            .collect::<Result<Vec<_>, _>>()?;
        let max = counts.iter().copied().max().unwrap_or(0);
        if max == 0 {
            return Ok(Vec::new());
        }
        Ok(terms
            .iter()
            .cloned()
            .zip(counts)
            .filter(|&(_, count)| count > 0)
            .map(|(pattern, count)| {
                (
                    pattern,
                    1.3 - ((count as f64 / max as f64) * 100_000.0).round() / 100_000.0,
                )
            })
            .collect())
    }

    fn query(
        &self,
        q: &mut QueryBuilder,
        options: &SearchOptions,
        scope: SearchScope,
        terms: &[String],
        popular: bool,
        now: time::PrimitiveDateTime,
    ) {
        self.append_eligible_filter(q, options, scope, popular, now);
        if !terms.is_empty() {
            let table = self.repo.table("search_terms");
            q.push(format!(
                " AND EXISTS (SELECT 1 FROM {table} s WHERE s.entity_id=e.id AND s.entity_type=e.type AND ("
            ));
            prefix_conditions(q, terms);
            q.push("))");
        }
    }

    /// Authoritative eligible-entity relation shared by both lexical and semantic vector queries.
    ///
    /// Enforces role aggregation, owner exceptions, private-draft isolation, parent-book and
    /// sub-page ancestor visibility, soft deletion, search scopes, and all BookStack filters
    /// strictly before any lexical or vector scoring occurs.
    pub(super) fn append_eligible_filter(
        &self,
        q: &mut QueryBuilder,
        options: &SearchOptions,
        scope: SearchScope,
        popular: bool,
        now: time::PrimitiveDateTime,
    ) {
        self.append_visible_from(q);
        match scope {
            SearchScope::All => {}
            SearchScope::Book(id) | SearchScope::BookSiblings(id) => {
                q.push(" AND e.type IN ('page','chapter') AND e.book_id=")
                    .push_bind(id);
                if matches!(scope, SearchScope::BookSiblings(_)) {
                    q.push(" AND COALESCE(e.chapter_id,0)=0");
                }
            }
            SearchScope::Chapter(id) => {
                q.push(" AND e.type='page' AND e.chapter_id=").push_bind(id);
            }
            SearchScope::Templates => {
                q.push(" AND e.type='page' AND p.template=TRUE");
            }
            SearchScope::ShelfBooks(shelf) => {
                let membership = self.repo.table("bookshelves_books");
                q.push(format!(" AND e.type='book' AND EXISTS (SELECT 1 FROM {membership} m WHERE m.book_id=e.id AND m.bookshelf_id="))
                    .push_bind(shelf).push(")");
            }
            SearchScope::SiblingType(kind) => {
                q.push(" AND e.type=").push_bind(kind.as_str());
            }
        }
        if popular {
            let table = self.repo.table("views");
            q.push(format!(
                " AND EXISTS (SELECT 1 FROM {table} v WHERE v.viewable_id=e.id AND v.viewable_type=e.type)"
            ));
        }
        for exact in &options.exacts {
            let wildcard = format!("%{}%", escape_like(&exact.value));
            negate(q, exact.negated);
            for (index, column) in ["e.name", "c.description", "p.text"].into_iter().enumerate() {
                if index > 0 {
                    q.push(" OR ");
                }
                like(q, column, &wildcard);
            }
            q.push(")");
        }
        for tag in &options.tags {
            let (name, op, value) = tag_parts(&tag.value);
            let table = self.repo.table("tags");
            negate(q, tag.negated);
            q.push(format!(
                "EXISTS (SELECT 1 FROM {table} t WHERE t.entity_id=e.id AND t.entity_type=e.type"
            ));
            if !name.is_empty() || value.is_empty() {
                q.push(" AND t.name=").push_bind(name);
            }
            if !value.is_empty() {
                q.push(" AND ");
                if op == "LIKE" {
                    // In explicit tag patterns % and _ are intentional SQL-style
                    // wildcards. Escape the escape character, not the pattern.
                    q.push("t.value LIKE ")
                        .push_bind(value.replace('!', "!!"))
                        .push(" ESCAPE '!'");
                } else if let Ok(number) = value.parse::<f64>()
                    && number.is_finite()
                {
                    numeric_tag_value(q, self.repo.kind());
                    q.push(" ").push(op).push(" ").push_bind(number);
                } else {
                    q.push("t.value ").push(op).push(" ").push_bind(value);
                }
            }
            q.push("))");
        }
        for f in &options.filters {
            let val = &f.option.value;
            let not = f.option.negated;
            match f.key.as_str() {
                "type" => {
                    let kinds: Vec<_> = val
                        .split('|')
                        .filter_map(|s| EntityType::try_from(s.to_owned()).ok())
                        .collect();
                    if kinds.is_empty() {
                        if !not {
                            q.push(" AND FALSE");
                        }
                    } else {
                        negate(q, not);
                        q.push("e.type IN (");
                        let mut list = q.separated(",");
                        for kind in kinds {
                            list.push_bind(kind.as_str());
                        }
                        q.push("))");
                    }
                }
                "in_name" | "in_title" | "in_body" => {
                    let wildcard = format!("%{}%", escape_like(val));
                    negate(q, not);
                    if f.key == "in_body" {
                        like(q, "c.description", &wildcard);
                        q.push(" OR ");
                        like(q, "p.text", &wildcard);
                    } else {
                        like(q, "e.name", &wildcard);
                    }
                    q.push(")");
                }
                "is_template" => {
                    negate(q, not);
                    q.push("COALESCE(p.template,FALSE))");
                }
                "is_restricted" => {
                    let table = self.repo.table("entity_permissions");
                    negate(q, not);
                    q.push(format!(
                        "EXISTS (SELECT 1 FROM {table} ep WHERE ep.entity_id=e.id AND ep.entity_type=e.type))"
                    ));
                }
                "viewed_by_me" | "not_viewed_by_me" => {
                    let table = self.repo.table("views");
                    negate(q, not != (f.key == "not_viewed_by_me"));
                    q.push(format!("EXISTS (SELECT 1 FROM {table} v WHERE v.viewable_id=e.id AND v.viewable_type=e.type AND v.user_id="))
                        .push_bind(self.viewer.id()).push("))");
                }
                "created_by" | "updated_by" | "owned_by" => {
                    let val = val.trim();
                    if val.is_empty() || val.len() > 191 || val.chars().any(char::is_control) {
                        continue;
                    }
                    let column = match f.key.as_str() {
                        "created_by" => "e.created_by",
                        "updated_by" => "e.updated_by",
                        _ => "e.owned_by",
                    };
                    if val == "me" {
                        negate(q, not);
                        q.push("COALESCE(")
                            .push(column)
                            .push(",0)=")
                            .push_bind(self.viewer.id())
                            .push(")");
                    } else {
                        let users = self.repo.table("users");
                        q.push(format!(" AND NOT EXISTS (SELECT 1 FROM {users} u WHERE "));
                        self.repo.kind().slug_matches(q, "u.slug", val);
                        q.push(" AND (COALESCE(")
                            .push(column)
                            .push(",0)")
                            .push(if not { "=" } else { "<>" })
                            .push("u.id))");
                    }
                }
                "created_after" | "created_before" | "updated_after" | "updated_before" => {
                    if let Some(date) = parse_date(val, now) {
                        negate(q, not);
                        q.push(if f.key.starts_with("created") {
                            "e.created_at"
                        } else {
                            "e.updated_at"
                        })
                        .push(if f.key.ends_with("after") { ">=" } else { "<" })
                        .push_bind(date)
                        .push(")");
                    } else {
                        // An invalid input must not remove the filter, even if negated.
                        q.push(" AND 1=0");
                    }
                }
                _ => {}
            }
        }
        if sort_filter(options).is_some() {
            let comments = self.repo.table("comments");
            q.push(format!(" AND EXISTS (SELECT 1 FROM {comments} cm WHERE cm.commentable_id=e.id AND cm.commentable_type=e.type)"));
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn try_run_hybrid(
        &self,
        provider: &dyn EmbeddingProvider,
        options: &SearchOptions,
        scope: SearchScope,
        terms: &[String],
        weighted: &[(String, f64)],
        pagination: Option<(u64, u32)>,
        preview: Preview,
        now: time::PrimitiveDateTime,
    ) -> DomainResult<Option<SearchPage>> {
        let query_text = build_semantic_query(options);
        if query_text.is_empty() {
            return Ok(None);
        }
        let vectors = match provider.embed_batch(&[query_text]).await {
            Ok(vectors) => vectors,
            Err(error) => {
                log::warn!("hybrid search embeddings unavailable; falling back to lexical: {error}");
                return Ok(None);
            }
        };
        let dims = match validate_batch_vectors(&vectors, 1, provider.configured_dimensions()) {
            Ok(dims) if dims > 0 => dims,
            Ok(_) | Err(_) => {
                log::warn!("hybrid search returned invalid query embedding; falling back to lexical");
                return Ok(None);
            }
        };
        let query_vec = &vectors[0];
        let Some(query_norm) = l2_norm(query_vec) else {
            return Ok(None);
        };

        let pgv_schema = pgvector_mirror_ready(&self.repo.pool, &self.repo.prefix).await?;
        // Execute lexical selection, vector scoring, and hydration from a single repeatable-read
        // snapshot after the outbound provider call finishes so search never mixes two revisions.
        let mut snap = self.repo.pool.begin_snapshot().await?;
        let lexical_keys = self
            .lexical_ranked_keys(&mut snap, options, scope, terms, weighted, now)
            .await?;
        let vector_hits = self
            .vector_ranked_pages(
                &mut snap,
                pgv_schema.as_deref(),
                options,
                scope,
                now,
                provider.model(),
                dims,
                query_vec,
                query_norm,
                provider.min_similarity(),
            )
            .await?;

        let fused = fuse_rrf(&lexical_keys, &vector_hits);
        let total = fused.len() as i64;
        let slice: &[FusedHit] = match pagination {
            Some((offset, count)) => {
                let start = usize::try_from(offset).unwrap_or(usize::MAX).min(fused.len());
                let take = (count.clamp(1, 1000) as usize).min(fused.len() - start);
                &fused[start..start + take]
            }
            None => &fused[..],
        };
        if slice.is_empty() {
            snap.commit().await?;
            return Ok(Some(SearchPage {
                total: if preview == Preview::Metadata { 0 } else { total },
                results: Vec::new(),
            }));
        }

        let hydrated = self.hydrate_results(&mut snap, slice, options, preview).await?;
        snap.commit().await?;

        Ok(Some(SearchPage {
            total: if preview == Preview::Metadata {
                hydrated.len() as i64
            } else {
                total
            },
            results: hydrated,
        }))
    }

    async fn lexical_ranked_keys(
        &self,
        db: &mut crate::db::DbConn,
        options: &SearchOptions,
        scope: SearchScope,
        terms: &[String],
        weighted: &[(String, f64)],
        now: time::PrimitiveDateTime,
    ) -> DomainResult<Vec<EntityKey>> {
        let terms_table = self.repo.table("search_terms");
        let mut q = QueryBuilder::new("SELECT e.id,e.type");
        if !weighted.is_empty() {
            q.push(", (SELECT SUM(s.score * CASE");
            for (pattern, multiplier) in weighted {
                q.push(" WHEN s.term LIKE ")
                    .push_bind(pattern)
                    .push(" ESCAPE '!' THEN ")
                    .push_bind(*multiplier);
            }
            q.push(format!(
                " ELSE 0 END) FROM {terms_table} s WHERE s.entity_id=e.id AND s.entity_type=e.type AND ("
            ));
            prefix_conditions(&mut q, terms);
            q.push(")) AS relevance");
        }
        self.query(&mut q, options, scope, terms, false, now);
        q.push(" ORDER BY ");
        let kind = self.repo.kind();
        if !weighted.is_empty() {
            q.push("relevance").push(kind.desc()).push(",");
        }
        q.push("e.updated_at")
            .push(kind.desc())
            .push(",e.id ASC,e.type ASC");
        let rows: Vec<EntityKey> = q.build_query_as().fetch_all(&mut *db).await?;
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    async fn vector_ranked_pages(
        &self,
        db: &mut crate::db::DbConn,
        pgv_schema: Option<&str>,
        options: &SearchOptions,
        scope: SearchScope,
        now: time::PrimitiveDateTime,
        model: &str,
        dims: usize,
        query_vec: &[f32],
        query_norm: f64,
        min_similarity: f64,
    ) -> DomainResult<Vec<VectorHit>> {
        let embeddings = self.repo.table("oxshelf_page_embeddings");

        let mut best_by_page: HashMap<u64, VectorHit> = HashMap::new();
        if let Some(ext_schema) = pgv_schema
            && let Some(literal) = pgvector_literal(query_vec)
        {
            let pgv = self.repo.table("oxshelf_page_embeddings_pgv");
            // Materialize dimension-compatible vectors before distance evaluation and guard `<=>`
            // with `vector_dims` so mixed-dimension online reindexing can never trigger a
            // pgvector dimension-mismatch error under any PostgreSQL join plan.
            let mut q = QueryBuilder::new(format!(
                "WITH compatible AS MATERIALIZED ( \
                 SELECT eligible.page_id, c.chunk_index, c.heading_id, c.heading_text, \
                  c.chunk_excerpt, v.embedding \
                 FROM (SELECT e.id AS page_id, p.revision_count"
            ));
            self.append_eligible_filter(&mut q, options, scope, false, now);
            q.push(format!(
                " AND e.type='page') eligible \
                 JOIN {embeddings} c ON c.page_id=eligible.page_id \
                  AND c.content_revision=eligible.revision_count \
                  AND c.model="
            ))
            .push_bind(model)
            .push(" AND c.dimensions=")
            .push_bind(dims as u32)
            .push(format!(
                " JOIN {pgv} v ON v.page_id=c.page_id AND v.chunk_index=c.chunk_index \
                  WHERE {ext_schema}.vector_dims(v.embedding)="
            ))
            .push_bind(dims as i32)
            .push(format!(
                ") SELECT page_id, chunk_index, heading_id, heading_text, chunk_excerpt, similarity \
                 FROM ( \
                   SELECT page_id, chunk_index, heading_id, heading_text, chunk_excerpt, \
                    CASE WHEN {ext_schema}.vector_dims(embedding)="
            ))
            .push_bind(dims as i32)
            .push(format!(
                " THEN (1.0 - (embedding OPERATOR({ext_schema}.<=>) CAST("
            ))
            .push_bind(literal.as_str())
            .push(format!(
                " AS {ext_schema}.vector))) ELSE NULL END AS similarity \
                   FROM compatible \
                 ) scored WHERE similarity >= "
            ))
            .push_bind(min_similarity)
            .push(" ORDER BY page_id ASC, chunk_index ASC");

            let rows: Vec<(u64, u32, String, String, String, f64)> =
                q.build_query_as().fetch_all(&mut *db).await?;
            for (page_id, chunk_index, heading_id, heading_text, chunk_excerpt, similarity) in rows {
                if !similarity.is_finite() {
                    continue;
                }
                let similarity = similarity.clamp(-1.0, 1.0);
                if similarity < min_similarity {
                    continue;
                }
                update_best_chunk(
                    &mut best_by_page,
                    VectorHit {
                        page_id,
                        chunk_index,
                        heading_id,
                        heading_text,
                        chunk_excerpt,
                        similarity,
                    },
                );
            }
        } else {
            // Paginate strictly on page_id boundaries inside the shared snapshot so one page's
            // chunks are always loaded together while bounding peak per-request vector memory.
            const PORTABLE_PAGE_BATCH: u64 = 16;
            type PortableChunkRow = (u64, u32, u32, String, String, String, Vec<u8>, f64);

            let mut after_page: Option<u64> = None;
            loop {
                let mut page_q = QueryBuilder::new(
                    "SELECT eligible.page_id, eligible.revision_count \
                     FROM (SELECT e.id AS page_id, p.revision_count",
                );
                self.append_eligible_filter(&mut page_q, options, scope, false, now);
                page_q.push(" AND e.type='page'");
                if let Some(last_id) = after_page {
                    page_q.push(" AND e.id > ").push_bind(last_id);
                }
                page_q
                    .push(format!(
                        ") eligible WHERE EXISTS (SELECT 1 FROM {embeddings} c \
                         WHERE c.page_id=eligible.page_id \
                           AND c.content_revision=eligible.revision_count \
                           AND c.model="
                    ))
                    .push_bind(model)
                    .push(" AND c.dimensions=")
                    .push_bind(dims as u32)
                    .push(") ORDER BY eligible.page_id ASC LIMIT ")
                    .push_bind(PORTABLE_PAGE_BATCH);

                let batch_pages: Vec<(u64, u32)> = page_q.build_query_as().fetch_all(&mut *db).await?;
                let batch_len = batch_pages.len() as u64;
                if batch_len == 0 {
                    break;
                }
                if let Some(&(last_id, _)) = batch_pages.last() {
                    after_page = Some(last_id);
                }
                let rev_by_page: HashMap<u64, u32> = batch_pages.iter().copied().collect();

                let mut chunk_q = QueryBuilder::new(format!(
                    "SELECT c.page_id, c.content_revision, c.chunk_index, c.heading_id, \
                     c.heading_text, c.chunk_excerpt, c.vector_f32, c.vector_norm \
                     FROM {embeddings} c WHERE c.model="
                ));
                chunk_q
                    .push_bind(model)
                    .push(" AND c.dimensions=")
                    .push_bind(dims as u32)
                    .push(" AND c.page_id IN (");
                let mut sep = chunk_q.separated(",");
                for &(page_id, _) in &batch_pages {
                    sep.push_bind(page_id);
                }
                chunk_q.push(") ORDER BY c.page_id ASC, c.chunk_index ASC");

                let rows: Vec<PortableChunkRow> = chunk_q.build_query_as().fetch_all(&mut *db).await?;
                for (
                    page_id,
                    content_revision,
                    chunk_index,
                    heading_id,
                    heading_text,
                    chunk_excerpt,
                    raw_vec,
                    vec_norm,
                ) in rows
                {
                    if rev_by_page.get(&page_id) != Some(&content_revision) {
                        continue;
                    }
                    let Some(vec) = decode_f32_le(&raw_vec, dims) else {
                        continue;
                    };
                    let Some(similarity) = cosine_similarity(query_vec, query_norm, &vec, vec_norm) else {
                        continue;
                    };
                    if similarity < min_similarity {
                        continue;
                    }
                    update_best_chunk(
                        &mut best_by_page,
                        VectorHit {
                            page_id,
                            chunk_index,
                            heading_id,
                            heading_text,
                            chunk_excerpt,
                            similarity,
                        },
                    );
                }
                if batch_len < PORTABLE_PAGE_BATCH {
                    break;
                }
            }
        }

        let mut ranked: Vec<VectorHit> = best_by_page.into_values().collect();
        ranked.sort_by(|a, b| {
            b.similarity
                .total_cmp(&a.similarity)
                .then_with(|| a.page_id.cmp(&b.page_id))
                .then_with(|| a.chunk_index.cmp(&b.chunk_index))
        });
        Ok(ranked)
    }

    async fn hydrate_results(
        &self,
        db: &mut crate::db::DbConn,
        slice: &[FusedHit],
        options: &SearchOptions,
        preview: Preview,
    ) -> DomainResult<Vec<SearchResult>> {
        let chapter = self.repo.table("entities");
        let access = PermissionApplicator::new(self.repo, self.viewer);
        let mut q = QueryBuilder::new("SELECT e.*,b.slug AS book_slug,");
        if self.api_visibility {
            q.push("CASE WHEN b.id IS NOT NULL");
            access.restrict_book_sql(&mut q);
            q.push(" THEN b.name END AS book_name,");
        } else {
            q.push("b.name AS book_name,");
        }
        q.push(format!(
            " (SELECT visible_ch.name FROM (SELECT e.id,e.name,e.book_id FROM {chapter} e WHERE e.type='chapter' AND e.deleted_at IS NULL"
        ));
        access.restrict_entity_sql(&mut q);
        q.push(") visible_ch WHERE visible_ch.id=e.chapter_id AND visible_ch.book_id=e.book_id) AS chapter_name,");
        q.push(match preview {
            Preview::Context => "COALESCE(p.text,c.description,'') AS body",
            Preview::Ordinary => "SUBSTRING(COALESCE(p.text,c.description,''),1,101) AS body",
            Preview::Metadata => "'' AS body",
        });
        self.append_visible_from(&mut q);
        q.push(" AND (e.id,e.type) IN (");
        let mut values = q.separated(",");
        for item in slice {
            values
                .push("(")
                .push_bind_unseparated(item.key.id)
                .push_unseparated(",")
                .push_bind_unseparated(item.key.kind.as_str())
                .push_unseparated(")");
        }
        q.push(")");
        let rows: Vec<SearchResult> = q.build_query_as().fetch_all(&mut *db).await?;
        let mut by_key: HashMap<EntityKey, SearchResult> =
            rows.into_iter().map(|row| (row.entity.key, row)).collect();
        let formatter = (preview != Preview::Metadata).then(|| SearchResultsFormatter::new(options));
        let mut ordered = Vec::with_capacity(slice.len());
        for hit in slice {
            if let Some(mut row) = by_key.remove(&hit.key) {
                row.score = Some(hit.score);
                if let Some(ref vec_hit) = hit.vector {
                    if !vec_hit.heading_id.is_empty() {
                        row.matched_anchor = Some(vec_hit.heading_id.clone());
                    }
                    if !vec_hit.heading_text.is_empty() {
                        row.matched_heading = Some(vec_hit.heading_text.clone());
                    }
                }
                if let Some(ref formatter) = formatter {
                    if preview == Preview::Context {
                        row.preview_name = formatter.excerpt(&row.entity.name, usize::MAX);
                        if hit.lexical_rank.is_none()
                            && let Some(ref vec_hit) = hit.vector
                            && !vec_hit.chunk_excerpt.is_empty()
                        {
                            row.excerpt = formatter.excerpt(&vec_hit.chunk_excerpt, 260);
                        } else {
                            row.excerpt = formatter.excerpt(&blank_include_tags(&row.body), 260);
                        }
                    } else if hit.lexical_rank.is_none()
                        && let Some(ref vec_hit) = hit.vector
                        && !vec_hit.chunk_excerpt.is_empty()
                    {
                        row.excerpt = ordinary_excerpt(&vec_hit.chunk_excerpt);
                    } else {
                        row.excerpt = ordinary_excerpt(&row.body);
                    }
                }
                ordered.push(row);
            }
        }
        Ok(ordered)
    }
}

fn scope_includes_pages(scope: SearchScope) -> bool {
    matches!(
        scope,
        SearchScope::All
            | SearchScope::Book(_)
            | SearchScope::Chapter(_)
            | SearchScope::Templates
            | SearchScope::BookSiblings(_)
            | SearchScope::SiblingType(EntityType::Page)
    )
}

fn options_can_match_pages(options: &SearchOptions) -> bool {
    for filter in &options.filters {
        if filter.key != "type" {
            continue;
        }
        let kinds: Vec<_> = filter
            .option
            .value
            .split('|')
            .filter_map(|s| EntityType::try_from(s.to_owned()).ok())
            .collect();
        if filter.option.negated {
            if kinds.contains(&EntityType::Page) {
                return false;
            }
        } else if !kinds.contains(&EntityType::Page) {
            return false;
        }
    }
    true
}

fn build_semantic_query(options: &SearchOptions) -> String {
    let mut parts: Vec<&str> = options.terms.iter().map(String::as_str).collect();
    for exact in &options.exacts {
        if !exact.negated && !exact.value.trim().is_empty() {
            parts.push(exact.value.trim());
        }
    }
    let joined = parts.join(" ");
    joined.chars().take(1_000).collect()
}

fn update_best_chunk(best_by_page: &mut HashMap<u64, VectorHit>, candidate: VectorHit) {
    match best_by_page.entry(candidate.page_id) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(candidate);
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            let current = slot.get();
            let better = candidate.similarity > current.similarity
                || (candidate.similarity.to_bits() == current.similarity.to_bits()
                    && candidate.chunk_index < current.chunk_index);
            if better {
                slot.insert(candidate);
            }
        }
    }
}

// A syntax guard must dominate conversions in a CASE, not a separate WHERE
// predicate that an optimizer can reorder. The appended sentinel also makes
// engines whose $ can match before a final newline reject trailing newlines.
fn numeric_tag_value(q: &mut QueryBuilder, kind: crate::db::DbKind) {
    use crate::db::DbKind;
    // Zero stays zero for any exponent, without casting either component.
    // Tag values are at most 191 characters, so any negative exponent with four
    // or more significant digits (<= -1000) always underflows f64 to exact 0.0.
    const ZERO: &str = "^[+-]?(0+([.]0*)?|[.]0+)([eE][+-]?[0-9]+)?!$";
    const UNDERFLOW: &str = "^[+-]?([0-9]+([.][0-9]*)?|[.][0-9]+)[eE]-0*[1-9][0-9]{3,}!$";
    const NUMBER: &str = "^[+-]?([0-9]+([.][0-9]*)?|[.][0-9]+)([eE][+-]?0*[0-9]{1,3})?!$";
    match kind {
        DbKind::Postgres => q.push(format!(
            "CASE WHEN (t.value || '!') ~ '{ZERO}' OR (t.value || '!') ~ '{UNDERFLOW}' THEN CAST(0 AS DOUBLE PRECISION)
                  WHEN (t.value || '!') ~ '{NUMBER}' THEN
                CASE WHEN pg_input_is_valid(t.value, 'double precision') THEN CAST(t.value AS DOUBLE PRECISION)
                     WHEN ABS(CAST(t.value AS NUMERIC)) < 1e-323 THEN CAST(0 AS DOUBLE PRECISION) END
             END"
        )),
        DbKind::Sqlite => q.push(format!(
            "CASE WHEN (t.value || '!') REGEXP '{ZERO}' OR (t.value || '!') REGEXP '{UNDERFLOW}' THEN 0.0
                  WHEN (t.value || '!') REGEXP '{NUMBER}' THEN
                CASE WHEN ABS(CAST(t.value AS REAL)) <= 1.7976931348623157e308 THEN CAST(t.value AS REAL) END
             END"
        )),
        DbKind::MySql | DbKind::MariaDb => {
            // MySQL string-to-double conversion can error on overflow. Determine
            // the scientific exponent from the digit positions, without doing
            // arithmetic on the mantissa. Tag values have at most 191 characters.
            let unsigned = "TRIM(LEADING '+' FROM TRIM(LEADING '-' FROM LOWER(t.value)))";
            let mantissa = format!("SUBSTRING_INDEX({unsigned},'e',1)");
            let digits = format!("REPLACE({mantissa},'.','')");
            let significant = format!("TRIM(LEADING '0' FROM {digits})");
            let exponent = format!(
                "(CAST(CASE WHEN LOCATE('e',{unsigned})>0 THEN SUBSTRING_INDEX({unsigned},'e',-1) ELSE '0' END AS SIGNED)
                  + CHAR_LENGTH(SUBSTRING_INDEX({mantissa},'.',1))
                  - (CHAR_LENGTH({digits}) - CHAR_LENGTH({significant})) - 1)"
            );
            // First 192 significant digits of the overflow rounding boundary
            // (2^1024 - 2^970). Stored mantissas have fewer digits, so comparing
            // the significant digits as bytes resolves the boundary exactly.
            const OVERFLOW: &str = "179769313486231580793728971405303415079934132710037826936173778980444968292764750946649017977587207096330286416692887910946555547851940402630657488671505820681908902000708383676273854845817711";
            q.push(format!(
                "CASE WHEN CONCAT(t.value,'!') REGEXP '{ZERO}' OR CONCAT(t.value,'!') REGEXP '{UNDERFLOW}' THEN 0e0
                      WHEN CONCAT(t.value,'!') REGEXP '{NUMBER}' THEN
                    CASE WHEN {exponent} < -324 THEN 0e0
                         WHEN {exponent} < 308 OR ({exponent}=308 AND CAST({significant} AS BINARY) < CAST('{OVERFLOW}' AS BINARY))
                         THEN t.value + 0e0 END
                 END"
            ))
        }
    };
}

fn parse_date(input: &str, now: time::PrimitiveDateTime) -> Option<time::PrimitiveDateTime> {
    use time::{Date, Duration, Month, Time};
    let input = input.trim().to_ascii_lowercase();
    let midnight = now.date().midnight();
    let parsed = match input.as_str() {
        "now" => Some(now),
        "today" => Some(midnight),
        "yesterday" => midnight.checked_sub(Duration::DAY),
        "tomorrow" => midnight.checked_add(Duration::DAY),
        _ if input.starts_with(['+', '-']) => {
            let mut parts = input.split_whitespace();
            let amount: i32 = parts.next()?.parse().ok()?;
            let unit = parts.next()?;
            if parts.next().is_some() {
                return None;
            }
            let n = i64::from(amount);
            match unit.strip_suffix('s').unwrap_or(unit) {
                "minute" => now.checked_add(Duration::minutes(n)),
                "hour" => now.checked_add(Duration::hours(n)),
                "day" => now.checked_add(Duration::days(n)),
                "week" => now.checked_add(Duration::weeks(n)),
                "month" | "year" => {
                    let months = i64::from(now.year()) * 12 + i64::from(u8::from(now.month())) - 1
                        + n * if unit.starts_with("year") { 12 } else { 1 };
                    let year = i32::try_from(months.div_euclid(12)).ok()?;
                    let month = Month::try_from((months.rem_euclid(12) + 1) as u8).ok()?;
                    // PHP's date arithmetic carries excess days into the following month.
                    Date::from_calendar_date(year, month, 1)
                        .ok()?
                        .with_time(now.time())
                        .checked_add(Duration::days(i64::from(now.day()) - 1))
                }
                _ => None,
            }
        }
        _ => {
            let date = input.get(..10)?;
            let (year, rest) = date.split_once('-')?;
            let (month, day) = rest.split_once('-')?;
            if year.len() != 4
                || month.len() != 2
                || day.len() != 2
                || !date.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            {
                return None;
            }
            let date = Date::from_calendar_date(
                year.parse().ok()?,
                Month::try_from(month.parse::<u8>().ok()?).ok()?,
                day.parse().ok()?,
            )
            .ok()?;
            let timestamp = input.get(10..)?;
            if timestamp.is_empty() {
                Some(date.midnight())
            } else {
                let clock = timestamp.strip_prefix(['t', ' '])?;
                let (clock, tail) = clock.split_at_checked(5)?;
                let [h1, h2, b':', m1, m2] = clock.as_bytes() else {
                    return None;
                };
                let pair = |a: u8, b: u8| {
                    (a.is_ascii_digit() && b.is_ascii_digit()).then(|| (a - b'0') * 10 + (b - b'0'))
                };
                let (second, offset) = if let Some(after_colon) = tail.strip_prefix(':') {
                    let (second, offset) = after_colon.split_at_checked(2)?;
                    let [s1, s2] = second.as_bytes() else {
                        return None;
                    };
                    (pair(*s1, *s2)?, offset)
                } else {
                    (0, tail)
                };
                let time = Time::from_hms(pair(*h1, *h2)?, pair(*m1, *m2)?, second).ok()?;
                let seconds = match offset.trim_start().as_bytes() {
                    b"" | b"z" => 0,
                    [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] | [sign @ (b'+' | b'-'), h1, h2, m1, m2] => {
                        let hours = pair(*h1, *h2)?;
                        let minutes = pair(*m1, *m2)?;
                        if hours > 23 || minutes > 59 {
                            return None;
                        }
                        let direction = if *sign == b'+' { 1 } else { -1 };
                        direction * (i64::from(hours) * 3600 + i64::from(minutes) * 60)
                    }
                    _ => return None,
                };
                date.with_time(time).checked_sub(Duration::seconds(seconds))
            }
        }
    }?;
    (1000..=9999).contains(&parsed.year()).then_some(parsed)
}

fn ordinary_excerpt(text: &str) -> String {
    let mut out = String::new();
    if text.chars().nth(100).is_some() {
        let end = text.char_indices().nth(97).map_or(text.len(), |(i, _)| i);
        escape_html_into(text[..end].trim_start(), &mut out);
        out.push_str("...");
    } else {
        escape_html_into(text.trim(), &mut out);
    }
    out
}

fn sort_filter(options: &SearchOptions) -> Option<bool> {
    options
        .filters
        .iter()
        .find(|f| f.key == "sort_by" && f.option.value == "last_commented")
        .map(|f| f.option.negated)
}

fn negate(q: &mut QueryBuilder, not: bool) {
    q.push(if not { " AND NOT (" } else { " AND (" });
}

fn escape_like(input: &str) -> String {
    input.replace('!', "!!").replace('%', "!%").replace('_', "!_")
}

fn prefix(term: &str) -> String {
    format!("{}%", escape_like(&term.to_lowercase()))
}

fn prefix_conditions(q: &mut QueryBuilder, terms: &[String]) {
    let mut clauses = q.separated(" OR ");
    for term in terms {
        clauses
            .push("s.term LIKE ")
            .push_bind_unseparated(term)
            .push_unseparated(" ESCAPE '!'");
    }
}

fn like(q: &mut QueryBuilder, column: &'static str, pattern: &str) {
    q.push("LOWER(COALESCE(")
        .push(column)
        .push(",'')) LIKE LOWER(")
        .push_bind(pattern)
        .push(") ESCAPE '!'");
}

/// Produces HTML-escaped excerpts with controlled highlight markup.
///
/// ```
/// use oxshelf_core::search::{SearchOptions, SearchResultsFormatter};
/// let options = SearchOptions::parse("fox", false);
/// assert_eq!(SearchResultsFormatter::new(&options).excerpt("<fox>", 40), "&lt;<strong>fox</strong>&gt;");
/// ```
pub struct SearchResultsFormatter(Option<regex::Regex>);

impl SearchResultsFormatter {
    /// Builds a matcher for positive search terms, phrases and text filters.
    pub fn new(options: &SearchOptions) -> Self {
        let mut needles: Vec<_> = options
            .terms
            .iter()
            .map(String::as_str)
            .chain(
                options
                    .exacts
                    .iter()
                    .filter(|o| !o.negated)
                    .map(|o| o.value.as_str()),
            )
            .chain(
                options
                    .filters
                    .iter()
                    .filter(|f| {
                        !f.option.negated && matches!(f.key.as_str(), "in_body" | "in_name" | "in_title")
                    })
                    .map(|f| f.option.value.as_str()),
            )
            .filter(|v| !v.is_empty())
            .collect();
        needles.sort_by_key(|s| std::cmp::Reverse(s.len()));
        let pattern = needles
            .into_iter()
            .map(regex::escape)
            .collect::<Vec<_>>()
            .join("|");
        Self(
            (!pattern.is_empty())
                .then(|| {
                    regex::RegexBuilder::new(&pattern)
                        .case_insensitive(true)
                        .build()
                        .ok()
                })
                .flatten(),
        )
    }

    /// Escapes an excerpt, adding highlight markup around matching terms.
    pub fn excerpt(&self, input: &str, limit: usize) -> String {
        let mut out = String::new();
        let mut windows: Vec<(usize, usize)> = Vec::new();
        if let Some(re) = &self.0
            && limit != usize::MAX
        {
            let context = (limit / 3).min(32);
            let mut covered = 0usize;
            for hit in overlapping_matches(re, input) {
                let left = input[..hit.start]
                    .char_indices()
                    .rev()
                    .nth(context.saturating_sub(1))
                    .map_or(0, |(i, _)| i);
                let right = hit.end + char_end(&input[hit.end..], context);
                let start = if let Some(last) = windows.last_mut()
                    && left <= last.1
                {
                    let end = last.1;
                    last.1 = last.1.max(right);
                    end
                } else {
                    windows.push((left, right));
                    left
                };
                if start < right {
                    covered = covered.saturating_add(input[start..right].chars().count());
                }
                if covered >= limit.saturating_add(32) {
                    break;
                }
            }
        }
        if windows.is_empty() {
            windows.push((0, input.len()));
        }
        let mut remaining = limit;
        let mut end = 0;
        for (start, stop) in windows {
            if remaining == 0 {
                break;
            }
            if start > end {
                out.push_str("...");
            }
            let window = &input[start..stop];
            let clipped = &window[..char_end(window, remaining)];
            end = start + clipped.len();
            if remaining != usize::MAX {
                remaining -= clipped.chars().count();
            }
            let mut last = 0;
            if let Some(re) = &self.0 {
                let mut matches = overlapping_matches(re, clipped).peekable();
                while let Some(mut found) = matches.next() {
                    while matches.peek().is_some_and(|next| next.start < found.end) {
                        if let Some(next) = matches.next() {
                            found.end = found.end.max(next.end);
                        }
                    }
                    escape_html_into(&clipped[last..found.start], &mut out);
                    out.push_str("<strong>");
                    escape_html_into(&clipped[found.clone()], &mut out);
                    out.push_str("</strong>");
                    last = found.end;
                }
            }
            escape_html_into(&clipped[last..], &mut out);
        }
        if end < input.len() {
            out.push_str("...");
        }
        out
    }
}

fn overlapping_matches<'a>(
    re: &'a regex::Regex,
    text: &'a str,
) -> impl Iterator<Item = std::ops::Range<usize>> + 'a {
    let mut next = 0;
    std::iter::from_fn(move || {
        let found = re.find_at(text, next)?;
        next = found.start() + text.get(found.start()..)?.chars().next()?.len_utf8();
        Some(found.range())
    })
}

fn char_end(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i)
}

pub(crate) fn escape_html_into(input: &str, out: &mut String) {
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_and_absolute_date_formats_share_a_clock() {
        let now = time::Date::from_calendar_date(2026, time::Month::March, 31)
            .unwrap()
            .with_hms(15, 20, 45)
            .unwrap();
        for (relative, absolute) in [
            ("now", "2026-03-31 15:20:45"),
            ("today", "2026-03-31"),
            ("yesterday", "2026-03-30T00:00:00"),
            ("tomorrow", "2026-04-01"),
            ("-2 weeks", "2026-03-17 15:20:45"),
            ("+1 day", "2026-04-01 15:20:45"),
            ("-1 month", "2026-03-03 15:20:45"),
            ("+1 year", "2027-03-31 15:20:45"),
            ("-2 hours", "2026-03-31 13:20:45"),
            ("+2 minutes", "2026-03-31T15:22:45Z"),
        ] {
            let time = parse_date(relative, now);
            assert!(time.is_some(), "{relative}");
            assert_eq!(time, parse_date(absolute, now), "{relative}");
        }
        for invalid in [
            "",
            "+999999999 weeks",
            "yesterdday",
            "2026-02-29",
            "2026-03-31T25:00:00",
        ] {
            assert_eq!(parse_date(invalid, now), None, "{invalid}");
        }
    }

    #[test]
    fn numeric_date_offsets_are_validated_and_normalized_to_utc() {
        let now = time::Date::from_calendar_date(2025, time::Month::January, 2)
            .unwrap()
            .midnight();
        for local in [
            "2025-01-02T05:30:00+05:30",
            "2025-01-02 05:30:00 +0530",
            "2025-01-01T20:30:00-03:30",
            "2025-01-01 20:30-0330",
            "2025-01-02T00:00:00Z",
        ] {
            assert_eq!(parse_date(local, now), Some(now), "{local}");
        }
        for invalid in [
            "0",
            "2025-02-29T05:30:00+05:30",
            "2025-01-02T00:00:00+24:00",
            "2025-01-02T00:00:00-0360",
            "2025-01-02T00:00:00+4:30",
            "2025-01-02T00:00:00+04:30Z",
            "1000-01-01T00:00:00+04:30",
        ] {
            assert_eq!(parse_date(invalid, now), None, "{invalid}");
        }
    }

    #[test]
    fn ordinary_excerpt_trims_after_deciding_where_to_truncate() {
        let input = format!("  <{}tail  ", "é".repeat(100));
        assert_eq!(ordinary_excerpt(&input), format!("&lt;{}...", "é".repeat(94)));
        assert_eq!(ordinary_excerpt("  <short>  "), "&lt;short&gt;");
    }

    #[test]
    fn full_preview_merges_nearby_hits_and_skips_distant_gaps() {
        let gap = "skip this ".repeat(80);
        let text = format!("< BETA and alpha before {gap}after beta 🦆 alpha &");
        let formatter = SearchResultsFormatter::new(&SearchOptions::parse("alpha beta", true));
        let out = formatter.excerpt(&text, 260);
        assert_eq!(out.matches("<strong>").count(), 4);
        assert!(out.contains("&lt; <strong>BETA</strong> and <strong>alpha</strong>"));
        assert!(out.contains("...") && !out.contains(&gap));
        assert!(out.ends_with("<strong>alpha</strong> &amp;"));
        let overlap = SearchResultsFormatter::new(&SearchOptions::parse("abc bcd", true));
        assert_eq!(overlap.excerpt("abcd", 260), "<strong>abcd</strong>");
        let ordinary = ordinary_excerpt(&format!("{}tail", "é".repeat(100)));
        assert_eq!(ordinary.chars().count(), 100);
        assert!(ordinary.ends_with("..."));
        assert!(!ordinary.contains("<strong>"));
    }
}
