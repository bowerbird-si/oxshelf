use super::{SearchOptions, options::tag_parts};
use crate::{
    DomainResult,
    auth::UserContext,
    models::{Entity, EntityKey, EntityType},
    permissions::PermissionApplicator,
    references::blank_include_tags,
    repository::Repository,
};
use sqlx::{AssertSqlSafe, MySql, QueryBuilder};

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
    #[sqlx(rename = "body")]
    body: String,
}

/// A page of results with a count across all pages.
///
/// ```
/// # fn count(page: oxshelf_core::search::SearchPage) -> i64 {
/// page.total
/// # }
/// ```
pub struct SearchPage {
    /// Number of visible matches before pagination.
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
}

impl<'a> SearchRunner<'a> {
    /// Associates the search runner with a repository and its current viewer.
    pub fn new(repo: &'a Repository, viewer: &'a UserContext) -> Self {
        Self { repo, viewer }
    }

    /// Fetches a count and a single page of visible matches.
    pub async fn run(
        &self,
        options: &SearchOptions,
        scope: SearchScope,
        page: u32,
        count: u32,
    ) -> DomainResult<SearchPage> {
        self.run_inner(options, scope, page, count, false).await
    }

    /// Finds the most viewed entities of the selected types, for the empty entity selector.
    pub async fn popular(&self, options: &SearchOptions) -> DomainResult<SearchPage> {
        self.run_inner(options, SearchScope::All, 1, 20, true).await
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
        let table = self.repo.prefix.table("tags");
        q.push(format!(")) visible JOIN {table} t ON t.entity_id=visible.id AND t.entity_type=visible.type ORDER BY t.`order`,t.id"));
        #[derive(sqlx::FromRow)]
        struct HitTag {
            #[sqlx(flatten)]
            key: EntityKey,
            #[sqlx(flatten)]
            tag: SearchTag,
        }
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
        let e = self.repo.prefix.table("entities");
        let mut tx = self.repo.pool.begin().await?;
        // Portable row lock to serialize concurrent counter creation.
        let locked: Option<u64> = sqlx::query_scalar(AssertSqlSafe(format!(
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
        let v = self.repo.prefix.table("views");
        let updated = sqlx::query(AssertSqlSafe(format!(
            "UPDATE {v} SET views=LEAST(CAST(views AS SIGNED)+1,2147483647),updated_at=NOW()
             WHERE user_id=? AND viewable_id=? AND viewable_type=? ORDER BY id LIMIT 1"
        )))
        .bind(self.viewer.id())
        .bind(key.id)
        .bind(key.kind.as_str())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {v} (user_id,viewable_id,viewable_type,views,created_at,updated_at) VALUES (?,?,?,1,NOW(),NOW())"
            ))).bind(self.viewer.id()).bind(key.id).bind(key.kind.as_str()).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn run_inner(
        &self,
        options: &SearchOptions,
        scope: SearchScope,
        page: u32,
        count: u32,
        popular: bool,
    ) -> DomainResult<SearchPage> {
        let terms: Vec<_> = options.terms.iter().map(|term| prefix(term)).collect();
        let weighted = self.adjustments(&terms).await?;
        let mut count_query = QueryBuilder::new("SELECT COUNT(*)");
        self.query(&mut count_query, options, scope, &terms, popular);
        let total = count_query
            .build_query_scalar()
            .fetch_one(&self.repo.pool)
            .await?;

        let ns = &self.repo.prefix;
        let terms_table = ns.table("search_terms");
        let chapter = ns.table("entities");
        let mut q = QueryBuilder::new(format!(
            "SELECT e.*,b.slug AS book_slug,b.name AS book_name, (SELECT visible_ch.name FROM (SELECT e.id,e.name,e.book_id FROM {chapter} e WHERE e.type='chapter' AND e.deleted_at IS NULL"
        ));
        PermissionApplicator::new(self.repo, self.viewer).restrict_entity_sql(&mut q);
        q.push(") visible_ch WHERE visible_ch.id=e.chapter_id AND visible_ch.book_id=e.book_id) AS chapter_name,COALESCE(p.text,c.description,'') AS body");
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
            let comments = ns.table("comments");
            q.push(format!(", (SELECT MAX(cm.created_at) FROM {comments} cm WHERE cm.commentable_id=e.id AND cm.commentable_type=e.type) AS last_commented"));
        }
        if popular {
            let views = ns.table("views");
            q.push(format!(", (SELECT SUM(v.views) FROM {views} v WHERE v.viewable_id=e.id AND v.viewable_type=e.type) AS popularity"));
        }
        self.query(&mut q, options, scope, &terms, popular);
        q.push(" ORDER BY ");
        if !weighted.is_empty() {
            q.push("relevance DESC,");
        }
        if let Some(ascending) = sort {
            q.push(if ascending {
                "last_commented ASC,"
            } else {
                "last_commented DESC,"
            });
        }
        if popular {
            q.push("popularity DESC,");
        }
        match scope {
            SearchScope::SiblingType(_) => q.push("e.name ASC,"),
            SearchScope::BookSiblings(_) | SearchScope::Chapter(_) if terms.is_empty() => {
                q.push("e.priority ASC,")
            }
            _ => q.push("e.updated_at DESC,"),
        };
        let count = u64::from(count.clamp(1, 1000));
        q.push("e.id ASC,e.type ASC LIMIT ")
            .push_bind(count)
            .push(" OFFSET ")
            .push_bind(u64::from(page.saturating_sub(1)) * count);
        let mut results: Vec<SearchResult> = q.build_query_as().fetch_all(&self.repo.pool).await?;
        let formatter = SearchResultsFormatter::new(options);
        for result in &mut results {
            result.preview_name = formatter.excerpt(&result.entity.name, usize::MAX);
            result.excerpt = formatter.excerpt(&blank_include_tags(&result.body), 260);
        }
        Ok(SearchPage { results, total })
    }

