//! Permission-aware page transclusion and the entity cross-link graph.
//!
//! ```
//! use oxshelf_core::references::PageIncludeParser;
//! assert_eq!(PageIncludeParser::blank("See {{@42#details}}"), "See ");
//! ```

mod includes;
mod links;
mod store;

pub use includes::PageIncludeParser;
pub use links::{CrossLinkParser, CrossLinkTarget};
pub use store::{ReferenceStore, ReferenceUpdater};

pub(crate) use includes::{blank_include_tags, purify_large_source, push_active_include_tags};
pub(crate) use store::{entity_batch, prune_orphans};
