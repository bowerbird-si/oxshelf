use std::io::{self, Write};

use serde_json::{Map, Value};

use super::schema::{
    Attributes, CalloutKind, Doc, DrawingKind, Kind, LinkAttributes, LinkTarget, Mark, MarkKind, Node,
};
use crate::DomainError;

pub(super) const MAX_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_NODES: usize = 10_000;
pub(super) const MAX_DEPTH: usize = 32;
pub(super) const MAX_TEXT_NODE: usize = 128 * 1024;
pub(super) const MAX_TABLE_ROWS: usize = 500;
pub(super) const MAX_TABLE_COLS: usize = 64;
pub(super) const MAX_CELLS: usize = 5_000;
pub(super) const MAX_SCENE: usize = 512 * 1024;
pub(super) const MAX_MERMAID: usize = 64 * 1024;

/// Invalid document structure, value, or resource usage.
///
/// ```
/// use oxshelf_core::doc::parse_and_validate;
/// let error = parse_and_validate(br#"{"type":"unknown"}"#).unwrap_err();
/// assert_eq!(error.reason(), "unknown node type");
/// ```
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid document at {path}: {reason}")]
pub struct DocValidationError {
    path: String,
    reason: &'static str,
}

impl DocValidationError {
    /// Path of the rejected node in ProseMirror JSON.
    ///
    /// ```
    /// let error = oxshelf_core::doc::parse_and_validate(b"[]").unwrap_err();
    /// assert_eq!(error.path(), "$");
    /// ```
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Stable category of the validation failure.
    ///
    /// ```
    /// let error = oxshelf_core::doc::parse_and_validate(b"[]").unwrap_err();
    /// assert_eq!(error.reason(), "expected node object");
    /// ```
    pub fn reason(&self) -> &'static str {
        self.reason
    }
}

impl From<DocValidationError> for DomainError {
    fn from(value: DocValidationError) -> Self {
        Self::Invalid(value.reason)
    }
}

fn error(path: &str, reason: &'static str) -> DocValidationError {
    DocValidationError {
        path: path.into(),
        reason,
    }
}

/// Parses UTF-8 ProseMirror JSON and validates its schema and resource bounds.
///
/// The input cap is 2 MiB. The document may have at most 10,000 nodes with
/// depth 32 (including the root), 128 KiB per text node and 2 MiB of text in
/// total. Each table may have up to 500 rows and 64 effective columns, with
/// 5,000 cells allowed across the document and spans of at most 64. Drawing
/// scenes are limited to 512 KiB and Mermaid source to 64 KiB.
///
/// ```
/// assert!(oxshelf_core::doc::parse_and_validate(br#"{"type":"doc"}"#).is_ok());
/// ```
pub fn parse_and_validate(input: &[u8]) -> Result<Doc, DocValidationError> {
    if input.len() > MAX_BYTES {
        return Err(error("$", "JSON byte limit exceeded"));
    }
    let value = serde_json::from_slice(input).map_err(|_| error("$", "invalid JSON"))?;
    validate(&value)
}

/// Validates an existing ProseMirror JSON value against the same schema and bounds.
///
/// ```
/// assert!(oxshelf_core::doc::validate(&serde_json::json!({"type":"doc"})).is_ok());
/// ```
pub fn validate(value: &Value) -> Result<Doc, DocValidationError> {
    // Bound recursive serialization and cloning, including arbitrary scene JSON.
    if !json_depth(value, MAX_DEPTH * 3) {
        return Err(error("$", "JSON nesting limit exceeded"));
    }
    if !fits_json(value, MAX_BYTES) {
        return Err(error("$", "JSON byte limit exceeded"));
    }
    let root = Budget::default().node(value, None, 1, "$")?;
    let mut json = value.clone();
    normalize(&mut json);
    Ok(Doc { json, root })
}

fn json_depth(value: &Value, remaining: usize) -> bool {
    remaining > 0
        && match value {
            Value::Object(object) => object.values().all(|v| json_depth(v, remaining - 1)),
            Value::Array(array) => array.iter().all(|v| json_depth(v, remaining - 1)),
            _ => true,
        }
}