    fn append_visible_from(&self, q: &mut QueryBuilder<MySql>) {
        let ns = &self.repo.prefix;
        let (e, p, c) = (
            ns.table("entities"),
            ns.table("entity_page_data"),
            ns.table("entity_container_data"),
        );
        q.push(format!(
            " FROM {e} e LEFT JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
              LEFT JOIN {p} p ON e.type='page' AND p.page_id=e.id
              LEFT JOIN {c} c ON c.entity_id=e.id AND c.entity_type=e.type
              WHERE e.deleted_at IS NULL AND (e.type<>'page' OR p.draft=0)"
        ));
        let permissions = PermissionApplicator::new(self.repo, self.viewer);
        permissions.restrict_navigation_sql(q);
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
        let table = self.repo.prefix.table("search_terms");
        q.push(" FROM (SELECT e.id,e.type");
        self.append_visible_from(&mut q);
        q.push(format!(
            ") visible JOIN {table} s ON s.entity_id=visible.id AND s.entity_type=visible.type WHERE ("
        ));
        prefix_conditions(&mut q, terms);
        q.push(")");
        let row = q.build().fetch_one(&self.repo.pool).await?;
        use sqlx::Row;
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
        q: &mut QueryBuilder<MySql>,
        options: &SearchOptions,
        scope: SearchScope,
        terms: &[String],
        popular: bool,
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
                q.push(" AND e.type='page' AND p.template=1");
            }
            SearchScope::SiblingType(kind) => {
                q.push(" AND e.type=").push_bind(kind.as_str());
            }
        }
        if popular {
            let table = self.repo.prefix.table("views");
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
            let table = self.repo.prefix.table("tags");
            negate(q, tag.negated);
            q.push(format!(
                "EXISTS (SELECT 1 FROM {table} t WHERE t.entity_id=e.id AND t.entity_type=e.type"
            ));
            if !name.is_empty() || value.is_empty() {
                q.push(" AND t.name=").push_bind(name);
            }
            if !value.is_empty() {
                q.push(" AND t.value ").push(op).push(" ");
                if op == "LIKE" {
                    // In explicit tag patterns % and _ are intentional SQL-style
                    // wildcards. Escape the escape character, not the pattern.
                    q.push_bind(value.replace('!', "!!")).push(" ESCAPE '!'");
                } else if let Ok(number) = value.parse::<f64>()
                    && number.is_finite()
                {
                    q.push_bind(number);
                } else {
                    q.push_bind(value);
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
                    q.push("COALESCE(p.template,0)=1)");
                }
                "is_restricted" => {
                    let table = self.repo.prefix.table("entity_permissions");
                    negate(q, not);
                    q.push(format!(
                        "EXISTS (SELECT 1 FROM {table} ep WHERE ep.entity_id=e.id AND ep.entity_type=e.type))"
                    ));
                }
                "viewed_by_me" | "not_viewed_by_me" => {
                    let table = self.repo.prefix.table("views");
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
                        let users = self.repo.prefix.table("users");
                        q.push(format!(" AND NOT EXISTS (SELECT 1 FROM {users} u WHERE u.slug="))
                            .push_bind(val)
                            .push(" AND (COALESCE(")
                            .push(column)
                            .push(",0)")
                            .push(if not { "=" } else { "<>" })
                            .push("u.id))");
                    }
                }
                "created_after" | "created_before" | "updated_after" | "updated_before" => {
                    if let Some(date) = parse_date(val) {
                        negate(q, not);
                        q.push(if f.key.starts_with("created") {
                            "e.created_at"
                        } else {
                            "e.updated_at"
                        })
                        .push(if f.key.ends_with("after") { ">=" } else { "<" })
                        .push_bind(date)
                        .push(")");
                    }
                }
                _ => {}
            }
        }
        if sort_filter(options).is_some() {
            let comments = self.repo.prefix.table("comments");
            q.push(format!(" AND EXISTS (SELECT 1 FROM {comments} cm WHERE cm.commentable_id=e.id AND cm.commentable_type=e.type)"));
        }
        if !terms.is_empty() {
            let table = self.repo.prefix.table("search_terms");
            q.push(format!(
                " AND EXISTS (SELECT 1 FROM {table} s WHERE s.entity_id=e.id AND s.entity_type=e.type AND ("
            ));
            prefix_conditions(q, terms);
            q.push("))");
        }
    }
}

