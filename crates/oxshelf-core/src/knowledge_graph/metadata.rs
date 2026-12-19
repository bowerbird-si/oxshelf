use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    db::{DbConn, QueryBuilder, query, query_as},
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
};
use serde_json::Value;
use sqlx::{AssertSqlSafe, types::Json};
use std::collections::BTreeMap;
use time::OffsetDateTime;

/// An editorial label independent of whether the page is published.
///
/// ```
/// use oxshelf_core::knowledge_graph::WorkflowStatus;
/// assert_eq!(WorkflowStatus::Verified.as_str(), "verified");
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkflowStatus {
    /// Reviewed and current.
    ///
    /// ```
    /// let _ = oxshelf_core::knowledge_graph::WorkflowStatus::Verified;
    /// ```
    Verified,
    /// Waiting for review.
    ///
    /// ```
    /// let _ = oxshelf_core::knowledge_graph::WorkflowStatus::InReview;
    /// ```
    InReview,
    /// Known to require changes.
    ///
    /// ```
    /// let _ = oxshelf_core::knowledge_graph::WorkflowStatus::Outdated;
    /// ```
    Outdated,
    /// Editorial work in progress. Does not unpublish the page.
    ///
    /// ```
    /// let _ = oxshelf_core::knowledge_graph::WorkflowStatus::Draft;
    /// ```
    Draft,
}

impl WorkflowStatus {
    /// Returns the portable database value.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::knowledge_graph::WorkflowStatus::InReview.as_str(), "in_review");
    /// ```
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::InReview => "in_review",
            Self::Outdated => "outdated",
            Self::Draft => "draft",
        }
    }

    fn from_sql(value: &str) -> sqlx::Result<Self> {
        match value {
            "verified" => Ok(Self::Verified),
            "in_review" => Ok(Self::InReview),
            "outdated" => Ok(Self::Outdated),
            "draft" => Ok(Self::Draft),
            _ => Err(sqlx::Error::Protocol("invalid page workflow status".into())),
        }
    }
}

/// Optional editorial and hierarchy data stored alongside a BookStack page.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository) -> sqlx::Result<()> {
/// let extension = repo.page_extension(7).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageExtension {
    /// Page whose metadata is stored.
    ///
    /// ```
    /// # fn example(ext: oxshelf_core::knowledge_graph::PageExtension) {
    /// let id = ext.page_id;
    /// # }
    /// ```
    pub page_id: u64,
    /// Direct parent in the page hierarchy.
    ///
    /// ```
    /// # fn example(ext: oxshelf_core::knowledge_graph::PageExtension) {
    /// let parent = ext.parent_page_id;
    /// # }
    /// ```
    pub parent_page_id: Option<u64>,
    /// Optional editorial label.
    ///
    /// ```
    /// # fn example(ext: oxshelf_core::knowledge_graph::PageExtension) {
    /// let status = ext.workflow_status;
    /// # }
    /// ```
    pub workflow_status: Option<WorkflowStatus>,
    /// Time of the last status write, including a status clear.
    ///
    /// ```
    /// # fn example(ext: oxshelf_core::knowledge_graph::PageExtension) {
    /// let changed_at = ext.status_updated_at;
    /// # }
    /// ```
    pub status_updated_at: Option<OffsetDateTime>,
    /// User who last changed or cleared the status.
    ///
    /// ```
    /// # fn example(ext: oxshelf_core::knowledge_graph::PageExtension) {
    /// let changed_by = ext.status_updated_by;
    /// # }
    /// ```
    pub status_updated_by: Option<u32>,
    /// Validated JSON object, when present.
    ///
    /// ```
    /// # fn example(ext: oxshelf_core::knowledge_graph::PageExtension) {
    /// let metadata = ext.frontmatter;
    /// # }
    /// ```
    pub frontmatter: Option<Value>,
    /// Most recent extension change.
    ///
    /// ```
    /// # fn example(ext: oxshelf_core::knowledge_graph::PageExtension) {
    /// let updated_at = ext.updated_at;
    /// # }
    /// ```
    pub updated_at: OffsetDateTime,
}

