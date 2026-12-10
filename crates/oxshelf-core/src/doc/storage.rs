use serde_json::Value;

use super::*;
use crate::{
    db::DbKind,
    doc::{self, ConversionResult, ConversionWarning, DOC_SCHEMA_VERSION, Doc},
    schema::TablePrefix,
};

/// Input to an actor's private autosave.
///
/// ```
/// use oxshelf_core::doc::PageDocDraftInput;
/// let draft = PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 3, 0);
/// assert_eq!(draft.expected_draft_generation, 0);
/// ```
#[derive(Clone, Debug)]
pub struct PageDocDraftInput {
    /// ProseMirror JSON, validated when saving.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 3, 0);
    /// assert_eq!(input.doc["type"], "doc");
    /// ```
    pub doc: Value,
    /// Published revision observed when editing began.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 3, 0);
    /// assert_eq!(input.expected_revision_count, 3);
    /// ```
    pub expected_revision_count: i32,
    /// Last generation observed on this private draft, or zero to start one.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 3, 0);
    /// assert_eq!(input.expected_draft_generation, 0);
    /// ```
    pub expected_draft_generation: u64,
}

impl PageDocDraftInput {
    /// Builds an autosave request from editor JSON and the last observed tokens.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 3, 1);
    /// assert_eq!(input.expected_draft_generation, 1);
    /// ```
    pub fn new(doc: Value, expected_revision_count: i32, expected_draft_generation: u64) -> Self {
        Self {
            doc,
            expected_revision_count,
            expected_draft_generation,
        }
    }
}

/// Input to an atomic publish.
///
/// ```
/// use oxshelf_core::doc::PageDocPublishInput;
/// let input = PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 3, 0);
/// assert_eq!(input.expected_revision_count, 3);
/// ```
#[derive(Clone, Debug)]
pub struct PageDocPublishInput {
    /// ProseMirror JSON, validated on publish.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0, 0);
    /// assert_eq!(input.doc["type"], "doc");
    /// ```
    pub doc: Value,
    /// Published revision count observed by the editor.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 9, 0);
    /// assert_eq!(input.expected_revision_count, 9);
    /// ```
    pub expected_revision_count: u32,
    /// Last observed private draft generation, or zero if none was observed.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 9, 2);
    /// assert_eq!(input.expected_draft_generation, 2);
    /// ```
    pub expected_draft_generation: u64,
    /// Optional replacement page title.
    ///
    /// ```
    /// let mut input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0, 0);
    /// input.name = Some("Notes".into());
    /// ```
    pub name: Option<String>,
    /// Optional revision summary.
    ///
    /// ```
    /// let mut input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0, 0);
    /// input.summary = Some("First version".into());
    /// ```
    pub summary: Option<String>,
}

impl PageDocPublishInput {
    /// Builds a publish request with the observed page revision and draft generation.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0, 0);
    /// assert_eq!(input.expected_draft_generation, 0);
    /// ```
    pub fn new(doc: Value, expected_revision_count: u32, expected_draft_generation: u64) -> Self {
        Self {
            doc,
            expected_revision_count,
            expected_draft_generation,
            name: None,
            summary: None,
        }
    }
}

/// Private editor projection of a page and its concurrency tokens.
///
/// ```
/// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
/// assert_eq!(state.doc.as_json()["type"], "doc");
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct PageDocEditorState {
    /// Validated editor document.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// assert_eq!(state.doc.as_json()["type"], "doc");
    /// # }
    /// ```
    pub doc: Doc,
    /// Warnings from legacy conversion.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// assert_eq!(state.lossless, state.conversion_warnings.is_empty());
    /// # }
    /// ```
    pub conversion_warnings: Vec<ConversionWarning>,
    /// Whether the projection preserved the source features supported by schema v1.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let show_conversion_notice = !state.lossless;
    /// # }
    /// ```
    pub lossless: bool,
    /// Published revision count to use as a publish precondition.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(state.doc.as_json().clone(), state.revision_count, state.draft_generation);
    /// # }
    /// ```
    pub revision_count: u32,
    /// Private generation to use as the next autosave precondition.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(state.doc.as_json().clone(), i32::try_from(state.revision_count).unwrap(), state.draft_generation);
    /// # }
    /// ```
    pub draft_generation: u64,
    /// Whether the caller has a private autosave.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let enable_discard = state.has_draft;
    /// # }
    /// ```
    pub has_draft: bool,
    /// Existing editor identifier, such as `"wysiwyg2024"`.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let was_markdown = state.editor == "markdown";
    /// # }
    /// ```
    pub editor: String,
}

