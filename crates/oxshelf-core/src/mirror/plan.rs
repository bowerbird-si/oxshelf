//! Database-independent diff and reporting for mirrored pages and chapters.
//!
//! ~~~
//! use oxshelf_core::mirror::plan::{EntityId, Live};
//! assert_eq!(Live::default().entities.len(), 0);
//! assert_eq!(EntityId::New(0).to_string(), "new-1");
//! ~~~

use super::{
    hierarchy::{Item, Kind, Tree, dirname},
    matching::{self, Record},
    render::{
        self, BaseUrls, LinkIssue, LinkReport, RenderError, SANITIZER_MAX_BYTES, SANITIZER_MAX_NODES, Target,
        grouped,
    },
    scan::{FolderIndex, MAX_REPORT_ITEMS, SkipReason, display_path},
};
use crate::{collaboration::Tag, knowledge_graph::WorkflowStatus};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, fmt};

/// The complete source snapshot used to build a plan.
///
/// ~~~
/// use oxshelf_core::mirror::{hierarchy::Tree, plan::Desired, render::BaseUrls, scan::FolderIndex};
/// let (index, tree, bases) = (FolderIndex::default(), Tree::default(), BaseUrls::default());
/// let desired = Desired::new(&index, &tree, &bases);
/// ~~~
#[derive(Clone, Copy)]
pub struct Desired<'a> {
    index: &'a FolderIndex,
    tree: &'a Tree,
    bases: &'a BaseUrls,
}

impl<'a> Desired<'a> {
    /// Pairs a prepared tree with its index and validated base URLs.
    ///
    /// ~~~
    /// use oxshelf_core::mirror::{hierarchy::Tree, plan::Desired, render::BaseUrls, scan::FolderIndex};
    /// let (index, tree, bases) = (FolderIndex::default(), Tree::default(), BaseUrls::default());
    /// let desired = Desired::new(&index, &tree, &bases);
    /// ~~~
    pub fn new(index: &'a FolderIndex, tree: &'a Tree, bases: &'a BaseUrls) -> Self {
        Self { index, tree, bases }
    }
}

/// A real wiki ID or the symbol for a planned insertion.
///
/// ~~~
/// use oxshelf_core::mirror::plan::EntityId;
/// assert_eq!(EntityId::New(0).to_string(), "new-1");
/// ~~~
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum EntityId {
    /// A persisted entity ID in the namespace of the associated entity kind.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::EntityId::Existing(42);
    /// ~~~
    Existing(u64),
    /// A symbolic ID derived from the entity's zero-based index in the desired tree.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::EntityId::New(0);
    /// ~~~
    New(usize),
}

impl fmt::Display for EntityId {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Existing(id) => write!(out, "{id}"),
            Self::New(index) => write!(out, "new-{}", index.saturating_add(1)),
        }
    }
}

/// Portable book and page placement.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::Placement) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Placement {
    /// Target book ID.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Placement) {
    /// let _ = &value.book;
    /// # }
    /// ~~~
    pub book: u64,
    /// Owning chapter, when within one.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Placement) {
    /// let _ = &value.chapter;
    /// # }
    /// ~~~
    pub chapter: Option<EntityId>,
    /// Parent page, when nested under a page.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Placement) {
    /// let _ = &value.parent;
    /// # }
    /// ~~~
    pub parent: Option<EntityId>,
    /// Zero-based position in its container.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Placement) {
    /// let _ = &value.priority;
    /// # }
    /// ~~~
    pub priority: u32,
}

/// Values loaded from live rows or proposed by a plan.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::Fields) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fields {
    /// Page or chapter name.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Fields) {
    /// let _ = &value.name;
    /// # }
    /// ~~~
    pub name: String,
    /// Chapter description, empty for pages.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Fields) {
    /// let _ = &value.description;
    /// # }
    /// ~~~
    pub description: String,
    /// Page HTML, empty for chapters.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Fields) {
    /// let _ = &value.html;
    /// # }
    /// ~~~
    pub html: String,
    /// Page tags in write order.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Fields) {
    /// let _ = &value.tags;
    /// # }
    /// ~~~
    pub tags: Vec<Tag>,
    /// Current page workflow status.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Fields) {
    /// let _ = &value.status;
    /// # }
    /// ~~~
    pub status: Option<WorkflowStatus>,
    /// Stored JSON object, using an empty object for absent metadata.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Fields) {
    /// let _ = &value.front_matter;
    /// # }
    /// ~~~
    pub front_matter: Value,
    /// Book, chapter, parent and priority.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Fields) {
    /// let _ = &value.placement;
    /// # }
    /// ~~~
    pub placement: Placement,
    /// Persisted source-note URL.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Fields) {
    /// let _ = &value.source_url;
    /// # }
    /// ~~~
    pub source_url: Option<String>,
}

