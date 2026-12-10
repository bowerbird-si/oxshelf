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
/// let draft = PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 0);
/// assert_eq!(draft.expected_draft_generation, 0);
/// ```
#[derive(Clone, Debug)]
pub struct PageDocDraftInput {
    /// ProseMirror JSON, validated when saving.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 0);
    /// assert_eq!(input.doc["type"], "doc");
    /// ```
    pub doc: Value,
    /// Last generation observed on this private draft, or zero to start one.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 0);
    /// assert_eq!(input.expected_draft_generation, 0);
    /// ```
    pub expected_draft_generation: u32,
}

impl PageDocDraftInput {
    /// Builds an autosave request from editor JSON and the last observed generation.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 1);
    /// assert_eq!(input.expected_draft_generation, 1);
    /// ```
    pub fn new(doc: Value, expected_draft_generation: u32) -> Self {
        Self {
            doc,
            expected_draft_generation,
        }
    }
}

/// Input to an atomic publish.
///
/// ```
/// use oxshelf_core::doc::PageDocPublishInput;
/// let input = PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 3);
/// assert_eq!(input.expected_revision_count, 3);
/// ```
#[derive(Clone, Debug)]
pub struct PageDocPublishInput {
    /// ProseMirror JSON, validated on publish.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0);
    /// assert_eq!(input.doc["type"], "doc");
    /// ```
    pub doc: Value,
    /// Published revision count observed by the editor.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 9);
    /// assert_eq!(input.expected_revision_count, 9);
    /// ```
    pub expected_revision_count: u32,
    /// Optional autosave generation precondition.
    ///
    /// ```
    /// let mut input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0);
    /// input.expected_draft_generation = Some(2);
    /// ```
    pub expected_draft_generation: Option<u32>,
    /// Optional replacement page title.
    ///
    /// ```
    /// let mut input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0);
    /// input.name = Some("Notes".into());
    /// ```
    pub name: Option<String>,
    /// Optional revision summary.
    ///
    /// ```
    /// let mut input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0);
    /// input.summary = Some("First version".into());
    /// ```
    pub summary: Option<String>,
}

