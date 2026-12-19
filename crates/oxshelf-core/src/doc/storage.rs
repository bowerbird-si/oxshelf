use serde_json::Value;

use super::*;
use crate::{
    db::DbKind,
    doc::{self, ConversionResult, ConversionWarning, DOC_SCHEMA_VERSION, Doc},
    schema::TablePrefix,
};

const UNMANAGED_LEGACY_DRAFT_VERSION: u32 = 0;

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
    /// Optional replacement draft title. When omitted, an existing private
    /// draft's title is preserved.
    ///
    /// ```
    /// let mut input = oxshelf_core::doc::PageDocDraftInput::new(serde_json::json!({"type":"doc"}), 3, 0);
    /// input.name = Some("Draft title".into());
    /// assert_eq!(input.name.as_deref(), Some("Draft title"));
    /// ```
    pub name: Option<String>,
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
            name: None,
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
    /// Replacement page labels. An empty list clears existing labels.
    ///
    /// ```
    /// let mut input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0, 0);
    /// input.tags = Some(vec![]);
    /// ```
    pub tags: Option<Vec<crate::collaboration::Tag>>,
    /// New template flag, requiring template management permission when changed.
    ///
    /// ```
    /// let mut input = oxshelf_core::doc::PageDocPublishInput::new(serde_json::json!({"type":"doc"}), 0, 0);
    /// input.template = Some(true);
    /// ```
    pub template: Option<bool>,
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
            tags: None,
            template: None,
        }
    }
}

/// A private autosave based on an older published revision, returned so the
/// author can recover or copy its content before discarding it.
///
/// ```
/// # fn example(stale: oxshelf_core::doc::StalePageDocDraft) {
/// assert_eq!(stale.doc.as_json()["type"], "doc");
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct StalePageDocDraft {
    /// Title saved in the stale private draft.
    ///
    /// ```
    /// # fn example(stale: oxshelf_core::doc::StalePageDocDraft) {
    /// let _ = &stale.title;
    /// # }
    /// ```
    pub title: String,
    /// Validated editor document recovered from the stale private draft.
    ///
    /// ```
    /// # fn example(stale: oxshelf_core::doc::StalePageDocDraft) {
    /// assert_eq!(stale.doc.as_json()["type"], "doc");
    /// # }
    /// ```
    pub doc: Doc,
    /// Warnings from converting a legacy stale private draft.
    ///
    /// ```
    /// # fn example(stale: oxshelf_core::doc::StalePageDocDraft) {
    /// assert_eq!(stale.lossless, stale.conversion_warnings.is_empty());
    /// # }
    /// ```
    pub conversion_warnings: Vec<ConversionWarning>,
    /// Whether the stale private draft converted without loss.
    ///
    /// ```
    /// # fn example(stale: oxshelf_core::doc::StalePageDocDraft) {
    /// let _ = stale.lossless;
    /// # }
    /// ```
    pub lossless: bool,
    /// Published revision count the stale private draft was based on, if known.
    ///
    /// ```
    /// # fn example(stale: oxshelf_core::doc::StalePageDocDraft) {
    /// let _ = stale.base_revision_count;
    /// # }
    /// ```
    pub base_revision_count: Option<u32>,
    /// Generation token required to discard this stale draft.
    ///
    /// ```
    /// # fn example(stale: oxshelf_core::doc::StalePageDocDraft) {
    /// assert_ne!(stale.draft_generation, 0);
    /// # }
    /// ```
    pub draft_generation: u64,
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
    /// Page title (from the active private draft if one exists, otherwise the published page).
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let _ = &state.title;
    /// # }
    /// ```
    pub title: String,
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
    /// Private generation to use as the next autosave or discard precondition.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let input = oxshelf_core::doc::PageDocDraftInput::new(state.doc.as_json().clone(), i32::try_from(state.revision_count).unwrap(), state.draft_generation);
    /// # }
    /// ```
    pub draft_generation: u64,
    /// Whether the caller has a private autosave (active or stale).
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let enable_discard = state.has_draft;
    /// # }
    /// ```
    pub has_draft: bool,
    /// Recoverable private draft based on an older published revision, if another
    /// publish happened after the draft was saved.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let needs_resolution = state.stale_draft.is_some();
    /// # }
    /// ```
    pub stale_draft: Option<StalePageDocDraft>,
    /// Existing editor identifier, such as `"wysiwyg2024"`.
    ///
    /// ```
    /// # fn example(state: oxshelf_core::doc::PageDocEditorState) {
    /// let was_markdown = state.editor == "markdown";
    /// # }
    /// ```
    pub editor: String,
    /// Raw Markdown from the same snapshot as the editor state, including active autosaves.
    ///
    /// ```
    /// # fn example(state: &oxshelf_core::doc::PageDocEditorState) {
    /// let source: &str = &state.raw_markdown;
    /// # }
    /// ```
    pub raw_markdown: String,
    /// Whether the active source is a canonical block document.
    ///
    /// ```
    /// # fn example(state: &oxshelf_core::doc::PageDocEditorState) {
    /// let blocks: bool = state.block_source;
    /// # }
    /// ```
    pub block_source: bool,
    /// Whether the active private draft carries lossy block-conversion warnings
    /// that require confirmation before publishing in either editor mode.
    ///
    /// ```
    /// # fn example(state: &oxshelf_core::doc::PageDocEditorState) {
    /// let needs_confirm: bool = state.draft_has_conversion_loss;
    /// # }
    /// ```
    pub draft_has_conversion_loss: bool,
    /// Published page's Markdown body from the same snapshot, used to distinguish
    /// unchanged Markdown publishes from source edits that discard canonical data.
    ///
    /// ```
    /// # fn example(state: &oxshelf_core::doc::PageDocEditorState) {
    /// let published: &str = &state.published_markdown;
    /// # }
    /// ```
    pub published_markdown: String,
    /// Whether the canonical block document or active block draft holds drawing
    /// scene data that Markdown cannot represent.
    ///
    /// ```
    /// # fn example(state: &oxshelf_core::doc::PageDocEditorState) {
    /// let has_scene: bool = state.markdown_has_scene_loss;
    /// # }
    /// ```
    pub markdown_has_scene_loss: bool,
    /// Whether the active private block draft itself holds drawing scene data
    /// that would be discarded by switching to and publishing Markdown.
    ///
    /// ```
    /// # fn example(state: &oxshelf_core::doc::PageDocEditorState) {
    /// let draft_scene: bool = state.draft_has_block_only_scene;
    /// # }
    /// ```
    pub draft_has_block_only_scene: bool,
    /// Whether the active private draft is an HTML-backed legacy draft whose
    /// source should be preserved on title-only saves and publishes.
    ///
    /// ```
    /// # fn example(state: &oxshelf_core::doc::PageDocEditorState) {
    /// let is_html_draft: bool = state.html_source;
    /// # }
    /// ```
    pub html_source: bool,
    /// Exact HTML for the active legacy source, when there is no native Markdown or block source.
    ///
    /// ```
    /// # fn example(state: &oxshelf_core::doc::PageDocEditorState) {
    /// let html = state.raw_html.as_deref();
    /// # }
    /// ```
    pub raw_html: Option<String>,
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
    /// Whether this saved private draft carries lossy conversion warnings.
    ///
    /// ```
    /// # fn example(saved: &oxshelf_core::doc::PageDocDraftSaved) {
    /// let _ = saved.draft_has_conversion_loss;
    /// # }
    /// ```
    pub draft_has_conversion_loss: bool,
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
    /// The publishing actor's committed draft generation.
    ///
    /// ```
    /// # fn example(result: &oxshelf_core::doc::PageDocPublished) {
    /// let generation: u64 = result.draft_generation;
    /// # }
    /// ```
    pub draft_generation: u64,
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
        let markdown = doc::render_markdown(doc)?;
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

pub(crate) const SCENE_LOSS_WARNING: &str =
    "Publishing Markdown source will discard embedded drawing scene data.";

pub(crate) fn decode_warning_messages(raw: Option<&str>) -> Vec<String> {
    decode_warnings(raw)
        .into_iter()
        .map(|w| w.message().to_owned())
        .collect()
}

pub(crate) fn legacy_warning_messages(html: &str, markdown: &str) -> Vec<String> {
    legacy_projection(html, markdown)
        .warnings
        .into_iter()
        .map(|w| w.message().to_owned())
        .collect()
}

fn preserves_canonical_doc(draft: &PrivateDoc, page: &Page, canonical_blocks: bool) -> bool {
    draft.json.is_none()
        && canonical_blocks
        && page.editor == "markdown"
        && draft.markdown == page.markdown
        && ((!page.markdown.is_empty() && draft.html.is_empty()) || draft.html == page.html)
}

pub(super) struct PrivateDoc {
    revision_id: u32,
    title: String,
    base_revision: Option<u32>,
    known_stale: Option<bool>,
    generation: Option<u64>,
    version: Option<u32>,
    json: Option<String>,
    warnings_json: Option<String>,
    html: String,
    text: String,
    markdown: String,
    updated_at: Option<time::OffsetDateTime>,
}
crate::db::row_projection!(PrivateDoc {
    revision_id,
    title,
    base_revision,
    known_stale,
    generation,
    version,
    json,
    warnings_json,
    html,
    text,
    markdown,
    updated_at
});

#[derive(Clone, Copy)]
pub(super) struct VersionStamp {
    id: u32,
    updated_at: Option<time::OffsetDateTime>,
}
crate::db::row_projection!(VersionStamp { id, updated_at });

pub(super) type LatestVersion = Option<VersionStamp>;

impl PrivateDoc {
    pub(super) fn generation(&self) -> u64 {
        self.generation.unwrap_or(u64::from(self.revision_id))
    }

    pub(super) fn revision_id(&self) -> u32 {
        self.revision_id
    }

    pub(super) fn title(&self) -> &str {
        &self.title
    }

    pub(super) fn html(&self) -> &str {
        &self.html
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn markdown(&self) -> &str {
        &self.markdown
    }

    pub(super) fn has_doc(&self) -> bool {
        self.json.is_some()
    }

    /// True when this private draft is protected by generation-checked concurrency control.
    ///
    /// Canonical block drafts (`doc IS NOT NULL`), pre-v0.2.3 `oxshelf_revision_docs` rows
    /// (`doc_schema_version IS NULL` with a recorded `draft_generation`), and v0.2.3+ v2 or
    /// generation-checked drafts are managed; only explicitly unmanaged unversioned legacy
    /// drafts (`doc_schema_version = 0`, `doc IS NULL`) or pre-v2 drafts without an
    /// `oxshelf_revision_docs` row remain unmanaged.
    pub(super) fn is_v2_managed(&self) -> bool {
        self.json.is_some()
            || (self.generation.is_some() && self.version != Some(UNMANAGED_LEGACY_DRAFT_VERSION))
    }

    pub(super) fn is_html_backed(&self) -> bool {
        self.json.is_none() && self.markdown.is_empty() && !self.html.is_empty()
    }

    pub(super) fn has_warnings(&self) -> bool {
        self.warnings_json.is_some()
    }

    pub(super) fn warnings(&self) -> Vec<String> {
        decode_warnings(self.warnings_json.as_deref())
            .into_iter()
            .map(|w| w.message().to_owned())
            .collect()
    }

    pub(super) fn validated_doc(&self) -> Option<Doc> {
        match (self.version, self.json.as_deref()) {
            (Some(version), Some(json)) => read_doc(version, json),
            _ => None,
        }
    }

    pub(super) fn has_block_only_scene(&self) -> bool {
        self.validated_doc().is_some_and(|doc| doc.has_block_only_scene())
    }

    pub(super) fn base_revision(&self) -> Option<u32> {
        self.base_revision
    }

    pub(super) fn is_known_stale(&self) -> bool {
        self.known_stale.unwrap_or(false)
    }

    pub(super) fn is_stale(&self, page: &Page, latest_version: LatestVersion) -> bool {
        if page.draft {
            return false;
        }
        if self.is_known_stale() {
            return true;
        }
        if let Some(base) = self.base_revision {
            return base != page.revision_count;
        }
        // Pre-Wave-3 legacy update_draft with no oxshelf_revision_docs row:
        // compare against the latest published version snapshot rather than
        // entities.updated_at (which also changes on ownership or permission
        // updates without publishing a revision). Fall back to
        // entities.updated_at only if all version snapshots were cleared.
        match latest_version {
            Some(version) => match (self.updated_at, version.updated_at) {
                (Some(draft_ts), Some(ver_ts)) if draft_ts > ver_ts => false,
                (Some(draft_ts), Some(ver_ts)) if draft_ts < ver_ts => true,
                _ => version.id > self.revision_id,
            },
            None => matches!(
                (self.updated_at, page.entity.updated_at),
                (Some(draft_ts), Some(page_ts)) if draft_ts < page_ts
            ),
        }
    }

    fn project(&self) -> ConversionResult {
        match (self.version, &self.json) {
            (Some(version), Some(json)) => read_doc(version, json).map_or_else(
                || legacy_projection(&self.html, &self.markdown),
                |doc| {
                    let warnings = decode_warnings(self.warnings_json.as_deref());
                    let lossless = warnings.is_empty();
                    ConversionResult {
                        doc,
                        warnings,
                        lossless,
                        rejected: false,
                    }
                },
            ),
            _ => legacy_projection(&self.html, &self.markdown),
        }
    }
}

fn encode_warnings(warnings: &[ConversionWarning]) -> Option<String> {
    if warnings.is_empty() {
        return None;
    }
    let messages: Vec<&str> = warnings.iter().map(ConversionWarning::message).collect();
    serde_json::to_string(&messages).ok()
}

fn decode_warnings(raw: Option<&str>) -> Vec<ConversionWarning> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut warnings: Vec<ConversionWarning> = serde_json::from_str::<Vec<String>>(raw)
        .unwrap_or_default()
        .into_iter()
        .map(ConversionWarning::from_message)
        .collect();
    warnings.sort_unstable();
    warnings.dedup();
    warnings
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
        rejected: false,
    }
}

