use std::collections::BTreeSet;

use dom_query::{Document, NodeRef};
use serde_json::{Map, Value, json};

use super::{
    schema::Doc,
    validate::{
        MAX_BYTES, MAX_CELLS, MAX_DEPTH, MAX_MERMAID, MAX_NODES, MAX_SCENE, MAX_TEXT_NODE, include, safe_id,
        safe_language, safe_url, validate,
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
}

type Attrs = Map<String, Value>;

#[derive(Debug)]
struct Limit;

type Bounded<T> = Result<T, Limit>;

struct Emitted {
    value: Value,
    depth: usize,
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
        lossless: warnings.is_empty(),
        warnings: warnings.into_iter().collect(),
    }
}

fn rejected(reason: &str) -> ConversionResult {
    result(Doc::empty(), BTreeSet::from([ConversionWarning(reason.into())]))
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
    from_html_inner(html, None, html, false, false)
}

fn decode_symbol_entity(bytes: &[u8]) -> Option<(usize, char)> {
    if bytes.first() != Some(&b'&') {
        return None;
    }
    for &(name, ch) in &[
        (b"&lsqb;" as &[u8], '['),
        (b"&lbrack;", '['),
        (b"&rsqb;", ']'),
        (b"&rbrack;", ']'),
        (b"&lcub;", '{'),
        (b"&lbrace;", '{'),
        (b"&rcub;", '}'),
        (b"&rbrace;", '}'),
    ] {
        if bytes.starts_with(name) {
            return Some((name.len(), ch));
        }
    }
    if bytes.get(1) != Some(&b'#') {
        return None;
    }
    let (radix, mut j) = match bytes.get(2) {
        Some(b'x' | b'X') => (16u32, 3usize),
        _ => (10u32, 2usize),
    };
    let start_digits = j;
    let mut value: u32 = 0;
    while j < bytes.len() {
        let d = match bytes[j] {
            b'0'..=b'9' => u32::from(bytes[j] - b'0'),
            b'a'..=b'f' if radix == 16 => u32::from(bytes[j] - b'a') + 10,
            b'A'..=b'F' if radix == 16 => u32::from(bytes[j] - b'A') + 10,
            _ => break,
        };
        value = value.saturating_mul(radix).saturating_add(d);
        j += 1;
    }
    if j == start_digits {
        return None;
    }
    if bytes.get(j) == Some(&b';') {
        j += 1;
    }
    let ch = match value {
        91 => '[',
        93 => ']',
        123 => '{',
        125 => '}',
        _ => return None,
    };
    Some((j, ch))
}

fn raw_text_html_tag(name: &str) -> Option<&'static str> {
    ["script", "style", "textarea", "title", "xmp", "plaintext"]
        .into_iter()
        .find(|tag| name.eq_ignore_ascii_case(tag))
}

fn foreign_breakout_or_integration_tag(name: &str) -> bool {
    [
        "b",
        "big",
        "blockquote",
        "body",
        "br",
        "center",
        "code",
        "dd",
        "desc",
        "div",
        "dl",
        "dt",
        "em",
        "embed",
        "foreignobject",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "head",
        "hr",
        "i",
        "img",
        "li",
        "listing",
        "menu",
        "meta",
        "nobr",
        "ol",
        "p",
        "pre",
        "ruby",
        "s",
        "small",
        "span",
        "strong",
        "strike",
        "sub",
        "sup",
        "table",
        "title",
        "tt",
        "u",
        "ul",
        "var",
        "annotation-xml",
    ]
    .into_iter()
    .any(|tag| name.eq_ignore_ascii_case(tag))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HtmlTagState {
    TagName,
    BeforeAttrName,
    AttrName,
    AfterAttrName,
    BeforeAttrValue,
    UnquotedAttrValue,
    QuotedAttrValue(u8),
}

/// Conservatively bounds HTML tag, comment, and declaration tokens before
/// `Document::fragment` allocates an arena. Because this preflight never skips
/// bytes for quotes, comments, or raw-text modes, tokenizer or namespace quirks
/// cannot hide tag-dense payloads from the pre-DOM bound.
fn html_tag_budget_fits(html: &str) -> bool {
    const MAX_TAG_TOKENS: usize = MAX_NODES + 2048;
    let bytes = html.as_bytes();
    let mut open_like = 0usize;
    let mut close_like = 0usize;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'<' {
            let next = bytes[i + 1];
            if next == b'/' {
                close_like += 1;
                if close_like > MAX_TAG_TOKENS {
                    return false;
                }
            } else if next.is_ascii_alphabetic() || matches!(next, b'!' | b'?') {
                open_like += 1;
                if open_like > MAX_TAG_TOKENS {
                    return false;
                }
            }
        }
        i += 1;
    }
    true
}

