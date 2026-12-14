//! Opt-in semantic page chunking, embedding client, and versioned vector storage.
//!
//! All outbound calls are disabled unless `EMBEDDINGS_PROVIDER` is explicitly enabled and use
//! a dedicated DNS-pinned, redirect-free HTTP transport separate from BookStack's webhook
//! `ALLOWED_SSR_HOSTS` allowlist.

use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use dom_query::{Document, NodeRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::AssertSqlSafe;

use crate::{
    DomainResult,
    config::{EmbeddingsConfig, EmbeddingsProviderKind, MAX_EMBEDDING_DIMENSIONS},
    db::{DbConn, DbKind, DbPool},
    hooks::{DomainHook, EntityEvent, HookFuture},
    jobs::JobQueue,
    models::EntityType,
    references::blank_include_tags,
    repository::Repository,
    schema::TablePrefix,
    ssr::{SsrError, SsrUrlValidator},
};

/// Maximum number of chunks stored per page.
pub const MAX_CHUNKS_PER_PAGE: usize = 64;

/// Maximum plain-text body characters per chunk before splitting.
pub const MAX_CHUNK_CHARS: usize = 2_000;

/// Maximum response payload bytes accepted from an embeddings endpoint (4 MiB).
pub const MAX_EMBEDDINGS_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// One heading-anchored plain-text chunk derived from a published page.
///
/// ```
/// use oxshelf_core::search::chunk_page_html;
/// let chunks = chunk_page_html("Runbook", r#"<h2 id="bkmrk-alerts">Alerts</h2><p>Pager policy.</p>"#, &[]);
/// assert_eq!(chunks.len(), 1);
/// assert_eq!(chunks[0].heading_id, "bkmrk-alerts");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageChunk {
    /// Zero-based sequential chunk index within the page.
    pub chunk_index: u32,
    /// Optional validated HTML anchor ID (`#bkmrk-...` or heading ID) for this section.
    pub heading_id: String,
    /// Plain-text heading label for this section, if any.
    pub heading_text: String,
    /// Bounded plain-text excerpt from this chunk for search snippets.
    pub excerpt: String,
    /// Normalized text sent to the embedding model (includes page title and section heading).
    pub text: String,
}