fn normalize(value: &mut Value) {
    let Some(node) = value.as_object_mut() else { return };
    for key in ["attrs", "content", "marks"] {
        if node.get(key).is_some_and(|v| {
            v.as_array().is_some_and(Vec::is_empty) || v.as_object().is_some_and(Map::is_empty)
        }) {
            node.remove(key);
        }
    }
    if let Some(children) = node.get_mut("content").and_then(Value::as_array_mut) {
        for child in children {
            normalize(child);
        }
    }
    if let Some(marks) = node.get_mut("marks").and_then(Value::as_array_mut) {
        marks.sort_by_key(|m| m["type"].as_str().and_then(MarkKind::parse).map(|k| k as u8));
        for mark in marks {
            normalize(mark);
        }
    }
}

fn fits_json(value: &Value, limit: usize) -> bool {
    struct Remaining(usize);
    impl Write for Remaining {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(buf.len())
                .ok_or_else(|| io::Error::other("JSON limit"))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Remaining(limit), value).is_ok()
}

#[derive(Default)]
struct Budget {
    nodes: usize,
    text: usize,
    cells: usize,
}

fn inline(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Text | Kind::HardBreak | Kind::IncludeTag | Kind::Wikilink | Kind::Mention
    )
}

fn block(kind: Kind) -> bool {
    !inline(kind)
        && !matches!(
            kind,
            Kind::Doc
                | Kind::ListItem
                | Kind::TaskItem
                | Kind::TableRow
                | Kind::TableHeader
                | Kind::TableCell
        )
}

fn allows(parent: Option<Kind>, child: Kind) -> bool {
    use Kind::*;
    match parent {
        None => child == Doc,
        Some(Paragraph | Heading) => inline(child) || child == Image,
        Some(CodeBlock) => child == Text,
        Some(BulletList | OrderedList) => child == ListItem,
        Some(TaskList) => child == TaskItem,
        Some(Table) => child == TableRow,
        Some(TableRow) => matches!(child, TableCell | TableHeader),
        Some(Doc | Blockquote | ListItem | TaskItem | TableCell | TableHeader | Callout | Details) => {
            block(child)
        }
        _ => false,
    }
}

impl Budget {
    fn node(
        &mut self,
        value: &Value,
        parent: Option<Kind>,
        depth: usize,
        path: &str,
    ) -> Result<Node, DocValidationError> {
        use Kind::*;
        let fail = |reason| error(path, reason);
        self.nodes += 1;
        if self.nodes > MAX_NODES || depth > MAX_DEPTH {
            return Err(fail("node count or nesting limit exceeded"));
        }
        let obj = value.as_object().ok_or_else(|| fail("expected node object"))?;
        let kind = obj
            .get("type")
            .and_then(Value::as_str)
            .and_then(Kind::parse)
            .ok_or_else(|| fail("unknown node type"))?;
        if !allows(parent, kind) {
            return Err(fail("invalid node nesting"));
        }
        let leaf = inline(kind) || matches!(kind, Image | Drawing | Mermaid | HorizontalRule);
        if obj.keys().any(|key| !match key.as_str() {
            "type" | "attrs" => true,
            "content" => !leaf,
            "marks" => kind == Text && parent != Some(CodeBlock),
            "text" => kind == Text,
            _ => false,
        }) {
            return Err(fail("unexpected node property"));
        }
        let attrs = attrs(obj, path)?;
        if !node_attrs(kind, &attrs) {
            return Err(fail("unknown or invalid node attribute"));
        }
        let text = if kind == Text {
            let text = obj
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && !s.contains('\0'))
                .ok_or_else(|| fail("invalid text"))?;
            self.text += text.len();
            if text.len() > MAX_TEXT_NODE || self.text > MAX_BYTES {
                return Err(fail("text byte limit exceeded"));
            }
            text.to_owned()
        } else {
            String::new()
        };
        let marks = obj
            .get("marks")
            .map_or_else(|| Ok(Vec::new()), |marks| parse_marks(marks, path))?;
        let children = if let Some(content) = obj.get("content") {
            let content = content.as_array().ok_or_else(|| fail("expected content array"))?;
            if kind == Table && content.len() > MAX_TABLE_ROWS {
                return Err(fail("table row limit exceeded"));
            }
            content
                .iter()
                .enumerate()
                .map(|(i, v)| self.node(v, Some(kind), depth + 1, &format!("{path}.content[{i}]")))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };
        if matches!(
            kind,
            Table
                | TableRow
                | BulletList
                | OrderedList
                | TaskList
                | ListItem
                | TaskItem
                | TableCell
                | TableHeader
                | Callout
                | Details
                | Blockquote
        ) && children.is_empty()
        {
            return Err(fail("container requires children"));
        }
        let node = Node {
            kind,
            attrs: Attributes::from_validated(kind, &attrs),
            text,
            marks,
            children,
        };
        if matches!(kind, TableCell | TableHeader) {
            self.cells += 1;
            if self.cells > MAX_CELLS {
                return Err(fail("table cell limit exceeded"));
            }
        }
        if kind == Table && !fits_table(&node) {
            return Err(fail("table geometry exceeds bounds"));
        }
        Ok(node)
    }
}

