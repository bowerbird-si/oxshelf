//! Planning and application for mirroring a local folder of Markdown files into a book.
//!
//! ```no_run
//! let index = oxshelf_core::mirror::scan::scan(std::path::Path::new("manual"))?;
//! # Ok::<(), oxshelf_core::mirror::scan::ScanError>(())
//! ```

pub mod apply;
pub mod front_matter;
pub mod hierarchy;
pub mod matching;
pub mod plan;
pub mod render;
pub mod scan;
pub mod slug;
mod slug_ranges;
pub(crate) mod store;

fn purify(html: &str, allow_batching: bool) -> crate::DomainResult<String> {
    if allow_batching {
        crate::entities::purify_wiki(html)
    } else {
        crate::entities::purify_wiki_once(html)
    }
}