/// Errors returned while generating or persisting page embeddings.
///
/// Display and Debug messages never contain API keys or raw upstream response bodies.
#[derive(Debug, thiserror::Error)]
pub enum EmbeddingError {
    /// Embeddings are disabled in configuration.
    #[error("Embeddings are disabled (EMBEDDINGS_PROVIDER=none)")]
    Disabled,
    /// Dedicated SSRF-hardened HTTP request failed.
    #[error("Embeddings transport error: {0}")]
    Transport(#[from] SsrError),
    /// Provider returned malformed JSON or mismatched batch structure.
    #[error("Invalid embeddings response: {0}")]
    InvalidResponse(&'static str),
    /// Provider returned a different vector dimension than configured or consistent within batch.
    #[error("Embedding vector dimension mismatch (expected {expected}, got {actual})")]
    DimensionMismatch {
        /// Expected vector length.
        expected: usize,
        /// Actual vector length returned by provider.
        actual: usize,
    },
    /// Provider returned non-finite, empty, oversized, or zero-norm vector values.
    #[error("Invalid embedding vector: {0}")]
    InvalidVector(&'static str),
    /// Underlying database query failed.
    #[error("Embeddings storage error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Boxed future returned by [`EmbeddingProvider::embed_batch`].
pub type EmbedFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, EmbeddingError>> + Send + 'a>>;

/// Pluggable embeddings backend used by background indexing, CLI reindexing, and hybrid search.
///
/// Production deployments construct [`HttpEmbeddingProvider::from_config`]; tests and benchmarks
/// may provide deterministic in-memory implementations.
pub trait EmbeddingProvider: Send + Sync {
    /// Model identifier stored alongside vectors (`oxshelf_page_embeddings.model`).
    fn model(&self) -> &str;

    /// Optional configured vector dimension enforced on every response.
    fn configured_dimensions(&self) -> Option<usize>;

    /// Minimum cosine similarity for a chunk to participate in hybrid semantic ranking.
    fn min_similarity(&self) -> f64 {
        0.25
    }

    /// Generates one embedding vector per input string, preserving input order.
    fn embed_batch<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a>;
}

/// Production HTTP embeddings client supporting OpenAI-compatible and Ollama endpoints.
///
/// Uses a dedicated DNS-pinned [`SsrUrlValidator`] strictly scoped to the configured
/// `EMBEDDINGS_ENDPOINT`, refuses all HTTP redirects so bearer tokens never leave the configured
/// origin, and never widens BookStack's webhook `ALLOWED_SSR_HOSTS` allowlist.
///
/// ```
/// use oxshelf_core::{config::OxShelfConfig, search::HttpEmbeddingProvider};
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
/// assert!(HttpEmbeddingProvider::from_config(config.embeddings()).is_none());
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
pub struct HttpEmbeddingProvider {
    config: EmbeddingsConfig,
    endpoint: String,
    validator: SsrUrlValidator,
}

impl HttpEmbeddingProvider {
    /// Builds an HTTP embeddings client when `config` explicitly enables a provider.
    pub fn from_config(config: &EmbeddingsConfig) -> Option<Self> {
        if !config.is_enabled() {
            return None;
        }
        let url = config.endpoint()?;
        let endpoint = url.as_str().to_owned();
        let mut pattern_url = url.clone();
        pattern_url.set_query(None);
        let validator = SsrUrlValidator::new(pattern_url.as_str(), false);
        Some(Self {
            config: config.clone(),
            endpoint,
            validator,
        })
    }

    async fn embed_batch_inner(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let payload = match self.config.provider() {
            EmbeddingsProviderKind::None => return Err(EmbeddingError::Disabled),
            EmbeddingsProviderKind::OpenAiCompatible => {
                let mut body = serde_json::json!({
                    "model": self.config.model(),
                    "input": inputs,
                });
                if let Some(dims) = self.config.dimensions() {
                    body["dimensions"] = serde_json::json!(dims);
                }
                serde_json::to_vec(&body).map_err(|_| EmbeddingError::InvalidResponse("encode request"))?
            }
            EmbeddingsProviderKind::Ollama => serde_json::to_vec(&serde_json::json!({
                "model": self.config.model(),
                "input": inputs,
            }))
            .map_err(|_| EmbeddingError::InvalidResponse("encode request"))?,
        };
        let auth = self
            .config
            .api_key()
            .map(|secret| format!("Bearer {}", secret.expose()));
        let mut headers = Vec::with_capacity(1);
        if let Some(ref value) = auth {
            headers.push(("Authorization", value.as_str()));
        }
        let raw = self
            .validator
            .post_json_strict(
                &self.endpoint,
                payload,
                &headers,
                MAX_EMBEDDINGS_RESPONSE_BYTES,
                self.config.timeout(),
                !self.config.allow_insecure_http(),
                self.config.allow_internal(),
            )
            .await?;
        let vectors = match self.config.provider() {
            EmbeddingsProviderKind::None => return Err(EmbeddingError::Disabled),
            EmbeddingsProviderKind::OpenAiCompatible => parse_openai_embeddings(&raw, inputs.len())?,
            EmbeddingsProviderKind::Ollama => parse_ollama_embeddings(&raw, inputs.len())?,
        };
        validate_batch_vectors(&vectors, inputs.len(), self.config.dimensions())?;
        Ok(vectors)
    }
}

impl EmbeddingProvider for HttpEmbeddingProvider {
    fn model(&self) -> &str {
        self.config.model()
    }

    fn configured_dimensions(&self) -> Option<usize> {
        self.config.dimensions()
    }

    fn min_similarity(&self) -> f64 {
        self.config.min_similarity()
    }

    fn embed_batch<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a> {
        Box::pin(self.embed_batch_inner(inputs))
    }
}

#[derive(Deserialize)]
struct OpenAiResponse {
    data: Vec<OpenAiItem>,
}

#[derive(Deserialize)]
struct OpenAiItem {
    index: usize,
    embedding: Vec<f64>,
}

fn parse_openai_embeddings(raw: &[u8], expected_len: usize) -> Result<Vec<Vec<f32>>, EmbeddingError> {
    let parsed: OpenAiResponse =
        serde_json::from_slice(raw).map_err(|_| EmbeddingError::InvalidResponse("malformed OpenAI JSON"))?;
    if parsed.data.len() != expected_len {
        return Err(EmbeddingError::InvalidResponse("embedding count mismatch"));
    }
    let mut ordered: Vec<Option<Vec<f32>>> = vec![None; expected_len];
    for item in parsed.data {
        if item.index >= expected_len || ordered[item.index].is_some() {
            return Err(EmbeddingError::InvalidResponse(
                "invalid or duplicate batch index",
            ));
        }
        ordered[item.index] = Some(to_f32_vec(&item.embedding)?);
    }
    ordered
        .into_iter()
        .map(|slot| slot.ok_or(EmbeddingError::InvalidResponse("missing batch index")))
        .collect()
}

#[derive(Deserialize)]
struct OllamaResponse {
    embeddings: Vec<Vec<f64>>,
}

fn parse_ollama_embeddings(raw: &[u8], expected_len: usize) -> Result<Vec<Vec<f32>>, EmbeddingError> {
    let parsed: OllamaResponse =
        serde_json::from_slice(raw).map_err(|_| EmbeddingError::InvalidResponse("malformed Ollama JSON"))?;
    if parsed.embeddings.len() != expected_len {
        return Err(EmbeddingError::InvalidResponse("embedding count mismatch"));
    }
    parsed.embeddings.iter().map(|vec| to_f32_vec(vec)).collect()
}

fn to_f32_vec(values: &[f64]) -> Result<Vec<f32>, EmbeddingError> {
    if values.is_empty() || values.len() > MAX_EMBEDDING_DIMENSIONS {
        return Err(EmbeddingError::InvalidVector("dimension out of bounds"));
    }
    let mut out = Vec::with_capacity(values.len());
    for &value in values {
        let f = value as f32;
        if !value.is_finite() || !f.is_finite() {
            return Err(EmbeddingError::InvalidVector("non-finite component"));
        }
        out.push(f);
    }
    Ok(out)
}

/// Validates a batch of embedding vectors for length, uniform dimensions, finite elements, and
/// non-zero L2 norms.
pub(crate) fn validate_batch_vectors(
    vectors: &[Vec<f32>],
    expected_len: usize,
    configured_dims: Option<usize>,
) -> Result<usize, EmbeddingError> {
    if vectors.len() != expected_len {
        return Err(EmbeddingError::InvalidResponse("embedding count mismatch"));
    }
    let mut dims = configured_dims;
    for vec in vectors {
        if vec.is_empty() || vec.len() > MAX_EMBEDDING_DIMENSIONS {
            return Err(EmbeddingError::InvalidVector("dimension out of bounds"));
        }
        if let Some(expected) = dims {
            if vec.len() != expected {
                return Err(EmbeddingError::DimensionMismatch {
                    expected,
                    actual: vec.len(),
                });
            }
        } else {
            dims = Some(vec.len());
        }
        if l2_norm(vec).is_none() {
            return Err(EmbeddingError::InvalidVector("non-finite or zero-norm vector"));
        }
    }
    Ok(dims.unwrap_or(0))
}

/// Computes the L2 norm of a vector, returning `None` if empty, non-finite, or zero-norm.
///
/// ```
/// use oxshelf_core::search::l2_norm;
/// assert!((l2_norm(&[3.0, 4.0]).unwrap() - 5.0).abs() < 1e-12);
/// assert!(l2_norm(&[0.0, 0.0]).is_none());
/// ```
pub fn l2_norm(values: &[f32]) -> Option<f64> {
    if values.is_empty() || values.len() > MAX_EMBEDDING_DIMENSIONS {
        return None;
    }
    let mut sum = 0.0_f64;
    for &v in values {
        if !v.is_finite() {
            return None;
        }
        let d = f64::from(v);
        sum += d * d;
    }
    let norm = sum.sqrt();
    (norm.is_finite() && norm > 0.0).then_some(norm)
}

/// Computes exact cosine similarity between two equal-length vectors with precomputed L2 norms.
///
/// ```
/// use oxshelf_core::search::{cosine_similarity, l2_norm};
/// let a = [1.0_f32, 0.0];
/// let b = [0.6_f32, 0.8];
/// let sim = cosine_similarity(&a, l2_norm(&a).unwrap(), &b, l2_norm(&b).unwrap()).unwrap();
/// assert!((sim - 0.6).abs() < 1e-6);
/// ```
pub fn cosine_similarity(a: &[f32], a_norm: f64, b: &[f32], b_norm: f64) -> Option<f64> {
    if a.is_empty()
        || a.len() != b.len()
        || !a_norm.is_finite()
        || !b_norm.is_finite()
        || a_norm <= 0.0
        || b_norm <= 0.0
    {
        return None;
    }
    let mut dot = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        dot += f64::from(x) * f64::from(y);
    }
    let sim = dot / (a_norm * b_norm);
    sim.is_finite().then_some(sim.clamp(-1.0, 1.0))
}

/// Encodes an `f32` embedding vector as portable little-endian IEEE-754 bytes.
pub(crate) fn encode_f32_le(values: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(values.len() * 4);
    for &value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

/// Decodes a little-endian IEEE-754 `f32` embedding vector, rejecting corrupt byte lengths or NaNs.
pub(crate) fn decode_f32_le(bytes: &[u8], expected_dims: usize) -> Option<Vec<f32>> {
    if expected_dims == 0
        || expected_dims > MAX_EMBEDDING_DIMENSIONS
        || bytes.len() != expected_dims.checked_mul(4)?
    {
        return None;
    }
    let mut out = Vec::with_capacity(expected_dims);
    let (chunks, _) = bytes.as_chunks::<4>();
    for chunk in chunks {
        let value = f32::from_le_bytes(*chunk);
        if !value.is_finite() {
            return None;
        }
        out.push(value);
    }
    Some(out)
}

/// Formats a validated vector into a PostgreSQL `pgvector` text literal (`[v0,v1,...]`).
pub(crate) fn pgvector_literal(values: &[f32]) -> Option<String> {
    if values.is_empty() || values.len() > MAX_EMBEDDING_DIMENSIONS {
        return None;
    }
    let mut out = String::with_capacity(values.len() * 12 + 2);
    out.push('[');
    for (idx, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return None;
        }
        if idx > 0 {
            out.push(',');
        }
        use std::fmt::Write as _;
        let _ = write!(out, "{v}");
    }
    out.push(']');
    Some(out)
}

/// Splits a page's sanitized HTML into heading-anchored chunks with symbolic includes blanked.
///
/// Include directives such as `{{@123}}` or `{{@123#section}}` are blanked rather than expanded so
/// content from referenced pages can never enter another page's embeddings.
///
/// ```
/// use oxshelf_core::search::chunk_page_html;
/// let chunks = chunk_page_html(
///     "Deployment",
///     r#"<p>Overview {{@999}}</p><h2 id="bkmrk-rollbacks">Rollbacks</h2><p>Revert safely.</p>"#,
///     &[("env".into(), "prod".into())],
/// );
/// assert_eq!(chunks.len(), 2);
/// assert!(!chunks[0].text.contains("999"));
/// assert_eq!(chunks[1].heading_id, "bkmrk-rollbacks");
/// ```
pub fn chunk_page_html(page_name: &str, html: &str, tags: &[(String, String)]) -> Vec<PageChunk> {
    let title = normalize_ws(page_name, 255);
    let doc = Document::fragment(html);
    doc.select("script,style,template").remove();
    for br in doc.select("br").nodes() {
        br.replace_with_html("\n");
    }

    let mut sections: Vec<(String, String, String)> = Vec::new();
    let mut current_id = String::new();
    let mut current_heading = String::new();
    let mut current_body = String::new();

    for child in doc.html_root().children() {
        collect_sections(
            &child,
            &mut sections,
            &mut current_id,
            &mut current_heading,
            &mut current_body,
        );
    }
    if !current_body.is_empty() || !current_heading.is_empty() {
        sections.push((current_id, current_heading, current_body));
    }

    let tag_line = format_tags(tags);
    let mut chunks = Vec::new();
    for (heading_id, heading_text, body) in sections {
        let pieces = split_body(&body, MAX_CHUNK_CHARS);
        let pieces = if pieces.is_empty() {
            vec![String::new()]
        } else {
            pieces
        };
        for piece in pieces {
            if chunks.len() >= MAX_CHUNKS_PER_PAGE {
                break;
            }
            let chunk_index = chunks.len() as u32;
            let excerpt_source = if !piece.is_empty() {
                piece.as_str()
            } else {
                heading_text.as_str()
            };
            let excerpt = truncate_chars(excerpt_source, 260);
            let mut text = String::new();
            if !title.is_empty() {
                text.push_str(&title);
            }
            if !heading_text.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&heading_text);
            }
            if !piece.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&piece);
            }
            if chunk_index == 0 && !tag_line.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&tag_line);
            }
            chunks.push(PageChunk {
                chunk_index,
                heading_id: heading_id.clone(),
                heading_text: heading_text.clone(),
                excerpt,
                text,
            });
        }
        if chunks.len() >= MAX_CHUNKS_PER_PAGE {
            break;
        }
    }

    if chunks.is_empty() {
        let mut text = title;
        if !tag_line.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&tag_line);
        }
        chunks.push(PageChunk {
            chunk_index: 0,
            heading_id: String::new(),
            heading_text: String::new(),
            excerpt: String::new(),
            text,
        });
    }
    chunks
}