// Keep metadata reads independent of document payloads and physical column
// order, including for cached prepared statements on an upgraded namespace.
const EXTENSION_METADATA: &str =
    "page_id,parent_page_id,workflow_status,status_updated_at,status_updated_by,frontmatter,updated_at";

impl crate::db::FromDbRow for PageExtension {
    fn from_row(row: &crate::db::DbRow) -> sqlx::Result<Self> {
        Ok(Self {
            page_id: row.try_get("page_id")?,
            parent_page_id: row.try_get("parent_page_id")?,
            workflow_status: row
                .try_get::<Option<String>, _>("workflow_status")?
                .as_deref()
                .map(WorkflowStatus::from_sql)
                .transpose()?,
            status_updated_at: row.try_get("status_updated_at")?,
            status_updated_by: row.try_get("status_updated_by")?,
            frontmatter: row.try_get::<Option<Json<Value>>, _>("frontmatter")?.map(|v| v.0),
            updated_at: row.try_get("updated_at")?,
        })
    }
}

/// Validates an object at most eight levels deep and 16 KiB encoded.
/// Keys are at most 128 bytes and strings at most 4 KiB. NUL and numbers
/// outside the portable MySQL JSON / PostgreSQL JSONB range are rejected.
///
/// ```
/// use oxshelf_core::knowledge_graph::validate_frontmatter;
/// assert!(validate_frontmatter(&serde_json::json!({"source": "manual"})).is_ok());
/// assert!(validate_frontmatter(&serde_json::json!(["manual"])).is_err());
/// ```
pub fn validate_frontmatter(value: &Value) -> DomainResult<()> {
    fn visit(value: &Value, depth: u8, budget: &mut usize) -> bool {
        if depth > 8 || *budget == 0 {
            return false;
        }
        *budget -= 1;
        match value {
            Value::Object(object) => object.iter().all(|(key, value)| {
                key.len() <= 128 && !key.contains('\0') && visit(value, depth + 1, budget)
            }),
            Value::Array(array) => array.iter().all(|value| visit(value, depth + 1, budget)),
            Value::String(s) => s.len() <= 4096 && !s.contains('\0'),
            // Bound input before serializing arbitrary-precision numbers and
            // reject magnitudes that are not representable across the engines.
            Value::Number(n) => {
                let text = n.as_str();
                let (coefficient, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
                text.len() <= 128
                    && exponent.parse::<i32>().is_ok_and(|n| n.unsigned_abs() <= 300)
                    && (n.is_i64() || n.is_u64() || {
                        coefficient
                            .bytes()
                            .filter(u8::is_ascii_digit)
                            .skip_while(|&b| b == b'0')
                            .count()
                            <= 15
                            && n.as_f64().is_some_and(f64::is_finite)
                    })
            }
            _ => true,
        }
    }

    struct SizeLimit(usize);
    impl std::io::Write for SizeLimit {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(data.len())
                .ok_or(std::io::ErrorKind::FileTooLarge)?;
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    if !value.is_object()
        || !visit(value, 1, &mut 4096)
        || serde_json::to_writer(SizeLimit(16 * 1024), value).is_err()
    {
        return Err(DomainError::Invalid("frontmatter must be a bounded JSON object"));
    }
    Ok(())
}

impl Repository {
    /// Reads stored extensions without checking visibility, like `page()`.
    /// Authorize the page separately before exposing its metadata to a viewer.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> sqlx::Result<()> {
    /// let metadata = repo.page_extension(7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn page_extension(&self, page: u64) -> sqlx::Result<Option<PageExtension>> {
        self.page_extension_on(&mut self.pool.acquire().await?, page)
            .await
    }

    /// Reads stored extensions in batches without checking visibility.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> sqlx::Result<()> {
    /// let metadata = repo.page_extensions_batch(&[7, 11]).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn page_extensions_batch(&self, pages: &[u64]) -> sqlx::Result<BTreeMap<u64, PageExtension>> {
        let table = self.table("oxshelf_page_extensions");
        let mut results = BTreeMap::new();
        for batch in pages.chunks(256) {
            let mut query = QueryBuilder::new(format!(
                "SELECT {EXTENSION_METADATA} FROM {table} WHERE page_id IN ("
            ));
            let mut ids = query.separated(",");
            for &id in batch {
                ids.push_bind(id);
            }
            query.push(")");
            let rows: Vec<PageExtension> = query.build_query_as().fetch_all(&self.pool).await?;
            results.extend(rows.into_iter().map(|row| (row.page_id, row)));
        }
        Ok(results)
    }

    /// Sets or clears editorial status without changing whether the page is published.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::knowledge_graph::WorkflowStatus;
    /// repo.set_page_status(actor, 7, Some(WorkflowStatus::Verified)).await
    /// # }
    /// ```
    pub async fn set_page_status(
        &self,
        actor: &UserContext,
        page: u64,
        status: Option<WorkflowStatus>,
    ) -> DomainResult<()> {
        let mut tx = self.begin_domain().await?;
        self.authorize_page_extension(&mut tx, actor, page).await?;
        self.write_page_status_on(&mut tx, actor, page, status).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn write_page_status_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: u64,
        status: Option<WorkflowStatus>,
    ) -> DomainResult<()> {
        self.ensure_page_extension(db, page).await?;
        let table = self.table("oxshelf_page_extensions");
        query(AssertSqlSafe(format!(
            "UPDATE {table} SET workflow_status=?,updated_at=CURRENT_TIMESTAMP,status_updated_at=CURRENT_TIMESTAMP,status_updated_by=? WHERE page_id=?"
        )))
        .bind(status.map(WorkflowStatus::as_str))
        .bind(actor.id())
        .bind(page)
        .execute(db)
        .await?;
        Ok(())
    }

    /// Sets or clears validated JSON frontmatter.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let metadata = serde_json::json!({"source": "manual"});
    /// repo.set_page_frontmatter(actor, 7, Some(&metadata)).await
    /// # }
    /// ```
    pub async fn set_page_frontmatter(
        &self,
        actor: &UserContext,
        page: u64,
        frontmatter: Option<&Value>,
    ) -> DomainResult<()> {
        if let Some(value) = frontmatter {
            validate_frontmatter(value)?;
        }
        let mut tx = self.begin_domain().await?;
        self.authorize_page_extension(&mut tx, actor, page).await?;
        self.write_page_frontmatter_on(&mut tx, page, frontmatter).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn write_page_frontmatter_on(
        &self,
        db: &mut DbConn,
        page: u64,
        frontmatter: Option<&Value>,
    ) -> DomainResult<()> {
        self.ensure_page_extension(db, page).await?;
        let table = self.table("oxshelf_page_extensions");
        query(AssertSqlSafe(format!(
            "UPDATE {table} SET frontmatter=?,updated_at=? WHERE page_id=?"
        )))
        .bind(frontmatter.map(Json))
        .bind(OffsetDateTime::now_utc())
        .bind(page)
        .execute(db)
        .await?;
        Ok(())
    }

    /// Lists published, graph-visible pages with the indicated status, optionally within a book.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::knowledge_graph::WorkflowStatus;
    /// let pages = repo.pages_with_status(viewer, Some(3), WorkflowStatus::Verified).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn pages_with_status(
        &self,
        viewer: &UserContext,
        book: Option<u64>,
        status: WorkflowStatus,
    ) -> DomainResult<Vec<Entity>> {
        let mut q = QueryBuilder::new("SELECT e.*");
        self.graph_visible_from(&mut q, viewer);
        self.graph_status_sql(&mut q, status);
        if let Some(book) = book {
            q.push(" AND e.book_id=").push_bind(book);
        }
        q.push(" ORDER BY e.book_id,e.priority")
            .push(self.kind().asc())
            .push(",e.id");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Lists visible books with at least one published, graph-visible page of this status.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::knowledge_graph::WorkflowStatus;
    /// let books = repo.books_with_page_status(viewer, WorkflowStatus::Verified).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn books_with_page_status(
        &self,
        viewer: &UserContext,
        status: WorkflowStatus,
    ) -> DomainResult<Vec<Entity>> {
        let table = self.table("entities");
        let mut q = QueryBuilder::new(format!(
            "SELECT book.* FROM {table} book WHERE book.type='book' AND book.id IN (SELECT e.book_id"
        ));
        self.graph_visible_from(&mut q, viewer);
        self.graph_status_sql(&mut q, status);
        q.push(") ORDER BY book.name,book.id");
        Ok(q.build_query_as().fetch_all(&self.pool).await?)
    }

    /// Counts published, graph-visible pages by book and workflow status.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let counts = repo.book_workflow_counts(viewer).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn book_workflow_counts(
        &self,
        viewer: &UserContext,
    ) -> DomainResult<BTreeMap<u64, Vec<(WorkflowStatus, i64)>>> {
        let ext = self.table("oxshelf_page_extensions");
        let mut q = QueryBuilder::new("SELECT e.book_id, x.workflow_status, COUNT(*)");
        let e = self.table("entities");
        let p = self.table("entity_page_data");
        q.push(format!(" FROM {ext} x JOIN {e} e ON e.id=x.page_id AND e.type='page'
            JOIN {e} b ON b.id=e.book_id AND b.type='book' AND b.deleted_at IS NULL
            JOIN {p} p ON p.page_id=e.id WHERE e.deleted_at IS NULL AND x.workflow_status IS NOT NULL AND p.draft=FALSE"));
        let access = PermissionApplicator::new(self, viewer);
        access.restrict_navigation_sql(&mut q);
        q.push(" GROUP BY e.book_id,x.workflow_status ORDER BY e.book_id,x.workflow_status");
        let rows: Vec<(u64, String, i64)> = q.build_query_as().fetch_all(&self.pool).await?;
        let mut result = BTreeMap::<_, Vec<_>>::new();
        for (book, status, count) in rows {
            result
                .entry(book)
                .or_default()
                .push((WorkflowStatus::from_sql(&status)?, count));
        }
        Ok(result)
    }

    fn graph_status_sql(&self, q: &mut QueryBuilder, status: WorkflowStatus) {
        let ext = self.table("oxshelf_page_extensions");
        q.push(format!(
            " AND e.type='page' AND EXISTS (SELECT 1 FROM {ext} x WHERE x.page_id=e.id AND x.workflow_status="
        ))
        .push_bind(status.as_str())
        .push(")");
    }

    async fn authorize_page_extension(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: u64,
    ) -> DomainResult<()> {
        let entity = self
            .lock_entity(db, EntityKey::new(page, EntityType::Page))
            .await?;
        self.require_draft_owner(db, actor, &entity).await?;
        let access = PermissionApplicator::new(self, actor);
        access.require(db, &entity, Permission::View).await?;
        access.require(db, &entity, Permission::Update).await?;
        self.require_graph_page_on(db, actor, page).await?;
        self.require_mirror_editable(db, entity.key).await
    }

    pub(crate) async fn ensure_page_extension(&self, db: &mut DbConn, page: u64) -> sqlx::Result<()> {
        let table = self.table("oxshelf_page_extensions");
        if self.page_extension_on(db, page).await?.is_none() {
            query(AssertSqlSafe(format!("INSERT INTO {table} (page_id) VALUES (?)")))
                .bind(page)
                .execute(db)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn page_extension_on(
        &self,
        db: &mut DbConn,
        page: u64,
    ) -> sqlx::Result<Option<PageExtension>> {
        let table = self.table("oxshelf_page_extensions");
        query_as(AssertSqlSafe(format!(
            "SELECT {EXTENSION_METADATA} FROM {table} WHERE page_id=?"
        )))
        .bind(page)
        .fetch_optional(db)
        .await
    }
}