/// A current entity and its previous mirror record.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::LiveEntity) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Clone, Debug, PartialEq)]
pub struct LiveEntity {
    /// Last successful record.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::LiveEntity) {
    /// let _ = &value.record;
    /// # }
    /// ~~~
    pub record: Record,
    /// Current values from the wiki.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::LiveEntity) {
    /// let _ = &value.fields;
    /// # }
    /// ~~~
    pub fields: Fields,
    /// Whether the entity has its own entity permissions.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::LiveEntity) {
    /// let _ = &value.restricted;
    /// # }
    /// ~~~
    pub restricted: bool,
}

/// The existing book and its mirrored entities.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::Live) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Live {
    /// ID of the target book.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Live) {
    /// let _ = &value.book;
    /// # }
    /// ~~~
    pub book: u64,
    /// Current mirrored chapters and pages.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Live) {
    /// let _ = &value.entities;
    /// # }
    /// ~~~
    pub entities: Vec<LiveEntity>,
}

/// One differing persisted field.
///
/// ~~~
/// use oxshelf_core::mirror::plan::Field;
/// assert_ne!(Field::Name, Field::SourcePath);
/// ~~~
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Field {
    /// Display name.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Name;
    /// ~~~
    Name,
    /// Chapter description.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Description;
    /// ~~~
    Description,
    /// Page HTML.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Html;
    /// ~~~
    Html,
    /// Page tags.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Tags;
    /// ~~~
    Tags,
    /// Workflow status.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Status;
    /// ~~~
    Status,
    /// JSON front matter.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::FrontMatter;
    /// ~~~
    FrontMatter,
    /// Owning book.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Book;
    /// ~~~
    Book,
    /// Owning chapter.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Chapter;
    /// ~~~
    Chapter,
    /// Parent page.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Parent;
    /// ~~~
    Parent,
    /// Position within the container.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Priority;
    /// ~~~
    Priority,
    /// Namespaced mirror record identity.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::Identity;
    /// ~~~
    Identity,
    /// Mirror record source path.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::SourcePath;
    /// ~~~
    SourcePath,
    /// Mirror record source URL.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::SourceUrl;
    /// ~~~
    SourceUrl,
    /// Mirror record source digest.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Field::SourceHash;
    /// ~~~
    SourceHash,
}

impl Field {
    fn placement(self) -> bool {
        matches!(self, Self::Book | Self::Chapter | Self::Parent | Self::Priority)
    }
}

/// The action proposed for an entity present in the desired tree.
///
/// ~~~
/// use oxshelf_core::mirror::plan::Action;
/// assert_ne!(Action::Create, Action::Unchanged);
/// ~~~
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Action {
    /// Insert a chapter or page.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Action::Create;
    /// ~~~
    Create,
    /// Write exactly these fields, which may include placement changes.
    ///
    /// ~~~
    /// use oxshelf_core::mirror::plan::{Action, Field};
    /// let _ = Action::Update(vec![Field::Name]);
    /// ~~~
    Update(Vec<Field>),
    /// Write only the listed placement fields.
    ///
    /// ~~~
    /// use oxshelf_core::mirror::plan::{Action, Field};
    /// let _ = Action::Move(vec![Field::Priority]);
    /// ~~~
    Move(Vec<Field>),
    /// Leave the existing entity and record untouched.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::Action::Unchanged;
    /// ~~~
    Unchanged,
}

/// Desired mirror record values.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::Source) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Debug)]
pub struct Source {
    /// Namespaced identity.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Source) {
    /// let _ = &value.identity;
    /// # }
    /// ~~~
    pub identity: String,
    /// Chapter or page.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Source) {
    /// let _ = &value.kind;
    /// # }
    /// ~~~
    pub kind: Kind,
    /// Relative path of the Markdown source or generated directory.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Source) {
    /// let _ = &value.source_path;
    /// # }
    /// ~~~
    pub source_path: String,
    /// SHA-256 of source bytes for Markdown pages.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Source) {
    /// let _ = &value.source_hash;
    /// # }
    /// ~~~
    pub source_hash: Option<[u8; 32]>,
}

/// A desired entity and its action.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::Entry) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Debug)]
pub struct Entry {
    /// Existing ID or symbol for a new ID.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Entry) {
    /// let _ = &value.entity;
    /// # }
    /// ~~~
    pub entity: EntityId,
    /// Action for the desired entity.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Entry) {
    /// let _ = &value.action;
    /// # }
    /// ~~~
    pub action: Action,
    /// Desired record metadata.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Entry) {
    /// let _ = &value.record;
    /// # }
    /// ~~~
    pub record: Source,
    /// Desired live values including rewritten HTML.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Entry) {
    /// let _ = &value.fields;
    /// # }
    /// ~~~
    pub fields: Fields,
}