fn collect_sections(
    node: &NodeRef<'_>,
    sections: &mut Vec<(String, String, String)>,
    current_id: &mut String,
    current_heading: &mut String,
    current_body: &mut String,
) {
    let Some(name) = node.node_name() else {
        if node.is_text() {
            let raw = node.text();
            let cleaned = blank_include_tags(&raw);
            let text = normalize_ws(&cleaned, usize::MAX);
            if !text.is_empty() {
                if !current_body.is_empty() {
                    current_body.push('\n');
                }
                current_body.push_str(&text);
            }
        }
        return;
    };
    let tag = name.to_ascii_lowercase();
    if matches!(tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
        if !current_body.is_empty() || !current_heading.is_empty() {
            sections.push((
                std::mem::take(current_id),
                std::mem::take(current_heading),
                std::mem::take(current_body),
            ));
        }
        *current_id = node
            .attr("id")
            .and_then(|value| valid_anchor_id(&value))
            .unwrap_or_default();
        let raw = node.text();
        let cleaned = blank_include_tags(&raw);
        *current_heading = normalize_ws(&cleaned, 255);
        return;
    }
    if matches!(
        tag.as_str(),
        "div" | "section" | "article" | "main" | "details" | "blockquote"
    ) && has_child_heading(node)
    {
        for child in node.children() {
            collect_sections(&child, sections, current_id, current_heading, current_body);
        }
        return;
    }
    let raw = node.text();
    let cleaned = blank_include_tags(&raw);
    let text = normalize_ws(&cleaned, usize::MAX);
    if !text.is_empty() {
        if !current_body.is_empty() {
            current_body.push('\n');
        }
        current_body.push_str(&text);
    }
}

fn has_child_heading(node: &NodeRef<'_>) -> bool {
    for child in node.children() {
        if let Some(name) = child.node_name() {
            let tag = name.to_ascii_lowercase();
            if matches!(tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                return true;
            }
        }
        if has_child_heading(&child) {
            return true;
        }
    }
    false
}

