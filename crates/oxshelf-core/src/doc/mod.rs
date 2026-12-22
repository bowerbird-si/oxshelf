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
pub(crate) use render::{render_html_for_rewrite, rendered_html_matches_stored};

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

/// Rewrites URL attributes (and optionally plain text) inside a validated canonical
/// [Doc] without disturbing embedded drawing scenes, then re-validates the result.
///
/// Returns `Ok(None)` when no node or mark changed.
///
/// ```
/// use oxshelf_core::doc::{parse_and_validate, rewrite_doc_urls};
/// let doc = parse_and_validate(
///     br#"{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Docs","marks":[{"type":"link","attrs":{"href":"https://old.example/a"}}]}]}]}"#,
/// )?;
/// let rewritten = rewrite_doc_urls(
///     &doc,
///     |u| u.starts_with("https://old.example").then(|| u.replacen("https://old.example", "https://new.example", 1)),
///     |_| None,
/// )?;
/// assert!(rewritten.is_some());
/// # Ok::<(), oxshelf_core::doc::DocValidationError>(())
/// ```
pub fn rewrite_doc_urls<F, T>(
    doc: &Doc,
    mut rewrite_url: F,
    mut rewrite_text: T,
) -> Result<Option<Doc>, DocValidationError>
where
    F: FnMut(&str) -> Option<String>,
    T: FnMut(&str) -> Option<String>,
{
    let mut value = doc.as_json().clone();
    let changed = rewrite_node_value(&mut value, &mut rewrite_url, &mut rewrite_text);
    if !changed {
        return Ok(None);
    }
    validate(&value).map(Some)
}

fn rewrite_node_value<F, T>(node: &mut serde_json::Value, rewrite_url: &mut F, rewrite_text: &mut T) -> bool
where
    F: FnMut(&str) -> Option<String>,
    T: FnMut(&str) -> Option<String>,
{
    let Some(obj) = node.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    let node_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("").to_owned();
    if matches!(node_type.as_str(), "image" | "drawing")
        && let Some(attrs) = obj.get_mut("attrs").and_then(|v| v.as_object_mut())
        && let Some(src) = attrs.get("src").and_then(|v| v.as_str()).map(str::to_owned)
        && let Some(next) = rewrite_url(&src)
        && next != src
    {
        attrs.insert("src".into(), serde_json::Value::String(next));
        changed = true;
    }
    if let Some(attrs) = obj.get_mut("attrs").and_then(|v| v.as_object_mut()) {
        for key in ["alt", "title", "summary", "code", "label"] {
            if let Some(raw) = attrs.get(key).and_then(|v| v.as_str()).map(str::to_owned)
                && let Some(next) = rewrite_text(&raw)
                && next != raw
            {
                attrs.insert(key.into(), serde_json::Value::String(next));
                changed = true;
            }
        }
    }
    if node_type == "text"
        && let Some(text) = obj.get("text").and_then(|v| v.as_str()).map(str::to_owned)
        && let Some(next) = rewrite_text(&text)
        && next != text
    {
        obj.insert("text".into(), serde_json::Value::String(next));
        changed = true;
    }
    if let Some(marks) = obj.get_mut("marks").and_then(|v| v.as_array_mut()) {
        for mark in marks {
            if let Some(mark_obj) = mark.as_object_mut()
                && mark_obj.get("type").and_then(|v| v.as_str()) == Some("link")
                && let Some(attrs) = mark_obj.get_mut("attrs").and_then(|v| v.as_object_mut())
            {
                if let Some(href) = attrs.get("href").and_then(|v| v.as_str()).map(str::to_owned)
                    && let Some(next) = rewrite_url(&href)
                    && next != href
                {
                    attrs.insert("href".into(), serde_json::Value::String(next));
                    changed = true;
                }
                if let Some(title) = attrs.get("title").and_then(|v| v.as_str()).map(str::to_owned)
                    && let Some(next) = rewrite_text(&title)
                    && next != title
                {
                    attrs.insert("title".into(), serde_json::Value::String(next));
                    changed = true;
                }
            }
        }
    }
    if let Some(children) = obj.get_mut("content").and_then(|v| v.as_array_mut()) {
        for child in children {
            if rewrite_node_value(child, rewrite_url, rewrite_text) {
                changed = true;
            }
        }
    }
    changed
}