/// An entity absent from the source tree after matching.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::Removal) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Clone, Debug, Serialize)]
pub struct Removal {
    /// Chapter or page.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Removal) {
    /// let _ = &value.kind;
    /// # }
    /// ~~~
    pub kind: Kind,
    /// Existing wiki ID.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Removal) {
    /// let _ = &value.id;
    /// # }
    /// ~~~
    pub id: u64,
    /// Previously recorded source path.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Removal) {
    /// let _ = &value.source_path;
    /// # }
    /// ~~~
    pub source_path: String,
    /// Whether the entity has its own entity permissions.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Removal) {
    /// let _ = &value.restricted;
    /// # }
    /// ~~~
    pub restricted: bool,
}

/// Actions, desired values, and diagnostics for one run.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::Plan) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Debug)]
pub struct Plan {
    /// Desired entries in parent-before-child tree order.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Plan) {
    /// let _ = &value.entries;
    /// # }
    /// ~~~
    pub entries: Vec<Entry>,
    /// Entities to remove after retained descendants are moved.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Plan) {
    /// let _ = &value.removals;
    /// # }
    /// ~~~
    pub removals: Vec<Removal>,
    /// Summary and diagnostics for this plan.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Plan) {
    /// let _ = &value.report;
    /// # }
    /// ~~~
    pub report: Report,
}

/// Number of entities affected by each kind of action.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::Counts) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Debug, Default, Serialize)]
pub struct Counts {
    /// Entities to insert.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Counts) {
    /// let _ = &value.created;
    /// # }
    /// ~~~
    pub created: usize,
    /// Entities with content, metadata or record changes.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Counts) {
    /// let _ = &value.updated;
    /// # }
    /// ~~~
    pub updated: usize,
    /// Entities with placement changes, including any also counted as updated.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Counts) {
    /// let _ = &value.moved;
    /// # }
    /// ~~~
    pub moved: usize,
    /// Entities to remove.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Counts) {
    /// let _ = &value.removed;
    /// # }
    /// ~~~
    pub removed: usize,
    /// Entities that need no writes.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Counts) {
    /// let _ = &value.unchanged;
    /// # }
    /// ~~~
    pub unchanged: usize,
}

/// Details of a Markdown page left out because it exceeded the HTML sanitizer limits.
///
/// ~~~
/// # fn example(page: &oxshelf_core::mirror::plan::OversizedPage) {
/// let _ = (&page.path, page.bytes, page.byte_limit, page.nodes, page.node_limit, page.limit);
/// # }
/// ~~~
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[non_exhaustive]
pub struct OversizedPage {
    /// Relative source path of the skipped Markdown page.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::OversizedPage) {
    /// let _ = &value.path;
    /// # }
    /// ~~~
    pub path: String,
    /// Measured HTML byte length passed to the sanitizer.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::OversizedPage) {
    /// let _ = value.bytes;
    /// # }
    /// ~~~
    pub bytes: usize,
    /// Maximum HTML byte limit enforced by the sanitizer.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::OversizedPage) {
    /// let _ = value.byte_limit;
    /// # }
    /// ~~~
    pub byte_limit: usize,
    /// Approximate number of HTML nodes in the sanitizer input.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::OversizedPage) {
    /// let _ = value.nodes;
    /// # }
    /// ~~~
    pub nodes: usize,
    /// Maximum HTML node limit enforced by the sanitizer.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::OversizedPage) {
    /// let _ = value.node_limit;
    /// # }
    /// ~~~
    pub node_limit: usize,
    /// Which sanitizer limit was exceeded (`"bytes"`, `"nodes"`, `"bytes-and-nodes"`, or `"other"`).
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::OversizedPage) {
    /// let _ = value.limit;
    /// # }
    /// ~~~
    pub limit: &'static str,
}

impl OversizedPage {
    pub(super) fn from_measured(path: String, bytes: usize, nodes: usize) -> Self {
        let over_bytes = bytes > SANITIZER_MAX_BYTES;
        let over_nodes = nodes > SANITIZER_MAX_NODES;
        let limit = match (over_bytes, over_nodes) {
            (true, true) => "bytes-and-nodes",
            (true, false) => "bytes",
            (false, true) => "nodes",
            (false, false) => "other",
        };
        Self {
            path,
            bytes,
            byte_limit: SANITIZER_MAX_BYTES,
            nodes,
            node_limit: SANITIZER_MAX_NODES,
            limit,
        }
    }