fn valid_anchor_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let first = trimmed.bytes().next()?;
    if !first.is_ascii_alphabetic()
        || trimmed.len() > 191
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn normalize_ws(input: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut pending_space = false;
    for ch in input.chars() {
        let ch = if ch == '\u{a0}' { ' ' } else { ch };
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count + 1 >= max_chars {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= max_chars {
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in input.chars().enumerate() {
        if idx >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

fn split_body(body: &str, max_chars: usize) -> Vec<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut remaining = trimmed;
    while !remaining.is_empty() {
        let mut split_byte = None;
        let mut last_space = None;
        for (chars, (byte_idx, ch)) in remaining.char_indices().enumerate() {
            if chars == max_chars {
                split_byte = Some(byte_idx);
                break;
            }
            if ch.is_whitespace() && chars > max_chars / 2 {
                last_space = Some(byte_idx);
            }
        }
        let Some(limit_byte) = split_byte else {
            out.push(remaining.trim().to_owned());
            break;
        };
        let cut = last_space.unwrap_or(limit_byte);
        let head = remaining[..cut].trim();
        if !head.is_empty() {
            out.push(head.to_owned());
        }
        remaining = remaining[cut..].trim_start();
    }
    out
}

fn format_tags(tags: &[(String, String)]) -> String {
    let mut sorted: Vec<_> = tags
        .iter()
        .map(|(k, v)| (normalize_ws(k, 128), normalize_ws(v, 128)))
        .filter(|(k, _)| !k.is_empty())
        .collect();
    sorted.sort();
    sorted.dedup();
    if sorted.is_empty() {
        return String::new();
    }
    let mut line = String::from("Tags: ");
    for (idx, (k, v)) in sorted.iter().enumerate() {
        if idx > 0 {
            line.push_str(", ");
        }
        line.push_str(k);
        if !v.is_empty() {
            line.push('=');
            line.push_str(v);
        }
    }
    truncate_chars(&line, 400)
}

/// Computes a deterministic SHA-256 hex digest over a page's symbolic chunked content and tags.
///
/// ```
/// use oxshelf_core::search::page_content_hash;
/// let h1 = page_content_hash("Doc", "<p>Hello {{@123}}</p>", &[]);
/// let h2 = page_content_hash("Doc", "<p>Hello {{@456}}</p>", &[]);
/// assert_eq!(h1, h2);
/// assert_eq!(h1.len(), 64);
/// ```
pub fn page_content_hash(page_name: &str, html: &str, tags: &[(String, String)]) -> String {
    let chunks = chunk_page_html(page_name, html, tags);
    hash_chunks(&chunks)
}

fn hash_chunks(chunks: &[PageChunk]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"oxshelf-embeddings-v1\0");
    for chunk in chunks {
        hasher.update(chunk.chunk_index.to_le_bytes());
        hasher.update(b"\0");
        hasher.update(chunk.heading_id.as_bytes());
        hasher.update(b"\0");
        hasher.update(chunk.heading_text.as_bytes());
        hasher.update(b"\0");
        hasher.update(chunk.text.as_bytes());
        hasher.update(b"\0");
    }
    hex::encode(hasher.finalize())
}

/// Outcome of processing one page embedding job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbedPageOutcome {
    /// Stored fresh embeddings for the page's current revision.
    Embedded {
        /// Number of chunks written.
        chunks: usize,
    },
    /// Page was missing, draft, or deleted; any stored embeddings were removed.
    Pruned,
    /// Page changed before or during the embedding request; stale result discarded safely.
    StaleDiscarded,
}

/// Progress counters emitted during a full CLI embeddings reindex.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReindexSummary {
    /// Total published non-deleted pages inspected.
    pub pages_scanned: usize,
    /// Pages newly embedded or updated.
    pub pages_embedded: usize,
    /// Pages skipped because their stored `(revision, model, dimensions, content_hash)` matched.
    pub pages_skipped: usize,
    /// Total embedding chunks written.
    pub chunks_written: usize,
    /// Orphaned, draft, or trashed embedding rows removed.
    pub orphans_pruned: usize,
}

/// Returns the quoted PostgreSQL schema hosting the `pgvector` (`vector`) extension, if installed.
pub(crate) async fn pgvector_schema(pool: &DbPool) -> sqlx::Result<Option<String>> {
    if pool.kind() != DbKind::Postgres {
        return Ok(None);
    }
    let mut conn = pool.acquire().await?;
    pgvector_schema_on(&mut conn).await
}

pub(crate) async fn pgvector_schema_on(db: &mut DbConn) -> sqlx::Result<Option<String>> {
    if db.kind() != DbKind::Postgres {
        return Ok(None);
    }
    let schema: Option<String> = crate::db::query_scalar(AssertSqlSafe(
        "SELECT n.nspname
         FROM pg_extension e
         JOIN pg_namespace n ON n.oid = e.extnamespace
         WHERE e.extname = 'vector'
         LIMIT 1",
    ))
    .fetch_optional(&mut *db)
    .await?;
    Ok(schema.map(|name| format!("\"{}\"", name.replace('"', "\"\""))))
}

pub(crate) async fn has_pgvector_table_on(db: &mut DbConn, prefix: &TablePrefix) -> sqlx::Result<bool> {
    if db.kind() != DbKind::Postgres {
        return Ok(false);
    }
    let name = format!("{}oxshelf_page_embeddings_pgv", prefix.as_str());
    let exists: bool = crate::db::query_scalar(AssertSqlSafe(
        "SELECT EXISTS(SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname=current_schema() AND c.relname=? AND c.relkind='r')",
    ))
    .bind(name)
    .fetch_one(&mut *db)
    .await?;
    Ok(exists)
}

/// Creates the optional PostgreSQL `pgvector` mirror table when the `vector` extension is active,
/// returning the quoted extension schema when ready.
pub(crate) async fn ensure_pgvector_table(
    db: &mut DbConn,
    prefix: &TablePrefix,
) -> sqlx::Result<Option<String>> {
    let Some(ext_schema) = pgvector_schema_on(db).await? else {
        return Ok(None);
    };
    let pgv = prefix.quoted_table(DbKind::Postgres, "oxshelf_page_embeddings_pgv");
    let pages = prefix.quoted_table(DbKind::Postgres, "entity_page_data");
    let fk = format!("{}oxshelf_page_embeddings_pgv_fk", prefix.as_str());
    db.run_ddl(format!(
        "CREATE TABLE IF NOT EXISTS {pgv} (
            page_id BIGINT NOT NULL,
            chunk_index INTEGER NOT NULL CHECK (chunk_index >= 0),
            embedding {ext_schema}.vector NOT NULL,
            PRIMARY KEY (page_id, chunk_index),
            CONSTRAINT \"{fk}\" FOREIGN KEY (page_id)
                REFERENCES {pages} (page_id) ON DELETE CASCADE
        )"
    ))
    .await?;
    Ok(Some(ext_schema))
}