impl PageDocPublishInput {
    /// Builds a publish request with the observed page revision count.
    ///
    /// ```
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0);
    /// assert!(input.expected_draft_generation.is_none());
    /// ```
    pub fn new(doc: Value, expected_revision_count: u32) -> Self {
        Self {
            doc,
            expected_revision_count,
            expected_draft_generation: None,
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
    /// let input = oxshelf_core::doc::PageDocPublishInput::new(state.doc.as_json().clone(), state.revision_count);
    /// # }
    /// ```
    pub revision_count: u32,
    /// Private generation to use as the next autosave precondition.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(state.doc.as_json().clone(), state.draft_generation);
    /// # }
    /// ```
    pub draft_generation: u32,
    /// Whether the caller has a block autosave on this revision.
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
    pub draft_generation: u32,
    /// The published count the autosave was based on.
    ///
    /// ```
    /// # fn example(saved: oxshelf_core::doc::PageDocDraftSaved) {
    /// let mut input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), saved.revision_count);
    /// input.expected_draft_generation = Some(saved.draft_generation);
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
}

impl Projection {
    fn new(doc: &Doc) -> DomainResult<Self> {
        Ok(Self {
            html: doc::render_html(doc)?,
            markdown: doc::render_markdown(doc),
            text: doc::render_plain_text(doc),
        })
    }

    fn apply(self, page: &mut Page) {
        (page.html, page.markdown, page.text) = (self.html, self.markdown, self.text);
    }
}

struct PrivateDoc {
    revision_id: u32,
    base: u32,
    generation: u32,
    doc: Option<Doc>,
}

impl PrivateDoc {
    fn current(&self, page: &Page) -> bool {
        self.base == page.revision_count && self.doc.is_some()
    }
}

fn legacy_projection(page: &Page) -> ConversionResult {
    if page.markdown.is_empty() {
        doc::from_html(&page.html)
    } else {
        doc::from_markdown(&page.markdown)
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
        let page = self
            .editable_page(db, &actor, page_id, Permission::Update)
            .await?;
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
        let row: Option<(u32, u32, u32, u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT r.id,r.revision_number,d.draft_generation,d.doc_schema_version,d.doc
             FROM {revs} r JOIN {docs} d ON d.revision_id=r.id
             WHERE r.page_id=? AND r.created_by=? AND r.type='update_draft'
             ORDER BY r.updated_at{},r.id DESC LIMIT 1",
            self.kind().desc()
        )))
        .bind(page.entity.key.id)
        .bind(actor.id())
        .fetch_optional(db)
        .await?;
        Ok(
            row.map(|(revision_id, base, generation, version, json)| PrivateDoc {
                revision_id,
                base,
                generation,
                doc: read_doc(version, &json),
            }),
        )
    }

    pub(super) async fn canonical_doc_on(&self, db: &mut DbConn, page: &Page) -> DomainResult<Option<Doc>> {
        let table = self.table("oxshelf_page_extensions");
        let row: Option<(String,u32,String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT doc,doc_schema_version,doc_source_hash FROM {table}
             WHERE page_id=? AND doc IS NOT NULL AND doc_schema_version IS NOT NULL AND doc_source_hash IS NOT NULL"
        ))).bind(page.entity.key.id).fetch_optional(db).await?;
        Ok(row.and_then(|(json, version, hash)| {
            (hash == doc::source_hash(&page.html, &page.markdown))
                .then(|| read_doc(version, &json))
                .flatten()
        }))
    }

    pub(super) async fn write_canonical_doc(
        &self,
        db: &mut DbConn,
        page: &Page,
        doc: &Doc,
    ) -> DomainResult<()> {
        self.ensure_page_extension(db, page.entity.key.id).await?;
        let table = self.table("oxshelf_page_extensions");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET doc=?,doc_schema_version=?,doc_source_hash=? WHERE page_id=?"
        )))
        .bind(doc.as_json().to_string())
        .bind(DOC_SCHEMA_VERSION)
        .bind(doc::source_hash(&page.html, &page.markdown))
        .bind(page.entity.key.id)
        .execute(db)
        .await?;
        Ok(())
    }

    pub(super) async fn write_revision_doc(
        &self,
        db: &mut DbConn,
        revision: u32,
        doc: &Doc,
        generation: u32,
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
        ))).bind(revision).bind(doc.as_json().to_string()).bind(DOC_SCHEMA_VERSION).bind(generation)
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
        let mut tx = self.begin_domain().await?;
        let (actor, page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        let private = self
            .private_doc_on(&mut tx, &actor, &page)
            .await?
            .filter(|d| d.current(&page));
        let generation = private.as_ref().map_or(0, |d| d.generation);
        let canonical = match private.and_then(|d| d.doc) {
            Some(doc) => Some(doc),
            None => self.canonical_doc_on(&mut tx, &page).await?,
        };
        let converted = canonical.map_or_else(
            || legacy_projection(&page),
            |doc| ConversionResult {
                doc,
                warnings: vec![],
                lossless: true,
            },
        );
        tx.commit().await?;
        Ok(PageDocEditorState {
            doc: converted.doc,
            conversion_warnings: converted.warnings,
            lossless: converted.lossless,
            revision_count: page.revision_count,
            draft_generation: generation,
            has_draft: generation != 0,
            editor: page.editor,
        })
    }

    /// Saves a private block autosave without rewriting a published page.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let state = repo.load_page_doc_for_edit(actor, 7).await?;
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(state.doc.as_json().clone(), state.draft_generation);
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
        let mut tx = self.begin_domain().await?;
        let (actor, mut page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        let private = self.private_doc_on(&mut tx, &actor, &page).await?;
        check_generation(&page, private.as_ref(), Some(input.expected_draft_generation))?;
        let generation = private
            .as_ref()
            .map_or(0, |d| d.generation)
            .checked_add(1)
            .ok_or(DomainError::Invalid("draft generation limit exceeded"))?;
        let doc = doc::validate(&input.doc)?;
        Projection::new(&doc)?.apply(&mut page);
        // An unpublished page is itself the owner's private draft. Keep its
        // legacy projection in sync while retaining the revision as its token.
        if page.draft {
            self.write_page(&mut tx, &actor, &page).await?;
            self.write_canonical_doc(&mut tx, &page, &doc).await?;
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
        self.write_revision_doc(&mut tx, id, &doc, generation).await?;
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
        let (actor, _) = self.block_editor_on(&mut tx, actor, page_id).await?;
        let removed = self.clear_update_draft(&mut tx, actor.id(), page_id).await?;
        tx.commit().await?;
        Ok(removed)
    }

    /// Publishes a validated document with revision and optional generation preconditions.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let state = repo.load_page_doc_for_edit(actor, 7).await?;
    /// let mut input = oxshelf_core::doc::PageDocPublishInput::new(state.doc.as_json().clone(), state.revision_count);
    /// input.expected_draft_generation = Some(state.draft_generation);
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
        let mut tx = self.begin_domain().await?;
        let (actor, mut page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        check_revision_count(Some(input.expected_revision_count), &page)?;
        let private = self.private_doc_on(&mut tx, &actor, &page).await?;
        check_generation(&page, private.as_ref(), input.expected_draft_generation)?;
        let doc = doc::validate(&input.doc)?;
        let canonical = self.canonical_doc_on(&mut tx, &page).await?;
        let summary = input.summary.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let title_unchanged = input
            .name
            .as_deref()
            .is_none_or(|name| name.trim() == page.entity.name);
        let unchanged_content = match &canonical {
            Some(current) => current == &doc,
            None => legacy_projection(&page).doc == doc,
        };
        if !page.draft && unchanged_content && title_unchanged && summary.is_none() {
            // No-op edits preserve even legacy markup that conversion cannot represent.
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
            Projection::new(&doc)?.apply(&mut page);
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
            self.write_canonical_doc(&mut tx, &page, &doc).await?;
            self.write_revision_doc(&mut tx, revision, &doc, 0).await?;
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

fn check_generation(page: &Page, draft: Option<&PrivateDoc>, expected: Option<u32>) -> DomainResult<()> {
    let actual = draft.filter(|d| d.current(page)).map_or(0, |d| d.generation);
    if let Some(expected) = expected.filter(|&generation| generation != actual) {
        return Err(DomainError::RevisionConflict {
            expected,
            actual,
            updated_at: page.entity.updated_at,
        });
    }
    Ok(())
}