    pub(super) fn from_html_limit(path: String, byte_limit: usize) -> Self {
        Self {
            path,
            bytes: byte_limit.saturating_add(1),
            byte_limit,
            nodes: 0,
            node_limit: SANITIZER_MAX_NODES,
            limit: "bytes",
        }
    }
}

impl fmt::Display for OversizedPage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let extra = if self.limit == "other" {
            "; another sanitizer limit, such as nesting depth, was reached"
        } else {
            ""
        };
        write!(
            out,
            "too large for the HTML sanitizer: {} bytes (limit {}) and about {} HTML nodes (limit {}){extra}",
            grouped(self.bytes),
            grouped(self.byte_limit),
            grouped(self.nodes),
            grouped(self.node_limit),
        )
    }
}

/// One warning retained in the report.
///
/// ~~~
/// # fn example(warning: &oxshelf_core::mirror::plan::Warning) {
/// let _ = serde_json::to_string(warning);
/// # }
/// ~~~
#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Warning {
    /// The scanner skipped this path for the given reason.
    ///
    /// ~~~
    /// use oxshelf_core::mirror::{plan::Warning, scan::SkipReason};
    /// let _ = Warning::Skipped("hidden".into(), SkipReason::Hidden);
    /// ~~~
    Skipped(String, SkipReason),
    /// A Markdown page exceeded the HTML sanitizer limits and was skipped via `--skip-oversized`.
    ///
    /// ~~~
    /// # fn example(page: oxshelf_core::mirror::plan::OversizedPage) {
    /// let _ = oxshelf_core::mirror::plan::Warning::Oversized(page);
    /// # }
    /// ~~~
    Oversized(OversizedPage),
    /// A front matter status value was unrecognized and retained as metadata.
    ///
    /// ~~~
    /// use oxshelf_core::mirror::plan::Warning;
    /// let _ = Warning::UnknownStatus("a.md".into(), serde_json::json!("unlisted"));
    /// ~~~
    UnknownStatus(String, Value),
    /// A query was stripped while converting a relative link to a wiki link.
    ///
    /// ~~~
    /// # fn example(link: oxshelf_core::mirror::render::LinkIssue) {
    /// let _ = oxshelf_core::mirror::plan::Warning::DroppedQuery(link);
    /// # }
    /// ~~~
    DroppedQuery(LinkIssue),
}

#[derive(Debug, Serialize)]
pub(crate) struct PreviewEntry {
    id: String,
    kind: Kind,
    source_path: String,
    action: &'static str,
}

impl Plan {
    pub(crate) fn describe_preview(&mut self) {
        self.report
            .changes
            .extend(self.entries.iter().filter_map(|entry| {
                let action = match entry.action {
                    Action::Create => "create",
                    Action::Update(_) => "update",
                    Action::Move(_) => "move",
                    Action::Unchanged => return None,
                };
                Some(PreviewEntry {
                    id: entry.entity.to_string(),
                    kind: entry.record.kind,
                    source_path: entry.record.source_path.clone(),
                    action,
                })
            }));
        self.report
            .changes
            .extend(self.removals.iter().map(|removal| PreviewEntry {
                id: removal.id.to_string(),
                kind: removal.kind,
                source_path: removal.source_path.clone(),
                action: "remove",
            }));
    }
}

/// Stable text and JSON summary of the planned run.
///
/// ~~~
/// # fn example(value: &oxshelf_core::mirror::plan::Report) {
/// let _ = value;
/// # }
/// ~~~
#[derive(Debug, Default, Serialize)]
pub struct Report {
    #[serde(skip)]
    pub(crate) claimed: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) changes: Vec<PreviewEntry>,
    /// Page actions.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Report) {
    /// let _ = &value.pages;
    /// # }
    /// ~~~
    pub pages: Counts,
    /// Chapter actions.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Report) {
    /// let _ = &value.chapters;
    /// # }
    /// ~~~
    pub chapters: Counts,
    /// Links rewritten to wiki pages or chapters.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Report) {
    /// let _ = &value.page_links;
    /// # }
    /// ~~~
    pub page_links: usize,
    /// Links rewritten to file or image base URLs.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Report) {
    /// let _ = &value.file_links;
    /// # }
    /// ~~~
    pub file_links: usize,
    /// Unresolved link and fragment examples.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Report) {
    /// let _ = &value.unresolved;
    /// # }
    /// ~~~
    pub unresolved: Vec<LinkIssue>,
    /// Number of additional unresolved diagnostics.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Report) {
    /// let _ = &value.unresolved_omitted;
    /// # }
    /// ~~~
    pub unresolved_omitted: usize,
    /// Warning examples.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Report) {
    /// let _ = &value.warnings;
    /// # }
    /// ~~~
    pub warnings: Vec<Warning>,
    /// Number of additional warnings.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::plan::Report) {
    /// let _ = &value.warnings_omitted;
    /// # }
    /// ~~~
    pub warnings_omitted: usize,
}