/// Successful private autosave.
///
/// ```
/// # fn example(saved: oxshelf_core::doc::PageDocDraftSaved) {
/// assert!(saved.draft_generation > 0);
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct PageDocDraftSaved {
    /// The new generation for this private autosave.
    ///
    /// ```
    /// # fn example(saved: oxshelf_core::doc::PageDocDraftSaved) {
    /// assert_ne!(saved.draft_generation, 0);
    /// # }
    /// ```
    pub draft_generation: u64,
    /// The published count the autosave was based on.
    ///
    /// ```
    /// # fn example(saved: oxshelf_core::doc::PageDocDraftSaved) {
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), saved.revision_count, saved.draft_generation);
    /// # }
    /// ```
    pub revision_count: u32,
}

/// Page state after a document publish.
///
/// ```
/// # fn example(published: oxshelf_core::doc::PageDocPublished) {
/// assert!(!published.page.draft);
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct PageDocPublished {
    /// The persisted page and its compatibility projections.
    ///
    /// ```
    /// # fn example(published: oxshelf_core::doc::PageDocPublished) {
    /// let count = published.page.revision_count;
    /// # }
    /// ```
    pub page: Page,
}

struct Projection {
    html: String,
    markdown: String,
    text: String,
    hash: String,
    json: String,
}

impl Projection {
    fn new(doc: &Doc) -> DomainResult<Self> {
        let html = doc::render_html(doc)?;
        let markdown = doc::render_markdown(doc);
        Ok(Self {
            hash: doc::source_hash(&html, &markdown),
            html,
            markdown,
            text: doc::render_plain_text(doc),
            json: doc.as_json().to_string(),
        })
    }

    fn apply(&mut self, page: &mut Page) {
        (page.html, page.markdown, page.text) = (
            std::mem::take(&mut self.html),
            std::mem::take(&mut self.markdown),
            std::mem::take(&mut self.text),
        );
    }
}

struct PrivateDoc {
    revision_id: u32,
    base: u32,
    generation: Option<u64>,
    version: Option<u32>,
    json: Option<String>,
    html: String,
    markdown: String,
}
crate::db::row_projection!(PrivateDoc {
    revision_id,
    base,
    generation,
    version,
    json,
    html,
    markdown
});

impl PrivateDoc {
    fn generation(&self) -> u64 {
        self.generation.unwrap_or(u64::from(self.revision_id))
    }

    fn convert(&self, page: &Page) -> Option<ConversionResult> {
        match (self.version, &self.json) {
            (Some(version), Some(json)) if self.base == page.revision_count => {
                Some(read_doc(version, json).map_or_else(
                    || legacy_projection(&self.html, &self.markdown),
                    lossless_projection,
                ))
            }
            // Do not silently rebase a stale block autosave onto a newer publication.
            (Some(_), _) => None,
            _ => Some(legacy_projection(&self.html, &self.markdown)),
        }
    }
}

type CanonicalDoc = (String, u32, String);

fn read_canonical(row: Option<CanonicalDoc>, page: &Page) -> Option<Doc> {
    row.and_then(|(json, version, hash)| {
        (hash == doc::source_hash(&page.html, &page.markdown))
            .then(|| read_doc(version, &json))
            .flatten()
    })
}

fn legacy_projection(html: &str, markdown: &str) -> ConversionResult {
    if markdown.is_empty() {
        doc::from_html(html)
    } else {
        doc::from_markdown(markdown)
    }
}

fn lossless_projection(doc: Doc) -> ConversionResult {
    ConversionResult {
        doc,
        warnings: vec![],
        lossless: true,
    }
}