/// Wraps HTML character references that decode to `[`, `]`, `{`, or `}` outside
/// tags, comments, and raw-text elements in the internal unforgeable escape tag
/// so `from_html` never promotes entity-encoded brackets or braces into active
/// wikilinks or includes.
fn guard_html_entities<'a>(html: &'a str, esc_tag: &str) -> Result<std::borrow::Cow<'a, str>, &'static str> {
    if !html.contains('&') {
        return Ok(std::borrow::Cow::Borrowed(html));
    }
    let bytes = html.as_bytes();
    let mut out = String::new();
    let mut last = 0usize;
    let mut i = 0usize;
    let mut wrapped = 0usize;
    let mut in_comment = false;
    let mut in_bogus_comment = false;
    let mut tag_state: Option<HtmlTagState> = None;
    let mut pending_foreign = false;
    let mut pending_raw_text: Option<&'static str> = None;
    let mut last_tag_byte = 0u8;
    let mut in_foreign = false;
    let mut raw_text: Option<&'static str> = None;

    while i < bytes.len() {
        if in_comment {
            if bytes[i..].starts_with(b"-->") {
                in_comment = false;
                i += 3;
            } else if bytes[i..].starts_with(b"--!>") {
                in_comment = false;
                i += 4;
            } else {
                i += 1;
            }
            continue;
        }
        if in_bogus_comment {
            if bytes[i] == b'>' {
                in_bogus_comment = false;
            }
            i += 1;
            continue;
        }
        if let Some(state) = tag_state {
            let b = bytes[i];
            let next_state = match state {
                HtmlTagState::TagName => match b {
                    b'>' => None,
                    b'/' => Some(HtmlTagState::BeforeAttrName),
                    _ if b.is_ascii_whitespace() => Some(HtmlTagState::BeforeAttrName),
                    _ => Some(HtmlTagState::TagName),
                },
                HtmlTagState::BeforeAttrName => match b {
                    b'>' => None,
                    b'/' => Some(HtmlTagState::BeforeAttrName),
                    _ if b.is_ascii_whitespace() => Some(HtmlTagState::BeforeAttrName),
                    _ => Some(HtmlTagState::AttrName),
                },
                HtmlTagState::AttrName => match b {
                    b'>' => None,
                    b'=' => Some(HtmlTagState::BeforeAttrValue),
                    b'/' => Some(HtmlTagState::BeforeAttrName),
                    _ if b.is_ascii_whitespace() => Some(HtmlTagState::AfterAttrName),
                    _ => Some(HtmlTagState::AttrName),
                },
                HtmlTagState::AfterAttrName => match b {
                    b'>' => None,
                    b'=' => Some(HtmlTagState::BeforeAttrValue),
                    b'/' => Some(HtmlTagState::BeforeAttrName),
                    _ if b.is_ascii_whitespace() => Some(HtmlTagState::AfterAttrName),
                    _ => Some(HtmlTagState::AttrName),
                },
                HtmlTagState::BeforeAttrValue => match b {
                    b'>' => None,
                    b'"' | b'\'' => Some(HtmlTagState::QuotedAttrValue(b)),
                    _ if b.is_ascii_whitespace() => Some(HtmlTagState::BeforeAttrValue),
                    _ => Some(HtmlTagState::UnquotedAttrValue),
                },
                HtmlTagState::UnquotedAttrValue => match b {
                    b'>' => None,
                    _ if b.is_ascii_whitespace() => Some(HtmlTagState::BeforeAttrName),
                    _ => Some(HtmlTagState::UnquotedAttrValue),
                },
                HtmlTagState::QuotedAttrValue(q) => {
                    if b == q {
                        Some(HtmlTagState::BeforeAttrName)
                    } else {
                        Some(HtmlTagState::QuotedAttrValue(q))
                    }
                }
            };
            if next_state.is_none() {
                if pending_foreign && last_tag_byte != b'/' {
                    in_foreign = true;
                }
                if let Some(raw) = pending_raw_text {
                    raw_text = Some(raw);
                }
                pending_foreign = false;
                pending_raw_text = None;
                last_tag_byte = 0;
            } else if !b.is_ascii_whitespace() {
                last_tag_byte = b;
            }
            tag_state = next_state;
            i += 1;
            continue;
        }
        if let Some(active_raw) = raw_text {
            if active_raw != "plaintext" && bytes[i] == b'<' && bytes.get(i + 1) == Some(&b'/') {
                let name_start = i + 2;
                let mut name_end = name_start;
                while name_end < bytes.len()
                    && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'-')
                {
                    name_end += 1;
                }
                let valid_delim = bytes
                    .get(name_end)
                    .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'));
                if valid_delim && html[name_start..name_end].eq_ignore_ascii_case(active_raw) {
                    raw_text = None;
                    tag_state = Some(HtmlTagState::TagName);
                    i = name_end;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            i += 4;
            if bytes.get(i) == Some(&b'>') {
                i += 1;
            } else if bytes[i..].starts_with(b"->") {
                i += 2;
            } else {
                in_comment = true;
            }
            continue;
        }
        if bytes[i] == b'<'
            && let Some(&next) = bytes.get(i + 1)
            && (next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?'))
        {
            let close = next == b'/';
            let bogus = matches!(next, b'!' | b'?')
                || (close && !bytes.get(i + 2).is_some_and(u8::is_ascii_alphabetic));
            if bogus {
                in_bogus_comment = true;
                i += 2;
                continue;
            }
            let name_start = i + 1 + usize::from(close);
            let mut name_end = name_start;
            while name_end < bytes.len()
                && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'-')
            {
                name_end += 1;
            }
            let tag_name = &html[name_start..name_end];
            let valid_delim = bytes
                .get(name_end)
                .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'));
            if valid_delim {
                if close {
                    if tag_name.eq_ignore_ascii_case("svg") || tag_name.eq_ignore_ascii_case("math") {
                        in_foreign = false;
                    }
                } else if tag_name.eq_ignore_ascii_case("svg") || tag_name.eq_ignore_ascii_case("math") {
                    pending_foreign = true;
                } else if in_foreign {
                    if foreign_breakout_or_integration_tag(tag_name) {
                        in_foreign = false;
                    }
                } else if let Some(raw) = raw_text_html_tag(tag_name) {
                    pending_raw_text = Some(raw);
                }
            }
            tag_state = Some(HtmlTagState::TagName);
            last_tag_byte = 0;
            i = name_end;
            continue;
        }
        if bytes[i] == b'&'
            && let Some((len, ch)) = decode_symbol_entity(&bytes[i..])
        {
            wrapped += 1;
            if wrapped > MAX_NODES {
                return Err("HTML exceeds conversion node or nesting limits");
            }
            if out.is_empty() {
                out.reserve(html.len() + 64);
            }
            out.push_str(&html[last..i]);
            out.push('<');
            out.push_str(esc_tag);
            out.push('>');
            out.push(ch);
            out.push_str("</");
            out.push_str(esc_tag);
            out.push('>');
            if out.len() > MAX_BYTES {
                return Err("HTML input exceeds 2 MiB");
            }
            i += len;
            last = i;
            continue;
        }
        i += 1;
    }
    if out.is_empty() {
        Ok(std::borrow::Cow::Borrowed(html))
    } else {
        out.push_str(&html[last..]);
        if out.len() <= MAX_BYTES {
            Ok(std::borrow::Cow::Owned(out))
        } else {
            Err("HTML input exceeds 2 MiB")
        }
    }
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
    wrapped_markdown_escapes: bool,
) -> ConversionResult {
    if raw_html.len() > MAX_BYTES {
        return rejected("HTML input exceeds 2 MiB");
    }
    if !html_tag_budget_fits(raw_html) {
        return rejected("HTML exceeds conversion node or nesting limits");
    }
    let owned_tag;
    let effective_tag = if let Some(tag) = escape_tag {
        Some(tag)
    } else if raw_html.contains('&') {
        owned_tag = unique_escape_tag(raw_html);
        Some(owned_tag.as_str())
    } else {
        None
    };
    let html = match effective_tag {
        Some(tag) => match guard_html_entities(raw_html, tag) {
            Ok(guarded) => guarded,
            Err(reason) => return rejected(reason),
        },
        None => std::borrow::Cow::Borrowed(raw_html),
    };
    if matches!(html, std::borrow::Cow::Owned(_)) && !html_tag_budget_fits(html.as_ref()) {
        return rejected("HTML exceeds conversion node or nesting limits");
    }
    let dom = Document::fragment(html.as_ref());
    let Some(root) = dom.root().first_element_child() else {
        return result(Doc::empty(), BTreeSet::new());
    };
    // Bound DOM depth before recursive processing. HTML parsing uses an arena,
    // so even very deeply nested input does not recurse during destruction.
    let mut budget = 0;
    if !dom_fits(root, 0, &mut budget) {
        return rejected("HTML exceeds conversion node or nesting limits");
    }
    let mut converter = Converter {
        escape_tag: effective_tag,
        ..Converter::default()
    };
    let output = converter
        .blocks(root.children_it(false))
        .and_then(|children| converter.node("doc", Attrs::new(), children));
    let Ok(output) = output else {
        converter.warnings.insert(ConversionWarning(
            "Legacy content exceeds the conversion output budget".into(),
        ));
        return result(Doc::empty(), converter.warnings);
    };
    let doc = match validate(&output.value) {
        Ok(doc) => doc,
        Err(error) => {
            converter.warn(format!("Legacy structure exceeds schema v1: {error}"));
            Doc::empty()
        }
    };
    // Cross-check exact graph wikilinks (across the full document budget) and
    // PageIncludeParser include tags (against the original unguarded legacy DOM)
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
    let source_includes = if wrapped_markdown_escapes {
        let tag = escape_tag.unwrap_or_default();
        let unguarded = raw_html
            .replace(&format!("<{tag}>"), "")
            .replace(&format!("</{tag}>"), "");
        let orig_dom = Document::fragment(unguarded.as_str());
        orig_dom
            .root()
            .first_element_child()
            .map_or_else(Vec::new, crate::references::active_include_tags)
    } else if matches!(html, std::borrow::Cow::Owned(_)) {
        let orig_dom = Document::fragment(raw_html);
        orig_dom
            .root()
            .first_element_child()
            .map_or_else(Vec::new, crate::references::active_include_tags)
    } else {
        crate::references::active_include_tags(root)
    };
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
    let mut wrapped_escapes = false;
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
                    wrapped_escapes = true;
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
                    wrapped_escapes = true;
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
    from_html_inner(&output.0, Some(&esc_tag), markdown, true, wrapped_escapes)
}

fn dom_fits(node: NodeRef<'_>, depth: usize, budget: &mut usize) -> bool {
    *budget += 1;
    depth <= MAX_DEPTH
        && *budget <= MAX_NODES
        && node
            .children_it(false)
            .all(|child| dom_fits(child, depth + 1, budget))
}

#[derive(Default)]
struct Converter<'a> {
    warnings: BTreeSet<ConversionWarning>,
    budget: Budget,
    escape_tag: Option<&'a str>,
    merge_next_text: bool,
}