impl fmt::Display for Report {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (label, counts) in [("Pages", &self.pages), ("Chapters", &self.chapters)] {
            writeln!(
                out,
                "{label}: {} created, {} updated, {} moved, {} removed, {} unchanged",
                counts.created, counts.updated, counts.moved, counts.removed, counts.unchanged
            )?;
        }
        for entry in &self.changes {
            writeln!(
                out,
                "  {} {:?} {:?} ({})",
                entry.action, entry.kind, entry.source_path, entry.id
            )?;
        }
        writeln!(
            out,
            "Links: {} to the wiki, {} to file URLs",
            self.page_links, self.file_links
        )?;
        writeln!(
            out,
            "Unresolved links: {}",
            self.unresolved.len() + self.unresolved_omitted
        )?;
        for issue in &self.unresolved {
            writeln!(out, "  {:?}: {:?} ({:?})", issue.file, issue.link, issue.kind)?;
        }
        if self.unresolved_omitted > 0 {
            writeln!(out, "  {} more", self.unresolved_omitted)?;
        }
        writeln!(out, "Warnings: {}", self.warnings.len() + self.warnings_omitted)?;
        for warning in &self.warnings {
            match warning {
                Warning::Skipped(path, reason) => writeln!(out, "  {path:?}: skipped ({reason:?})")?,
                Warning::Oversized(page) => writeln!(out, "  {:?}: skipped ({page})", page.path)?,
                Warning::UnknownStatus(path, status) => writeln!(out, "  {path:?}: unknown status {status}")?,
                Warning::DroppedQuery(link) => {
                    writeln!(out, "  {:?}: dropped query from {:?}", link.file, link.link)?
                }
            }
        }
        if self.warnings_omitted > 0 {
            writeln!(out, "  {} more", self.warnings_omitted)?;
        }
        Ok(())
    }
}

/// A plan could not be completed safely.
///
/// ~~~
/// use oxshelf_core::mirror::plan::PlanError;
/// assert!(PlanError::Restricted(vec![]).to_string().contains("permissions"));
/// ~~~
#[derive(Debug)]
#[non_exhaustive]
pub enum PlanError {
    /// Removal would discard explicit entity permissions.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::PlanError::Restricted(Vec::new());
    /// ~~~
    Restricted(Vec<Removal>),
    /// One or more pages could not be resolved and purified.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::plan::PlanError::Render(Vec::new());
    /// ~~~
    Render(Vec<RenderError>),
}

impl std::error::Error for PlanError {}

impl fmt::Display for PlanError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Restricted(removals) => {
                write!(out, "removal would discard entity permissions")?;
                for removal in removals {
                    write!(
                        out,
                        "\n  {:?} {:?} ({})",
                        removal.kind, removal.source_path, removal.id
                    )?;
                }
            }
            Self::Render(errors) => {
                for (index, error) in errors.iter().enumerate() {
                    if index != 0 {
                        writeln!(out)?;
                    }
                    write!(out, "{error}")?;
                }
            }
        }
        Ok(())
    }
}

fn action(old: &LiveEntity, record: &Source, next: &Fields) -> Action {
    let a = &old.fields;
    let changes = [
        (Field::Name, a.name != next.name),
        (Field::Description, a.description != next.description),
        (Field::Html, a.html != next.html),
        (Field::Tags, a.tags != next.tags),
        (Field::Status, a.status != next.status),
        (Field::FrontMatter, a.front_matter != next.front_matter),
        (Field::Book, a.placement.book != next.placement.book),
        (Field::Chapter, a.placement.chapter != next.placement.chapter),
        (Field::Parent, a.placement.parent != next.placement.parent),
        (Field::Priority, a.placement.priority != next.placement.priority),
        (Field::Identity, old.record.identity != record.identity),
        (Field::SourcePath, old.record.source_path != record.source_path),
        (Field::SourceUrl, a.source_url != next.source_url),
        (Field::SourceHash, old.record.source_hash != record.source_hash),
    ];
    let changed = changes
        .into_iter()
        .filter_map(|(field, differs)| differs.then_some(field))
        .collect::<Vec<_>>();
    if changed.is_empty() {
        Action::Unchanged
    } else if changed.iter().all(|field| field.placement()) {
        Action::Move(changed)
    } else {
        Action::Update(changed)
    }
}

