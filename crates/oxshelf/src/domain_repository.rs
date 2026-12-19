use std::sync::{Arc, atomic::AtomicBool};

use oxshelf_core::{
    config::OxShelfConfig,
    entities::ContentOptions,
    references::ReferenceUpdater,
    repository::Repository,
    search::{EmbeddingIndexHook, SearchIndex},
};

pub(crate) fn configure(
    repo: Repository,
    config: &OxShelfConfig,
    embeddings_enabled: Arc<AtomicBool>,
) -> Repository {
    repo.with_auth_options(config)
        .with_content_options(ContentOptions::from_config(config))
        .with_domain_hook(SearchIndex)
        .with_domain_hook(EmbeddingIndexHook::shared(Arc::clone(&embeddings_enabled)))
        .with_domain_hook(ReferenceUpdater::from_config(config).with_embeddings_enabled(embeddings_enabled))
}