fn class(node: NodeRef<'_>, name: &str) -> bool {
    node.class()
        .is_some_and(|classes| classes.split_ascii_whitespace().any(|c| c == name))
}

fn name(node: NodeRef<'_>, expected: &str) -> bool {
    node.node_name().is_some_and(|n| n.as_ref() == expected)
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
    if digits_len == 0 || inner[..digits_len].parse::<u64>().is_err() {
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

fn checkbox(node: NodeRef<'_>) -> Option<NodeRef<'_>> {
    let first = node.children_it(false).find(|n| !n.is_ascii_empty())?;
    let input = if name(first, "p") {
        first.children_it(false).find(|n| !n.is_ascii_empty())?
    } else {
        first
    };
    (name(input, "input")
        && input
            .attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("checkbox")))
    .then_some(input)
}

impl Converter<'_> {
    fn is_escape_tag(&self, tag: &str) -> bool {
        self.escape_tag.is_some_and(|esc| esc == tag)
    }

    fn is_escape_node(&self, node: NodeRef<'_>) -> bool {
        self.escape_tag
            .is_some_and(|esc| node.node_name().is_some_and(|n| n.as_ref() == esc))
    }

    fn is_guard_span(&self, node: NodeRef<'_>) -> bool {
        name(node, "span")
            && node.attrs().is_empty()
            && node
                .children_it(false)
                .all(|child| child.is_text() || self.is_escape_node(child))
            && matches!(node.text().as_ref(), "{" | "[")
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

    fn attrs(&mut self, n: NodeRef<'_>, keys: &[&str], classes: impl Fn(&str) -> bool) {
        for a in n.attrs() {
            if !keys.contains(&a.name.local.as_ref()) || !a.name.ns.is_empty() {
                let key: String = a.name.local.chars().take(80).collect();
                self.warn(format!("Unsupported HTML attribute {key}"));
            }
        }
        if let Some(value) = n.class() {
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

    fn copy_attr(&mut self, node: NodeRef<'_>, attrs: &mut Attrs, key: &str, max: usize) -> Bounded<()> {
        if let Some(value) = node.attr(key) {
            if value.len() <= max && !value.contains('\0') {
                self.string_attr(attrs, key, &value)?;
            } else {
                self.warn(format!("Unsupported or oversized HTML attribute {key}"));
            }
        }
        Ok(())
    }

    fn id(&mut self, n: NodeRef<'_>, attrs: &mut Attrs) -> Bounded<()> {
        if let Some(id) = n.attr("id") {
            if safe_id(&id) {
                self.string_attr(attrs, "id", &id)?;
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

    fn flattened_attr(&mut self, n: NodeRef<'_>, key: &str, max: usize) -> String {
        let mut text = String::new();
        for child in n.descendants_it().filter(|n| n.is_text()) {
            let slice = child.text();
            if text.len() + slice.len() > max || slice.contains('\0') {
                self.warn(format!("Unsupported or oversized HTML attribute {key}"));
                return String::new();
            }
            text.push_str(&slice);
        }
        text
    }

    fn blocks<'a>(&mut self, nodes: impl Iterator<Item = NodeRef<'a>>) -> Bounded<Vec<Emitted>> {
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
        let mut blocks = Vec::new();
        let mut inline = Vec::new();
        let nodes: Vec<NodeRef<'a>> = nodes.collect();
        for (idx, &n) in nodes.iter().enumerate() {
            let tag = n.node_name().unwrap_or_default();
            if is_block_tag(tag.as_ref()) {
                if !inline.is_empty() {
                    blocks.push(self.paragraph(std::mem::take(&mut inline))?);
                }
                blocks.extend(self.block(n, &tag)?);
            } else if tag.as_ref() == "img"
                && inline.is_empty()
                && nodes[idx + 1..]
                    .iter()
                    .find(|next| !next.is_text() || !next.is_ascii_empty())
                    .is_none_or(|next| {
                        next.node_name()
                            .is_some_and(|t| t.as_ref() == "img" || is_block_tag(t.as_ref()))
                    })
            {
                if let Some(attrs) = self.image(n)? {
                    blocks.push(self.node("image", attrs, vec![])?);
                }
            } else if !n.is_text() || !n.is_ascii_empty() || !inline.is_empty() {
                self.inline(n, &mut inline, &[], None)?;
            }
        }
        if !inline.is_empty() {
            blocks.push(self.paragraph(inline)?);
        }
        Ok(blocks)
    }

    fn inline_children(&mut self, n: NodeRef<'_>) -> Bounded<Vec<Emitted>> {
        let mut out = Vec::new();
        for child in n.children_it(false) {
            self.inline(child, &mut out, &[], None)?;
        }
        Ok(out)
    }

    fn inline(
        &mut self,
        n: NodeRef<'_>,
        out: &mut Vec<Emitted>,
        marks: &[&Mark],
        ignored: Option<NodeRef<'_>>,
    ) -> Bounded<()> {
        if ignored.is_some_and(|skip| skip.id == n.id) {
            return Ok(());
        }
        if n.is_text() {
            let text = n.text();
            if text.len() > MAX_TEXT_NODE {
                self.warn("Legacy text node exceeds 128 KiB");
            }
            self.text(&text, marks, out)?;
            return Ok(());
        }
        if n.is_comment() {
            self.warn("Unsupported HTML comment");
        }
        let Some(tag) = n.node_name() else { return Ok(()) };
        if self.is_escape_tag(tag.as_ref()) {
            let text = n.text();
            self.text_node_inner(&text, marks, out, true)?;
            return Ok(());
        }
        self.merge_next_text = false;
        let mut attrs = Attrs::new();
        let before_attrs = self.budget.serialized_bytes;
        let kind = match tag.as_ref() {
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
            "span" if class(n, "ox-mention") => {
                let classes = n.class().unwrap_or_default();
                if let Some(id) = classes
                    .split_ascii_whitespace()
                    .find_map(|s| s.strip_prefix("ox-user-")?.parse::<u32>().ok())
                {
                    self.attrs(n, &["class"], |s| {
                        s == "ox-mention" || s == format!("ox-user-{id}")
                    });
                    if !marks.is_empty()
                        || n.children_it(false)
                            .any(|c| !c.is_text() && !self.is_escape_node(c) && !self.is_guard_span(c))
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
                if n.attr("href").is_some_and(|s| safe_url(&s, true)) {
                    self.copy_attr(n, &mut attrs, "href", 4096)?;
                    self.copy_attr(n, &mut attrs, "title", 4096)?;
                    if let Some(value) = n.attr("target") {
                        if matches!(value.as_ref(), "_blank" | "_self") {
                            self.copy_attr(n, &mut attrs, "target", 6)?;
                        } else {
                            self.warn("Unsupported link target");
                        }
                    }
                    if n.attr("rel").is_some_and(|s| s.as_ref() != "noopener noreferrer") {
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
                self.unsupported_element(tag.as_ref());
                return Ok(());
            }
            _ => {
                self.unsupported_element(tag.as_ref());
                ""
            }
        };
        if tag.as_ref() != "a" {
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
        for child in n.children_it(false) {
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

    fn image(&mut self, n: NodeRef<'_>) -> Bounded<Option<Attrs>> {
        self.attrs(n, &["src", "alt", "title"], |_| false);
        if !n.attr("src").is_some_and(|src| safe_url(&src, false)) {
            self.warn("Unsafe or unsupported image URL");
            return Ok(None);
        }
        let mut attrs = Attrs::new();
        for key in ["src", "alt", "title"] {
            self.copy_attr(n, &mut attrs, key, 4096)?;
        }
        Ok(Some(attrs))
    }

    fn block(&mut self, n: NodeRef<'_>, tag: &str) -> Bounded<Vec<Emitted>> {
        let mut attrs = Attrs::new();
        let (kind, children) = match tag {
            "p" | "div" if class(n, "callout") => {
                let kind = ["info", "success", "warning", "danger"]
                    .into_iter()
                    .find(|c| class(n, c))
                    .unwrap_or("info");
                self.attrs(n, &["id", "class"], |s| s == "callout" || s == kind);
                self.id(n, &mut attrs)?;
                self.string_attr(&mut attrs, "kind", kind)?;
                let children = if tag == "p" {
                    {
                        let children = self.inline_children(n)?;
                        vec![self.paragraph(children)?]
                    }
                } else {
                    self.blocks(n.children_it(false))?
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
                self.scalar_attr(&mut attrs, "open", json!(n.has_attr("open")))?;
                let summary = n.children_it(false).find(|c| name(*c, "summary"));
                let text = summary.map_or_else(String::new, |s| {
                    self.attrs(s, &[], |_| false);
                    if s.children_it(false)
                        .any(|c| !c.is_text() && !self.is_escape_node(c) && !self.is_guard_span(c))
                    {
                        self.warn("Summary formatting cannot be represented");
                    }
                    self.flattened_attr(s, "summary", 4096)
                });
                self.string_attr(&mut attrs, "summary", &text)?;
                let children = self.blocks(
                    n.children_it(false)
                        .filter(|c| summary.is_none_or(|s| s.id != c.id)),
                )?;
                ("details", self.nonempty(children)?)
            }
            "ul" | "ol" => {
                self.attrs(n, &["id", "start", "class"], |s| {
                    s == "task-list" || s == "contains-task-list"
                });
                self.id(n, &mut attrs)?;
                if tag == "ol" {
                    self.integer(n, &mut attrs, "start", i32::MAX as u64)?;
                } else if n.has_attr("start") {
                    self.warn("Unsupported start on unordered list");
                }
                let task = tag == "ul"
                    && (class(n, "task-list")
                        || class(n, "contains-task-list")
                        || n.children_it(false)
                            .any(|c| name(c, "li") && checkbox(c).is_some()));
                let mut items = Vec::new();
                for li in n.children_it(false).filter(|c| !c.is_ascii_empty()) {
                    if !name(li, "li") {
                        self.warn("Unsupported child in HTML list");
                        continue;
                    }
                    self.attrs(li, &["class"], |s| s == "task-list-item");
                    let mut flags = Attrs::new();
                    let check = checkbox(li);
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
                            json!(check.is_some_and(|c| c.has_attr("checked"))),
                        )?;
                    }
                    let mut inline = Vec::new();
                    for c in li.children_it(false) {
                        if task && check.is_some_and(|input| input.id == c.id) {
                            continue;
                        }
                        if name(c, "p")
                            && task
                            && check.is_some_and(|input| input.parent().is_some_and(|p| p.id == c.id))
                        {
                            let mut p = Attrs::new();
                            self.attrs(c, &["id"], |_| false);
                            self.id(c, &mut p)?;
                            let mut inner = Vec::new();
                            for child in c.children_it(false) {
                                self.inline(child, &mut inner, &[], check)?;
                            }
                            content.push(self.node("paragraph", p, inner)?);
                        } else if c.is_element()
                            && !self.is_escape_node(c)
                            && !matches!(
                                c.node_name().unwrap_or_default().as_ref(),
                                "strong"
                                    | "b"
                                    | "em"
                                    | "i"
                                    | "u"
                                    | "s"
                                    | "del"
                                    | "code"
                                    | "a"
                                    | "img"
                                    | "br"
                                    | "span"
                                    | "input"
                            )
                        {
                            if !inline.is_empty() {
                                content.push(self.paragraph(std::mem::take(&mut inline))?);
                            }
                            content.extend(self.blocks(std::iter::once(c))?);
                        } else if !c.is_ascii_empty() || !inline.is_empty() {
                            self.inline(c, &mut inline, &[], None)?;
                        }
                    }
                    if !inline.is_empty() {
                        content.push(self.paragraph(inline)?);
                    }
                    let content = self.nonempty(content)?;
                    items.push(self.node(if task { "taskItem" } else { "listItem" }, flags, content)?);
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
                let children = self.blocks(n.children_it(false))?;
                ("blockquote", self.nonempty(children)?)
            }
            "hr" => {
                self.attrs(n, &[], |_| false);
                ("horizontalRule", vec![])
            }
            "pre" => {
                self.attrs(n, &["id", "class"], |s| s == "ox-mermaid" || lang(s).is_some());
                let code = n.first_element_child().filter(|c| name(*c, "code"));
                if let Some(code) = code {
                    self.attrs(code, &["class"], |s| lang(s).is_some());
                    if code
                        .children_it(false)
                        .any(|c| !c.is_text() && !self.is_guard_span(c) && !self.is_escape_node(c))
                    {
                        self.warn("Unsupported code block markup");
                    }
                }
                if n.children_it(false).any(|c| {
                    !c.is_text()
                        && !self.is_guard_span(c)
                        && !self.is_escape_node(c)
                        && code.is_none_or(|code| c.id != code.id)
                }) {
                    self.warn("Unsupported preformatted block markup");
                }
                if class(n, "ox-mermaid") {
                    if n.has_attr("id") {
                        self.warn("Mermaid bookmark is not supported");
                    }
                    let text = self.flattened_attr(n, "code", MAX_MERMAID);
                    self.string_attr(&mut attrs, "code", &text)?;
                    ("mermaid", vec![])
                } else {
                    self.id(n, &mut attrs)?;
                    let classes = code
                        .and_then(|c| c.class())
                        .or_else(|| n.class())
                        .unwrap_or_default();
                    if let Some(lang) = classes.split_ascii_whitespace().find_map(lang) {
                        if safe_language(lang) {
                            self.string_attr(&mut attrs, "language", lang)?;
                        } else {
                            self.warn("Unsupported or oversized HTML attribute language");
                        }
                    }
                    let mut children = Vec::new();
                    for child in n.descendants_it().filter(|n| n.is_text()) {
                        let text = child.text();
                        let mut rest = text.as_ref();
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
                let mut rows = Vec::new();
                for child in n.children_it(false).filter(|c| !c.is_ascii_empty()) {
                    if name(child, "tr") {
                        rows.push(self.row(child)?);
                    } else if name(child, "tbody") || name(child, "thead") || name(child, "tfoot") {
                        self.attrs(child, &[], |_| false);
                        for row in child.children_it(false).filter(|c| !c.is_ascii_empty()) {
                            if name(row, "tr") {
                                rows.push(self.row(row)?);
                            } else {
                                self.warn("Unsupported child in HTML table group");
                            }
                        }
                    } else {
                        self.warn("Unsupported child in HTML table");
                    }
                }
                ("table", rows)
            }
            "div" if n.has_attr("drawio-diagram") || class(n, "ox-drawing") => {
                self.attrs(n, &["id", "class", "drawio-diagram"], |s| {
                    matches!(s, "ox-drawing" | "drawio" | "excalidraw")
                });
                self.id(n, &mut attrs)?;
                let kind = if class(n, "excalidraw") && !n.has_attr("drawio-diagram") {
                    "excalidraw"
                } else {
                    "drawio"
                };
                self.string_attr(&mut attrs, "kind", kind)?;
                if let Some(scene) = n.attr("drawio-diagram") {
                    if scene.len() <= MAX_SCENE
                        && json_string_bytes(&scene) <= MAX_SCENE
                        && !scene.contains('\0')
                    {
                        self.string_attr(&mut attrs, "scene", &scene)?;
                    } else {
                        self.warn("Unsupported or oversized HTML attribute drawio-diagram");
                    }
                }
                if let Some(img) = n.first_element_child().filter(|i| name(*i, "img")) {
                    if let Some(mut image) = self.image(img)? {
                        if image.remove("title").is_some() {
                            self.warn("Drawing preview title cannot be represented");
                        }
                        attrs.extend(image);
                    }
                    if n.children_it(false)
                        .any(|c| c.id != img.id && !c.is_ascii_empty())
                    {
                        self.warn("Unsupported drawing wrapper content");
                    }
                } else {
                    let alt = self.flattened_attr(n, "alt", 4096);
                    self.string_attr(&mut attrs, "alt", &alt)?;
                    if n.children_it(false)
                        .any(|c| !c.is_text() && !self.is_escape_node(c) && !self.is_guard_span(c))
                    {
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
                return self.blocks(n.children_it(false));
            }
        };
        Ok(vec![self.node(kind, attrs, children)?])
    }

    fn row(&mut self, row: NodeRef<'_>) -> Bounded<Emitted> {
        self.attrs(row, &[], |_| false);
        let mut cells = Vec::new();
        for cell in row.children_it(false).filter(|c| !c.is_ascii_empty()) {
            let kind = if name(cell, "th") {
                "tableHeader"
            } else if name(cell, "td") {
                "tableCell"
            } else {
                self.warn("Unsupported child in HTML table row");
                continue;
            };
            self.attrs(cell, &["colspan", "rowspan"], |_| false);
            let mut attrs = Attrs::new();
            for key in ["colspan", "rowspan"] {
                self.integer(cell, &mut attrs, key, 64)?;
            }
            let children = self.blocks(cell.children_it(false))?;
            let children = self.nonempty(children)?;
            cells.push(self.node(kind, attrs, children)?);
        }
        self.node("tableRow", Attrs::new(), cells)
    }

    fn integer(&mut self, n: NodeRef<'_>, attrs: &mut Attrs, key: &str, max: u64) -> Bounded<()> {
        if let Some(raw) = n.attr(key) {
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
    fn preflight_rejects_tag_and_comment_dense_html_before_dom_parse() {
        let over = MAX_NODES + 2049;
        for payload in [
            "<b>".repeat(over),
            "</p>".repeat(over),
            "<!-->".repeat(over),
            "<!---x--!>".repeat(over),
            "</>".repeat(over),
            format!("<!\">{}", "<b>".repeat(over)),
            format!("<a x=1\">{}", "<b>".repeat(over)),
            format!("<svg><title>{}", "<b>".repeat(over)),
            format!("<math><textarea>{}", "<b>".repeat(over)),
        ] {
            assert!(payload.len() <= MAX_BYTES);
            assert!(!html_tag_budget_fits(&payload));
            let projected = from_html(&payload);
            assert_eq!(projected.doc, Doc::empty());
            assert!(
                projected
                    .warnings
                    .iter()
                    .any(|w| w.message().contains("node or nesting limits"))
            );
        }
        let entity_flood = format!("<p>{}</p>", "&#91;".repeat(MAX_NODES + 1));
        assert!(entity_flood.len() <= MAX_BYTES);
        let projected = from_html(&entity_flood);
        assert_eq!(projected.doc, Doc::empty());
        assert!(
            projected
                .warnings
                .iter()
                .any(|w| w.message().contains("node or nesting limits"))
        );

        let quoted_lt = format!("<p><img src=\"/a.png\" alt=\"{}\"></p>", "<b>".repeat(1200));
        assert!(html_tag_budget_fits(&quoted_lt));
    }
}