fn fits_table(table: &Node) -> bool {
    let mut occupied = [0; MAX_TABLE_COLS];
    for (row, cells) in table.children.iter().enumerate() {
        let mut col = 0;
        for cell in &cells.children {
            while occupied.get(col).is_some_and(|&until| until > row) {
                col += 1;
            }
            let width = cell.attrs.colspan.unwrap_or(1) as usize;
            let height = cell.attrs.rowspan.unwrap_or(1) as usize;
            let Some(span) = occupied.get_mut(col..col + width) else {
                return false;
            };
            if span.iter().any(|&until| until > row) || row + height > table.children.len() {
                return false;
            }
            span.fill(row + height);
            col += width;
        }
    }
    true
}

fn attrs(obj: &Map<String, Value>, path: &str) -> Result<Map<String, Value>, DocValidationError> {
    obj.get("attrs").map_or_else(
        || Ok(Map::new()),
        |value| {
            value
                .as_object()
                .cloned()
                .ok_or_else(|| error(path, "expected attributes object"))
        },
    )
}

fn string(value: &Value, limit: usize) -> Option<&str> {
    value.as_str().filter(|s| s.len() <= limit && !s.contains('\0'))
}

fn number(v: &Value, from: u64, to: u64) -> bool {
    v.as_u64().is_some_and(|n| (from..=to).contains(&n))
}

pub(super) fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.as_bytes()[0].is_ascii_alphabetic()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

pub(super) fn safe_language(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'.' | b'#'))
}

pub(super) fn safe_url(s: &str, link: bool) -> bool {
    if s.is_empty()
        || s.len() > 4096
        || s.contains('\\')
        || s.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    if s.starts_with('/') {
        return !s.starts_with("//");
    }
    if link && s.starts_with('#') {
        return true;
    }
    if link && s.strip_prefix("mailto:").is_some_and(|s| !s.is_empty()) {
        return true;
    }
    s.strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .is_some_and(|tail| !tail.is_empty() && !tail.starts_with('/'))
        && url::Url::parse(s)
            .is_ok_and(|url| url.has_host() && url.username().is_empty() && url.password().is_none())
}

pub(super) fn include(s: &str) -> bool {
    if s.len() > 512 {
        return false;
    }
    let Some(inner) = s.strip_prefix("{{@").and_then(|s| s.strip_suffix("}}")) else {
        return false;
    };
    let (page, section) = inner.split_once('#').map_or((inner, None), |(p, s)| (p, Some(s)));
    page.bytes().all(|b| b.is_ascii_digit())
        && page.parse::<u64>().is_ok_and(|id| id > 0)
        && section.is_none_or(safe_id)
}

fn wiki_part(s: &str, label: Option<&str>) -> bool {
    crate::knowledge_graph::valid_doc_wikilink(s, label)
}