impl Counts {
    fn record(&mut self, action: &Action) {
        match action {
            Action::Create => self.created += 1,
            Action::Update(changed) => {
                self.updated += 1;
                self.moved += usize::from(changed.iter().any(|field| field.placement()));
            }
            Action::Move(_) => self.moved += 1,
            Action::Unchanged => self.unchanged += 1,
        }
    }
}

impl Report {
    /// Returns whether the report records entity changes or a newly saved mirror claim.
    ///
    /// ~~~
    /// use oxshelf_core::mirror::plan::Report;
    /// assert!(!Report::default().has_changes());
    /// ~~~
    pub fn has_changes(&self) -> bool {
        self.claimed
            || [&self.pages, &self.chapters].iter().any(|counts| {
                counts.created != 0 || counts.updated != 0 || counts.moved != 0 || counts.removed != 0
            })
    }

    fn counts(&mut self, kind: Kind) -> &mut Counts {
        match kind {
            Kind::Chapter => &mut self.chapters,
            Kind::Page => &mut self.pages,
        }
    }

    fn warning(&mut self, warning: Warning) {
        if self.warnings.len() < MAX_REPORT_ITEMS {
            self.warnings.push(warning);
        } else {
            self.warnings_omitted += 1;
        }
    }
}

fn placement(book: u64, item: &Item, entities: &[EntityId]) -> Placement {
    Placement {
        book,
        chapter: item.chapter.and_then(|index| entities.get(index).copied()),
        parent: item.parent.and_then(|index| entities.get(index).copied()),
        priority: item.priority,
    }
}

/// Matches and compares the pure desired state with the live snapshot.
///
/// The URL callback receives the item kind, a real or symbolic ID, and the
/// desired item. The caller supplies URLs for both pages and chapters. The
/// callback can translate symbols to newly allocated IDs when resolving links
/// again during apply.
///
/// ~~~
/// use oxshelf_core::mirror::{hierarchy::Tree, plan::{Desired, Live, build}, render::BaseUrls, scan::FolderIndex};
/// let (index, tree, bases) = (FolderIndex::default(), Tree::default(), BaseUrls::default());
/// let plan = build(Desired::new(&index, &tree, &bases), &Live::default(), false, |_, id, _| format!("/link/{id}"))?;
/// assert!(plan.entries.is_empty());
/// # Ok::<(), oxshelf_core::mirror::plan::PlanError>(())
/// ~~~
pub fn build(
    desired: Desired<'_>,
    live: &Live,
    allow_restricted_removal: bool,
    url: impl Fn(Kind, EntityId, &Item) -> String,
) -> Result<Plan, PlanError> {
    build_with_oversized(desired, live, allow_restricted_removal, &BTreeMap::new(), url)
}

pub(super) fn build_staging(
    desired: Desired<'_>,
    live: &Live,
    allow_restricted_removal: bool,
) -> Result<Plan, PlanError> {
    let Desired { tree, bases, .. } = desired;
    let records = live
        .entities
        .iter()
        .map(|entity| entity.record.clone())
        .collect::<Vec<_>>();
    let assignment = matching::assign(&tree.items, &records);
    let mut removals = assignment
        .removals
        .iter()
        .map(|&i| Removal {
            kind: records[i].kind,
            id: records[i].id,
            source_path: records[i].source_path.clone(),
            restricted: live.entities[i].restricted,
        })
        .collect::<Vec<_>>();
    removals.sort_by(|a, b| a.source_path.cmp(&b.source_path).then_with(|| a.id.cmp(&b.id)));
    if !allow_restricted_removal {
        let restricted = removals
            .iter()
            .filter(|item| item.restricted)
            .cloned()
            .collect::<Vec<_>>();
        if !restricted.is_empty() {
            return Err(PlanError::Restricted(restricted));
        }
    }
    let entities: Vec<_> = assignment
        .existing
        .iter()
        .enumerate()
        .map(|(i, old)| old.map_or(EntityId::New(i), |old| EntityId::Existing(records[old].id)))
        .collect();
    let mut entries = Vec::with_capacity(tree.items.len());
    for (i, item) in tree.items.iter().enumerate() {
        let record = Source {
            identity: item.identity.clone(),
            kind: item.kind,
            source_path: item.source_path.clone(),
            source_hash: item.source_hash,
        };
        let fields = Fields {
            name: item.name.clone(),
            description: if item.kind == Kind::Chapter {
                item.description.clone()
            } else {
                String::new()
            },
            html: String::new(),
            tags: item.tags.clone(),
            status: item.status,
            front_matter: item.front_matter.clone(),
            placement: placement(live.book, item, &entities),
            source_url: if item.source_hash.is_some() {
                bases.source_url(&item.source_path)
            } else {
                None
            },
        };
        let action = assignment.existing[i].map_or(Action::Create, |old| {
            action(&live.entities[old], &record, &fields)
        });
        entries.push(Entry {
            entity: entities[i],
            action,
            record,
            fields,
        });
    }
    Ok(Plan {
        entries,
        removals,
        report: Report::default(),
    })
}

