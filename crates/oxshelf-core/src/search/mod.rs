//! BookStack-compatible search indexing, options, ranking and result previews.
//!
//! ```
//! use oxshelf_core::search::SearchOptions;
//! assert_eq!(SearchOptions::parse("wiki {type:page}", false).counts(), [1, 0, 0, 1]);
//! ```

mod index;
mod options;
mod query;

pub use index::SearchIndex;
pub use options::SearchOptions;
pub(crate) use query::escape_html_into;
pub use query::{SearchPage, SearchResult, SearchResultsFormatter, SearchRunner, SearchScope, SearchTag};