fn node_attrs(kind: Kind, attrs: &Map<String, Value>) -> bool {
    use Kind::*;
    let required: &[&str] = match kind {
        Heading => &["level"],
        TaskItem => &["checked"],
        Image => &["src"],
        Callout | Drawing => &["kind"],
        Details => &["summary", "open"],
        IncludeTag | Wikilink => &["target"],
        Mention => &["userId", "label"],
        Mermaid => &["code"],
        _ => &[],
    };
    required.iter().all(|key| attrs.contains_key(*key))
        && attrs.iter().all(|(key, v)| match (kind, key.as_str()) {
            (Heading, "level") => number(v, 1, 6),
            (
                Heading | Paragraph | Callout | Details | CodeBlock | Table | BulletList | OrderedList
                | TaskList | Blockquote | Drawing,
                "id",
            ) => string(v, 255).is_some_and(safe_id),
            (OrderedList, "start") => number(v, 1, i32::MAX as u64),
            (TaskItem, "checked") | (Details, "open") => v.is_boolean(),
            (CodeBlock, "language") => v.as_str().is_some_and(safe_language),
            (TableCell | TableHeader, "colspan" | "rowspan") => number(v, 1, 64),
            (Image | Drawing, "src") => string(v, 4096).is_some_and(|s| safe_url(s, false)),
            (Image | Drawing, "alt") | (Image, "title") | (Details, "summary") | (Mention, "label") => {
                string(v, 4096).is_some()
            }
            (Callout, "kind") => v.as_str().and_then(CalloutKind::parse).is_some(),
            (Drawing, "kind") => v.as_str().and_then(DrawingKind::parse).is_some(),
            (Drawing, "scene") => {
                (v.is_object() || v.is_array() || v.is_string())
                    && json_depth(v, MAX_DEPTH)
                    && fits_json(v, MAX_SCENE)
            }
            (IncludeTag, "target") => string(v, 512).is_some_and(include),
            (Wikilink, "target") => {
                string(v, 512).is_some_and(|s| wiki_part(s, attrs.get("label").and_then(Value::as_str)))
            }
            (Wikilink, "label") => string(v, 512).is_some(),
            (Mention, "userId") => number(v, 0, u32::MAX.into()),
            (Mermaid, "code") => string(v, MAX_MERMAID).is_some(),
            _ => false,
        })
}

fn parse_marks(value: &Value, path: &str) -> Result<Vec<Mark>, DocValidationError> {
    let fail = |reason| error(path, reason);
    let list = value
        .as_array()
        .filter(|a| a.len() <= 6)
        .ok_or_else(|| fail("invalid marks array"))?;
    let mut marks: Vec<Mark> = Vec::new();
    for value in list {
        let obj = value
            .as_object()
            .filter(|o| o.keys().all(|k| matches!(k.as_str(), "type" | "attrs")))
            .ok_or_else(|| fail("invalid mark object"))?;
        let kind = obj
            .get("type")
            .and_then(Value::as_str)
            .and_then(MarkKind::parse)
            .ok_or_else(|| fail("unknown mark type"))?;
        if marks.iter().any(|m| m.kind == kind) {
            return Err(fail("duplicate mark"));
        }
        let attrs = attrs(obj, path)?;
        let valid = if kind == MarkKind::Link {
            attrs.contains_key("href")
                && attrs.iter().all(|(key, value)| match key.as_str() {
                    "href" => string(value, 4096).is_some_and(|s| safe_url(s, true)),
                    "title" => string(value, 4096).is_some(),
                    "target" => value.as_str().and_then(LinkTarget::parse).is_some(),
                    _ => false,
                })
        } else {
            attrs.is_empty()
        };
        if !valid {
            return Err(fail("unknown or invalid mark attribute"));
        }
        marks.push(Mark {
            kind,
            link: (kind == MarkKind::Link).then(|| LinkAttributes::from_validated(&attrs)),
        });
    }
    marks.sort_by_key(|mark| mark.kind as u8);
    Ok(marks)
}