fn parse_date(input: &str) -> Option<time::Date> {
    let (year, rest) = input.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    if year.len() != 4 || month.len() != 2 || day.len() != 2 {
        return None;
    }
    let year = year.parse().ok()?;
    if !(1000..=9999).contains(&year) {
        return None;
    }
    time::Date::from_calendar_date(
        year,
        time::Month::try_from(month.parse::<u8>().ok()?).ok()?,
        day.parse().ok()?,
    )
    .ok()
}

fn sort_filter(options: &SearchOptions) -> Option<bool> {
    options
        .filters
        .iter()
        .find(|f| f.key == "sort_by" && f.option.value == "last_commented")
        .map(|f| f.option.negated)
}

fn negate(q: &mut QueryBuilder<MySql>, not: bool) {
    q.push(if not { " AND NOT (" } else { " AND (" });
}

fn escape_like(input: &str) -> String {
    input.replace('!', "!!").replace('%', "!%").replace('_', "!_")
}

fn prefix(term: &str) -> String {
    format!("{}%", escape_like(&term.to_lowercase()))
}

fn prefix_conditions(q: &mut QueryBuilder<MySql>, terms: &[String]) {
    let mut clauses = q.separated(" OR ");
    for term in terms {
        clauses
            .push("s.term LIKE ")
            .push_bind_unseparated(term)
            .push_unseparated(" ESCAPE '!'");
    }
}

fn like(q: &mut QueryBuilder<MySql>, column: &'static str, pattern: &str) {
    q.push("COALESCE(")
        .push(column)
        .push(",'') LIKE ")
        .push_bind(pattern)
        .push(" ESCAPE '!'");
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
        let first = self.0.as_ref().and_then(|re| re.find(input));
        let start = first.map_or(0, |m| {
            let before = &input[..m.start()];
            before.char_indices().rev().nth(limit / 3).map_or(0, |(i, _)| i)
        });
        let remaining = &input[start..];
        let end = remaining
            .char_indices()
            .nth(limit)
            .map_or(remaining.len(), |(i, _)| i);
        let content = &remaining[..end];
        let mut out = String::new();
        if start > 0 {
            out.push('…');
        }
        let mut last = 0;
        if let Some(re) = &self.0 {
            for found in re.find_iter(content) {
                escape_html_into(&content[last..found.start()], &mut out);
                out.push_str("<strong>");
                escape_html_into(found.as_str(), &mut out);
                out.push_str("</strong>");
                last = found.end();
            }
        }
        escape_html_into(&content[last..], &mut out);
        if end < remaining.len() {
            out.push('…');
        }
        out
    }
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
