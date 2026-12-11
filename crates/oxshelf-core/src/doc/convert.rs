use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::{
    dom::{DomArena, NodeId, parse_bounded_fragment},
    schema::Doc,
    validate::{
        MAX_BYTES, MAX_CELLS, MAX_DEPTH, MAX_MERMAID, MAX_NODES, MAX_SCENE, MAX_TABLE_COLS, MAX_TABLE_ROWS,
        MAX_TEXT_NODE, include, safe_id, safe_language, safe_url, validate,
    },
};

/// A legacy feature that could not be represented in schema v1.
///
/// ```
/// use oxshelf_core::doc::from_html;
/// let result = from_html("<p style=\"color:red\">Text</p>");
/// assert!(!result.warnings[0].message().is_empty());
/// ```
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ConversionWarning(String);

impl ConversionWarning {
    /// Describes the unsupported construct or exceeded limit.
    ///
    /// ```
    /// let result = oxshelf_core::doc::from_html("<iframe></iframe>");
    /// assert!(result.warnings[0].message().contains("iframe"));
    /// ```
    pub fn message(&self) -> &str {
        &self.0
    }

    pub(crate) fn from_message(message: String) -> Self {
        Self(message)
    }
}

/// Validated projection of legacy content and any losses incurred.
///
/// ```
/// let result = oxshelf_core::doc::from_markdown("# Welcome");
/// assert!(result.lossless);
/// ```
#[derive(Clone, Debug)]
pub struct ConversionResult {
    /// Safe, validated editor content.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::doc::from_html("").doc.as_json()["type"], "doc");
    /// ```
    pub doc: Doc,
    /// Unsupported markup and resource-limit diagnostics.
    ///
    /// ```
    /// assert!(!oxshelf_core::doc::from_html("<form></form>").warnings.is_empty());
    /// ```
    pub warnings: Vec<ConversionWarning>,
    /// Whether conversion needed to drop an unsupported construct.
    ///
    /// ```
    /// assert!(oxshelf_core::doc::from_html("<p>Hello</p>").lossless);
    /// ```
    pub lossless: bool,
    /// Whether conversion could not produce a valid projection within its limits.
    ///
    /// ```
    /// let result = oxshelf_core::doc::from_html(&"x".repeat(2_097_153));
    /// assert!(result.rejected);
    /// ```
    pub rejected: bool,
}

type Attrs = Map<String, Value>;

#[derive(Debug)]
struct Limit;

type Bounded<T> = Result<T, Limit>;

struct Emitted {
    value: Value,
    depth: usize,
}

struct ParsedCell {
    kind: &'static str,
    children: Vec<Emitted>,
    colspan: Option<usize>,
    rowspan: Option<usize>,
}

struct ParsedRow {
    cells: Option<Vec<ParsedCell>>,
    group_id: usize,
}

struct Mark {
    kind: &'static str,
    value: Value,
    bytes: usize,
}

#[derive(Default)]
struct Budget {
    nodes: usize,
    text_bytes: usize,
    table_cells: usize,
    serialized_bytes: usize,
}

impl Budget {
    fn bytes(&mut self, bytes: usize) -> Bounded<()> {
        self.serialized_bytes += bytes;
        if self.serialized_bytes > MAX_BYTES {
            return Err(Limit);
        }
        Ok(())
    }

    fn node(&mut self, kind: &str, depth: usize) -> Bounded<()> {
        self.nodes += 1;
        self.table_cells += usize::from(matches!(kind, "tableCell" | "tableHeader"));
        if self.nodes > MAX_NODES || self.table_cells > MAX_CELLS || depth > MAX_DEPTH {
            return Err(Limit);
        }
        // Covers the type, field names, delimiters and trailing comma, with
        // text, attributes and marks accounted for separately.
        self.bytes(48 + kind.len())
    }
}

fn json_string_bytes(value: &str) -> usize {
    value.len()
        + 2
        + value
            .bytes()
            .map(|b| match b {
                b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 1,
                0..=31 => 5,
                _ => 0,
            })
            .sum::<usize>()
}

fn result(doc: Doc, warnings: BTreeSet<ConversionWarning>) -> ConversionResult {
    ConversionResult {
        doc,
        rejected: false,
        lossless: warnings.is_empty(),
        warnings: warnings.into_iter().collect(),
    }
}

pub(crate) fn rejected(reason: &str) -> ConversionResult {
    ConversionResult {
        rejected: true,
        ..result(Doc::empty(), BTreeSet::from([ConversionWarning(reason.into())]))
    }
}

/// Converts legacy Lexical and TinyMCE HTML without executing markup.
///
/// Unsupported markup produces explicit warnings. Inputs beyond the resource
/// budget produce an empty, valid document and a warning.
///
/// ```
/// use oxshelf_core::doc::from_html;
/// let result = from_html(r#"<h2 id="bkmrk-notes">Notes</h2>"#);
/// assert!(result.lossless);
/// ```
pub fn from_html(html: &str) -> ConversionResult {
    from_html_inner(html, None, html, false)
}

fn collect_doc_symbols(
    node: &super::schema::Node,
    wikilinks: &mut Vec<(String, Option<String>)>,
    includes: &mut Vec<String>,
) {
    match node.kind {
        super::schema::Kind::Wikilink => {
            if let Some(target) = node.attrs.target.as_deref() {
                wikilinks.push((
                    target.trim().to_owned(),
                    node.attrs.label.as_deref().map(|s| s.trim().to_owned()),
                ));
            }
        }
        super::schema::Kind::IncludeTag => {
            if let Some(target) = node.attrs.target.as_deref() {
                includes.push(target.to_owned());
            }
        }
        _ => {
            for child in &node.children {
                collect_doc_symbols(child, wikilinks, includes);
            }
        }
    }
}

fn from_html_inner(
    raw_html: &str,
    escape_tag: Option<&str>,
    raw_source: &str,
    source_is_markdown: bool,
) -> ConversionResult {
    if raw_html.len() > MAX_BYTES {
        return rejected("HTML input exceeds 2 MiB");
    }
    let Ok(arena) = parse_bounded_fragment(raw_html) else {
        return rejected("HTML exceeds conversion node or nesting limits");
    };
    let Some(root) = arena.root_element() else {
        return result(Doc::empty(), BTreeSet::new());
    };
    if !arena.fits(root) {
        return rejected("HTML exceeds conversion node or nesting limits");
    }
    let mut converter = Converter {
        arena: &arena,
        warnings: BTreeSet::new(),
        budget: Budget::default(),
        escape_tag,
        merge_next_text: false,
    };
    let output = converter
        .blocks(arena.children(root))
        .and_then(|children| converter.node("doc", Attrs::new(), children));
    let Ok(output) = output else {
        converter.warnings.insert(ConversionWarning(
            "Legacy content exceeds the conversion output budget".into(),
        ));
        return ConversionResult {
            rejected: true,
            ..result(Doc::empty(), converter.warnings)
        };
    };
    let doc = match validate(&output.value) {
        Ok(doc) => doc,
        Err(error) => {
            converter.warn(format!("Legacy structure exceeds schema v1: {error}"));
            return ConversionResult {
                rejected: true,
                ..result(Doc::empty(), converter.warnings)
            };
        }
    };
    // Cross-check exact graph wikilinks (across the full document budget) and
    // PageIncludeParser include tags (against the original unguarded DOM runs)
    // so no symbol can be silently dropped, altered, or newly activated without
    // a conversion warning.
    let mut doc_links = Vec::new();
    let mut doc_includes = Vec::new();
    collect_doc_symbols(&doc.root, &mut doc_links, &mut doc_includes);
    let source_links: Vec<(String, Option<String>)> =
        crate::knowledge_graph::wikilink_spans_with_limit(raw_source, source_is_markdown, MAX_NODES + 1)
            .into_iter()
            .map(|(_, link)| (link.raw_target().to_owned(), link.alias().map(str::to_owned)))
            .collect();
    if doc_links != source_links {
        converter.warn("Unsupported wikilink syntax cannot be preserved as a link");
    }
    let source_includes = arena.active_include_tags(root, escape_tag);
    if doc_includes != source_includes {
        converter.warn("Unsupported include tag syntax cannot be preserved as an include");
    }
    result(doc, converter.warnings)
}

