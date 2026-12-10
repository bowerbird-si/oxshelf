//! Published page hierarchies, workflow metadata, and permission-checked graph reads.
//!
//! Page parentage is an overlay on BookStack containers. Parent and child
//! share their book and chapter, and legacy lists still render each page
//! once in its original priority order. A closure records page ancestors,
//! including trash that can be restored. The overlay never grants access:
//! every graph read also checks normal BookStack grants on the page, its
//! book, and the complete parent-page chain.
//!
//! Published page writes index wiki references. Run reference regeneration
//! to index wiki syntax already present in an upgraded database. Soft deletion
//! keeps a link's existing target ID for restore. Permanent deletion retains
//! only a tombstone so a reused ID cannot silently become the target.
//!
//! ```
//! use oxshelf_core::knowledge_graph::parse_wikilinks;
//! assert_eq!(parse_wikilinks("[[Welcome]]").len(), 1);
//! ```

mod hierarchy;
mod metadata;
mod parser;
mod read;
pub(crate) mod wikilinks;

pub use hierarchy::MAX_SUBPAGE_DEPTH;
pub use metadata::{PageExtension, WorkflowStatus, validate_frontmatter};
pub use parser::{WikiLink, parse_wikilinks, wikilink_spans};
pub(crate) use parser::{is_graph_wikilink, valid_doc_wikilink, wikilink_spans_with_limit};
pub use read::{HoverPreview, KnowledgeGraph};
pub use wikilinks::WikiLinkState;