pub(crate) async fn load_canonical_doc_on_prefix(
    db: &mut DbConn,
    prefix: &TablePrefix,
    page: u64,
    html: &str,
    markdown: &str,
) -> DomainResult<Option<Doc>> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_page_extensions");
    let row: Option<CanonicalDoc> = crate::db::query_as(AssertSqlSafe(format!(
        "SELECT doc,doc_schema_version,doc_source_hash FROM {table}
         WHERE page_id=? AND doc IS NOT NULL AND doc_schema_version IS NOT NULL AND doc_source_hash IS NOT NULL"
    )))
    .bind(page)
    .fetch_optional(&mut *db)
    .await?;
    Ok(row.and_then(|(json, version, hash)| {
        (hash == doc::source_hash(html, markdown))
            .then(|| read_doc(version, &json))
            .flatten()
    }))
}

pub(crate) async fn write_canonical_doc_on_prefix(
    db: &mut DbConn,
    prefix: &TablePrefix,
    page: u64,
    doc: &Doc,
    html: &str,
    markdown: &str,
) -> DomainResult<()> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_page_extensions");
    let json = doc.as_json().to_string();
    let hash = doc::source_hash(html, markdown);
    let ignore = match db.kind() {
        DbKind::MySql | DbKind::MariaDb => "INSERT IGNORE INTO",
        DbKind::Sqlite => "INSERT OR IGNORE INTO",
        DbKind::Postgres => "INSERT INTO",
    };
    let suffix = match db.kind() {
        DbKind::Postgres => " ON CONFLICT (page_id) DO NOTHING",
        DbKind::MySql | DbKind::MariaDb | DbKind::Sqlite => "",
    };
    crate::db::query(AssertSqlSafe(format!(
        "{ignore} {table} (page_id) VALUES (?){suffix}"
    )))
    .bind(page)
    .execute(&mut *db)
    .await?;
    crate::db::query(AssertSqlSafe(format!(
        "UPDATE {table} SET doc=?,doc_schema_version=?,doc_source_hash=? WHERE page_id=?"
    )))
    .bind(json)
    .bind(DOC_SCHEMA_VERSION)
    .bind(hash)
    .bind(page)
    .execute(&mut *db)
    .await?;
    Ok(())
}