fn unique_escape_tag(markdown: &str) -> String {
    const PREFIX: &[u8] = b"ox-md-esc-";
    const MAX_TRACKED: usize = 262_144;
    let bytes = markdown.as_bytes();
    let mut used = vec![false; (bytes.len() / PREFIX.len()).min(MAX_TRACKED) + 2];
    let mut i = 0;
    while i + PREFIX.len() < bytes.len() {
        if bytes[i..i + PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
            let mut j = i + PREFIX.len();
            let mut value = 0usize;
            let mut has_digits = false;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                has_digits = true;
                value = value
                    .saturating_mul(10)
                    .saturating_add(usize::from(bytes[j] - b'0'));
                j += 1;
            }
            if has_digits && j < bytes.len() && bytes[j].eq_ignore_ascii_case(&b'z') {
                if let Some(slot) = used.get_mut(value) {
                    *slot = true;
                }
                i = j + 1;
                continue;
            }
            i += PREFIX.len();
        } else {
            i += 1;
        }
    }
    let id = used
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(k, &taken)| (!taken).then_some(k))
        .unwrap_or(used.len());
    format!("ox-md-esc-{id}z")
}

fn escape_inline_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Converts BookStack Markdown, including embedded HTML, tasks and tables.
///
/// ```
/// use oxshelf_core::doc::{from_markdown, render_plain_text};
/// assert_eq!(render_plain_text(&from_markdown("## Notes").doc), "Notes");
/// ```
pub fn from_markdown(markdown: &str) -> ConversionResult {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};
    if markdown.len() > MAX_BYTES {
        return rejected("Markdown input exceeds 2 MiB");
    }
    struct Bounded(String);
    impl std::fmt::Write for Bounded {
        fn write_str(&mut self, value: &str) -> std::fmt::Result {
            if self.0.len() + value.len() > MAX_BYTES {
                return Err(std::fmt::Error);
            }
            self.0.push_str(value);
            Ok(())
        }
    }
    let esc_tag = unique_escape_tag(markdown);
    let mut output = Bounded(String::new());
    let mut depth = 0usize;
    let mut opaque = 0usize;
    let mut exceeded = false;
    let mut consume_following_bracket_at: Option<usize> = None;
    let options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    let parser = Parser::new_ext(markdown, options)
        .into_offset_iter()
        .enumerate()
        .map_while(|(i, (event, range))| {
            match &event {
                Event::Start(tag) => {
                    depth += 1;
                    if matches!(tag, Tag::CodeBlock(_) | Tag::Image { .. } | Tag::Link { .. }) {
                        opaque += 1;
                    }
                }
                Event::End(tag) => {
                    depth = depth.saturating_sub(1);
                    if matches!(tag, TagEnd::CodeBlock | TagEnd::Image | TagEnd::Link) {
                        opaque = opaque.saturating_sub(1);
                    }
                }
                _ => {}
            }
            if depth > MAX_DEPTH || i >= 2 * MAX_NODES {
                exceeded = true;
                return None;
            }
            if opaque == 0
                && let Event::Text(ref text) = event
            {
                let follow = consume_following_bracket_at.take();
                let is_second_of_escaped_opener =
                    follow.is_some_and(|pos| pos == range.start && text.starts_with('['));
                let first = text.as_bytes().first().copied();
                let escaped_first = matches!(first, Some(b'[' | b']' | b'{' | b'}' | b'\\'))
                    && (markdown.as_bytes()[..range.start]
                        .iter()
                        .rev()
                        .take_while(|&&b| b == b'\\')
                        .count()
                        % 2
                        == 1
                        || (text.len() == 1
                            && markdown
                                .get(range.clone())
                                .is_some_and(|raw| raw != text.as_ref())));
                if escaped_first {
                    let (wrapped, rest) = if first == Some(b'[') && text.starts_with("[[") {
                        ("[[", &text[2..])
                    } else {
                        if text.as_ref() == "[" {
                            consume_following_bracket_at = Some(range.end);
                        }
                        (&text[..1], &text[1..])
                    };
                    return Some(Event::InlineHtml(
                        format!("<{esc_tag}>{wrapped}</{esc_tag}>{}", escape_inline_html(rest)).into(),
                    ));
                }
                if is_second_of_escaped_opener {
                    return Some(Event::InlineHtml(
                        format!("<{esc_tag}>[</{esc_tag}>{}", escape_inline_html(&text[1..])).into(),
                    ));
                }
            } else {
                consume_following_bracket_at = None;
            }
            Some(event)
        });
    if html::write_html_fmt(&mut output, parser).is_err() || exceeded {
        return rejected("Markdown exceeds conversion node or nesting limits");
    }
    from_html_inner(&output.0, Some(&esc_tag), markdown, true)
}

struct Converter<'a> {
    arena: &'a DomArena,
    warnings: BTreeSet<ConversionWarning>,
    budget: Budget,
    escape_tag: Option<&'a str>,
    merge_next_text: bool,
}

/// Matches BookStack's legacy include tag grammar (`references/includes.rs`)
/// so conversion warns when an active legacy include (such as `{{@ 42}}`)
/// cannot be preserved as a canonical `includeTag` node.
fn is_legacy_include(s: &str) -> bool {
    let Some(inner) = s.strip_prefix("{{@").and_then(|s| s.strip_suffix("}}")) else {
        return false;
    };
    let inner = inner.strip_prefix(|c: char| c.is_whitespace()).unwrap_or(inner);
    let digits_len = inner.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return false;
    }
    let rest = &inner[digits_len..];
    let rest = rest.trim_end();
    if rest.trim().is_empty() {
        return true;
    }
    let Some(section) = rest.trim_start().strip_prefix('#') else {
        return false;
    };
    !section.contains(['}', '\r', '\n'])
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "blockquote"
            | "pre"
            | "hr"
            | "table"
            | "div"
            | "details"
            | "figure"
            | "section"
            | "article"
    )
}