pub(super) fn build_with_oversized(
    desired: Desired<'_>,
    live: &Live,
    allow_restricted_removal: bool,
    oversized: &BTreeMap<String, OversizedPage>,
    url: impl Fn(Kind, EntityId, &Item) -> String,
) -> Result<Plan, PlanError> {
    let Desired { index, tree, bases } = desired;
    let records = live
        .entities
        .iter()
        .map(|entity| entity.record.clone())
        .collect::<Vec<_>>();
    let assignment = matching::assign(&tree.items, &records);
    let mut removals = assignment
        .removals
        .iter()
        .map(|&i| Removal {
            kind: records[i].kind,
            id: records[i].id,
            source_path: records[i].source_path.clone(),
            restricted: live.entities[i].restricted,
        })
        .collect::<Vec<_>>();
    removals.sort_by(|a, b| a.source_path.cmp(&b.source_path).then_with(|| a.id.cmp(&b.id)));
    if !allow_restricted_removal {
        let restricted = removals
            .iter()
            .filter(|item| item.restricted)
            .cloned()
            .collect::<Vec<_>>();
        if !restricted.is_empty() {
            return Err(PlanError::Restricted(restricted));
        }
    }

    let entities: Vec<_> = assignment
        .existing
        .iter()
        .enumerate()
        .map(|(i, old)| old.map_or(EntityId::New(i), |old| EntityId::Existing(records[old].id)))
        .collect();
    let urls: Vec<_> = tree
        .items
        .iter()
        .zip(&entities)
        .map(|(item, &id)| url(item.kind, id, item))
        .collect();
    let resolve = |path: &str| {
        let i = *tree.targets.get(path)?;
        let item = tree.items.get(i)?;
        let url = urls.get(i)?.clone();
        Some(match &item.page {
            Some(page) => Target::page(url, &page.anchors),
            None => Target::chapter(url),
        })
    };

    let mut entries = Vec::new();
    let mut errors = Vec::new();
    let mut report = Report::default();
    let mut links = LinkReport::default();
    for (path, reason) in &index.skipped {
        let displayed = display_path(path);
        if *reason == SkipReason::Oversized
            && let Some(page) = oversized.get(displayed.as_ref())
        {
            report.warning(Warning::Oversized(page.clone()));
        } else {
            report.warning(Warning::Skipped(displayed.into_owned(), *reason));
        }
    }
    for (i, item) in tree.items.iter().enumerate() {
        let html = if let Some(page) = &item.page {
            if let Some(status) = &item.unknown_status {
                report.warning(Warning::UnknownStatus(item.source_path.clone(), status.clone()));
            }
            let folder = if item.source_hash.is_some() {
                dirname(&item.source_path)
            } else {
                item.source_path.as_str()
            };
            match render::rewrite(&item.source_path, folder, page, index, bases, resolve, &mut links) {
                Ok(html) => html,
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            }
        } else {
            String::new()
        };
        let record = Source {
            identity: item.identity.clone(),
            kind: item.kind,
            source_path: item.source_path.clone(),
            source_hash: item.source_hash,
        };
        let fields = Fields {
            name: item.name.clone(),
            description: if item.kind == Kind::Chapter {
                item.description.clone()
            } else {
                String::new()
            },
            html,
            tags: item.tags.clone(),
            status: item.status,
            front_matter: item.front_matter.clone(),
            placement: placement(live.book, item, &entities),
            source_url: if item.source_hash.is_some() {
                bases.source_url(&item.source_path)
            } else {
                None
            },
        };
        let action = assignment.existing[i].map_or(Action::Create, |old| {
            action(&live.entities[old], &record, &fields)
        });
        report.counts(item.kind).record(&action);
        entries.push(Entry {
            entity: entities[i],
            action,
            record,
            fields,
        });
    }
    if !errors.is_empty() {
        return Err(PlanError::Render(errors));
    }
    for removal in &removals {
        report.counts(removal.kind).removed += 1;
    }
    report.page_links = links.page_links;
    report.file_links = links.file_links;
    report.unresolved = links.unresolved;
    report.unresolved_omitted = links.unresolved_omitted;
    for warning in links.queries {
        report.warning(Warning::DroppedQuery(warning));
    }
    report.warnings_omitted += links.queries_omitted;
    Ok(Plan {
        entries,
        removals,
        report,
    })
}