pub(crate) async fn write_revision_doc_on_prefix(
    db: &mut DbConn,
    prefix: &TablePrefix,
    revision: u32,
    doc: &Doc,
) -> DomainResult<()> {
    let table = prefix.quoted_table(db.kind(), "oxshelf_revision_docs");
    let json = doc.as_json().to_string();
    let conflict = match db.kind() {
        DbKind::MySql | DbKind::MariaDb => {
            "ON DUPLICATE KEY UPDATE doc=VALUES(doc),doc_schema_version=VALUES(doc_schema_version),updated_at=CURRENT_TIMESTAMP"
        }
        DbKind::Sqlite | DbKind::Postgres => {
            "ON CONFLICT (revision_id) DO UPDATE SET doc=excluded.doc,doc_schema_version=excluded.doc_schema_version,updated_at=CURRENT_TIMESTAMP"
        }
    };
    crate::db::query(AssertSqlSafe(format!(
        "INSERT INTO {table} (revision_id,doc,doc_schema_version,draft_generation,known_stale) VALUES (?,?,?,0,FALSE) {conflict}"
    )))
    .bind(revision)
    .bind(json)
    .bind(DOC_SCHEMA_VERSION)
    .execute(&mut *db)
    .await?;
    Ok(())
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
    pub(super) async fn block_editor_on(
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
        let page = self.block_editor_page_on(db, &actor, page_id).await?;
        Ok((actor, page))
    }

    pub(crate) async fn block_editor_page_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page_id: u64,
    ) -> DomainResult<Page> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let mut query = QueryBuilder::new("SELECT e.id");
        self.graph_from(&mut query, actor, true);
        let access = PermissionApplicator::new(self, actor);
        access.restrict_page_chapter_sql(&mut query);
        query.push(" AND e.type='page' AND e.id=").push_bind(page_id);
        query
            .build_query_scalar::<u64>()
            .fetch_optional(&mut *db)
            .await?
            .ok_or(DomainError::NotFound)?;
        let page = self.page_on(db, page_id).await?;
        if page.draft {
            let parent = match page.entity.chapter_id.filter(|id| *id != 0) {
                Some(id) => EntityKey::new(id, EntityType::Chapter),
                None => EntityKey::new(
                    page.entity.book_id.ok_or(DomainError::NotFound)?,
                    EntityType::Book,
                ),
            };
            let parent = self
                .graph_entity_on(db, actor, parent)
                .await?
                .ok_or(DomainError::NotFound)?;
            access.require(db, &parent, Permission::PageCreate).await?;
        } else {
            access.require(db, &page.entity, Permission::Update).await?;
        }
        Ok(page)
    }

    pub(super) async fn checked_doc_editor_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
        revision: Option<u32>,
        generation: u64,
    ) -> DomainResult<(UserContext, Page, Option<PrivateDoc>)> {
        let (actor, page) = self.block_editor_on(db, actor, id).await?;
        self.require_mirror_editable(db, page.entity.key).await?;
        let private = self.private_doc_on(db, &actor, &page).await?;
        let latest_version = if private.is_some() && !page.draft {
            self.latest_version_on(db, id).await?
        } else {
            None
        };
        let high_water = if page.draft {
            self.draft_high_water_on(db, id).await?
        } else {
            0
        };
        let actor_high_water = self.actor_draft_generation_on(db, id, actor.id()).await?;
        if let Some(draft) = &private
            && draft.is_stale(&page, latest_version)
        {
            return Err(DomainError::StaleDraftConflict {
                base_revision: draft.base_revision,
                current_revision: page.revision_count,
                draft_generation: draft.generation().max(actor_high_water),
            });
        }
        let revision = revision.ok_or(DomainError::Invalid("expected revision count is required"))?;
        check_revision_count(Some(revision), &page)?;
        check_generation(
            generation,
            effective_generation(&page, private.as_ref(), high_water, actor_high_water),
        )?;
        Ok((actor, page, private))
    }

    pub(crate) async fn check_unpublished_doc_generation_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
        expected: u64,
    ) -> DomainResult<()> {
        let (actor, page) = self.block_editor_on(db, actor, id).await?;
        if !page.draft {
            return Err(DomainError::NotFound);
        }
        let private = self.private_doc_on(db, &actor, &page).await?;
        let high_water = self.draft_high_water_on(db, id).await?;
        let actor_high_water = self.actor_draft_generation_on(db, id, actor.id()).await?;
        check_generation(
            expected,
            effective_generation(&page, private.as_ref(), high_water, actor_high_water),
        )
    }

    pub(super) async fn checked_markdown_editor_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        id: u64,
        revision: Option<u32>,
        generation: u64,
        requested_editor: Option<&str>,
    ) -> DomainResult<(UserContext, Page)> {
        let (actor, page, _) = self
            .checked_doc_editor_on(db, actor, id, revision, generation)
            .await?;
        if page.editor != "markdown"
            && !(requested_editor == Some("markdown") && actor.has(Permission::EditorChange))
        {
            return Err(DomainError::Invalid("source mode requires a Markdown page"));
        }
        Ok((actor, page))
    }

    pub(super) async fn private_doc_on(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        page: &Page,
    ) -> DomainResult<Option<PrivateDoc>> {
        let revs = self.table("page_revisions");
        let docs = self.table("oxshelf_revision_docs");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT r.id AS revision_id,r.name AS title,d.base_revision_count AS base_revision,
                    d.known_stale AS known_stale,d.draft_generation AS generation,
                    d.doc_schema_version AS version,d.doc AS json,
                    d.conversion_warnings AS warnings_json,r.html,r.text,r.markdown,r.updated_at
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

    pub(super) async fn private_doc_by_id_on(
        &self,
        db: &mut DbConn,
        revision_id: u32,
    ) -> DomainResult<Option<PrivateDoc>> {
        let revs = self.table("page_revisions");
        let docs = self.table("oxshelf_revision_docs");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT r.id AS revision_id,r.name AS title,d.base_revision_count AS base_revision,
                    d.known_stale AS known_stale,d.draft_generation AS generation,
                    d.doc_schema_version AS version,d.doc AS json,
                    d.conversion_warnings AS warnings_json,r.html,r.text,r.markdown,r.updated_at
             FROM {revs} r LEFT JOIN {docs} d ON d.revision_id=r.id
             WHERE r.id=?"
        )))
        .bind(revision_id)
        .fetch_optional(db)
        .await?)
    }

    pub(super) async fn latest_version_on(
        &self,
        db: &mut DbConn,
        page_id: u64,
    ) -> DomainResult<LatestVersion> {
        let revs = self.table("page_revisions");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id,updated_at FROM {revs} WHERE page_id=? AND type='version' ORDER BY id DESC LIMIT 1"
        )))
        .bind(page_id)
        .fetch_optional(db)
        .await?)
    }

    pub(super) async fn rebase_private_draft_revision(
        &self,
        db: &mut DbConn,
        draft: &PrivateDoc,
        revision_count: u32,
        previous_published_title: &str,
        new_published_title: &str,
    ) -> DomainResult<()> {
        let docs = self.table("oxshelf_revision_docs");
        let updated = crate::db::query(AssertSqlSafe(format!(
            "UPDATE {docs} SET base_revision_count=? WHERE revision_id=?"
        )))
        .bind(revision_count)
        .bind(draft.revision_id)
        .execute(&mut *db)
        .await?
        .rows_affected();
        if updated == 0 {
            self.upsert_revision_doc(
                db,
                draft.revision_id,
                draft.json.as_deref(),
                draft.version,
                draft.generation(),
                Some(revision_count),
                false,
                draft.warnings_json.as_deref(),
            )
            .await?;
        }
        if draft.title() == previous_published_title && new_published_title != previous_published_title {
            let revs = self.table("page_revisions");
            crate::db::query(AssertSqlSafe(format!("UPDATE {revs} SET name=? WHERE id=?")))
                .bind(new_published_title)
                .bind(draft.revision_id)
                .execute(&mut *db)
                .await?;
        }
        Ok(())
    }

    pub(super) async fn draft_high_water_on(&self, db: &mut DbConn, page: u64) -> DomainResult<u64> {
        let table = self.table("oxshelf_page_extensions");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT draft_generation FROM {table} WHERE page_id=?"
        )))
        .bind(page)
        .fetch_optional(db)
        .await?
        .unwrap_or(0))
    }

    pub(super) async fn actor_draft_generation_on(
        &self,
        db: &mut DbConn,
        page: u64,
        user_id: u32,
    ) -> DomainResult<u64> {
        let table = self.table("oxshelf_draft_generations");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT draft_generation FROM {table} WHERE page_id=? AND user_id=?"
        )))
        .bind(page)
        .bind(user_id)
        .fetch_optional(db)
        .await?
        .unwrap_or(0))
    }

    pub(super) async fn advance_draft_generation(
        &self,
        db: &mut DbConn,
        page: u64,
        user_id: u32,
        high_water: u64,
        actor_high_water: u64,
        current: u64,
    ) -> DomainResult<u64> {
        let next = high_water
            .max(actor_high_water)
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
        .execute(&mut *db)
        .await?;
        let actors = self.table("oxshelf_draft_generations");
        let conflict = if self.kind().mysql_family() {
            "ON DUPLICATE KEY UPDATE draft_generation=VALUES(draft_generation),updated_at=CURRENT_TIMESTAMP"
        } else {
            "ON CONFLICT (page_id, user_id) DO UPDATE SET draft_generation=excluded.draft_generation,updated_at=CURRENT_TIMESTAMP"
        };
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {actors} (page_id,user_id,draft_generation) VALUES (?,?,?) {conflict}"
        )))
        .bind(page)
        .bind(user_id)
        .bind(next)
        .execute(db)
        .await?;
        Ok(next)
    }

    pub(super) async fn preflight_base_conversion_warnings(
        &self,
        actor: &UserContext,
        page_id: u64,
    ) -> DomainResult<Option<(String, String, Option<String>)>> {
        let mut db = self.pool.begin_snapshot().await?;
        let (_, snap_page) = self.block_editor_on(&mut db, actor, page_id).await?;
        let canonical = self.canonical_row_on(&mut db, page_id).await?;
        db.commit().await?;
        if read_canonical(canonical, &snap_page).is_none() {
            let warnings = encode_warnings(&legacy_projection(&snap_page.html, &snap_page.markdown).warnings);
            Ok(Some((snap_page.html, snap_page.markdown, warnings)))
        } else {
            Ok(None)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn record_legacy_draft_generation(
        &self,
        db: &mut DbConn,
        page: &Page,
        (user_id, revision): (u32, u32),
        base: (Option<u32>, bool),
        (new_markdown, replaced_html_draft): (&str, Option<&str>),
        preflight_base: Option<&(String, String, Option<String>)>,
        managed: bool,
    ) -> DomainResult<(u64, bool)> {
        let (base_revision, known_stale) = base;
        let page_id = page.entity.key.id;
        let docs = self.table("oxshelf_revision_docs");
        type ExistingRevisionDocRow = (u64, Option<u32>, Option<String>, Option<String>);
        let existing: Option<ExistingRevisionDocRow> =
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT draft_generation,doc_schema_version,doc,conversion_warnings FROM {docs} WHERE revision_id=?"
            )))
            .bind(revision)
            .fetch_optional(&mut *db)
            .await?;
        let (existing_gen, existing_has_doc, existing_had_scene, mut warnings) = match existing {
            Some((gen_val, version, doc, raw_warnings)) => {
                let had_scene = match (version, doc.as_deref()) {
                    (Some(v), Some(json)) => read_doc(v, json).is_some_and(|d| d.has_block_only_scene()),
                    _ => false,
                };
                (
                    Some(gen_val),
                    doc.is_some(),
                    had_scene,
                    decode_warnings(raw_warnings.as_deref()),
                )
            }
            None => (None, false, false, Vec::new()),
        };
        let canonical = self.canonical_doc_on(db, page).await?;
        if existing_has_doc && warnings.is_empty() && canonical.is_none() {
            let cached = match preflight_base {
                Some((html, md, cached)) if html == &page.html && md == &page.markdown => {
                    decode_warnings(cached.as_deref())
                }
                _ => legacy_projection(&page.html, &page.markdown).warnings,
            };
            warnings.extend(cached);
        }
        if let Some(html) = replaced_html_draft {
            warnings.extend(legacy_projection(html, "").warnings);
        }
        if existing_had_scene
            || (canonical.as_ref().is_some_and(Doc::has_block_only_scene) && new_markdown != page.markdown)
        {
            warnings.push(ConversionWarning::from_message(SCENE_LOSS_WARNING.into()));
        }
        warnings.sort_unstable();
        warnings.dedup();
        let preserved_warnings = encode_warnings(&warnings);
        let high_water = self.draft_high_water_on(db, page_id).await?;
        let actor_high_water = self.actor_draft_generation_on(db, page_id, user_id).await?;
        let current = existing_gen.unwrap_or(u64::from(revision));
        let generation = self
            .advance_draft_generation(db, page_id, user_id, high_water, actor_high_water, current)
            .await?;
        self.upsert_revision_doc(
            db,
            revision,
            None,
            (!managed).then_some(UNMANAGED_LEGACY_DRAFT_VERSION),
            generation,
            base_revision,
            known_stale,
            preserved_warnings.as_deref(),
        )
        .await?;
        Ok((generation, preserved_warnings.is_some()))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn record_draft_metadata_generation(
        &self,
        db: &mut DbConn,
        page: u64,
        user_id: u32,
        draft: &PrivateDoc,
        base_revision: Option<u32>,
        known_stale: bool,
        managed: bool,
    ) -> DomainResult<u64> {
        let high_water = self.draft_high_water_on(db, page).await?;
        let actor_high_water = self.actor_draft_generation_on(db, page, user_id).await?;
        let generation = self
            .advance_draft_generation(
                db,
                page,
                user_id,
                high_water,
                actor_high_water,
                draft.generation(),
            )
            .await?;
        let version = if draft.json.is_some() {
            draft.version
        } else if managed {
            None
        } else {
            draft.version.or(Some(UNMANAGED_LEGACY_DRAFT_VERSION))
        };
        self.upsert_revision_doc(
            db,
            draft.revision_id,
            draft.json.as_deref(),
            version,
            generation,
            base_revision,
            known_stale,
            draft.warnings_json.as_deref(),
        )
        .await?;
        Ok(generation)
    }

    async fn canonical_row_on(&self, db: &mut DbConn, page: u64) -> DomainResult<Option<CanonicalDoc>> {
        let table = self.table("oxshelf_page_extensions");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT doc,doc_schema_version,doc_source_hash FROM {table}
             WHERE page_id=? AND doc IS NOT NULL AND doc_schema_version IS NOT NULL AND doc_source_hash IS NOT NULL"
        ))).bind(page).fetch_optional(db).await?)
    }

    pub(crate) async fn canonical_doc_on(&self, db: &mut DbConn, page: &Page) -> DomainResult<Option<Doc>> {
        Ok(read_canonical(
            self.canonical_row_on(db, page.entity.key.id).await?,
            page,
        ))
    }

    pub(crate) async fn write_canonical_doc(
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

    pub(crate) async fn write_revision_doc(
        &self,
        db: &mut DbConn,
        revision: u32,
        doc: &Doc,
        generation: u64,
    ) -> DomainResult<()> {
        let json = doc.as_json().to_string();
        self.upsert_revision_doc(
            db,
            revision,
            Some(&json),
            Some(DOC_SCHEMA_VERSION),
            generation,
            None,
            false,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn upsert_revision_doc(
        &self,
        db: &mut DbConn,
        revision: u32,
        json: Option<&str>,
        version: Option<u32>,
        generation: u64,
        base_revision: Option<u32>,
        known_stale: bool,
        warnings: Option<&str>,
    ) -> DomainResult<()> {
        let table = self.table("oxshelf_revision_docs");
        let conflict = match self.kind() {
            DbKind::MySql | DbKind::MariaDb => {
                "ON DUPLICATE KEY UPDATE doc=VALUES(doc),doc_schema_version=VALUES(doc_schema_version),draft_generation=VALUES(draft_generation),base_revision_count=VALUES(base_revision_count),known_stale=VALUES(known_stale),conversion_warnings=VALUES(conversion_warnings),updated_at=CURRENT_TIMESTAMP"
            }
            DbKind::Sqlite | DbKind::Postgres => {
                "ON CONFLICT (revision_id) DO UPDATE SET doc=excluded.doc,doc_schema_version=excluded.doc_schema_version,draft_generation=excluded.draft_generation,base_revision_count=excluded.base_revision_count,known_stale=excluded.known_stale,conversion_warnings=excluded.conversion_warnings,updated_at=CURRENT_TIMESTAMP"
            }
        };
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (revision_id,doc,doc_schema_version,draft_generation,base_revision_count,known_stale,conversion_warnings) VALUES (?,?,?,?,?,?,?) {conflict}"
        )))
        .bind(revision)
        .bind(json)
        .bind(version)
        .bind(generation)
        .bind(base_revision)
        .bind(known_stale)
        .bind(warnings)
        .execute(db)
        .await?;
        Ok(())
    }

    pub(super) async fn restorable_doc(&self, db: &mut DbConn, old: &Revision) -> DomainResult<Option<Doc>> {
        let table = self.table("oxshelf_revision_docs");
        let row: Option<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT doc_schema_version,doc FROM {table} WHERE revision_id=? AND doc IS NOT NULL AND doc_schema_version IS NOT NULL"
        )))
        .bind(old.id)
        .fetch_optional(db)
        .await?;
        Ok(row
            .and_then(|(version, json)| read_doc(version, &json))
            .filter(|doc| {
                doc::render_html_for_comparison(doc).is_ok_and(|html| html == old.html)
                    && doc::render_markdown(doc).is_ok_and(|md| md == old.markdown)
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
        let (page, private, latest_version, high_water, actor_high_water, canonical) = {
            let mut db = self.pool.begin_snapshot().await?;
            let (actor, page) = self.block_editor_on(&mut db, actor, page_id).await?;
            let private = self.private_doc_on(&mut db, &actor, &page).await?;
            let latest_version = if private.is_some() && !page.draft {
                self.latest_version_on(&mut db, page_id).await?
            } else {
                None
            };
            let high_water = if page.draft {
                self.draft_high_water_on(&mut db, page_id).await?
            } else {
                0
            };
            let actor_high_water = self
                .actor_draft_generation_on(&mut db, page_id, actor.id())
                .await?;
            let canonical = self.canonical_row_on(&mut db, page_id).await?;
            db.commit().await?;
            (
                page,
                private,
                latest_version,
                high_water,
                actor_high_water,
                canonical,
            )
        };
        let generation = effective_generation(&page, private.as_ref(), high_water, actor_high_water);
        let canonical = read_canonical(canonical, &page);
        let canonical_blocks = canonical.is_some();
        let published_has_scene = canonical.as_ref().is_some_and(Doc::has_block_only_scene);
        let published_markdown = page.markdown.clone();
        let mut base = canonical.map_or_else(
            || legacy_projection(&page.html, &page.markdown),
            lossless_projection,
        );
        let html_backed_page = !canonical_blocks && page.markdown.is_empty() && !page.html.is_empty();
        let markdown_editor = page.editor == "markdown";
        match private {
            Some(draft) if draft.is_stale(&page, latest_version) => {
                let stale = draft.project();
                let raw_markdown = if markdown_editor && html_backed_page {
                    crate::doc::render_markdown(&base.doc)?
                } else {
                    page.markdown
                };
                Ok(PageDocEditorState {
                    title: page.entity.name,
                    doc: base.doc,
                    conversion_warnings: base.warnings,
                    lossless: base.lossless,
                    revision_count: page.revision_count,
                    draft_generation: generation,
                    has_draft: true,
                    stale_draft: Some(StalePageDocDraft {
                        title: draft.title,
                        doc: stale.doc,
                        conversion_warnings: stale.warnings,
                        lossless: stale.lossless,
                        base_revision_count: draft.base_revision,
                        draft_generation: generation,
                    }),
                    editor: page.editor,
                    raw_markdown,
                    block_source: canonical_blocks || (markdown_editor && html_backed_page),
                    draft_has_conversion_loss: markdown_editor && html_backed_page && !base.lossless,
                    published_markdown,
                    markdown_has_scene_loss: published_has_scene,
                    draft_has_block_only_scene: false,
                    html_source: markdown_editor && html_backed_page,
                    raw_html: html_backed_page.then_some(page.html),
                })
            }
            Some(draft) => {
                let preserves_canonical = preserves_canonical_doc(&draft, &page, canonical_blocks);
                let html_backed_draft = !preserves_canonical && draft.is_html_backed();
                let mut active = if preserves_canonical {
                    lossless_projection(base.doc)
                } else {
                    draft.project()
                };
                let mut draft_warnings = decode_warnings(draft.warnings_json.as_deref());
                if !preserves_canonical
                    && draft.json.is_none()
                    && published_has_scene
                    && !draft_warnings.iter().any(|w| w.message() == SCENE_LOSS_WARNING)
                {
                    draft_warnings.push(ConversionWarning::from_message(SCENE_LOSS_WARNING.into()));
                }
                let draft_has_conversion_loss = !draft_warnings.is_empty()
                    || (draft.json.is_some() && !base.lossless)
                    || (markdown_editor && html_backed_draft && !active.lossless);
                let draft_has_block_only_scene = draft.json.is_some() && active.doc.has_block_only_scene();
                active.warnings.extend(draft_warnings);
                active.warnings.append(&mut base.warnings);
                active.warnings.sort_unstable();
                active.warnings.dedup();
                active.lossless = active.warnings.is_empty();
                let raw_markdown = if markdown_editor && html_backed_draft {
                    crate::doc::render_markdown(&active.doc)?
                } else {
                    draft.markdown
                };
                Ok(PageDocEditorState {
                    title: draft.title,
                    doc: active.doc,
                    conversion_warnings: active.warnings,
                    lossless: active.lossless,
                    revision_count: page.revision_count,
                    draft_generation: generation,
                    has_draft: true,
                    stale_draft: None,
                    editor: page.editor,
                    raw_markdown,
                    block_source: draft.json.is_some() || (markdown_editor && html_backed_draft),
                    draft_has_conversion_loss,
                    published_markdown,
                    markdown_has_scene_loss: published_has_scene || draft_has_block_only_scene,
                    draft_has_block_only_scene,
                    html_source: html_backed_draft,
                    raw_html: html_backed_draft.then_some(draft.html),
                })
            }
            None => {
                let raw_markdown = if markdown_editor && html_backed_page {
                    crate::doc::render_markdown(&base.doc)?
                } else {
                    page.markdown
                };
                Ok(PageDocEditorState {
                    title: page.entity.name,
                    doc: base.doc,
                    conversion_warnings: base.warnings,
                    lossless: base.lossless,
                    revision_count: page.revision_count,
                    draft_generation: generation,
                    has_draft: false,
                    stale_draft: None,
                    editor: page.editor,
                    raw_markdown,
                    block_source: canonical_blocks || (markdown_editor && html_backed_page),
                    draft_has_conversion_loss: markdown_editor && html_backed_page && !base.lossless,
                    published_markdown,
                    markdown_has_scene_loss: published_has_scene,
                    draft_has_block_only_scene: false,
                    html_source: markdown_editor && html_backed_page,
                    raw_html: html_backed_page.then_some(page.html),
                })
            }
        }
    }

    /// Loads a visible published template for insertion, with conversion diagnostics.
    ///
    /// In Markdown mode, a native Markdown template returns its exact source
    /// and no projection. Otherwise the result carries a validated projection
    /// (including an explicit rejection flag if conversion failed).
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let (native, blocks) = repo.editor_template_content(actor, 7, false).await?;
    /// assert!(native.is_none() && blocks.is_some());
    /// # Ok(())
    /// # }
    /// ```
    pub async fn editor_template_content(
        &self,
        actor: &UserContext,
        id: u64,
        markdown_mode: bool,
    ) -> DomainResult<(Option<String>, Option<ConversionResult>)> {
        let mut db = self.pool.begin_snapshot().await?;
        if !self.published_page_visible_on(&mut db, actor, id).await? {
            return Err(DomainError::NotFound);
        }
        let page = self.page_on(&mut db, id).await?;
        if !page.template {
            return Err(DomainError::NotFound);
        }
        let canonical = self.canonical_doc_on(&mut db, &page).await?;
        db.commit().await?;
        if markdown_mode
            && canonical.is_none()
            && page.editor == "markdown"
            && (!page.markdown.is_empty() || page.html.is_empty())
        {
            if page.markdown.len() > crate::markdown::MAX_CONVERSION_BYTES {
                return Ok((
                    None,
                    Some(crate::doc::rejected(
                        "Template Markdown exceeds the conversion byte limit.",
                    )),
                ));
            }
            return Ok((Some(page.markdown), None));
        }
        let projection = canonical
            .map(|doc| {
                let mut projection = lossless_projection(doc);
                if markdown_mode && projection.doc.has_block_only_scene() {
                    projection.lossless = false;
                    projection.warnings.push(ConversionWarning::from_message(
                        "Template drawings contain scene data that Markdown cannot represent.".into(),
                    ));
                }
                projection
            })
            .unwrap_or_else(|| legacy_projection(&page.html, &page.markdown));
        Ok((None, Some(projection)))
    }

    /// Checks whether a viewer-visible page's projection comes from canonical blocks.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let is_blocks = repo.has_canonical_page_doc(viewer, 7).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn has_canonical_page_doc(&self, viewer: &UserContext, id: u64) -> DomainResult<bool> {
        let mut db = self.pool.begin_snapshot().await?;
        self.require_graph_page_on(&mut db, viewer, id).await?;
        let page = self.page_on(&mut db, id).await?;
        let blocks = self.canonical_doc_on(&mut db, &page).await?.is_some();
        db.commit().await?;
        Ok(blocks)
    }

    /// Loads raw Markdown and raw HTML for the caller's stale private draft, if present.
    ///
    /// Canonical block drafts return `(None, None)` because their validated `Doc` already
    /// carries the exact source (including any embedded drawing scene).
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let sources = repo.load_stale_draft_sources(actor, 7).await?;
    /// let _ = sources;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn load_stale_draft_sources(
        &self,
        actor: &UserContext,
        page_id: u64,
    ) -> DomainResult<Option<(Option<String>, Option<String>)>> {
        let mut db = self.pool.begin_snapshot().await?;
        let (actor, page) = self.block_editor_on(&mut db, actor, page_id).await?;
        let private = self.private_doc_on(&mut db, &actor, &page).await?;
        let latest_version = if private.is_some() && !page.draft {
            self.latest_version_on(&mut db, page_id).await?
        } else {
            None
        };
        db.commit().await?;
        let Some(draft) = private.filter(|d| d.is_stale(&page, latest_version)) else {
            return Ok(None);
        };
        if draft.has_doc() {
            Ok(Some((None, None)))
        } else if !draft.markdown.is_empty() {
            Ok(Some((Some(draft.markdown), None)))
        } else if !draft.html.is_empty() {
            Ok(Some((None, Some(draft.html))))
        } else {
            Ok(Some((None, None)))
        }
    }

    /// Rewrites `old` to `new` across canonical page documents, revision documents, and
    /// private block drafts inside an active database transaction, keeping projections and
    /// `doc_source_hash` consistent. Fails closed if any active canonical document cannot
    /// be decoded or rewritten losslessly.
    ///
    /// Returns `(pages_updated, revisions_updated)`.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, tx: &mut oxshelf_core::db::DbConn) -> oxshelf_core::DomainResult<()> {
    /// let (pages, revisions) = repo.rewrite_canonical_docs_urls_on(tx, "https://old.example", "https://new.example").await?;
    /// let _ = (pages, revisions);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn rewrite_canonical_docs_urls_on(
        &self,
        db: &mut DbConn,
        old: &str,
        new: &str,
    ) -> DomainResult<(u64, u64)> {
        if old == new || old.is_empty() {
            return Ok((0, 0));
        }
        let replace = |value: &str| value.contains(old).then(|| value.replace(old, new));
        let ext_table = self.table("oxshelf_page_extensions");
        let page_table = self.table("entity_page_data");
        type PageDocRewriteRow = (u64, String, Option<u32>, Option<String>, String, String, String);
        let page_rows: Vec<PageDocRewriteRow> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT e.page_id, e.doc, e.doc_schema_version, e.doc_source_hash,
                        p.html, p.markdown, p.text
                 FROM {ext_table} e
                 JOIN {page_table} p ON p.page_id = e.page_id
                 WHERE e.doc IS NOT NULL"
        )))
        .fetch_all(&mut *db)
        .await?;
        let mut pages_updated = 0u64;
        for (page_id, raw_doc, schema_ver, stored_hash, html, markdown, text) in page_rows {
            let active = stored_hash
                .as_deref()
                .is_some_and(|h| h == doc::source_hash(&html, &markdown));
            if active {
                let parsed = schema_ver.and_then(|v| read_doc(v, &raw_doc));
                let Some(doc) = parsed else {
                    if html.contains(old)
                        || markdown.contains(old)
                        || text.contains(old)
                        || raw_doc.contains(old)
                    {
                        return Err(DomainError::Invalid(
                            "canonical page document could not be decoded for lossless URL migration",
                        ));
                    }
                    continue;
                };
                match doc::rewrite_doc_urls(&doc, replace, replace) {
                    Ok(Some(updated)) => {
                        let proj = Projection::new(&updated)?;
                        crate::db::query(AssertSqlSafe(format!(
                            "UPDATE {page_table} SET html=?,text=?,markdown=? WHERE page_id=?"
                        )))
                        .bind(&proj.html)
                        .bind(&proj.text)
                        .bind(&proj.markdown)
                        .bind(page_id)
                        .execute(&mut *db)
                        .await?;
                        crate::db::query(AssertSqlSafe(format!(
                            "UPDATE {ext_table} SET doc=?,doc_schema_version=?,doc_source_hash=? WHERE page_id=?"
                        )))
                        .bind(&proj.json)
                        .bind(DOC_SCHEMA_VERSION)
                        .bind(&proj.hash)
                        .bind(page_id)
                        .execute(&mut *db)
                        .await?;
                        pages_updated += 1;
                    }
                    Ok(None) => {}
                    Err(_) => {
                        return Err(DomainError::Invalid(
                            "canonical page document could not be rewritten losslessly during URL migration",
                        ));
                    }
                }
            } else if html.contains(old) || markdown.contains(old) || text.contains(old) {
                // Already non-canonical (stale sidecar): update projections cleanly as plain text.
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {page_table} SET html=?,text=?,markdown=? WHERE page_id=?"
                )))
                .bind(html.replace(old, new))
                .bind(text.replace(old, new))
                .bind(markdown.replace(old, new))
                .bind(page_id)
                .execute(&mut *db)
                .await?;
                pages_updated += 1;
            }
        }

        let rev_docs_table = self.table("oxshelf_revision_docs");
        let rev_table = self.table("page_revisions");
        let rev_rows: Vec<(u32, String, Option<u32>, String, String, String)> =
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT d.revision_id, d.doc, d.doc_schema_version,
                        r.html, r.markdown, r.text
                 FROM {rev_docs_table} d
                 JOIN {rev_table} r ON r.id = d.revision_id
                 WHERE d.doc IS NOT NULL"
            )))
            .fetch_all(&mut *db)
            .await?;
        let mut revisions_updated = 0u64;
        for (revision_id, raw_doc, schema_ver, html, markdown, text) in rev_rows {
            let parsed = schema_ver.and_then(|v| read_doc(v, &raw_doc));
            let Some(doc) = parsed else {
                if html.contains(old) || markdown.contains(old) || text.contains(old) || raw_doc.contains(old)
                {
                    return Err(DomainError::Invalid(
                        "canonical revision document could not be decoded for lossless URL migration",
                    ));
                }
                continue;
            };
            let matches_projection = doc::render_html_for_comparison(&doc)
                .is_ok_and(|rendered| rendered == html)
                && doc::render_markdown(&doc).is_ok_and(|rendered| rendered == markdown);
            if matches_projection {
                match doc::rewrite_doc_urls(&doc, replace, replace) {
                    Ok(Some(updated)) => {
                        let proj = Projection::new(&updated)?;
                        crate::db::query(AssertSqlSafe(format!(
                            "UPDATE {rev_table} SET html=?,text=?,markdown=? WHERE id=?"
                        )))
                        .bind(&proj.html)
                        .bind(&proj.text)
                        .bind(&proj.markdown)
                        .bind(revision_id)
                        .execute(&mut *db)
                        .await?;
                        crate::db::query(AssertSqlSafe(format!(
                            "UPDATE {rev_docs_table} SET doc=?,doc_schema_version=?,updated_at=CURRENT_TIMESTAMP WHERE revision_id=?"
                        )))
                        .bind(&proj.json)
                        .bind(DOC_SCHEMA_VERSION)
                        .bind(revision_id)
                        .execute(&mut *db)
                        .await?;
                        revisions_updated += 1;
                    }
                    Ok(None) => {}
                    Err(_) => {
                        return Err(DomainError::Invalid(
                            "canonical revision document could not be rewritten losslessly during URL migration",
                        ));
                    }
                }
            } else if html.contains(old) || markdown.contains(old) || text.contains(old) {
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {rev_table} SET html=?,text=?,markdown=? WHERE id=?"
                )))
                .bind(html.replace(old, new))
                .bind(text.replace(old, new))
                .bind(markdown.replace(old, new))
                .bind(revision_id)
                .execute(&mut *db)
                .await?;
                revisions_updated += 1;
            }
        }
        Ok((pages_updated, revisions_updated))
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
        if let Some(name) = input.name.as_deref() {
            validate_name(name)?;
        }
        let doc = doc::validate(&input.doc)?;
        let mut projection = Projection::new(&doc)?;

        // Compute conversion warnings from any legacy private draft or non-canonical
        // base page outside the domain lock so lossy block autosaves always carry
        // their warnings even if the author later switches back to Markdown mode.
        let (preflight_legacy, preflight_base) = {
            let mut db = self.pool.begin_snapshot().await?;
            let (snap_actor, snap_page) = self.block_editor_on(&mut db, actor, page_id).await?;
            let private = self.private_doc_on(&mut db, &snap_actor, &snap_page).await?;
            let canonical = self.canonical_row_on(&mut db, page_id).await?;
            db.commit().await?;
            let legacy_draft = private
                .as_ref()
                .filter(|draft| draft.json.is_none())
                .map(|draft| {
                    let warnings = legacy_projection(&draft.html, &draft.markdown).warnings;
                    (
                        draft.revision_id,
                        draft.html.clone(),
                        draft.markdown.clone(),
                        warnings,
                    )
                });
            let base_warnings = if read_canonical(canonical, &snap_page).is_none() {
                let warnings = legacy_projection(&snap_page.html, &snap_page.markdown).warnings;
                Some((snap_page.html, snap_page.markdown, warnings))
            } else {
                None
            };
            (legacy_draft, base_warnings)
        };

        let mut tx = self.begin_domain().await?;
        let (actor, mut page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        self.require_mirror_editable(&mut tx, page.entity.key).await?;
        let private = self.private_doc_on(&mut tx, &actor, &page).await?;
        let latest_version = if private.is_some() && !page.draft {
            self.latest_version_on(&mut tx, page_id).await?
        } else {
            None
        };
        let actor_high_water = self
            .actor_draft_generation_on(&mut tx, page_id, actor.id())
            .await?;
        if let Some(draft) = private.as_ref().filter(|d| d.is_stale(&page, latest_version)) {
            return Err(DomainError::StaleDraftConflict {
                base_revision: draft.base_revision,
                current_revision: page.revision_count,
                draft_generation: draft.generation().max(actor_high_water),
            });
        }
        check_revision_count(Some(expected_revision), &page)?;
        let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
        let current = effective_generation(&page, private.as_ref(), high_water, actor_high_water);
        check_generation(input.expected_draft_generation, current)?;
        let generation = self
            .advance_draft_generation(
                &mut tx,
                page_id,
                actor.id(),
                high_water,
                actor_high_water,
                current,
            )
            .await?;

        let draft_title = input
            .name
            .as_deref()
            .map(str::trim)
            .or_else(|| private.as_ref().map(|d| d.title.as_str()))
            .unwrap_or(&page.entity.name)
            .to_owned();
        let mut combined_warnings = match private.as_ref() {
            Some(draft) if draft.json.is_some() => decode_warnings(draft.warnings_json.as_deref()),
            Some(draft) => {
                let mut warnings = decode_warnings(draft.warnings_json.as_deref());
                let converted = match &preflight_legacy {
                    Some((rid, html, md, cached))
                        if *rid == draft.revision_id && html == &draft.html && md == &draft.markdown =>
                    {
                        cached.clone()
                    }
                    _ => legacy_projection(&draft.html, &draft.markdown).warnings,
                };
                warnings.extend(converted);
                warnings
            }
            None => Vec::new(),
        };
        let canonical = self.canonical_doc_on(&mut tx, &page).await?;
        if canonical.is_none() {
            let base_warnings = match &preflight_base {
                Some((html, md, cached)) if html == &page.html && md == &page.markdown => cached.clone(),
                _ => legacy_projection(&page.html, &page.markdown).warnings,
            };
            combined_warnings.extend(base_warnings);
        } else if private
            .as_ref()
            .is_some_and(|draft| draft.json.is_none() && !preserves_canonical_doc(draft, &page, true))
            && canonical.as_ref().is_some_and(Doc::has_block_only_scene)
        {
            combined_warnings.push(ConversionWarning::from_message(SCENE_LOSS_WARNING.into()));
        }
        combined_warnings.sort_unstable();
        combined_warnings.dedup();
        let preserved_warnings = encode_warnings(&combined_warnings);

        projection.apply(&mut page);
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
            "UPDATE {table} SET name=?,html=?,text=?,markdown=?,revision_number=0,updated_at=CURRENT_TIMESTAMP WHERE id=?"
        )))
        .bind(&draft_title)
        .bind(&page.html)
        .bind(&page.text)
        .bind(&page.markdown)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        self.upsert_revision_doc(
            &mut tx,
            id,
            Some(&projection.json),
            Some(DOC_SCHEMA_VERSION),
            generation,
            Some(page.revision_count),
            false,
            preserved_warnings.as_deref(),
        )
        .await?;
        tx.commit().await?;
        Ok(PageDocDraftSaved {
            draft_generation: generation,
            revision_count: page.revision_count,
            draft_has_conversion_loss: preserved_warnings.is_some(),
        })
    }

    /// Removes only the caller's private autosave revision if its generation
    /// matches `expected_draft_generation`.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let state = repo.load_page_doc_for_edit(actor, 7).await?;
    /// let discarded = repo.discard_page_doc_draft(actor, 7, state.draft_generation).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn discard_page_doc_draft(
        &self,
        actor: &UserContext,
        page_id: u64,
        expected_draft_generation: u64,
    ) -> DomainResult<bool> {
        let mut tx = self.begin_domain().await?;
        let (actor, page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        self.require_mirror_editable(&mut tx, page.entity.key).await?;
        let private = self.private_doc_on(&mut tx, &actor, &page).await?;
        let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
        let actor_high_water = self
            .actor_draft_generation_on(&mut tx, page_id, actor.id())
            .await?;
        let current = effective_generation(&page, private.as_ref(), high_water, actor_high_water);
        check_generation(expected_draft_generation, current)?;
        if private.is_none() {
            tx.commit().await?;
            return Ok(false);
        }
        self.advance_draft_generation(
            &mut tx,
            page_id,
            actor.id(),
            high_water,
            actor_high_water,
            current,
        )
        .await?;
        let removed = self.clear_update_draft(&mut tx, actor.id(), page_id).await?;
        tx.commit().await?;
        Ok(removed)
    }

    /// Atomically rebases the caller's stale private autosave onto the current
    /// published revision when both `expected_revision_count` and
    /// `expected_draft_generation` match.
    ///
    /// Preserves the draft's exact stored representation (canonical block JSON,
    /// raw Markdown, or raw HTML) in place without deleting the durable copy.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let state = repo.load_page_doc_for_edit(actor, 7).await?;
    /// let next_gen = repo.rebase_stale_page_doc_draft(actor, 7, state.revision_count, state.draft_generation).await?;
    /// assert!(next_gen > state.draft_generation);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn rebase_stale_page_doc_draft(
        &self,
        actor: &UserContext,
        page_id: u64,
        expected_revision_count: u32,
        expected_draft_generation: u64,
    ) -> DomainResult<u64> {
        let mut tx = self.begin_domain().await?;
        let (actor, page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        self.require_mirror_editable(&mut tx, page.entity.key).await?;
        let private = self.private_doc_on(&mut tx, &actor, &page).await?;
        let latest_version = if private.is_some() && !page.draft {
            self.latest_version_on(&mut tx, page_id).await?
        } else {
            None
        };
        let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
        let actor_high_water = self
            .actor_draft_generation_on(&mut tx, page_id, actor.id())
            .await?;
        let current = effective_generation(&page, private.as_ref(), high_water, actor_high_water);
        check_revision_count(Some(expected_revision_count), &page)?;
        check_generation(expected_draft_generation, current)?;
        let Some(draft) = private.filter(|d| d.is_stale(&page, latest_version)) else {
            return Err(DomainError::Invalid("no stale private draft to rebase"));
        };
        let generation = self
            .advance_draft_generation(
                &mut tx,
                page_id,
                actor.id(),
                high_water,
                actor_high_water,
                current,
            )
            .await?;
        let revs = self.table("page_revisions");
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {revs} SET updated_at=CURRENT_TIMESTAMP WHERE id=?"
        )))
        .bind(draft.revision_id)
        .execute(&mut *tx)
        .await?;
        let version = draft.json.as_ref().and(draft.version);
        self.upsert_revision_doc(
            &mut tx,
            draft.revision_id,
            draft.json.as_deref(),
            version,
            generation,
            Some(page.revision_count),
            false,
            draft.warnings_json.as_deref(),
        )
        .await?;
        tx.commit().await?;
        Ok(generation)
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
                || {
                    legacy_projection(&base.html, &base.markdown)
                        .doc
                        .semantically_eq(&doc)
                },
                |current| current.semantically_eq(&doc),
            );

        let mut tx = self.begin_domain().await?;
        let (actor, mut page) = self.block_editor_on(&mut tx, actor, page_id).await?;
        self.require_mirror_editable(&mut tx, page.entity.key).await?;
        let private = self.private_doc_on(&mut tx, &actor, &page).await?;
        let latest_version = if private.is_some() && !page.draft {
            self.latest_version_on(&mut tx, page_id).await?
        } else {
            None
        };
        let actor_high_water = self
            .actor_draft_generation_on(&mut tx, page_id, actor.id())
            .await?;
        if let Some(draft) = private.as_ref().filter(|d| d.is_stale(&page, latest_version)) {
            return Err(DomainError::StaleDraftConflict {
                base_revision: draft.base_revision,
                current_revision: page.revision_count,
                draft_generation: draft.generation().max(actor_high_water),
            });
        }
        check_revision_count(Some(input.expected_revision_count), &page)?;
        let high_water = self.draft_high_water_on(&mut tx, page_id).await?;
        let current = effective_generation(&page, private.as_ref(), high_water, actor_high_water);
        check_generation(input.expected_draft_generation, current)?;

        // Legacy no-op detection uses a preflight snapshot to keep conversion
        // out of the domain lock. Never use that comparison for a different source.
        let unchanged_content = unchanged_content
            && base.draft == page.draft
            && base.revision_count == page.revision_count
            && base.html == page.html
            && base.markdown == page.markdown;
        Self::validate_doc_tags(input.tags.as_deref())?;
        let template_changed = input.template.is_some_and(|flag| flag != page.template);
        if template_changed {
            actor.require(Permission::TemplatesManage)?;
        }
        let draft_generation = if page.draft || private.is_some() {
            self.advance_draft_generation(
                &mut tx,
                page_id,
                actor.id(),
                high_water,
                actor_high_water,
                current,
            )
            .await?
        } else {
            actor_high_water
        };
        let summary = input.summary.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let title_unchanged = input
            .name
            .as_deref()
            .is_none_or(|name| name.trim() == page.entity.name);
        if !page.draft
            && unchanged_content
            && title_unchanged
            && summary.is_none()
            && !template_changed
            && input.tags.is_none()
        {
            // No-op edits preserve even legacy markup that conversion cannot represent.
            self.clear_update_draft(&mut tx, actor.id(), page_id).await?;
            tx.commit().await?;
            return Ok(PageDocPublished {
                page,
                draft_generation,
            });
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
            let name = input
                .name
                .as_deref()
                .or_else(|| {
                    initial
                        .then(|| private.as_ref().map(|draft| draft.title.as_str()))
                        .flatten()
                })
                .unwrap_or(&page.entity.name)
                .to_owned();
            self.rename(&mut tx, &mut page.entity, &name).await?;
        }
        let attach = initial || canonical.is_some() || !unchanged_content;
        if attach {
            projection.apply(&mut page);
        }
        if let Some(template) = input.template {
            page.template = template;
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
        self.save_entity_tags(&mut tx, key(page_id), input.tags.as_deref())
            .await?;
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
            self.upsert_revision_doc(
                &mut tx,
                revision,
                Some(&projection.json),
                Some(DOC_SCHEMA_VERSION),
                0,
                Some(page.revision_count),
                false,
                None,
            )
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
        Ok(PageDocPublished {
            page,
            draft_generation,
        })
    }
}

fn read_doc(version: u32, json: &str) -> Option<Doc> {
    (version == DOC_SCHEMA_VERSION)
        .then(|| doc::parse_and_validate(json.as_bytes()).ok())
        .flatten()
}

fn effective_generation(
    page: &Page,
    draft: Option<&PrivateDoc>,
    high_water: u64,
    actor_high_water: u64,
) -> u64 {
    if page.draft {
        high_water.max(actor_high_water)
    } else {
        draft.map_or(actor_high_water, |d| d.generation().max(actor_high_water))
    }
}

fn check_generation(expected: u64, actual: u64) -> DomainResult<()> {
    if expected != actual {
        return Err(DomainError::DraftGenerationConflict { expected, actual });
    }
    Ok(())
}