/// Returns the quoted `pgvector` extension schema ONLY when `oxshelf_page_embeddings_pgv`
/// exists AND covers every row currently stored in the portable `oxshelf_page_embeddings` table.
///
/// If an operator enables `pgvector` on an already-indexed PostgreSQL database without yet
/// backfilling the mirror, readers transparently stay on the exact portable table instead of
/// dropping existing semantic results.
pub(crate) async fn pgvector_mirror_ready(
    pool: &DbPool,
    prefix: &TablePrefix,
) -> sqlx::Result<Option<String>> {
    let Some(ext_schema) = pgvector_schema(pool).await? else {
        return Ok(None);
    };
    let mut conn = pool.acquire().await?;
    if !has_pgvector_table_on(&mut conn, prefix).await? {
        return Ok(None);
    }
    let portable = prefix.quoted_table(DbKind::Postgres, "oxshelf_page_embeddings");
    let pgv = prefix.quoted_table(DbKind::Postgres, "oxshelf_page_embeddings_pgv");
    let missing: bool = crate::db::query_scalar(AssertSqlSafe(format!(
        "SELECT EXISTS(
            SELECT 1 FROM {portable} c
            WHERE NOT EXISTS (
                SELECT 1 FROM {pgv} v
                WHERE v.page_id = c.page_id AND v.chunk_index = c.chunk_index
            )
        )"
    )))
    .fetch_one(&mut conn)
    .await?;
    if missing {
        return Ok(None);
    }
    Ok(Some(ext_schema))
}

/// Ensures the PostgreSQL `pgvector` mirror table exists and mirrors every portable embedding row
/// inside the caller's existing transaction.
pub(crate) async fn sync_pgvector_from_portable_on(
    db: &mut DbConn,
    prefix: &TablePrefix,
) -> sqlx::Result<Option<(String, usize)>> {
    if db.kind() != DbKind::Postgres {
        return Ok(None);
    }
    let Some(ext_schema) = ensure_pgvector_table(db, prefix).await? else {
        return Ok(None);
    };
    let portable = prefix.quoted_table(DbKind::Postgres, "oxshelf_page_embeddings");
    let pgv = prefix.quoted_table(DbKind::Postgres, "oxshelf_page_embeddings_pgv");

    // Incremental mirror synchronization: avoid rewriting the mirror on ordinary restarts when
    // every portable row is already present and no orphan pgvector rows exist.
    let has_orphans: Option<i32> = crate::db::query_scalar(AssertSqlSafe(format!(
        "SELECT 1 FROM {pgv} v
         WHERE NOT EXISTS (
             SELECT 1 FROM {portable} p WHERE p.page_id=v.page_id AND p.chunk_index=v.chunk_index
         ) LIMIT 1"
    )))
    .fetch_optional(&mut *db)
    .await?;
    if has_orphans.is_some() {
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {pgv} v
             WHERE NOT EXISTS (
                 SELECT 1 FROM {portable} p WHERE p.page_id=v.page_id AND p.chunk_index=v.chunk_index
             )"
        )))
        .execute(&mut *db)
        .await?;
    }

    let mut synced = 0usize;
    let mut after_page = 0_u64;
    let mut after_chunk = 0_u32;
    let mut has_cursor = false;
    loop {
        let rows: Vec<(u64, u32, u32, Vec<u8>)> = if has_cursor {
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT p.page_id, p.chunk_index, p.dimensions, p.vector_f32
                 FROM {portable} p
                 LEFT JOIN {pgv} v ON v.page_id=p.page_id AND v.chunk_index=p.chunk_index
                 WHERE (v.page_id IS NULL OR {ext_schema}.vector_dims(v.embedding) <> p.dimensions)
                   AND (p.page_id > ? OR (p.page_id = ? AND p.chunk_index > ?))
                 ORDER BY p.page_id ASC, p.chunk_index ASC LIMIT 512"
            )))
            .bind(after_page)
            .bind(after_page)
            .bind(after_chunk)
            .fetch_all(&mut *db)
            .await?
        } else {
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT p.page_id, p.chunk_index, p.dimensions, p.vector_f32
                 FROM {portable} p
                 LEFT JOIN {pgv} v ON v.page_id=p.page_id AND v.chunk_index=p.chunk_index
                 WHERE v.page_id IS NULL OR {ext_schema}.vector_dims(v.embedding) <> p.dimensions
                 ORDER BY p.page_id ASC, p.chunk_index ASC LIMIT 512"
            )))
            .fetch_all(&mut *db)
            .await?
        };
        if rows.is_empty() {
            break;
        }
        let batch_len = rows.len();
        for (page_id, chunk_index, dims, bytes) in rows {
            after_page = page_id;
            after_chunk = chunk_index;
            has_cursor = true;
            let Some(vec) = decode_f32_le(&bytes, dims as usize) else {
                continue;
            };
            let Some(literal) = pgvector_literal(&vec) else {
                continue;
            };
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {pgv} (page_id, chunk_index, embedding)
                 VALUES (?, ?, CAST(? AS {ext_schema}.vector))
                 ON CONFLICT (page_id, chunk_index) DO UPDATE SET embedding=excluded.embedding"
            )))
            .bind(page_id)
            .bind(chunk_index)
            .bind(literal)
            .execute(&mut *db)
            .await?;
            synced += 1;
        }
        if batch_len < 512 {
            break;
        }
    }
    Ok(Some((ext_schema, synced)))
}

/// Mirrors copied portable embeddings into PostgreSQL's optional `pgvector` table under the
/// OxShelf domain mutation lock so concurrent indexing writes cannot be lost or mismatched.
pub(crate) async fn sync_pgvector_from_portable(pool: &DbPool, prefix: &TablePrefix) -> sqlx::Result<usize> {
    if pool.kind() != DbKind::Postgres {
        return Ok(0);
    }
    let mut tx = pool.begin_domain(prefix).await?;
    let synced = match sync_pgvector_from_portable_on(&mut tx, prefix).await? {
        Some((_, count)) => count,
        None => 0,
    };
    tx.commit().await?;
    Ok(synced)
}

/// Manages versioned page embeddings storage, stale-job discard, and bulk reindexing.
pub struct EmbeddingIndex;