#[cfg(test)]
mod tests {
    use super::super::{hierarchy, scan::MarkdownFile};
    use super::*;

    fn files(path: &str, hash: u8, body: &str) -> FolderIndex {
        let mut index = FolderIndex::default();
        for folder in std::iter::successors(Some(dirname(path)), |folder| Some(dirname(folder)))
            .take_while(|folder| !folder.is_empty())
        {
            index.folders.insert(folder.into());
        }
        index.markdown.insert(
            path.into(),
            MarkdownFile {
                bytes: body.as_bytes().into(),
                hash: [hash; 32],
            },
        );
        index
    }

    fn url(_: Kind, id: EntityId, _: &Item) -> String {
        format!("https://example.test/mount/link/{id}")
    }

    fn snapshot(plan: Plan) -> Live {
        Live {
            book: 7,
            entities: plan
                .entries
                .into_iter()
                .map(|entry| LiveEntity {
                    record: Record {
                        identity: entry.record.identity,
                        kind: entry.record.kind,
                        id: match entry.entity {
                            EntityId::New(i) => i as u64 + 1,
                            EntityId::Existing(id) => id,
                        },
                        source_path: entry.record.source_path,
                        source_hash: entry.record.source_hash,
                    },
                    fields: Fields {
                        placement: Placement {
                            chapter: entry.fields.placement.chapter.map(|id| match id {
                                EntityId::New(i) => EntityId::Existing(i as u64 + 1),
                                id => id,
                            }),
                            parent: entry.fields.placement.parent.map(|id| match id {
                                EntityId::New(i) => EntityId::Existing(i as u64 + 1),
                                id => id,
                            }),
                            ..entry.fields.placement
                        },
                        ..entry.fields
                    },
                    restricted: true,
                })
                .collect(),
        }
    }

    #[test]
    fn compares_exact_fields_and_keeps_restrictions_on_recognized_items() {
        let bases = BaseUrls::default();
        for (old_path, new_path, initial, changed, old_hash, new_hash) in [
            ("one/a.md", "one/a.md", "body", "other body", 1, 2),
            (
                "one/a.md",
                "one/b.md",
                "---\nid: alpha\n---\n# Page",
                "---\nid: alpha\n---\n# Page",
                1,
                1,
            ),
            ("one/a.md", "two/b.md", "# Page\n\nbody", "# Page\n\nbody", 1, 1),
        ] {
            let index = files(old_path, old_hash, initial);
            let tree = hierarchy::build(&index, "id").unwrap();
            let desired = Desired::new(&index, &tree, &bases);
            let live = snapshot(
                build(
                    desired,
                    &Live {
                        book: 7,
                        entities: vec![],
                    },
                    false,
                    url,
                )
                .unwrap(),
            );
            let unchanged = build(desired, &live, false, url).unwrap();
            assert!(
                unchanged
                    .entries
                    .iter()
                    .all(|entry| entry.action == Action::Unchanged)
            );
            let next_index = files(new_path, new_hash, changed);
            let next_tree = hierarchy::build(&next_index, "id").unwrap();
            let plan = build(Desired::new(&next_index, &next_tree, &bases), &live, false, url).unwrap();
            assert!(plan.removals.is_empty());
            let entry = &plan.entries[next_tree.targets[new_path]];
            assert_eq!(entry.entity, EntityId::Existing(2));
            if old_path == new_path {
                assert_eq!(entry.action, Action::Update(vec![Field::Html, Field::SourceHash]));
            } else if old_path.starts_with("one/") && new_path.starts_with("one/") {
                assert_eq!(entry.action, Action::Update(vec![Field::SourcePath]));
            } else {
                assert_eq!(
                    entry.action,
                    Action::Update(vec![Field::Identity, Field::SourcePath])
                );
                assert_eq!(plan.entries[0].entity, EntityId::Existing(1));
            }
        }
    }

    #[test]
    fn fails_closed_on_restricted_page_and_chapter_removal() {
        let index = files("one/a.md", 1, "# Page");
        let tree = hierarchy::build(&index, "id").unwrap();
        let bases = BaseUrls::default();
        let live =
            snapshot(build(Desired::new(&index, &tree, &bases), &Live::default(), false, url).unwrap());
        let index = FolderIndex::default();
        let tree = Tree::default();
        let desired = Desired::new(&index, &tree, &bases);
        let error = build(desired, &live, false, url).unwrap_err();
        assert!(matches!(error, PlanError::Restricted(items) if items.len() == 2));
        let plan = build(desired, &live, true, url).unwrap();
        assert_eq!(plan.report.pages.removed, 1);
        assert_eq!(plan.report.chapters.removed, 1);
    }
}