impl Converter<'_> {
    fn class(&self, node: NodeId, expected: &str) -> bool {
        self.arena
            .class(node)
            .is_some_and(|classes| classes.split_ascii_whitespace().any(|c| c == expected))
    }

    fn name(&self, node: NodeId, expected: &str) -> bool {
        self.arena.node_name(node).is_some_and(|n| n == expected)
    }

    fn checkbox(&self, node: NodeId) -> Option<NodeId> {
        let first = self
            .arena
            .children(node)
            .iter()
            .copied()
            .find(|&n| !self.arena.is_ascii_empty(n))?;
        let input = if self.name(first, "p") {
            self.arena
                .children(first)
                .iter()
                .copied()
                .find(|&n| !self.arena.is_ascii_empty(n))?
        } else {
            first
        };
        (self.name(input, "input")
            && self
                .arena
                .attr(input, "type")
                .is_some_and(|t| t.eq_ignore_ascii_case("checkbox")))
        .then_some(input)
    }

    fn is_escape_tag(&self, tag: &str) -> bool {
        self.escape_tag.is_some_and(|esc| esc == tag)
    }

    fn is_escape_node(&self, node: NodeId) -> bool {
        self.escape_tag
            .is_some_and(|esc| self.arena.node_name(node).is_some_and(|n| n == esc))
    }

    fn is_guard_span(&self, node: NodeId) -> bool {
        if !self.name(node, "span")
            || !self.arena.attrs(node).is_empty()
            || !self
                .arena
                .children(node)
                .iter()
                .all(|&child| self.arena.is_text(child) || self.is_escape_node(child))
        {
            return false;
        }
        let mut text = String::new();
        self.arena.collect_text_into(node, &mut text);
        matches!(text.as_str(), "{" | "[")
    }

    fn warn(&mut self, warning: impl Into<String>) {
        if self.warnings.len() < 128 {
            self.warnings.insert(ConversionWarning(warning.into()));
        }
    }

    fn unsupported_element(&mut self, tag: &str) {
        let tag = &tag[..tag.floor_char_boundary(tag.len().min(80))];
        self.warn(format!("Unsupported HTML element <{tag}>"));
    }

    fn attrs(&mut self, n: NodeId, keys: &[&str], classes: impl Fn(&str) -> bool) {
        for (key_name, has_ns, _) in self.arena.attrs(n) {
            if !keys.contains(&key_name.as_str()) || *has_ns {
                let key: String = key_name.chars().take(80).collect();
                self.warn(format!("Unsupported HTML attribute {key}"));
            }
        }
        if let Some(value) = self.arena.class(n) {
            for token in value.split_ascii_whitespace().filter(|s| !classes(s)) {
                let class: String = token.chars().take(80).collect();
                self.warn(format!("Unsupported HTML class {class}"));
            }
        }
    }

    fn node(&mut self, kind: &str, attrs: Attrs, children: Vec<Emitted>) -> Bounded<Emitted> {
        let depth = 1 + children.iter().map(|child| child.depth).max().unwrap_or(0);
        self.budget.node(kind, depth)?;
        let mut value = json!({"type":kind});
        if !attrs.is_empty() {
            value["attrs"] = Value::Object(attrs);
        }
        if !children.is_empty() {
            value["content"] = Value::Array(children.into_iter().map(|child| child.value).collect());
        }
        Ok(Emitted { value, depth })
    }

    fn paragraph(&mut self, children: Vec<Emitted>) -> Bounded<Emitted> {
        self.node("paragraph", Attrs::new(), children)
    }

    fn nonempty(&mut self, mut children: Vec<Emitted>) -> Bounded<Vec<Emitted>> {
        if children.is_empty() {
            children.push(self.paragraph(vec![])?);
        }
        Ok(children)
    }

    fn string_attr(&mut self, attrs: &mut Attrs, key: &str, value: &str) -> Bounded<()> {
        self.budget.bytes(key.len() + 4 + json_string_bytes(value))?;
        attrs.insert(key.into(), Value::String(value.to_owned()));
        Ok(())
    }

    fn scalar_attr(&mut self, attrs: &mut Attrs, key: &str, value: Value) -> Bounded<()> {
        // The only scalars are booleans and integers of at most 10 digits.
        self.budget.bytes(key.len() + 4 + 10)?;
        attrs.insert(key.into(), value);
        Ok(())
    }

    fn copy_attr(&mut self, node: NodeId, attrs: &mut Attrs, key: &str, max: usize) -> Bounded<()> {
        if let Some(value) = self.arena.attr(node, key) {
            if value.len() <= max && !value.contains('\0') {
                self.string_attr(attrs, key, value)?;
            } else {
                self.warn(format!("Unsupported or oversized HTML attribute {key}"));
            }
        }
        Ok(())
    }

    fn id(&mut self, n: NodeId, attrs: &mut Attrs) -> Bounded<()> {
        if let Some(id) = self.arena.attr(n, "id") {
            if safe_id(id) {
                self.string_attr(attrs, "id", id)?;
            } else {
                self.warn("Unsupported HTML bookmark ID");
            }
        }
        Ok(())
    }

    fn text_node(&mut self, text: &str, marks: &[&Mark], out: &mut Vec<Emitted>) -> Bounded<()> {
        self.text_node_inner(text, marks, out, false)
    }

    fn text_node_inner(
        &mut self,
        text: &str,
        marks: &[&Mark],
        out: &mut Vec<Emitted>,
        from_escape: bool,
    ) -> Bounded<()> {
        if text.is_empty() {
            return Ok(());
        }
        let merge = from_escape || self.merge_next_text;
        self.merge_next_text = from_escape;
        self.budget.text_bytes += text.len();
        if self.budget.text_bytes > MAX_BYTES {
            return Err(Limit);
        }
        if merge
            && let Some(last) = out.last_mut()
            && last.value.get("type").and_then(Value::as_str) == Some("text")
            && last
                .value
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|existing| existing.len() + text.len() <= MAX_TEXT_NODE)
            && match last.value.get("marks").and_then(Value::as_array) {
                None => marks.is_empty(),
                Some(existing) => {
                    existing.len() == marks.len()
                        && existing.iter().zip(marks.iter()).all(|(a, b)| a == &b.value)
                }
            }
        {
            self.budget.bytes(json_string_bytes(text))?;
            if let Some(Value::String(existing)) = last.value.get_mut("text") {
                existing.push_str(text);
            }
            return Ok(());
        }
        self.budget.node("text", 1)?;
        self.budget
            .bytes(json_string_bytes(text) + marks.iter().map(|mark| mark.bytes).sum::<usize>())?;
        // Cloning a link mark can repeat its attributes thousands of times.
        // Debit their full serialized size before making each copy.
        let mut value = json!({"type":"text","text":text});
        if !marks.is_empty() {
            value["marks"] = Value::Array(marks.iter().map(|m| m.value.clone()).collect());
        }
        out.push(Emitted { value, depth: 1 });
        Ok(())
    }

    fn flattened_attr(&mut self, n: NodeId, key: &str, max: usize) -> String {
        let mut text = String::new();
        for slice in self.arena.descendant_text_slices(n) {
            if text.len() + slice.len() > max || slice.contains('\0') {
                self.warn(format!("Unsupported or oversized HTML attribute {key}"));
                return String::new();
            }
            text.push_str(slice);
        }
        text
    }

    fn flush_inline_run(&mut self, run: &mut Vec<NodeId>, out: &mut Vec<Emitted>) -> Bounded<()> {
        if run.is_empty() {
            return Ok(());
        }
        let nodes = std::mem::take(run);
        let mut saw_img = false;
        let mut only_images = true;
        for &n in &nodes {
            if self.arena.is_ascii_empty(n) {
                continue;
            }
            if self.name(n, "img") {
                saw_img = true;
            } else {
                only_images = false;
                break;
            }
        }
        if saw_img && only_images {
            for n in nodes {
                if self.name(n, "img")
                    && let Some(attrs) = self.image(n)?
                {
                    out.push(self.node("image", attrs, vec![])?);
                }
            }
            return Ok(());
        }
        let mut inline = Vec::new();
        for n in nodes {
            self.inline(n, &mut inline, &[], None)?;
        }
        if !inline.is_empty() {
            out.push(self.paragraph(inline)?);
        }
        Ok(())
    }

    fn blocks(&mut self, nodes: &[NodeId]) -> Bounded<Vec<Emitted>> {
        let mut blocks = Vec::new();
        let mut inline_run = Vec::new();
        for &n in nodes {
            let tag = self.arena.node_name(n).unwrap_or_default();
            if is_block_tag(tag) {
                self.flush_inline_run(&mut inline_run, &mut blocks)?;
                blocks.extend(self.block(n, tag)?);
            } else if !self.arena.is_ascii_empty(n) || !inline_run.is_empty() {
                inline_run.push(n);
            }
        }
        self.flush_inline_run(&mut inline_run, &mut blocks)?;
        Ok(blocks)
    }

    fn inline_children(&mut self, n: NodeId) -> Bounded<Vec<Emitted>> {
        let mut out = Vec::new();
        for &child in self.arena.children(n) {
            self.inline(child, &mut out, &[], None)?;
        }
        Ok(out)
    }

    fn inline(
        &mut self,
        n: NodeId,
        out: &mut Vec<Emitted>,
        marks: &[&Mark],
        ignored: Option<NodeId>,
    ) -> Bounded<()> {
        if ignored.is_some_and(|skip| skip == n) {
            return Ok(());
        }
        if let Some(text) = self.arena.text_slice(n) {
            if text.len() > MAX_TEXT_NODE {
                self.warn("Legacy text node exceeds 128 KiB");
            }
            if self.arena.is_entity_text(n) {
                let mut rest = text;
                while !rest.is_empty() {
                    let end = rest.floor_char_boundary(MAX_TEXT_NODE.min(rest.len()));
                    self.text_node_inner(&rest[..end], marks, out, true)?;
                    rest = &rest[end..];
                }
            } else {
                self.text(text, marks, out)?;
            }
            return Ok(());
        }
        if self.arena.is_comment(n) {
            self.warn("Unsupported HTML comment");
        }
        let Some(tag) = self.arena.node_name(n) else {
            return Ok(());
        };
        if self.is_escape_tag(tag) {
            let mut text = String::new();
            self.arena.collect_text_into(n, &mut text);
            self.text_node_inner(&text, marks, out, true)?;
            return Ok(());
        }
        self.merge_next_text = false;
        let mut attrs = Attrs::new();
        let before_attrs = self.budget.serialized_bytes;
        let kind = match tag {
            "br" => {
                self.attrs(n, &[], |_| false);
                out.push(self.node("hardBreak", Attrs::new(), vec![])?);
                return Ok(());
            }
            "img" => {
                if let Some(image) = self.image(n)? {
                    if !marks.is_empty() {
                        self.warn("Image formatting cannot be represented");
                    }
                    out.push(self.node("image", image, vec![])?);
                }
                return Ok(());
            }
            "span" if self.class(n, "ox-mention") => {
                let classes = self.arena.class(n).unwrap_or_default();
                if let Some(id) = classes
                    .split_ascii_whitespace()
                    .find_map(|s| s.strip_prefix("ox-user-")?.parse::<u32>().ok())
                {
                    self.attrs(n, &["class"], |s| {
                        s == "ox-mention" || s == format!("ox-user-{id}")
                    });
                    if !marks.is_empty()
                        || self.arena.children(n).iter().any(|&c| {
                            !self.arena.is_text(c) && !self.is_escape_node(c) && !self.is_guard_span(c)
                        })
                    {
                        self.warn("Mention formatting cannot be represented");
                    }
                    let label = self.flattened_attr(n, "label", 4096);
                    self.scalar_attr(&mut attrs, "userId", json!(id))?;
                    self.string_attr(&mut attrs, "label", &label)?;
                    out.push(self.node("mention", attrs, vec![])?);
                    return Ok(());
                }
                self.warn("Invalid legacy mention");
                ""
            }
            "b" | "strong" => "bold",
            "i" | "em" => "italic",
            "s" | "strike" | "del" => "strike",
            "u" => "underline",
            "code" => "code",
            "a" => {
                self.attrs(n, &["href", "title", "target", "rel"], |_| false);
                if self.arena.attr(n, "href").is_some_and(|s| safe_url(s, true)) {
                    self.copy_attr(n, &mut attrs, "href", 4096)?;
                    self.copy_attr(n, &mut attrs, "title", 4096)?;
                    if let Some(value) = self.arena.attr(n, "target") {
                        if matches!(value, "_blank" | "_self") {
                            self.copy_attr(n, &mut attrs, "target", 6)?;
                        } else {
                            self.warn("Unsupported link target");
                        }
                    }
                    if self
                        .arena
                        .attr(n, "rel")
                        .is_some_and(|s| s != "noopener noreferrer")
                    {
                        self.warn("Unsupported link relation");
                    }
                    "link"
                } else {
                    self.warn("Unsafe or unsupported link URL");
                    ""
                }
            }
            "span" => "",
            "script" | "style" | "iframe" | "embed" | "object" | "form" | "input" | "textarea" | "select"
            | "button" | "template" | "svg" | "math" | "video" | "audio" => {
                self.unsupported_element(tag);
                return Ok(());
            }
            _ => {
                self.unsupported_element(tag);
                ""
            }
        };
        if tag != "a" {
            self.attrs(n, &[], |_| false);
        }
        let mark;
        let mut marks = marks.to_vec();
        if !kind.is_empty() && !marks.iter().any(|m| m.kind == kind) {
            let overhead = 32 + kind.len();
            self.budget.bytes(overhead)?;
            let mut value = json!({"type":kind});
            if !attrs.is_empty() {
                value["attrs"] = Value::Object(attrs);
            }
            mark = Mark {
                kind,
                value,
                bytes: self.budget.serialized_bytes - before_attrs,
            };
            marks.push(&mark);
        }
        for &child in self.arena.children(n) {
            self.inline(child, out, &marks, ignored)?;
        }
        Ok(())
    }

    fn text_chunks(&mut self, text: &str, marks: &[&Mark], out: &mut Vec<Emitted>) -> Bounded<()> {
        let mut rest = text;
        while !rest.is_empty() {
            let end = rest.floor_char_boundary(MAX_TEXT_NODE.min(rest.len()));
            self.text_node(&rest[..end], marks, out)?;
            rest = &rest[end..];
        }
        Ok(())
    }

    fn warn_lost_formatted_symbols(&mut self, text: &str, marks: &[&Mark]) {
        let check_wikilinks = !marks.iter().any(|m| matches!(m.kind, "code" | "link"));
        let mut skip_until = 0;
        for (start, _) in text.match_indices(['{', '[']) {
            if start < skip_until {
                continue;
            }
            let rest = &text[start..];
            let candidate = &rest[..rest.floor_char_boundary(rest.len().min(516))];
            let escaped_opener = text.as_bytes()[..start]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count()
                % 2
                == 1;
            if escaped_opener && (candidate.starts_with("[[") || candidate.starts_with("{{@")) {
                skip_until = start + 2;
                continue;
            }
            if !escaped_opener && candidate.starts_with("{{@") {
                if candidate
                    .find("}}")
                    .map(|end| &candidate[..end + 2])
                    .is_some_and(is_legacy_include)
                {
                    self.warn("Formatted include tag cannot be preserved as an include");
                }
            } else if check_wikilinks
                && !escaped_opener
                && let Some(tail) = candidate.strip_prefix("[[")
            {
                let mut offset = 0;
                while let Some(pos) = tail[offset..].find("]]") {
                    let end = offset + pos;
                    let escaped_close = tail.as_bytes()[..end]
                        .iter()
                        .rev()
                        .take_while(|&&b| b == b'\\')
                        .count()
                        % 2
                        == 1;
                    if !escaped_close {
                        if crate::knowledge_graph::is_graph_wikilink(&tail[..end]) {
                            self.warn("Unsupported wikilink syntax cannot be preserved as a link");
                        }
                        break;
                    }
                    offset = end + 2;
                }
            }
        }
    }

    fn text(&mut self, text: &str, marks: &[&Mark], out: &mut Vec<Emitted>) -> Bounded<()> {
        if text.is_empty() {
            return Ok(());
        }
        if !marks.is_empty() {
            self.warn_lost_formatted_symbols(text, marks);
            return self.text_chunks(text, marks, out);
        }
        // Scan symbolic syntax, without looking up any page or expanding tags.
        // Check no more than 516 bytes per candidate even on malformed input.
        let mut last = 0;
        let mut skip_until = 0;
        for (start, _) in text.match_indices(['{', '[']) {
            if start < last || start < skip_until {
                continue;
            }
            let rest = &text[start..];
            let candidate = &rest[..rest.floor_char_boundary(rest.len().min(516))];
            let escaped_opener = text.as_bytes()[..start]
                .iter()
                .rev()
                .take_while(|&&b| b == b'\\')
                .count()
                % 2
                == 1;
            if escaped_opener && (candidate.starts_with("[[") || candidate.starts_with("{{@")) {
                skip_until = start + 2;
                continue;
            }
            let matched = if !escaped_opener && candidate.starts_with("{{@") {
                candidate.find("}}").and_then(|end| {
                    let slice = &candidate[..end + 2];
                    if include(slice) {
                        Some((slice.len(), "includeTag", slice, None))
                    } else {
                        if is_legacy_include(slice) {
                            self.warn("Unsupported include tag syntax cannot be preserved as an include");
                        }
                        None
                    }
                })
            } else if !escaped_opener && let Some(tail) = candidate.strip_prefix("[[") {
                let mut offset = 0;
                let mut found = None;
                while let Some(pos) = tail[offset..].find("]]") {
                    let end = offset + pos;
                    let escaped_close = tail.as_bytes()[..end]
                        .iter()
                        .rev()
                        .take_while(|&&b| b == b'\\')
                        .count()
                        % 2
                        == 1;
                    if !escaped_close {
                        let raw = &tail[..end];
                        let (target, label) = raw.split_once('|').map_or((raw, None), |(t, l)| (t, Some(l)));
                        if crate::knowledge_graph::valid_doc_wikilink(target, label) {
                            found = Some((end + 4, "wikilink", target, label));
                        } else if crate::knowledge_graph::is_graph_wikilink(raw) {
                            self.warn("Unsupported wikilink syntax cannot be preserved as a link");
                        }
                        break;
                    }
                    offset = end + 2;
                }
                found
            } else {
                None
            };
            if let Some((length, kind, target, label)) = matched {
                if start > last {
                    self.text_chunks(&text[last..start], marks, out)?;
                }
                let mut attrs = Attrs::new();
                self.string_attr(&mut attrs, "target", target)?;
                if let Some(label) = label {
                    self.string_attr(&mut attrs, "label", label)?;
                }
                out.push(self.node(kind, attrs, vec![])?);
                last = start + length;
            }
        }
        if last < text.len() {
            self.text_chunks(&text[last..], marks, out)?;
        }
        Ok(())
    }

    fn image(&mut self, n: NodeId) -> Bounded<Option<Attrs>> {
        self.attrs(n, &["src", "alt", "title"], |_| false);
        if !self.arena.attr(n, "src").is_some_and(|src| safe_url(src, false)) {
            self.warn("Unsafe or unsupported image URL");
            return Ok(None);
        }
        let mut attrs = Attrs::new();
        for key in ["src", "alt", "title"] {
            self.copy_attr(n, &mut attrs, key, 4096)?;
        }
        Ok(Some(attrs))
    }

    fn block(&mut self, n: NodeId, tag: &str) -> Bounded<Vec<Emitted>> {
        let mut attrs = Attrs::new();
        let (kind, children) =
            match tag {
                "p" | "div" if self.class(n, "callout") => {
                    let kind = ["info", "success", "warning", "danger"]
                        .into_iter()
                        .find(|c| self.class(n, c))
                        .unwrap_or("info");
                    self.attrs(n, &["id", "class"], |s| s == "callout" || s == kind);
                    self.id(n, &mut attrs)?;
                    self.string_attr(&mut attrs, "kind", kind)?;
                    let children = if tag == "p" {
                        let children = self.inline_children(n)?;
                        vec![self.paragraph(children)?]
                    } else {
                        self.blocks(self.arena.children(n))?
                    };
                    ("callout", self.nonempty(children)?)
                }
                "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    self.attrs(n, &["id"], |_| false);
                    self.id(n, &mut attrs)?;
                    if tag == "p" {
                        ("paragraph", self.inline_children(n)?)
                    } else {
                        self.scalar_attr(&mut attrs, "level", json!(tag.as_bytes()[1] - b'0'))?;
                        ("heading", self.inline_children(n)?)
                    }
                }
                "details" => {
                    self.attrs(n, &["id", "open"], |_| false);
                    self.id(n, &mut attrs)?;
                    self.scalar_attr(&mut attrs, "open", json!(self.arena.has_attr(n, "open")))?;
                    let summary = self
                        .arena
                        .children(n)
                        .iter()
                        .copied()
                        .find(|&c| self.name(c, "summary"));
                    let text = summary.map_or_else(String::new, |s| {
                        self.attrs(s, &[], |_| false);
                        if self.arena.children(s).iter().any(|&c| {
                            !self.arena.is_text(c) && !self.is_escape_node(c) && !self.is_guard_span(c)
                        }) {
                            self.warn("Summary formatting cannot be represented");
                        }
                        self.flattened_attr(s, "summary", 4096)
                    });
                    self.string_attr(&mut attrs, "summary", &text)?;
                    let body_nodes: Vec<NodeId> = self
                        .arena
                        .children(n)
                        .iter()
                        .copied()
                        .filter(|&c| summary.is_none_or(|s| s != c))
                        .collect();
                    let children = self.blocks(&body_nodes)?;
                    ("details", self.nonempty(children)?)
                }
                "ul" | "ol" => {
                    self.attrs(n, &["id", "start", "class"], |s| {
                        s == "task-list" || s == "contains-task-list"
                    });
                    self.id(n, &mut attrs)?;
                    if tag == "ol" {
                        self.integer(n, &mut attrs, "start", i32::MAX as u64)?;
                    } else if self.arena.has_attr(n, "start") {
                        self.warn("Unsupported start on unordered list");
                    }
                    let task = tag == "ul"
                        && (self.class(n, "task-list")
                            || self.class(n, "contains-task-list")
                            || self
                                .arena
                                .children(n)
                                .iter()
                                .any(|&c| self.name(c, "li") && self.checkbox(c).is_some()));
                    let mut items = Vec::new();
                    for &li in self.arena.children(n) {
                        if self.arena.is_ascii_empty(li) {
                            continue;
                        }
                        if !self.name(li, "li") {
                            self.warn("Unsupported child in HTML list");
                            continue;
                        }
                        self.attrs(li, &["class"], |s| s == "task-list-item");
                        let mut flags = Attrs::new();
                        let check = self.checkbox(li);
                        let mut content = Vec::new();
                        if task {
                            if let Some(input) = check {
                                self.attrs(input, &["type", "checked", "disabled"], |_| false);
                            } else {
                                self.warn("Mixed bullet and task list items converted to tasks");
                            }
                            self.scalar_attr(
                                &mut flags,
                                "checked",
                                json!(check.is_some_and(|c| self.arena.has_attr(c, "checked"))),
                            )?;
                        }
                        let mut inline_run = Vec::new();
                        for &c in self.arena.children(li) {
                            if task && check.is_some_and(|input| input == c) {
                                continue;
                            }
                            if self.name(c, "p")
                                && task
                                && check.is_some_and(|input| self.arena.parent(input) == Some(c))
                            {
                                self.flush_inline_run(&mut inline_run, &mut content)?;
                                let mut p = Attrs::new();
                                self.attrs(c, &["id"], |_| false);
                                self.id(c, &mut p)?;
                                let mut inner = Vec::new();
                                for &child in self.arena.children(c) {
                                    self.inline(child, &mut inner, &[], check)?;
                                }
                                content.push(self.node("paragraph", p, inner)?);
                            } else if let Some(child_tag) = self.arena.node_name(c)
                                && !self.is_escape_node(c)
                                && is_block_tag(child_tag)
                            {
                                self.flush_inline_run(&mut inline_run, &mut content)?;
                                content.extend(self.block(c, child_tag)?);
                            } else if !self.arena.is_ascii_empty(c) || !inline_run.is_empty() {
                                inline_run.push(c);
                            }
                        }
                        self.flush_inline_run(&mut inline_run, &mut content)?;
                        let content = self.nonempty(content)?;
                        items.push(self.node(if task { "taskItem" } else { "listItem" }, flags, content)?);
                    }
                    if items.is_empty() {
                        self.warn("Empty HTML list cannot be represented");
                        return Ok(vec![]);
                    }
                    (
                        if task {
                            "taskList"
                        } else if tag == "ol" {
                            "orderedList"
                        } else {
                            "bulletList"
                        },
                        items,
                    )
                }
                "blockquote" => {
                    self.attrs(n, &["id"], |_| false);
                    self.id(n, &mut attrs)?;
                    let children = self.blocks(self.arena.children(n))?;
                    ("blockquote", self.nonempty(children)?)
                }
                "hr" => {
                    self.attrs(n, &[], |_| false);
                    ("horizontalRule", vec![])
                }
                "pre" => {
                    self.attrs(n, &["id", "class"], |s| s == "ox-mermaid" || lang(s).is_some());
                    let code = self
                        .arena
                        .first_element_child(n)
                        .filter(|&c| self.name(c, "code"));
                    if let Some(code) = code {
                        self.attrs(code, &["class"], |s| lang(s).is_some());
                        if self.arena.children(code).iter().any(|&c| {
                            !self.arena.is_text(c) && !self.is_guard_span(c) && !self.is_escape_node(c)
                        }) {
                            self.warn("Unsupported code block markup");
                        }
                    }
                    if self.arena.children(n).iter().any(|&c| {
                        !self.arena.is_text(c)
                            && !self.is_guard_span(c)
                            && !self.is_escape_node(c)
                            && code.is_none_or(|code| c != code)
                    }) {
                        self.warn("Unsupported preformatted block markup");
                    }
                    if self.class(n, "ox-mermaid") {
                        if self.arena.has_attr(n, "id") {
                            self.warn("Mermaid bookmark is not supported");
                        }
                        let text = self.flattened_attr(n, "code", MAX_MERMAID);
                        self.string_attr(&mut attrs, "code", &text)?;
                        ("mermaid", vec![])
                    } else {
                        self.id(n, &mut attrs)?;
                        let classes = code
                            .and_then(|c| self.arena.class(c))
                            .or_else(|| self.arena.class(n))
                            .unwrap_or_default();
                        if let Some(lang) = classes.split_ascii_whitespace().find_map(lang) {
                            if safe_language(lang) {
                                self.string_attr(&mut attrs, "language", lang)?;
                            } else {
                                self.warn("Unsupported or oversized HTML attribute language");
                            }
                        }
                        let mut children = Vec::new();
                        for text in self.arena.descendant_text_slices(n) {
                            let mut rest = text;
                            while !rest.is_empty() {
                                let end = rest.floor_char_boundary(rest.len().min(MAX_TEXT_NODE));
                                self.text_node_inner(&rest[..end], &[], &mut children, true)?;
                                rest = &rest[end..];
                            }
                        }
                        self.merge_next_text = false;
                        ("codeBlock", children)
                    }
                }
                "table" => {
                    self.attrs(n, &["id"], |_| false);
                    self.id(n, &mut attrs)?;
                    let mut raw_rows = Vec::new();
                    let mut next_group = 0usize;
                    let mut direct_group: Option<usize> = None;
                    for &child in self.arena.children(n) {
                        if self.arena.is_ascii_empty(child) {
                            continue;
                        }
                        if self.name(child, "tr") {
                            let group_id = *direct_group.get_or_insert_with(|| {
                                let id = next_group;
                                next_group += 1;
                                id
                            });
                            raw_rows.push(ParsedRow {
                                cells: self.row_cells(child)?,
                                group_id,
                            });
                        } else if self.name(child, "tbody")
                            || self.name(child, "thead")
                            || self.name(child, "tfoot")
                        {
                            direct_group = None;
                            let group_id = next_group;
                            next_group += 1;
                            self.attrs(child, &[], |_| false);
                            for &row in self.arena.children(child) {
                                if self.arena.is_ascii_empty(row) {
                                    continue;
                                }
                                if self.name(row, "tr") {
                                    raw_rows.push(ParsedRow {
                                        cells: self.row_cells(row)?,
                                        group_id,
                                    });
                                } else {
                                    self.warn("Unsupported child in HTML table group");
                                }
                            }
                        } else {
                            self.warn("Unsupported child in HTML table");
                        }
                    }
                    let Some(rows) = self.build_table_rows(raw_rows)? else {
                        return Ok(vec![]);
                    };
                    ("table", rows)
                }
                "div" if self.arena.has_attr(n, "drawio-diagram") || self.class(n, "ox-drawing") => {
                    self.attrs(n, &["id", "class", "drawio-diagram"], |s| {
                        matches!(s, "ox-drawing" | "drawio" | "excalidraw")
                    });
                    self.id(n, &mut attrs)?;
                    let kind = if self.class(n, "excalidraw") && !self.arena.has_attr(n, "drawio-diagram") {
                        "excalidraw"
                    } else {
                        "drawio"
                    };
                    self.string_attr(&mut attrs, "kind", kind)?;
                    if let Some(scene) = self.arena.attr(n, "drawio-diagram") {
                        if scene.len() <= MAX_SCENE
                            && json_string_bytes(scene) <= MAX_SCENE
                            && !scene.contains('\0')
                        {
                            self.string_attr(&mut attrs, "scene", scene)?;
                        } else {
                            self.warn("Unsupported or oversized HTML attribute drawio-diagram");
                        }
                    }
                    if let Some(img) = self.arena.first_element_child(n).filter(|&i| self.name(i, "img")) {
                        if let Some(mut image) = self.image(img)? {
                            if image.remove("title").is_some() {
                                self.warn("Drawing preview title cannot be represented");
                            }
                            attrs.extend(image);
                        }
                        if self
                            .arena
                            .children(n)
                            .iter()
                            .any(|&c| c != img && !self.arena.is_ascii_empty(c))
                        {
                            self.warn("Unsupported drawing wrapper content");
                        }
                    } else {
                        let alt = self.flattened_attr(n, "alt", 4096);
                        self.string_attr(&mut attrs, "alt", &alt)?;
                        if self.arena.children(n).iter().any(|&c| {
                            !self.arena.is_text(c) && !self.is_escape_node(c) && !self.is_guard_span(c)
                        }) {
                            self.warn("Unsupported drawing wrapper content");
                        }
                    }
                    ("drawing", vec![])
                }
                _ => {
                    self.attrs(n, &[], |_| false);
                    if tag != "div" {
                        self.unsupported_element(tag);
                    }
                    return self.blocks(self.arena.children(n));
                }
            };
        Ok(vec![self.node(kind, attrs, children)?])
    }

    fn table_span(&mut self, n: NodeId, key: &str) -> Option<usize> {
        let raw = self.arena.attr(n, key)?;
        let digits = raw.strip_prefix('+').unwrap_or(raw);
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            let trimmed = digits.trim_start_matches('0');
            if !trimmed.is_empty() {
                return Some(trimmed.parse::<usize>().unwrap_or(usize::MAX));
            }
        }
        self.warn(format!("Unsupported value for HTML {key}"));
        None
    }

    fn row_cells(&mut self, row: NodeId) -> Bounded<Option<Vec<ParsedCell>>> {
        self.attrs(row, &[], |_| false);
        let mut cells = Vec::new();
        for &cell in self.arena.children(row) {
            if self.arena.is_ascii_empty(cell) {
                continue;
            }
            let kind = if self.name(cell, "th") {
                "tableHeader"
            } else if self.name(cell, "td") {
                "tableCell"
            } else {
                self.warn("Unsupported child in HTML table row");
                continue;
            };
            self.attrs(cell, &["colspan", "rowspan"], |_| false);
            let colspan = self.table_span(cell, "colspan");
            let rowspan = self.table_span(cell, "rowspan");
            let children = self.blocks(self.arena.children(cell))?;
            let children = self.nonempty(children)?;
            cells.push(ParsedCell {
                kind,
                children,
                colspan,
                rowspan,
            });
        }
        if cells.is_empty() {
            self.warn("Empty HTML table row cannot be represented");
            return Ok(None);
        }
        Ok(Some(cells))
    }

    fn build_table_rows(&mut self, raw_rows: Vec<ParsedRow>) -> Bounded<Option<Vec<Emitted>>> {
        let total_orig = raw_rows.len();
        let mut prefix_kept = Vec::with_capacity(total_orig + 1);
        prefix_kept.push(0usize);
        for row in &raw_rows {
            let next = prefix_kept.last().copied().unwrap_or(0) + usize::from(row.cells.is_some());
            prefix_kept.push(next);
        }
        let kept_count = prefix_kept[total_orig];
        if kept_count == 0 {
            self.warn("Empty HTML table cannot be represented");
            return Ok(None);
        }
        if kept_count > MAX_TABLE_ROWS {
            self.warn("Unsupported HTML table geometry cannot be represented");
            return Ok(None);
        }
        let mut group_end = vec![total_orig; total_orig];
        let mut i = 0;
        while i < total_orig {
            let group = raw_rows[i].group_id;
            let mut end = i + 1;
            while end < total_orig && raw_rows[end].group_id == group {
                end += 1;
            }
            for slot in &mut group_end[i..end] {
                *slot = end;
            }
            i = end;
        }

        let mut occupied = [0usize; MAX_TABLE_COLS];
        let mut compacted_rows: Vec<Vec<ParsedCell>> = Vec::with_capacity(kept_count);
        for (orig_r, row) in raw_rows.into_iter().enumerate() {
            let Some(cells) = row.cells else {
                continue;
            };
            let kept_r = prefix_kept[orig_r];
            let mut col = 0usize;
            let mut row_plan = Vec::with_capacity(cells.len());
            for mut cell in cells {
                while occupied.get(col).is_some_and(|&until| until > kept_r) {
                    col += 1;
                }
                let width = cell.colspan.unwrap_or(1);
                if width > MAX_TABLE_COLS {
                    self.warn("Unsupported HTML table geometry cannot be represented");
                    return Ok(None);
                }
                let raw_height = cell.rowspan.unwrap_or(1);
                let g_end = group_end[orig_r];
                let clamped_orig_end = orig_r.saturating_add(raw_height).min(g_end);
                if orig_r.saturating_add(raw_height) > g_end {
                    self.warn("Unsupported HTML table geometry cannot be represented");
                }
                let height = (prefix_kept[clamped_orig_end] - kept_r).max(1);
                if height > 64 {
                    self.warn("Unsupported HTML table geometry cannot be represented");
                    return Ok(None);
                }
                let Some(span) = occupied.get_mut(col..col + width) else {
                    self.warn("Unsupported HTML table geometry cannot be represented");
                    return Ok(None);
                };
                if span.iter().any(|&until| until > kept_r) {
                    self.warn("Unsupported HTML table geometry cannot be represented");
                    return Ok(None);
                }
                span.fill(kept_r + height);
                col += width;
                cell.rowspan = cell.rowspan.and_then(|raw| {
                    if height > 1 {
                        Some(height)
                    } else if raw == 1 {
                        Some(1)
                    } else {
                        None
                    }
                });
                row_plan.push(cell);
            }
            compacted_rows.push(row_plan);
        }

        let mut emitted_rows = Vec::with_capacity(compacted_rows.len());
        for row_plan in compacted_rows {
            let mut emitted_cells = Vec::with_capacity(row_plan.len());
            for cell in row_plan {
                let mut attrs = Attrs::new();
                if let Some(c) = cell.colspan {
                    self.scalar_attr(&mut attrs, "colspan", json!(c))?;
                }
                if let Some(r) = cell.rowspan {
                    self.scalar_attr(&mut attrs, "rowspan", json!(r))?;
                }
                emitted_cells.push(self.node(cell.kind, attrs, cell.children)?);
            }
            emitted_rows.push(self.node("tableRow", Attrs::new(), emitted_cells)?);
        }
        Ok(Some(emitted_rows))
    }

    fn integer(&mut self, n: NodeId, attrs: &mut Attrs, key: &str, max: u64) -> Bounded<()> {
        if let Some(raw) = self.arena.attr(n, key) {
            if raw.len() <= 20
                && let Ok(int) = raw.parse::<u64>()
                && (1..=max).contains(&int)
            {
                self.scalar_attr(attrs, key, json!(int))?;
            } else {
                self.warn(format!("Unsupported value for HTML {key}"));
            }
        }
        Ok(())
    }
}

