//! Phase 1 document authority. Documents are validated before they can be rendered.
//!
//! ```
//! let doc = oxshelf_core::doc::parse_and_validate(br#"{"type":"doc"}"#)?;
//! assert_eq!(oxshelf_core::doc::render_plain_text(&doc), "");
//! # Ok::<(), oxshelf_core::doc::DocValidationError>(())
//! ```

mod convert;
mod dom;
mod render;
mod schema;
mod validate;
pub(crate) use crate::revisions::block_doc as storage;
pub(crate) use convert::rejected;
pub(crate) use dom::html_equivalent;

pub use convert::{ConversionResult, ConversionWarning, from_html, from_markdown};
pub use render::{render_html, render_markdown, render_plain_text, source_hash};
pub use schema::Doc;
pub use storage::{
    PageDocDraftInput, PageDocDraftSaved, PageDocEditorState, PageDocPublishInput, PageDocPublished,
    StalePageDocDraft,
};
pub use validate::{DocValidationError, parse_and_validate, validate};

/// Persisted ProseMirror schema version.
///
/// ```
/// assert_eq!(oxshelf_core::doc::DOC_SCHEMA_VERSION, 1);
/// ```
pub const DOC_SCHEMA_VERSION: u32 = 1;
