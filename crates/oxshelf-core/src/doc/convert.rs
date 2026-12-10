use std::collections::BTreeSet;

use dom_query::{Document, NodeRef};
use serde_json::{Map, Value, json};

use super::{
    schema::Doc,
    validate::{MAX_BYTES, MAX_DEPTH, MAX_NODES, MAX_TEXT_NODE, include, safe_id, safe_url, validate},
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

fn node(kind: &str, attrs: Attrs, children: Vec<Value>) -> Value {
    let mut value = json!({"type":kind});
    if !attrs.is_empty() {
        value["attrs"] = Value::Object(attrs);
    }
    if !children.is_empty() {
        value["content"] = Value::Array(children);
    }
    value
}

fn paragraph(children: Vec<Value>) -> Value {
    node("paragraph", Attrs::new(), children)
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
    if html.len() > MAX_BYTES {
        return rejected("HTML input exceeds 2 MiB");
    }
    let dom = Document::fragment(html);
    let Some(root) = dom.root().first_element_child() else {
        return result(Doc::empty(), BTreeSet::new());
    };
    // Bound DOM depth before recursive processing. HTML parsing uses an arena,
    // so even very deeply nested input does not recurse during destruction.
    let mut budget = 0;
    if !dom_fits(root, 0, &mut budget) {
        return rejected("HTML exceeds conversion node or nesting limits");
    }
    let mut converter = Converter::default();
    let children = converter.blocks(root.children_it(false));
    let json = node("doc", Attrs::new(), children);
    let doc = match validate(&json) {
        Ok(doc) => doc,
        Err(error) => {
            converter.warn(format!("Legacy structure exceeds schema v1: {error}"));
            Doc::empty()
        }
    };
    result(doc, converter.warnings)
}

/// Converts BookStack Markdown, including embedded HTML, tasks and tables.
///
/// ```
/// use oxshelf_core::doc::{from_markdown, render_plain_text};
/// assert_eq!(render_plain_text(&from_markdown("## Notes").doc), "Notes");
/// ```
pub fn from_markdown(markdown: &str) -> ConversionResult {
    use pulldown_cmark::{Event, Options, Parser, html};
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
    let mut output = Bounded(String::new());
    let mut depth = 0usize;
    let mut exceeded = false;
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_HEADING_ATTRIBUTES;
    let parser = Parser::new_ext(markdown, options)
        .enumerate()
        .map_while(|(i, event)| {
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth > MAX_DEPTH || i >= 2 * MAX_NODES {
                exceeded = true;
                None
            } else {
                Some(event)
            }
        });
    if html::write_html_fmt(&mut output, parser).is_err() || exceeded {
        return rejected("Markdown exceeds conversion node or nesting limits");
    }
    from_html(&output.0)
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
struct Converter {
    warnings: BTreeSet<ConversionWarning>,
    symbols: usize,
}

fn class(node: NodeRef<'_>, name: &str) -> bool {
    node.class()
        .is_some_and(|classes| classes.split_ascii_whitespace().any(|c| c == name))
}

fn name(node: NodeRef<'_>, expected: &str) -> bool {
    node.node_name().is_some_and(|n| n.as_ref() == expected)
}

fn copy_attr(node: NodeRef<'_>, attrs: &mut Attrs, key: &str) {
    if let Some(value) = node.attr(key) {
        attrs.insert(key.into(), Value::String(value.to_string()));
    }
}

fn text_node(text: &str, marks: &[Value]) -> Value {
    if marks.is_empty() {
        json!({"type":"text","text":text})
    } else {
        json!({"type":"text","text":text,"marks":marks})
    }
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

impl Converter {
    fn warn(&mut self, warning: impl Into<String>) {
        if self.warnings.len() < 128 {
            self.warnings.insert(ConversionWarning(warning.into()));
        }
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

    fn id(&mut self, n: NodeRef<'_>, attrs: &mut Attrs) {
        if let Some(id) = n.attr("id") {
            if safe_id(&id) {
                attrs.insert("id".into(), Value::String(id.to_string()));
            } else {
                self.warn("Unsupported HTML bookmark ID");
            }
        }
    }

    fn blocks<'a>(&mut self, nodes: impl Iterator<Item = NodeRef<'a>>) -> Vec<Value> {
        let mut blocks = Vec::new();
        let mut inline = Vec::new();
        for n in nodes {
            let tag = n.node_name().unwrap_or_default();
            if matches!(
                tag.as_ref(),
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
            ) {
                if !inline.is_empty() {
                    blocks.push(paragraph(std::mem::take(&mut inline)));
                }
                blocks.extend(self.block(n, &tag));
            } else if !n.is_text() || !n.is_ascii_empty() || !inline.is_empty() {
                self.inline(n, &mut inline, &[], None);
            }
        }
        if !inline.is_empty() {
            blocks.push(paragraph(inline));
        }
        blocks
    }

    fn inline_children(&mut self, n: NodeRef<'_>) -> Vec<Value> {
        let mut out = Vec::new();
        for child in n.children_it(false) {
            self.inline(child, &mut out, &[], None);
        }
        out
    }

    fn inline(
        &mut self,
        n: NodeRef<'_>,
        out: &mut Vec<Value>,
        marks: &[Value],
        ignored: Option<NodeRef<'_>>,
    ) {
        if ignored.is_some_and(|skip| skip.id == n.id) {
            return;
        }
        if n.is_text() {
            let text = n.text();
            if text.len() > MAX_TEXT_NODE {
                self.warn("Legacy text node exceeds 128 KiB");
                // Split at UTF-8 boundaries without losing readable content.
                let mut rest = text.as_ref();
                while !rest.is_empty() {
                    let end = rest.floor_char_boundary(MAX_TEXT_NODE.min(rest.len()));
                    self.text(&rest[..end], marks, out);
                    rest = &rest[end..];
                }
            } else {
                self.text(&text, marks, out);
            }
            return;
        }
        if n.is_comment() {
            self.warn("Unsupported HTML comment");
        }
        let Some(tag) = n.node_name() else { return };
        let mut attrs = Attrs::new();
        let mark = match tag.as_ref() {
            "br" => {
                self.attrs(n, &[], |_| false);
                out.push(json!({"type":"hardBreak"}));
                return;
            }
            "img" => {
                if let Some(image) = self.image(n) {
                    if !marks.is_empty() {
                        self.warn("Image formatting cannot be represented");
                    }
                    out.push(node("image", image, vec![]));
                }
                return;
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
                    if !marks.is_empty() || n.children_it(false).any(|c| !c.is_text()) {
                        self.warn("Mention formatting cannot be represented");
                    }
                    out.push(json!({"type":"mention","attrs":{"userId":id,"label":n.text().to_string()}}));
                    return;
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
                    copy_attr(n, &mut attrs, "href");
                    copy_attr(n, &mut attrs, "title");
                    if let Some(value) = n.attr("target") {
                        if matches!(value.as_ref(), "_blank" | "_self") {
                            copy_attr(n, &mut attrs, "target");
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
                self.warn(format!("Unsupported HTML element <{tag}>"));
                return;
            }
            _ => {
                self.warn(format!("Unsupported HTML element <{tag}>"));
                ""
            }
        };
        if tag.as_ref() != "a" {
            self.attrs(n, &[], |_| false);
        }
        let mut marks = marks.to_vec();
        if !mark.is_empty() && !marks.iter().any(|m| m["type"] == mark) {
            marks.push(node(mark, attrs, vec![]));
        }
        for child in n.children_it(false) {
            self.inline(child, out, &marks, ignored);
        }
    }

    fn text(&mut self, text: &str, marks: &[Value], out: &mut Vec<Value>) {
        if text.is_empty() {
            return;
        }
        if !marks.is_empty() || self.symbols >= MAX_NODES {
            out.push(text_node(text, marks));
            return;
        }
        // Scan symbolic syntax, without looking up any page or expanding tags.
        // Check no more than 516 bytes per candidate even on malformed input.
        let mut last = 0;
        for (start, _) in text.match_indices(['{', '[']) {
            if start < last {
                continue;
            }
            let rest = &text[start..];
            let candidate = &rest[..rest.floor_char_boundary(rest.len().min(516))];
            let matched = if candidate.starts_with("{{@") {
                candidate
                    .find("}}")
                    .map(|end| &candidate[..end + 2])
                    .filter(|s| include(s))
                    .map(|s| (s.len(), json!({"type":"includeTag","attrs":{"target":s}})))
            } else if let Some(tail) = candidate.strip_prefix("[[") {
                tail.find("]]").and_then(|end| {
                    let raw = &tail[..end];
                    let (target, label) = raw.split_once('|').map_or((raw, None), |(t, l)| (t, Some(l)));
                    if !crate::knowledge_graph::valid_doc_wikilink(target, label) {
                        return None;
                    }
                    let mut attrs = json!({"target":target});
                    if let Some(label) = label {
                        attrs["label"] = json!(label);
                    }
                    Some((end + 4, json!({"type":"wikilink","attrs":attrs})))
                })
            } else {
                None
            };
            if let Some((length, value)) = matched {
                if start > last {
                    out.push(text_node(&text[last..start], marks));
                }
                out.push(value);
                self.symbols += 1;
                last = start + length;
                if self.symbols >= MAX_NODES {
                    self.warn("Legacy text contains too many symbolic nodes");
                    break;
                }
            }
        }
        if last < text.len() {
            out.push(text_node(&text[last..], marks));
        }
    }

    fn image(&mut self, n: NodeRef<'_>) -> Option<Attrs> {
        self.attrs(n, &["src", "alt", "title"], |_| false);
        if !n.attr("src").is_some_and(|src| safe_url(&src, false)) {
            self.warn("Unsafe or unsupported image URL");
            return None;
        }
        let mut attrs = Attrs::new();
        for key in ["src", "alt", "title"] {
            copy_attr(n, &mut attrs, key);
        }
        Some(attrs)
    }

    fn block(&mut self, n: NodeRef<'_>, tag: &str) -> Vec<Value> {
        let mut attrs = Attrs::new();
        let (kind, children) = match tag {
            "p" | "div" if class(n, "callout") => {
                let kind = ["info", "success", "warning", "danger"]
                    .into_iter()
                    .find(|c| class(n, c))
                    .unwrap_or("info");
                self.attrs(n, &["id", "class"], |s| s == "callout" || s == kind);
                self.id(n, &mut attrs);
                attrs.insert("kind".into(), json!(kind));
                let children = if tag == "p" {
                    vec![paragraph(self.inline_children(n))]
                } else {
                    self.blocks(n.children_it(false))
                };
                ("callout", nonempty(children))
            }
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.attrs(n, &["id"], |_| false);
                self.id(n, &mut attrs);
                if tag == "p" {
                    ("paragraph", self.inline_children(n))
                } else {
                    attrs.insert("level".into(), json!(tag.as_bytes()[1] - b'0'));
                    ("heading", self.inline_children(n))
                }
            }
            "details" => {
                self.attrs(n, &["id", "open"], |_| false);
                self.id(n, &mut attrs);
                attrs.insert("open".into(), json!(n.has_attr("open")));
                let summary = n.element_children().into_iter().find(|c| name(*c, "summary"));
                let text = summary.map_or_else(String::new, |s| {
                    self.attrs(s, &[], |_| false);
                    if s.children_it(false).any(|c| !c.is_text()) {
                        self.warn("Summary formatting cannot be represented");
                    }
                    s.text().to_string()
                });
                attrs.insert("summary".into(), json!(text));
                (
                    "details",
                    nonempty(
                        self.blocks(
                            n.children_it(false)
                                .filter(|c| summary.is_none_or(|s| s.id != c.id)),
                        ),
                    ),
                )
            }
            "ul" | "ol" => {
                self.attrs(n, &["id", "start", "class"], |s| {
                    s == "task-list" || s == "contains-task-list"
                });
                self.id(n, &mut attrs);
                if tag == "ol" {
                    self.integer(n, &mut attrs, "start", i32::MAX as u64);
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
                        }
                        flags.insert(
                            "checked".into(),
                            json!(check.is_some_and(|c| c.has_attr("checked"))),
                        );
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
                            self.id(c, &mut p);
                            let mut inner = Vec::new();
                            for child in c.children_it(false) {
                                self.inline(child, &mut inner, &[], check);
                            }
                            content.push(node("paragraph", p, inner));
                        } else if c.is_element()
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
                                content.push(paragraph(std::mem::take(&mut inline)));
                            }
                            content.extend(self.blocks(std::iter::once(c)));
                        } else if !c.is_ascii_empty() || !inline.is_empty() {
                            self.inline(c, &mut inline, &[], None);
                        }
                    }
                    if !inline.is_empty() {
                        content.push(paragraph(inline));
                    }
                    items.push(node(
                        if task { "taskItem" } else { "listItem" },
                        flags,
                        nonempty(content),
                    ));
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
                self.id(n, &mut attrs);
                ("blockquote", nonempty(self.blocks(n.children_it(false))))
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
                    if code.children_it(false).any(|c| !c.is_text()) {
                        self.warn("Unsupported code block markup");
                    }
                }
                if n.children_it(false)
                    .any(|c| !c.is_text() && code.is_none_or(|code| c.id != code.id))
                {
                    self.warn("Unsupported preformatted block markup");
                }
                let text = n.text();
                if class(n, "ox-mermaid") {
                    if n.has_attr("id") {
                        self.warn("Mermaid bookmark is not supported");
                    }
                    attrs.insert("code".into(), json!(text.to_string()));
                    ("mermaid", vec![])
                } else {
                    self.id(n, &mut attrs);
                    let classes = code
                        .and_then(|c| c.class())
                        .or_else(|| n.class())
                        .unwrap_or_default();
                    if let Some(lang) = classes.split_ascii_whitespace().find_map(lang) {
                        attrs.insert("language".into(), json!(lang));
                    }
                    let mut children = Vec::new();
                    let mut rest = text.as_ref();
                    while !rest.is_empty() {
                        let end = rest.floor_char_boundary(rest.len().min(MAX_TEXT_NODE));
                        children.push(text_node(&rest[..end], &[]));
                        rest = &rest[end..];
                    }
                    ("codeBlock", children)
                }
            }
            "table" => {
                self.attrs(n, &["id"], |_| false);
                self.id(n, &mut attrs);
                let mut rows = Vec::new();
                for child in n.children_it(false).filter(|c| !c.is_ascii_empty()) {
                    if name(child, "tr") {
                        rows.push(self.row(child));
                    } else if name(child, "tbody") || name(child, "thead") || name(child, "tfoot") {
                        self.attrs(child, &[], |_| false);
                        for row in child.children_it(false).filter(|c| !c.is_ascii_empty()) {
                            if name(row, "tr") {
                                rows.push(self.row(row));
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
                self.id(n, &mut attrs);
                let kind = if class(n, "excalidraw") && !n.has_attr("drawio-diagram") {
                    "excalidraw"
                } else {
                    "drawio"
                };
                attrs.insert("kind".into(), json!(kind));
                if let Some(scene) = n.attr("drawio-diagram") {
                    attrs.insert("scene".into(), json!(scene.to_string()));
                }
                if let Some(img) = n.first_element_child().filter(|i| name(*i, "img")) {
                    if let Some(mut image) = self.image(img) {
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
                    attrs.insert("alt".into(), json!(n.text().to_string()));
                    if n.children_it(false).any(|c| !c.is_text()) {
                        self.warn("Unsupported drawing wrapper content");
                    }
                }
                ("drawing", vec![])
            }
            _ => {
                self.attrs(n, &[], |_| false);
                if tag != "div" {
                    self.warn(format!("Unsupported HTML element <{tag}>"));
                }
                return self.blocks(n.children_it(false));
            }
        };
        vec![node(kind, attrs, children)]
    }

    fn row(&mut self, row: NodeRef<'_>) -> Value {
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
                self.integer(cell, &mut attrs, key, 64);
            }
            cells.push(node(kind, attrs, nonempty(self.blocks(cell.children_it(false)))));
        }
        node("tableRow", Attrs::new(), cells)
    }

    fn integer(&mut self, n: NodeRef<'_>, attrs: &mut Attrs, key: &str, max: u64) {
        if let Some(raw) = n.attr(key) {
            if let Ok(int) = raw.parse::<u64>()
                && (1..=max).contains(&int)
            {
                attrs.insert(key.into(), json!(int));
            } else {
                self.warn(format!("Unsupported value for HTML {key}"));
            }
        }
    }
}

fn nonempty(mut children: Vec<Value>) -> Vec<Value> {
    if children.is_empty() {
        children.push(paragraph(vec![]));
    }
    children
}

fn lang(class: &str) -> Option<&str> {
    class
        .strip_prefix("language-")
        .or_else(|| class.strip_prefix("lang-"))
        .filter(|s| !s.is_empty())
}