fn lang(class: &str) -> Option<&str> {
    class
        .strip_prefix("language-")
        .or_else(|| class.strip_prefix("lang-"))
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::render_plain_text;

    fn repeated_link_text(title_bytes: usize) -> String {
        format!(
            "<p><a href=\"/reference\" title=\"{}\">{}</a></p>",
            "z".repeat(title_bytes),
            "<span>x</span>".repeat(3000)
        )
    }

    #[test]
    fn oversized_link_title_is_omitted_before_repeating_the_mark() {
        let projected = from_html(&repeated_link_text(8192));
        assert!(
            projected
                .warnings
                .iter()
                .any(|w| w.message().contains("attribute title"))
        );
        assert_eq!(render_plain_text(&projected.doc), "x".repeat(3000));
        assert!(projected.doc.as_json().to_string().len() < MAX_BYTES / 4);
    }

    #[test]
    fn permitted_link_title_cannot_amplify_output_past_byte_budget() {
        let html = repeated_link_text(4096);
        for projected in [from_html(&html), from_markdown(&html)] {
            assert_eq!(projected.doc, Doc::empty());
            assert!(
                projected
                    .warnings
                    .iter()
                    .any(|w| w.message().contains("output budget"))
            );
        }
    }

    #[test]
    fn parser_enforces_dom_node_budget_during_tree_construction() {
        // Active formatting-element reconstruction bomb: a small number of
        // source tokens (`<p>x`) would cause html5ever to reconstruct 12+
        // formatting elements per paragraph without a parse-time TreeSink cap.
        let formatting_bomb = format!(
            "{}{}",
            "<p><b><i><u><s><a href='/a'><small><big><tt><font><em><strong><code>",
            "<p>x".repeat(1200)
        );
        assert!(formatting_bomb.len() < 10_000);
        assert!(parse_bounded_fragment(&formatting_bomb).is_err());

        for (label, payload) in [
            ("formatting_bomb", formatting_bomb),
            ("open_b", "<b>".repeat(MAX_NODES + 100)),
            ("close_p", "</p>".repeat(MAX_NODES + 100)),
            ("abrupt_comment", "<!-->".repeat(MAX_NODES + 100)),
            ("bang_comment", "<!---x--!>".repeat(MAX_NODES + 100)),
            ("bogus_comment", "</1>".repeat(MAX_NODES + 100)),
            ("bogus_quote", format!("<!\">{}", "<b>".repeat(MAX_NODES + 100))),
            (
                "unquoted_attr_quote",
                format!("<a x=1\">{}", "<b>".repeat(MAX_NODES + 100)),
            ),
            (
                "svg_title",
                format!("<svg><title>{}", "<b>".repeat(MAX_NODES + 100)),
            ),
            (
                "alternating_entity",
                format!("<p>{}</p>", "&#91;a".repeat(MAX_NODES)),
            ),
        ] {
            assert!(payload.len() <= MAX_BYTES, "{label}");
            let projected = from_html(&payload);
            assert_eq!(projected.doc, Doc::empty(), "{label}");
            assert!(
                projected
                    .warnings
                    .iter()
                    .any(|w| w.message().contains("node or nesting limits")),
                "{label}: {:?}",
                projected.warnings
            );
        }

        let quoted_lt = format!("<p><img src=\"/a.png\" alt=\"{}\"></p>", "<b>".repeat(1200));
        let arena = parse_bounded_fragment(&quoted_lt).expect("quoted attribute fits");
        assert!(arena.allocated_nodes() < 16);
    }

    #[test]
    fn parser_bounds_pending_table_text_before_flush() {
        use super::super::dom::parse_bounded_fragment_with_stats;

        let null_split = format!("<table>{}", "a\0".repeat(50_000));
        assert!(null_split.len() <= MAX_BYTES);
        let (res, stats) = parse_bounded_fragment_with_stats(&null_split);
        assert!(res.is_err());
        assert!(stats.allocated_nodes < 16);
        assert!(stats.pending_char_tokens <= MAX_NODES + 16);
        assert!(stats.pending_char_bytes <= MAX_BYTES);
        assert!(stats.forwarded_text_bytes <= 2 * MAX_BYTES);

        let entity_split = format!("<table>{}", "&#91;".repeat(20_000));
        assert!(entity_split.len() <= MAX_BYTES);
        let (res, stats) = parse_bounded_fragment_with_stats(&entity_split);
        assert!(res.is_err());
        assert!(stats.allocated_nodes < 16);
        assert!(stats.pending_char_tokens <= MAX_NODES + 16);
        assert!(stats.pending_char_bytes <= MAX_BYTES);

        let doctype_split = format!("<table>{}", "a<!doctype html>".repeat(20_000));
        assert!(doctype_split.len() <= MAX_BYTES);
        let (res, stats) = parse_bounded_fragment_with_stats(&doctype_split);
        assert!(res.is_err());
        assert!(stats.allocated_nodes < 16);
        assert!(stats.pending_char_tokens <= MAX_NODES + 16);
        assert!(stats.pending_char_bytes <= MAX_BYTES);

        let marker_heavy = format!("<table>{}", "\u{FDD0}".repeat(500_000));
        assert!(marker_heavy.len() <= MAX_BYTES);
        let (res, stats) = parse_bounded_fragment_with_stats(&marker_heavy);
        assert!(res.is_err());
        assert!(stats.allocated_nodes < 16);
        assert!(stats.pending_char_bytes <= MAX_BYTES);

        let projected = from_html(&null_split);
        assert_eq!(projected.doc, Doc::empty());
        assert!(
            projected
                .warnings
                .iter()
                .any(|w| w.message().contains("node or nesting limits"))
        );
    }
}