impl EmbeddingIndex {
    /// Deletes stored embedding chunks for one page inside an existing transaction or connection.
    pub(crate) async fn delete_page_on(
        db: &mut DbConn,
        prefix: &TablePrefix,
        page_id: u64,
    ) -> DomainResult<()> {
        let table = prefix.quoted_table(db.kind(), "oxshelf_page_embeddings");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE page_id=?")))
            .bind(page_id)
            .execute(&mut *db)
            .await?;
        if has_pgvector_table_on(db, prefix).await? {
            let pgv = prefix.quoted_table(db.kind(), "oxshelf_page_embeddings_pgv");
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {pgv} WHERE page_id=?")))
                .bind(page_id)
                .execute(&mut *db)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn delete_mismatched_hash_on(
        db: &mut DbConn,
        prefix: &TablePrefix,
        page_id: u64,
        expected_hash: &str,
    ) -> DomainResult<()> {
        let table = prefix.quoted_table(db.kind(), "oxshelf_page_embeddings");
        let deleted = crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE page_id=? AND content_hash<>?"
        )))
        .bind(page_id)
        .bind(expected_hash)
        .execute(&mut *db)
        .await?;
        if deleted.rows_affected() > 0 && has_pgvector_table_on(db, prefix).await? {
            let pgv = prefix.quoted_table(db.kind(), "oxshelf_page_embeddings_pgv");
            crate::db::query(AssertSqlSafe(format!(
                "DELETE FROM {pgv} v
                 WHERE v.page_id=?
                   AND NOT EXISTS (
                       SELECT 1 FROM {table} p WHERE p.page_id=v.page_id AND p.chunk_index=v.chunk_index
                   )"
            )))
            .bind(page_id)
            .execute(&mut *db)
            .await?;
        }
        Ok(())
    }

    /// Computes and stores embeddings for one page if it is still published, non-deleted, and
    /// matches `(expected_revision, expected_content_hash)` both before and after the provider call.
    ///
    /// ```no_run
    /// # async fn example(
    /// #     repo: &oxshelf_core::repository::Repository,
    /// #     provider: &dyn oxshelf_core::search::EmbeddingProvider,
    /// # ) -> Result<(), oxshelf_core::search::EmbeddingError> {
    /// use oxshelf_core::search::EmbeddingIndex;
    /// let _ = EmbeddingIndex::embed_page_if_current(repo, provider, 42, 1, "abc").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn embed_page_if_current(
        repo: &Repository,
        provider: &dyn EmbeddingProvider,
        page_id: u64,
        expected_revision: u32,
        expected_content_hash: &str,
    ) -> Result<EmbedPageOutcome, EmbeddingError> {
        let Some(snapshot) = load_published_page(&repo.pool, &repo.prefix, page_id).await? else {
            let mut tx = repo.begin_domain().await?;
            if load_published_page_on(&mut tx, &repo.prefix, page_id)
                .await?
                .is_some()
            {
                return Ok(EmbedPageOutcome::StaleDiscarded);
            }
            Self::delete_page_on(&mut tx, &repo.prefix, page_id)
                .await
                .map_err(domain_to_embedding_err)?;
            tx.commit().await?;
            return Ok(EmbedPageOutcome::Pruned);
        };
        let chunks = chunk_page_html(&snapshot.name, &snapshot.html, &snapshot.tags);
        let content_hash = hash_chunks(&chunks);
        if snapshot.revision_count != expected_revision || content_hash != expected_content_hash {
            return Ok(EmbedPageOutcome::StaleDiscarded);
        }
        Self::embed_loaded_page(
            repo,
            provider,
            page_id,
            snapshot.revision_count,
            &chunks,
            &content_hash,
        )
        .await
    }

    async fn embed_loaded_page(
        repo: &Repository,
        provider: &dyn EmbeddingProvider,
        page_id: u64,
        expected_revision: u32,
        chunks: &[PageChunk],
        expected_hash: &str,
    ) -> Result<EmbedPageOutcome, EmbeddingError> {
        let inputs: Vec<String> = chunks.iter().map(|chunk| chunk.text.clone()).collect();
        let vectors = provider.embed_batch(&inputs).await?;
        let dims = validate_batch_vectors(&vectors, chunks.len(), provider.configured_dimensions())?;

        // Serialize final freshness check, pgvector mirror creation/backfill, and row replacement
        // under the domain lock so concurrent page edits, restores, or mirror rebuilds cannot race.
        let mut tx = repo.begin_domain().await?;
        let pgv_schema = if repo.kind() == DbKind::Postgres {
            if has_pgvector_table_on(&mut tx, &repo.prefix).await? {
                pgvector_schema_on(&mut tx).await?
            } else {
                sync_pgvector_from_portable_on(&mut tx, &repo.prefix)
                    .await?
                    .map(|(schema, _)| schema)
            }
        } else {
            None
        };
        let Some(current) = load_published_page_on(&mut tx, &repo.prefix, page_id).await? else {
            Self::delete_page_on(&mut tx, &repo.prefix, page_id)
                .await
                .map_err(domain_to_embedding_err)?;
            tx.commit().await?;
            return Ok(EmbedPageOutcome::Pruned);
        };
        let current_hash = page_content_hash(&current.name, &current.html, &current.tags);
        if current.revision_count != expected_revision || current_hash != expected_hash {
            return Ok(EmbedPageOutcome::StaleDiscarded);
        }

        let table = repo.prefix.quoted_table(tx.kind(), "oxshelf_page_embeddings");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE page_id=?")))
            .bind(page_id)
            .execute(&mut *tx)
            .await?;
        let pgv = pgv_schema.as_ref().map(|schema| {
            (
                repo.prefix
                    .quoted_table(DbKind::Postgres, "oxshelf_page_embeddings_pgv"),
                schema,
            )
        });
        if let Some((ref pgv_table, _)) = pgv {
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {pgv_table} WHERE page_id=?")))
                .bind(page_id)
                .execute(&mut *tx)
                .await?;
        }

        let model = provider.model();
        for (chunk, vector) in chunks.iter().zip(vectors.iter()) {
            let norm =
                l2_norm(vector).ok_or(EmbeddingError::InvalidVector("non-finite or zero-norm vector"))?;
            let bytes = encode_f32_le(vector);
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {table}
                 (page_id, chunk_index, content_revision, model, dimensions, heading_id, heading_text, chunk_excerpt, content_hash, vector_f32, vector_norm, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, CURRENT_TIMESTAMP)"
            )))
            .bind(page_id)
            .bind(chunk.chunk_index)
            .bind(expected_revision)
            .bind(model)
            .bind(dims as u32)
            .bind(chunk.heading_id.as_str())
            .bind(chunk.heading_text.as_str())
            .bind(chunk.excerpt.as_str())
            .bind(expected_hash)
            .bind(bytes)
            .bind(norm)
            .execute(&mut *tx)
            .await?;
            if let Some((ref pgv_table, ext_schema)) = pgv {
                let literal = pgvector_literal(vector)
                    .ok_or(EmbeddingError::InvalidVector("non-finite vector literal"))?;
                crate::db::query(AssertSqlSafe(format!(
                    "INSERT INTO {pgv_table} (page_id, chunk_index, embedding) VALUES (?, ?, CAST(? AS {ext_schema}.vector))"
                )))
                .bind(page_id)
                .bind(chunk.chunk_index)
                .bind(literal)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(EmbedPageOutcome::Embedded { chunks: chunks.len() })
    }

    /// Rebuilds or refreshes embeddings for all published, non-deleted pages and prunes stale
    /// rows for drafts or deleted pages.
    ///
    /// ```no_run
    /// # async fn example(
    /// #     repo: &oxshelf_core::repository::Repository,
    /// #     provider: &dyn oxshelf_core::search::EmbeddingProvider,
    /// # ) -> Result<(), oxshelf_core::search::EmbeddingError> {
    /// use oxshelf_core::search::EmbeddingIndex;
    /// let summary = EmbeddingIndex::reindex_all(repo, provider, 50, false, |_| Ok(())).await?;
    /// println!("{}", summary.pages_embedded);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn reindex_all(
        repo: &Repository,
        provider: &dyn EmbeddingProvider,
        batch_size: usize,
        force: bool,
        mut progress: impl FnMut(&ReindexSummary) -> io::Result<()>,
    ) -> Result<ReindexSummary, EmbeddingError> {
        let batch_size = batch_size.clamp(1, 250) as u64;
        let entities = repo.table("entities");
        let pages = repo.table("entity_page_data");
        let embeddings = repo.table("oxshelf_page_embeddings");
        let mut summary = ReindexSummary::default();
        let mut cursor = 0_u64;
        let model = provider.model();
        let configured_dims = provider.configured_dimensions().map(|d| d as u32);
        let mut effective_dims = configured_dims;

        loop {
            let ids: Vec<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT e.id FROM {entities} e
                 JOIN {pages} p ON p.page_id=e.id
                 WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE AND e.id>?
                 ORDER BY e.id ASC LIMIT ?"
            )))
            .bind(cursor)
            .bind(batch_size)
            .fetch_all(&repo.pool)
            .await?;
            if ids.is_empty() {
                break;
            }
            for page_id in &ids {
                cursor = *page_id;
                let Some(snapshot) = load_published_page(&repo.pool, &repo.prefix, *page_id).await? else {
                    continue;
                };
                summary.pages_scanned += 1;
                let chunks = chunk_page_html(&snapshot.name, &snapshot.html, &snapshot.tags);
                let content_hash = hash_chunks(&chunks);
                if !force {
                    let existing: Option<(u32, String, u32, String, i64)> =
                        crate::db::query_as(AssertSqlSafe(format!(
                            "SELECT MIN(content_revision), MIN(model), MIN(dimensions), MIN(content_hash), COUNT(*)
                             FROM {embeddings} WHERE page_id=? GROUP BY page_id"
                        )))
                        .bind(*page_id)
                        .fetch_optional(&repo.pool)
                        .await?;
                    if let Some((rev, stored_model, stored_dims, stored_hash, count)) = existing
                        && rev == snapshot.revision_count
                        && stored_model == model
                        && stored_hash == content_hash
                        && count == chunks.len() as i64
                    {
                        // When EMBEDDINGS_DIMENSIONS is unset (native dimensions), probe the
                        // provider once so an explicit-to-native dimension change is never skipped.
                        if effective_dims.is_none() {
                            let probe = provider.embed_batch(&["dimension probe".to_owned()]).await?;
                            let dims = validate_batch_vectors(&probe, 1, None)?;
                            effective_dims = Some(dims as u32);
                        }
                        if effective_dims == Some(stored_dims) {
                            summary.pages_skipped += 1;
                            continue;
                        }
                    }
                }
                match Self::embed_loaded_page(
                    repo,
                    provider,
                    *page_id,
                    snapshot.revision_count,
                    &chunks,
                    &content_hash,
                )
                .await?
                {
                    EmbedPageOutcome::Embedded { chunks } => {
                        summary.pages_embedded += 1;
                        summary.chunks_written += chunks;
                    }
                    EmbedPageOutcome::Pruned | EmbedPageOutcome::StaleDiscarded => {}
                }
            }
            progress(&summary).map_err(sqlx::Error::Io)?;
            if (ids.len() as u64) < batch_size {
                break;
            }
        }

        // Prune rows whose page no longer exists, was trashed, or reverted to draft, and ensure
        // the optional pgvector mirror is complete under the domain mutation lock.
        let mut tx = repo.begin_domain().await?;
        let deleted = crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {embeddings} WHERE NOT EXISTS (
                 SELECT 1 FROM {entities} e
                 JOIN {pages} p ON p.page_id=e.id
                 WHERE e.id={embeddings}.page_id AND e.type='page'
                   AND e.deleted_at IS NULL AND p.draft=FALSE
             )"
        )))
        .execute(&mut *tx)
        .await?;
        summary.orphans_pruned = deleted.rows_affected() as usize;
        if has_pgvector_table_on(&mut tx, &repo.prefix).await? {
            let pgv = repo
                .prefix
                .quoted_table(DbKind::Postgres, "oxshelf_page_embeddings_pgv");
            crate::db::query(AssertSqlSafe(format!(
                "DELETE FROM {pgv} WHERE NOT EXISTS (
                     SELECT 1 FROM {embeddings} e
                     WHERE e.page_id={pgv}.page_id AND e.chunk_index={pgv}.chunk_index
                 )"
            )))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        if repo.kind() == DbKind::Postgres
            && pgvector_schema(&repo.pool).await?.is_some()
            && pgvector_mirror_ready(&repo.pool, &repo.prefix).await?.is_none()
        {
            let _ = sync_pgvector_from_portable(&repo.pool, &repo.prefix).await?;
        }
        Ok(summary)
    }

    /// Enqueues background embedding jobs for every published, non-deleted page.
    pub async fn enqueue_all(repo: &Repository) -> DomainResult<usize> {
        let entities = repo.table("entities");
        let pages = repo.table("entity_page_data");
        let mut cursor = 0_u64;
        let mut enqueued = 0usize;
        loop {
            let ids: Vec<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT e.id FROM {entities} e
                 JOIN {pages} p ON p.page_id=e.id
                 WHERE e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE AND e.id>?
                 ORDER BY e.id ASC LIMIT 200"
            )))
            .bind(cursor)
            .fetch_all(&repo.pool)
            .await?;
            if ids.is_empty() {
                break;
            }
            let mut tx = repo.pool.begin_write().await?;
            for page_id in &ids {
                cursor = *page_id;
                let Some(snapshot) = load_published_page_on(&mut tx, &repo.prefix, *page_id).await? else {
                    continue;
                };
                let hash = page_content_hash(&snapshot.name, &snapshot.html, &snapshot.tags);
                JobQueue::enqueue_embed_page_on_prefix(
                    &mut tx,
                    &repo.prefix,
                    *page_id,
                    snapshot.revision_count,
                    hash,
                )
                .await?;
                enqueued += 1;
            }
            tx.commit().await?;
            if ids.len() < 200 {
                break;
            }
        }
        Ok(enqueued)
    }
}