pub(crate) async fn invalidate_page_doc(
    db: &mut DbConn,
    prefix: &TablePrefix,
    page: u64,
) -> sqlx::Result<bool> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_page_extensions");
    let updated = crate::db::query(AssertSqlSafe(format!(
        "UPDATE {table} SET doc=NULL,doc_schema_version=NULL,doc_source_hash=NULL WHERE page_id=?
         AND (doc IS NOT NULL OR doc_schema_version IS NOT NULL OR doc_source_hash IS NOT NULL)"
    )))
    .bind(page)
    .execute(db)
    .await?;
    Ok(updated.rows_affected() != 0)
}

impl Repository {
    async fn block_editor_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page_id: u64,
    ) -> DomainResult<(UserContext, Page)> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let actor = self.user_context_on(db, actor.id()).await?;
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let mut query = QueryBuilder::new("SELECT e.id");
        self.graph_from(&mut query, &actor, true);
        let access = PermissionApplicator::new(self, &actor);
        access.restrict_page_chapter_sql(&mut query);
        query.push(" AND e.type='page' AND e.id=").push_bind(page_id);
        query
            .build_query_scalar::<u64>()
            .fetch_optional(&mut *db)
            .await?
            .ok_or(DomainError::NotFound)?;
        let page = self.page_on(db, page_id).await?;
        access.require(db, &page.entity, Permission::Update).await?;
        Ok((actor, page))
    }

    async fn private_doc_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: &Page,
    ) -> DomainResult<Option<PrivateDoc>> {
        let revs = self.table("page_revisions");
        let docs = self.table("oxshelf_revision_docs");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT r.id AS revision_id,r.revision_number AS base,d.draft_generation AS generation,
                    d.doc_schema_version AS version,d.doc AS json,r.html,r.markdown
             FROM {revs} r LEFT JOIN {docs} d ON d.revision_id=r.id
             WHERE r.page_id=? AND r.created_by=? AND r.type='update_draft'
             ORDER BY r.updated_at{},r.id DESC LIMIT 1",
            self.kind().desc()
        )))
        .bind(page.entity.key.id)
        .bind(actor.id())
        .fetch_optional(db)
        .await?)
    }

    async fn draft_high_water_on(&self, db: &mut DbConn, page: u64) -> DomainResult<u64> {
        let table = self.table("oxshelf_page_extensions");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT draft_generation FROM {table} WHERE page_id=?"
        )))
        .bind(page)
        .fetch_optional(db)
        .await?
        .unwrap_or(0))
    }

    async fn advance_draft_generation(
        &self,
        db: &mut DbConn,
        page: u64,
        high_water: u64,
        current: u64,
    ) -> DomainResult<u64> {
        let next = high_water
            .max(current)
            .checked_add(1)
            .filter(|&value| i64::try_from(value).is_ok())
            .ok_or(DomainError::Invalid("draft generation limit exceeded"))?;
        self.ensure_page_extension(db, page).await?;
        let table = self.table("oxshelf_page_extensions");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET draft_generation=? WHERE page_id=?"
        )))
        .bind(next)
        .bind(page)
        .execute(db)
        .await?;
        Ok(next)
    }

    async fn canonical_row_on(&self, db: &mut DbConn, page: u64) -> DomainResult<Option<CanonicalDoc>> {
        let table = self.table("oxshelf_page_extensions");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT doc,doc_schema_version,doc_source_hash FROM {table}
             WHERE page_id=? AND doc IS NOT NULL AND doc_schema_version IS NOT NULL AND doc_source_hash IS NOT NULL"
        ))).bind(page).fetch_optional(db).await?)
    }

    pub(super) async fn canonical_doc_on(&self, db: &mut DbConn, page: &Page) -> DomainResult<Option<Doc>> {
        Ok(read_canonical(
            self.canonical_row_on(db, page.entity.key.id).await?,
            page,
        ))
    }

    pub(super) async fn write_canonical_doc(
        &self,
        db: &mut DbConn,
        page: &Page,
        doc: &Doc,
    ) -> DomainResult<()> {
        self.write_canonical_json(
            db,
            page.entity.key.id,
            &doc.as_json().to_string(),
            &doc::source_hash(&page.html, &page.markdown),
        )
        .await
    }

    async fn write_canonical_json(
        &self,
        db: &mut DbConn,
        page: u64,
        json: &str,
        hash: &str,
    ) -> DomainResult<()> {
        self.ensure_page_extension(db, page).await?;
        let table = self.table("oxshelf_page_extensions");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET doc=?,doc_schema_version=?,doc_source_hash=? WHERE page_id=?"
        )))
        .bind(json)
        .bind(DOC_SCHEMA_VERSION)
        .bind(hash)
        .bind(page)
        .execute(db)
        .await?;
        Ok(())
    }

    pub(super) async fn write_revision_doc(
        &self,
        db: &mut DbConn,
        revision: u32,
        doc: &Doc,
        generation: u64,
    ) -> DomainResult<()> {
        self.write_revision_json(db, revision, &doc.as_json().to_string(), generation)
            .await
    }

    async fn write_revision_json(
        &self,
        db: &mut DbConn,
        revision: u32,
        json: &str,
        generation: u64,
    ) -> DomainResult<()> {
        let table = self.table("oxshelf_revision_docs");
        let conflict = match self.kind() {
            DbKind::MySql | DbKind::MariaDb => {
                "ON DUPLICATE KEY UPDATE doc=VALUES(doc),doc_schema_version=VALUES(doc_schema_version),draft_generation=VALUES(draft_generation),updated_at=CURRENT_TIMESTAMP"
            }
            DbKind::Sqlite | DbKind::Postgres => {
                "ON CONFLICT (revision_id) DO UPDATE SET doc=excluded.doc,doc_schema_version=excluded.doc_schema_version,draft_generation=excluded.draft_generation,updated_at=CURRENT_TIMESTAMP"
            }
        };
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (revision_id,doc,doc_schema_version,draft_generation) VALUES (?,?,?,?) {conflict}"
        ))).bind(revision).bind(json).bind(DOC_SCHEMA_VERSION).bind(generation)
            .execute(db).await?;
        Ok(())
    }

    pub(super) async fn restorable_doc(&self, db: &mut DbConn, old: &Revision) -> DomainResult<Option<Doc>> {
        let table = self.table("oxshelf_revision_docs");
        let row: Option<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT doc_schema_version,doc FROM {table} WHERE revision_id=?"
        )))
        .bind(old.id)
        .fetch_optional(db)
        .await?;
        Ok(row
            .and_then(|(version, json)| read_doc(version, &json))
            .filter(|doc| {
                doc::render_html(doc).is_ok_and(|html| html == old.html)
                    && doc::render_markdown(doc) == old.markdown
            }))
    }

    /// Loads a document and the current actor's private autosave, if any.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let state = repo.load_page_doc_for_edit(actor, 7).await?;
    /// assert_eq!(state.doc.as_json()["type"], "doc");
    /// # Ok(())
    /// # }
    /// ```
    pub async fn load_page_doc_for_edit(
        &self,
        actor: &UserContext,
        page_id: u64,
    ) -> DomainResult<PageDocEditorState> {
        let (page, private, high_water, canonical) = {
            let mut db = self.pool.begin_snapshot().await?;
            let (actor, page) = self.block_editor_on(&mut db, actor, page_id).await?;
            let private = self.private_doc_on(&mut db, &actor, &page).await?;
            let high_water = if page.draft {
                self.draft_high_water_on(&mut db, page_id).await?
            } else {
                0
            };
            let canonical = self.canonical_row_on(&mut db, page_id).await?;
            db.commit().await?;
            (page, private, high_water, canonical)
        };
        let generation = effective_generation(&page, private.as_ref(), high_water);
        let mut base = read_canonical(canonical, &page).map_or_else(
            || legacy_projection(&page.html, &page.markdown),
            lossless_projection,
        );
        let converted = if let Some(mut private) = private.as_ref().and_then(|draft| draft.convert(&page)) {
            private.warnings.append(&mut base.warnings);
            private.warnings.sort_unstable();
            private.warnings.dedup();
            private.lossless = private.warnings.is_empty();
            private
        } else {
            base
        };
        Ok(PageDocEditorState {
            doc: converted.doc,
            conversion_warnings: converted.warnings,
            lossless: converted.lossless,
            revision_count: page.revision_count,
            draft_generation: generation,
            has_draft: private.is_some(),
            editor: page.editor,
        })
    }

    /// Saves a private block autosave without rewriting a published page.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let state = repo.load_page_doc_for_edit(actor, 7).await?;
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(state.doc.as_json().clone(), i32::try_from(state.revision_count).unwrap(), state.draft_generation);
    /// let saved = repo.save_page_doc_draft(actor, 7, &input).await?;
    /// assert!(saved.draft_generation > state.draft_generation);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn save_page_doc_draft(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageDocDraftInput,
    ) -> DomainResult<PageDocDraftSaved> {
        let expected_revision = u32::try_from(input.expected_revision_count)
            .map_err(|_| DomainError::Invalid("revision count must be nonnegative"))?;
        let doc = doc::validate(&input.doc)?;
        let mut projection = Projection::new(&doc)?;
        let mut tx = self.begin_domain().await?;
        let (actor, mut page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        check_revision_count(Some(expected_revision), &page)?;
        let private = self.private_doc_on(&mut tx, &actor, &page).await?;
        let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
        let current = effective_generation(&page, private.as_ref(), high_water);
        check_generation(input.expected_draft_generation, current)?;
        let generation = self
            .advance_draft_generation(&mut tx, page_id, high_water, current)
            .await?;
        projection.apply(&mut page);
        // An unpublished page is itself the owner's private draft.
        if page.draft {
            self.write_page(&mut tx, &actor, &page).await?;
            self.write_canonical_json(&mut tx, page_id, &projection.json, &projection.hash)
                .await?;
        }
        let id = match private {
            Some(draft) => draft.revision_id,
            None => {
                self.clear_update_draft(&mut tx, actor.id(), page_id).await?;
                self.insert_revision(&mut tx, actor.id(), &page, "update_draft", None)
                    .await?
            }
        };
        let table = self.table("page_revisions");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET name=?,html=?,text=?,markdown=?,revision_number=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
        ))).bind(&page.entity.name).bind(&page.html).bind(&page.text).bind(&page.markdown)
            .bind(page.revision_count).bind(id).execute(&mut *tx).await?;
        self.write_revision_json(&mut tx, id, &projection.json, generation)
            .await?;
        tx.commit().await?;
        Ok(PageDocDraftSaved {
            draft_generation: generation,
            revision_count: page.revision_count,
        })
    }

    /// Removes only the caller's private autosave revision.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let discarded = repo.discard_page_doc_draft(actor, 7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn discard_page_doc_draft(&self, actor: &UserContext, page_id: u64) -> DomainResult<bool> {
        let mut tx = self.begin_domain().await?;
        let (actor, page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        let private = self.private_doc_on(&mut tx, &actor, &page).await?;
        if private.is_some() {
            let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
            let current = effective_generation(&page, private.as_ref(), high_water);
            self.advance_draft_generation(&mut tx, page_id, high_water, current)
                .await?;
        }
        let removed = self.clear_update_draft(&mut tx, actor.id(), page_id).await?;
        tx.commit().await?;
        Ok(removed)
    }

    /// Publishes a validated document with revision and generation preconditions.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let state = repo.load_page_doc_for_edit(actor, 7).await?;
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(state.doc.as_json().clone(), state.revision_count, state.draft_generation);
    /// let result = repo.publish_page_doc(actor, 7, &input).await?;
    /// assert!(!result.page.draft);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn publish_page_doc(
        &self,
        actor: &UserContext,
        page_id: u64,
        input: &PageDocPublishInput,
    ) -> DomainResult<PageDocPublished> {
        let doc = doc::validate(&input.doc)?;
        let mut projection = Projection::new(&doc)?;
        let (base, stored) = {
            let mut db = self.pool.begin_snapshot().await?;
            let (_, base) = self.block_editor_on(&mut db, actor, page_id).await?;
            let stored = self.canonical_row_on(&mut db, page_id).await?;
            db.commit().await?;
            (base, stored)
        };
        let canonical = read_canonical(stored, &base);
        let unchanged_content = !base.draft
            && canonical.as_ref().map_or_else(
                || legacy_projection(&base.html, &base.markdown).doc == doc,
                |current| current == &doc,
            );

        let mut tx = self.begin_domain().await?;
        let (actor, mut page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        check_revision_count(Some(input.expected_revision_count), &page)?;
        let private = self.private_doc_on(&mut tx, &actor, &page).await?;
        let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
        let current = effective_generation(&page, private.as_ref(), high_water);
        check_generation(input.expected_draft_generation, current)?;

        // Legacy no-op detection uses a preflight snapshot to keep conversion
        // out of the domain lock. Never use that comparison for a different source.
        let unchanged_content = unchanged_content
            && base.draft == page.draft
            && base.revision_count == page.revision_count
            && base.html == page.html
            && base.markdown == page.markdown;
        let summary = input.summary.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let title_unchanged = input
            .name
            .as_deref()
            .is_none_or(|name| name.trim() == page.entity.name);
        if !page.draft && unchanged_content && title_unchanged && summary.is_none() {
            // No-op edits preserve even legacy markup that conversion cannot represent.
            if current > high_water {
                self.advance_draft_generation(&mut tx, page_id, high_water, current)
                    .await?;
            }
            self.clear_update_draft(&mut tx, actor.id(), page_id).await?;
            tx.commit().await?;
            return Ok(PageDocPublished { page });
        }
        let previous = page.entity.clone();
        let initial = page.draft;
        if initial {
            let book = page.entity.book_id.ok_or(DomainError::NotFound)?;
            let chapter = page.entity.chapter_id.filter(|id| *id != 0);
            let parent = self.lock_parent(&mut tx, book, chapter).await?;
            PermissionApplicator::new(self, &actor)
                .require(&mut tx, &parent, Permission::PageCreate)
                .await?;
            if let Some(parent) = self.page_parent_on(&mut tx, page_id).await? {
                self.validate_sub_page_parent_on(&mut tx, &actor, book, chapter, parent)
                    .await?;
            }
            page.entity.priority = Some(self.next_priority(&mut tx, book, chapter).await?);
        }
        if initial || input.name.is_some() {
            let name = input.name.as_deref().unwrap_or(&page.entity.name).to_owned();
            self.rename(&mut tx, &mut page.entity, &name).await?;
        }
        let attach = initial || canonical.is_some() || !unchanged_content;
        if attach {
            projection.apply(&mut page);
        }
        page.draft = false;
        page.revision_count = page
            .revision_count
            .checked_add(1)
            .ok_or(DomainError::Invalid("revision limit exceeded"))?;
        self.write_page(&mut tx, &actor, &page).await?;
        if initial {
            JointPermissionBuilder(self)
                .rebuild(&mut tx, Some(key(page_id)), None)
                .await?;
        }
        self.clear_update_draft(&mut tx, actor.id(), page_id).await?;
        let revision = self
            .insert_revision_row(
                &mut tx,
                actor.id(),
                &page,
                "version",
                summary.or(initial.then_some("Initial publish")),
            )
            .await?;
        if attach {
            self.write_canonical_json(&mut tx, page_id, &projection.json, &projection.hash)
                .await?;
            self.write_revision_json(&mut tx, revision, &projection.json, 0)
                .await?;
        }
        self.prune_revisions(&mut tx, page_id).await?;
        let event = if initial {
            EntityEvent::Published(key(page_id))
        } else {
            EntityEvent::Updated(&previous)
        };
        let activity = self
            .record_activity(
                &mut tx,
                actor.id(),
                if initial { "page_create" } else { "page_update" },
                key(page_id),
                "",
            )
            .await?;
        self.emit_entity_event(&mut tx, event).await?;
        crate::sorting::BookSorter::new(self)
            .run_assigned_on(&mut tx, page.entity.book_id, &[page.entity.key])
            .await?;
        let page = self.page_on(&mut tx, page_id).await?;
        self.commit_with_activities(tx, [&activity]).await?;
        Ok(PageDocPublished { page })
    }
}

fn read_doc(version: u32, json: &str) -> Option<Doc> {
    (version == DOC_SCHEMA_VERSION)
        .then(|| doc::parse_and_validate(json.as_bytes()).ok())
        .flatten()
}

fn effective_generation(page: &Page, draft: Option<&PrivateDoc>, high_water: u64) -> u64 {
    if page.draft {
        high_water
    } else {
        draft.map_or(0, PrivateDoc::generation)
    }
}

fn check_generation(expected: u64, actual: u64) -> DomainResult<()> {
    if expected != actual {
        return Err(DomainError::DraftGenerationConflict { expected, actual });
    }
    Ok(())
}
