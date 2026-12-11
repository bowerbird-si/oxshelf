//! BookStack-compatible search indexing, options, ranking, opt-in hybrid RRF, and near-duplicate detection.
//!
//! ```
//! use oxshelf_core::search::SearchOptions;
//! assert_eq!(SearchOptions::parse("wiki {type:page}", false).counts(), [1, 0, 0, 1]);
//! ```

mod duplicates;
mod embeddings;
mod index;
mod options;
mod query;

pub use duplicates::{
    DuplicateDetector, DuplicateOptions, DuplicatePageSummary, DuplicatePair, DuplicateReport,
};
pub use embeddings::{
    EmbedFuture, EmbedPageOutcome, EmbeddingError, EmbeddingIndex, EmbeddingIndexHook, EmbeddingProvider,
    HttpEmbeddingProvider, MAX_CHUNK_CHARS, MAX_CHUNKS_PER_PAGE, MAX_EMBEDDINGS_RESPONSE_BYTES, PageChunk,
    ReindexSummary, chunk_page_html, cosine_similarity, l2_norm, page_content_hash,
};
pub(crate) use embeddings::{sync_pgvector_from_portable, sync_pgvector_from_portable_on};
pub use index::SearchIndex;
pub use options::SearchOptions;
pub use query::{
    FusedHit, RRF_K, SearchPage, SearchResult, SearchResultsFormatter, SearchRunner, SearchScope, SearchTag,
    VectorHit, fuse_rrf,
};