/// Domain hook that clears embeddings on page deletion/drafting and enqueues background embedding
/// jobs when semantic embeddings are enabled.
///
/// ```
/// use oxshelf_core::{repository::Repository, search::EmbeddingIndexHook};
/// # fn enable(repo: Repository) {
/// let repo = repo.with_domain_hook(EmbeddingIndexHook::new(false));
/// # }
/// ```
pub struct EmbeddingIndexHook {
    enabled: Arc<AtomicBool>,
}

impl EmbeddingIndexHook {
    /// Creates the hook. When `enabled` is `false`, no background embedding jobs are enqueued
    /// while stale/deleted embeddings are still cleaned up atomically.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
        }
    }

    /// Creates the hook backed by a shared atomic toggle so callers can attach a runtime
    /// provider without registering a duplicate hook.
    pub const fn shared(enabled: Arc<AtomicBool>) -> Self {
        Self { enabled }
    }
}

impl EmbeddingIndex {
    /// Schedules an embedding refresh for a published page inside an active database
    /// transaction whenever semantic embeddings are enabled, the page already has indexed
    /// vectors, or an unreserved `EmbedPage` job is already queued for that page.
    pub(crate) async fn schedule_refresh_on_prefix(
        db: &mut DbConn,
        prefix: &TablePrefix,
        page_id: u64,
        force_enabled: bool,
    ) -> DomainResult<()> {
        let Some(snapshot) = load_published_page_on(db, prefix, page_id).await? else {
            return Self::delete_page_on(db, prefix, page_id).await;
        };
        let should_enqueue = if force_enabled {
            true
        } else {
            let table = prefix.quoted_table(db.kind(), "oxshelf_page_embeddings");
            let has_vectors: Option<i32> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT 1 FROM {table} WHERE page_id=? LIMIT 1"
            )))
            .bind(page_id)
            .fetch_optional(&mut *db)
            .await?;
            has_vectors.is_some()
                || JobQueue::has_pending_embed_page_on_prefix(db, prefix, page_id).await?
        };
        if !should_enqueue {
            return Ok(());
        }
        let content_hash = page_content_hash(&snapshot.name, &snapshot.html, &snapshot.tags);
        JobQueue::enqueue_embed_page_on_prefix(
            db,
            prefix,
            page_id,
            snapshot.revision_count,
            content_hash,
        )
        .await?;
        Ok(())
    }
}

impl DomainHook for EmbeddingIndexHook {
    fn on_entity_event<'a>(
        &'a self,
        db: &'a mut DbConn,
        prefix: &'a TablePrefix,
        event: EntityEvent<'a>,
    ) -> HookFuture<'a> {
        let key = event.key();
        if key.kind != EntityType::Page {
            return Box::pin(async { Ok(()) });
        }
        let enabled = self.enabled.load(Ordering::Relaxed);
        let is_delete = matches!(
            event,
            EntityEvent::SoftDeleted(_) | EntityEvent::PermanentlyDeleted(_)
        );
        Box::pin(async move {
            if is_delete {
                return EmbeddingIndex::delete_page_on(db, prefix, key.id).await;
            }
            let Some(snapshot) = load_published_page_on(db, prefix, key.id).await? else {
                return EmbeddingIndex::delete_page_on(db, prefix, key.id).await;
            };
            let content_hash = page_content_hash(&snapshot.name, &snapshot.html, &snapshot.tags);
            // Invalidate obsolete vectors atomically whenever content or tags change the
            // embedding hash (even if page.revision_count did not advance, such as tag-only edits,
            // or if the provider later fails through all retries).
            EmbeddingIndex::delete_mismatched_hash_on(db, prefix, key.id, &content_hash).await?;
            if !enabled {
                return Ok(());
            }
            JobQueue::enqueue_embed_page_on_prefix(db, prefix, key.id, snapshot.revision_count, content_hash)
                .await?;
            Ok(())
        })
    }
}

struct PublishedPageSnapshot {
    name: String,
    html: String,
    revision_count: u32,
    tags: Vec<(String, String)>,
}

async fn load_published_page(
    pool: &DbPool,
    prefix: &TablePrefix,
    page_id: u64,
) -> sqlx::Result<Option<PublishedPageSnapshot>> {
    let mut conn = pool.acquire().await?;
    load_published_page_on(&mut conn, prefix, page_id).await
}

async fn load_published_page_on(
    db: &mut DbConn,
    prefix: &TablePrefix,
    page_id: u64,
) -> sqlx::Result<Option<PublishedPageSnapshot>> {
    let entities = prefix.quoted_table(db.kind(), "entities");
    let pages = prefix.quoted_table(db.kind(), "entity_page_data");
    let row: Option<(String, Option<String>, u32)> = crate::db::query_as(AssertSqlSafe(format!(
        "SELECT e.name, p.html, p.revision_count
         FROM {entities} e
         JOIN {pages} p ON p.page_id=e.id
         WHERE e.id=? AND e.type='page' AND e.deleted_at IS NULL AND p.draft=FALSE"
    )))
    .bind(page_id)
    .fetch_optional(&mut *db)
    .await?;
    let Some((name, html, revision_count)) = row else {
        return Ok(None);
    };
    let tags_table = prefix.quoted_table(db.kind(), "tags");
    let tags: Vec<(String, String)> = crate::db::query_as(AssertSqlSafe(format!(
        "SELECT name, value FROM {tags_table} WHERE entity_id=? AND entity_type='page'"
    )))
    .bind(page_id)
    .fetch_all(&mut *db)
    .await?;
    Ok(Some(PublishedPageSnapshot {
        name,
        html: html.unwrap_or_default(),
        revision_count,
        tags,
    }))
}

fn domain_to_embedding_err(err: crate::DomainError) -> EmbeddingError {
    match err {
        crate::DomainError::Database(db) => EmbeddingError::Database(db),
        _ => EmbeddingError::InvalidResponse("storage cleanup failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunking_blanks_symbolic_includes_and_preserves_anchors() {
        let html = r#"
            <p>Intro text {{@42}} and {{@99#secret}}.</p>
            <h2 id="bkmrk-alerts">Alerting Rules</h2>
            <p>Escalation steps for on-call engineers.</p>
            <h3 id="2026-bad-id">Invalid ID Heading</h3>
            <p>Still keeps text without invalid anchor.</p>
            <script>alert("xss")</script>
        "#;
        let chunks = chunk_page_html("On-Call Guide", html, &[("team".into(), "sre".into())]);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].heading_id, "");
        assert!(!chunks[0].text.contains("42"));
        assert!(!chunks[0].text.contains("99"));
        assert!(!chunks[0].text.contains("secret"));
        assert!(chunks[0].text.contains("Tags: team=sre"));
        assert_eq!(chunks[1].heading_id, "bkmrk-alerts");
        assert_eq!(chunks[1].heading_text, "Alerting Rules");
        assert!(chunks[1].text.contains("Escalation steps"));
        assert_eq!(chunks[2].heading_id, "");
        assert_eq!(chunks[2].heading_text, "Invalid ID Heading");
        assert!(!chunks[2].text.contains("xss"));
    }

    #[test]
    fn vector_roundtrip_and_validation_reject_bad_inputs() {
        let v = [0.25_f32, -0.5, 0.75, 1.0];
        let bytes = encode_f32_le(&v);
        assert_eq!(decode_f32_le(&bytes, 4).as_deref(), Some(v.as_slice()));
        assert!(decode_f32_le(&bytes, 3).is_none());
        assert!(l2_norm(&[0.0, 0.0]).is_none());
        assert!(l2_norm(&[f32::NAN, 1.0]).is_none());
        assert!(l2_norm(&[f32::INFINITY, 1.0]).is_none());
        assert_eq!(pgvector_literal(&[1.0, -2.5]).as_deref(), Some("[1,-2.5]"));
    }
}
