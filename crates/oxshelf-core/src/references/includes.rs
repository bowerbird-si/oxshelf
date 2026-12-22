use crate::{
    DomainError, DomainResult, auth::UserContext, entities::ContentOptions, models::Page,
    repository::Repository,
};
use dom_query::{Document, NodeRef, SerializableNodeRef};
use html5ever::serialize::{SerializeOpts, TraversalScope, serialize};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    io::{self, Write},
    sync::LazyLock,
};

static TAG: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\{\{@\s?([0-9]+)(?:\s*#([^}\r\n]*))?\s*\}\}").ok());
const MAX_DEPTH: usize = 3;
const MAX_ELEMENT_DEPTH: usize = 128;
const MAX_TARGETS: usize = 256;
const MAX_INCLUDED_BYTES: usize = 8 * 1024 * 1024;

/// Expands the visible, published targets of BookStack include tags.
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository, viewer: &oxshelf_core::auth::UserContext, page: &oxshelf_core::models::Page) -> oxshelf_core::DomainResult<()> {
/// let html = oxshelf_core::references::PageIncludeParser::new(repo, viewer).render(page).await?;
/// # Ok(())
/// # }
/// ```
pub struct PageIncludeParser<'a> {
    repo: &'a Repository,
    viewer: &'a UserContext,
}

impl<'a> PageIncludeParser<'a> {
    /// Associates transclusion with the current viewer.
    pub fn new(repo: &'a Repository, viewer: &'a UserContext) -> Self {
        Self { repo, viewer }
    }

    /// Removes include tags from text without fetching the included pages.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::references::PageIncludeParser::blank("{{@42}}title"), "title");
    /// ```
    pub fn blank(text: &str) -> Cow<'_, str> {
        blank_include_tags(text)
    }

    /// Expands include tags in an HTML fragment using an in-memory map of pre-fetched page HTML,
    /// bounded by `limit` output bytes, returning the expanded fragment and any uncached target IDs.
    ///
    /// ```
    /// use std::collections::HashMap;
    /// use oxshelf_core::references::PageIncludeParser;
    /// let cache = HashMap::from([(2, Some("<p>Included</p>".into()))]);
    /// let (html, needed) = PageIncludeParser::render_fragment("<p>{{@2}}</p>", 1, &cache, 4096)?;
    /// assert!(needed.is_empty());
    /// assert!(html.contains("Included"));
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn render_fragment(
        html: &str,
        page_id: u64,
        fetched: &HashMap<u64, Option<String>>,
        limit: usize,
    ) -> io::Result<(String, Vec<u64>)> {
        render_fragment(html, page_id, fetched, limit)
    }

    /// Generates missing bookmark IDs and deduplicates colliding element `id` attributes,
    /// bounded by `limit` serialized output bytes.
    ///
    /// ```
    /// use oxshelf_core::references::PageIncludeParser;
    /// let repaired = PageIncludeParser::repair_ids(r#"<p id="a">1</p><p id="a">2</p>"#, 4096)?;
    /// assert!(repaired.contains(r#"id="a-1""#));
    /// # Ok::<(), std::io::Error>(())
    /// ```
    pub fn repair_ids(html: &str, limit: usize) -> io::Result<String> {
        repair_ids(html, limit)
    }

    /// Renders a page for the REST API, including oversized imported pages.
    ///
    /// For example, an imported page over the purifier limit renders in purified fragments.
    pub async fn render_api(&self, page: &Page) -> DomainResult<String> {
        match self.render(page).await {
            Err(DomainError::Html(laravel_rust_purifier::PurifierError::ResourceLimit)) => {
                purify_large_source(&page.html)
            }
            result => result,
        }
    }

    /// Expands up to three levels, then sanitizes the assembled page.
    /// Missing, forbidden, draft and cyclic targets are indistinguishable.
    /// If expansion exceeds the byte limit, returns the sanitized source without expansion.
    /// An oversized source is returned purified, without attempting expansion.
    pub async fn render(&self, page: &Page) -> DomainResult<String> {
        let options = ContentOptions::default();
        let (_, html) = options.prepare(&page.html)?;
        if html.len() > MAX_INCLUDED_BYTES {
            return Ok(html);
        }
        if !html.contains("{{@") {
            return Ok(html);
        }

        let mut fetched = HashMap::new();
        let mut cache_bytes = 0;
        for _ in 0..MAX_DEPTH {
            let Ok((_, needed)) = render_fragment(&html, page.entity.key.id, &fetched, MAX_INCLUDED_BYTES)
            else {
                return Ok(bounded_fallback(&html));
            };
            if needed.is_empty() {
                break;
            }
            for id in needed.into_iter().take(MAX_TARGETS - fetched.len()) {
                let content = match self.repo.graph_export_page(self.viewer, id).await? {
                    Some(target)
                        if !target.draft && target.html.len() <= MAX_INCLUDED_BYTES - cache_bytes =>
                    {
                        let (_, clean) = options.prepare(&target.html)?;
                        if clean.len() <= MAX_INCLUDED_BYTES - cache_bytes {
                            cache_bytes += clean.len();
                            Some(clean)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                fetched.insert(id, content);
            }
            if fetched.len() == MAX_TARGETS {
                break;
            }
        }
        let Ok((rendered, _)) = render_fragment(&html, page.entity.key.id, &fetched, MAX_INCLUDED_BYTES)
        else {
            return Ok(bounded_fallback(&html));
        };
        let Ok(repaired) = repair_ids(&rendered, MAX_INCLUDED_BYTES) else {
            return Ok(bounded_fallback(&html));
        };
        match options.prepare(&repaired) {
            Ok((_, clean)) if clean.len() <= MAX_INCLUDED_BYTES => Ok(clean),
            Ok(_) | Err(DomainError::Html(laravel_rust_purifier::PurifierError::ResourceLimit)) => {
                Ok(bounded_fallback(&html))
            }
            Err(error) => Err(error),
        }
    }
}

// The upstream purifier limits each fragment. Split an oversized imported
// source at nearby block endings where possible, and only concatenate purified,
// balanced fragments. A fragment that still cannot be purified is inert text.
fn purify_large_source(source: &str) -> DomainResult<String> {
    let source = blank_include_tags(source);
    let mut pending = vec![source.as_ref()];
    let mut html = String::new();
    while let Some(fragment) = pending.pop() {
        match ContentOptions::default().prepare(fragment) {
            Ok((_, clean)) => html.push_str(&clean),
            Err(DomainError::Html(laravel_rust_purifier::PurifierError::ResourceLimit))
                if fragment.len() > 8192 =>
            {
                let mut split = fragment.len() / 2;
                while !fragment.is_char_boundary(split) {
                    split -= 1;
                }
                if let Some((offset, _)) = fragment[..split].rmatch_indices("</").next()
                    && split - offset <= 4096
                    && let Some(end) = fragment[offset..split].find('>')
                {
                    split = offset + end + 1;
                }
                let (left, right) = fragment.split_at(split);
                pending.push(right);
                pending.push(left);
            }
            Err(DomainError::Html(laravel_rust_purifier::PurifierError::ResourceLimit)) => {
                for ch in fragment.chars() {
                    match ch {
                        '&' => html.push_str("&amp;"),
                        '<' => html.push_str("&lt;"),
                        '>' => html.push_str("&gt;"),
                        _ => html.push(ch),
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(html)
}

pub(crate) fn blank_include_tags(text: &str) -> Cow<'_, str> {
    TAG.as_ref()
        .map_or(Cow::Borrowed(text), |tag| tag.replace_all(text, ""))
}

/// Collects all legacy include tags that `PageIncludeParser` would expand in a
/// single DOM text node, using the exact `TAG` grammar without truncation.
pub(crate) fn push_active_include_tags(text: &str, found: &mut Vec<String>) {
    let Some(tag) = TAG.as_ref() else {
        return;
    };
    if !text.contains("{{@") {
        return;
    }
    for m in tag.find_iter(text) {
        found.push(m.as_str().to_owned());
    }
}

fn bounded_fallback(html: &str) -> String {
    if html.len() <= MAX_INCLUDED_BYTES {
        html.to_owned()
    } else {
        String::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Placement {
    Inline,
    Split,
    BeforeParagraph,
    AfterParagraph,
}

struct Piece {
    html: String,
    placement: Placement,
}

impl Piece {
    fn inline(html: String) -> Self {
        Self {
            html,
            placement: Placement::Inline,
        }
    }
}

struct Paragraph {
    depth: usize,
    len: usize,
    offset: usize,
}

struct Expansion<'a> {
    fetched: &'a HashMap<u64, Option<String>>,
    needed: Vec<u64>,
    requested: HashSet<u64>,
    ancestry: Vec<u64>,
    budget: usize,
    parse_budget: usize,
}

// All escaped text, serialized DOM nodes, and cloned tag attributes charge the
// same budget before growing a buffer. Moving or concatenating pieces never
// charges twice: the sum of their serialized lengths is already bounded.
struct Output<'a> {
    html: Vec<u8>,
    remaining: &'a mut usize,
}

impl Write for Output<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        *self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or_else(|| io::Error::other("include output limit"))?;
        self.html.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Output<'_> {
    fn finish(self) -> io::Result<String> {
        String::from_utf8(self.html).map_err(io::Error::other)
    }

    fn escape(&mut self, text: &str) -> io::Result<()> {
        let mut last = 0;
        for (i, ch) in text.char_indices() {
            let escaped = match ch {
                '&' => "&amp;",
                '<' => "&lt;",
                '>' => "&gt;",
                '"' => "&quot;",
                '\'' => "&#39;",
                _ => continue,
            };
            self.write_all(&text.as_bytes()[last..i])?;
            self.write_all(escaped.as_bytes())?;
            last = i + ch.len_utf8();
        }
        self.write_all(&text.as_bytes()[last..])
    }
}

fn serialize_node(node: &NodeRef<'_>, scope: TraversalScope, budget: &mut usize) -> io::Result<String> {
    let mut out = Output {
        html: Vec::new(),
        remaining: budget,
    };
    serialize(
        &mut out,
        &SerializableNodeRef::from(*node),
        SerializeOpts {
            traversal_scope: scope,
            ..Default::default()
        },
    )?;
    out.finish()
}

fn render_fragment(
    html: &str,
    page_id: u64,
    fetched: &HashMap<u64, Option<String>>,
    limit: usize,
) -> io::Result<(String, Vec<u64>)> {
    let mut expansion = Expansion {
        fetched,
        needed: Vec::new(),
        requested: HashSet::new(),
        ancestry: vec![page_id],
        budget: limit,
        parse_budget: limit.min(MAX_INCLUDED_BYTES),
    };
    if html.len() > MAX_INCLUDED_BYTES {
        return Err(io::Error::other("include input limit"));
    }
    let doc = Document::fragment(html);
    crate::entities::restore_initial_line_feeds(&doc);
    let output = expansion
        .children(&doc.html_root(), 0, &mut None)?
        .into_iter()
        .map(|p| p.html)
        .collect();
    Ok((output, expansion.needed))
}

impl Expansion<'_> {
    fn children(
        &mut self,
        node: &NodeRef<'_>,
        depth: usize,
        paragraph: &mut Option<Paragraph>,
    ) -> io::Result<Vec<Piece>> {
        let mut pieces = Vec::new();
        for child in node.children() {
            pieces.extend(self.node(&child, depth + 1, paragraph)?);
        }
        Ok(pieces)
    }

    fn node(
        &mut self,
        node: &NodeRef<'_>,
        depth: usize,
        paragraph: &mut Option<Paragraph>,
    ) -> io::Result<Vec<Piece>> {
        let tag = TAG.as_ref();
        let text = node.text();
        let name = node.node_name();
        if depth > MAX_ELEMENT_DEPTH
            || self.ancestry.len() > MAX_DEPTH
            || !text.contains("{{@")
            || tag.is_none()
            || (!node.is_text() && !node.is_element())
        {
            if let Some(p) = paragraph {
                p.offset += text.len();
            }
            return Ok(vec![Piece::inline(serialize_node(
                node,
                TraversalScope::IncludeNode,
                &mut self.budget,
            )?)]);
        }
        if node.is_text() {
            let mut pieces = Vec::new();
            let mut last = 0;
            for captures in tag.into_iter().flat_map(|tag| tag.captures_iter(&text)) {
                let Some(tag) = captures.get(0) else { continue };
                self.push_text(&mut pieces, &text[last..tag.start()])?;
                if let Some(id) = captures.get(1).and_then(|m| m.as_str().parse::<u64>().ok()) {
                    let section = captures
                        .get(2)
                        .map(|s| s.as_str().trim())
                        .filter(|s| !s.is_empty());
                    let placement = match paragraph {
                        Some(p) if p.depth + 1 == depth => Placement::Split,
                        Some(p) if p.offset + tag.start() + 3 < p.len.div_ceil(2) => {
                            Placement::BeforeParagraph
                        }
                        Some(_) => Placement::AfterParagraph,
                        None => Placement::Inline,
                    };
                    pieces.extend(self.include(id, section, placement)?);
                }
                last = tag.end();
            }
            self.push_text(&mut pieces, &text[last..])?;
            if let Some(p) = paragraph {
                p.offset += text.len();
            }
            return Ok(pieces);
        }
        let Some(name) = name else { return Ok(Vec::new()) };
        let is_p = &*name == "p";
        let children = if is_p {
            self.children(
                node,
                depth,
                &mut Some(Paragraph {
                    depth,
                    len: text.len(),
                    offset: 0,
                }),
            )?
        } else {
            self.children(node, depth, paragraph)?
        };
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut inline = String::new();
        let mut middle = Vec::new();
        for mut child in children {
            match child.placement {
                Placement::Inline => inline.push_str(&child.html),
                Placement::BeforeParagraph => before.push(child),
                Placement::AfterParagraph => after.push(child),
                Placement::Split => {
                    if !inline.is_empty() {
                        middle.push(Piece::inline(self.wrap(node, &name, &inline, true)?));
                        inline.clear();
                    }
                    child.placement = Placement::Inline;
                    middle.push(child);
                }
            }
        }
        if !inline.is_empty() || (!is_p && paragraph.is_none()) {
            middle.push(Piece::inline(self.wrap(node, &name, &inline, false)?));
        }
        if is_p {
            for piece in before.iter_mut().chain(&mut after) {
                piece.placement = Placement::Inline;
            }
        }
        before.extend(middle);
        before.extend(after);
        Ok(before)
    }

    fn include(&mut self, id: u64, section: Option<&str>, placement: Placement) -> io::Result<Vec<Piece>> {
        if self.ancestry.contains(&id) {
            return Ok(Vec::new());
        }
        let Some(found) = self.fetched.get(&id) else {
            if self.needed.len() < MAX_TARGETS && self.requested.insert(id) {
                self.needed.push(id);
            }
            return Ok(Vec::new());
        };
        let Some(html) = found else {
            return Ok(Vec::new());
        };
        self.parse_budget = self
            .parse_budget
            .checked_sub(html.len())
            .ok_or_else(|| io::Error::other("include parsing limit"))?;
        self.ancestry.push(id);
        let doc = Document::fragment(html.as_str());
        crate::entities::restore_initial_line_feeds(&doc);
        let root = doc.html_root();
        generate_bookmarks(&doc);
        let (mut pieces, block) = match section {
            None => (self.children(&root, 0, &mut None)?, true),
            Some(section) => {
                let ids = doc.select("[id]");
                match ids
                    .nodes()
                    .iter()
                    .find(|el| el.attr("id").as_deref() == Some(section))
                {
                    Some(node)
                        if matches!(node.node_name().as_deref(), Some("table" | "ul" | "ol" | "pre")) =>
                    {
                        (self.node(node, 0, &mut None)?, true)
                    }
                    Some(node) => (self.children(node, 0, &mut None)?, false),
                    None => (Vec::new(), false),
                }
            }
        };
        self.ancestry.pop();
        if block {
            for piece in &mut pieces {
                piece.placement = placement;
            }
        }
        Ok(pieces)
    }

    fn output(&mut self) -> Output<'_> {
        Output {
            html: Vec::new(),
            remaining: &mut self.budget,
        }
    }

    fn push_text(&mut self, pieces: &mut Vec<Piece>, text: &str) -> io::Result<()> {
        if !text.is_empty() {
            let mut out = self.output();
            out.escape(text)?;
            pieces.push(Piece::inline(out.finish()?));
        }
        Ok(())
    }

    fn wrap(&mut self, node: &NodeRef<'_>, name: &str, html: &str, drop_id: bool) -> io::Result<String> {
        let mut out = self.output();
        write!(out, "<{name}")?;
        for attr in node.attrs() {
            if drop_id && &*attr.name.local == "id" {
                continue;
            }
            write!(out, " {}=\"", attr.name.local)?;
            out.escape(&attr.value)?;
            out.write_all(b"\"")?;
        }
        out.write_all(b">")?;
        // These child bytes were checked when first emitted.
        out.html.extend_from_slice(html.as_bytes());
        write!(out, "</{name}>")?;
        out.finish()
    }
}

fn generate_bookmarks(doc: &Document) {
    const BOOKMARK_ENCODE: &percent_encoding::AsciiSet =
        &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.');
    let mut existing: HashSet<_> = doc
        .select("[id]")
        .nodes()
        .iter()
        .filter_map(|node| node.attr("id").map(|id| id.to_string()))
        .collect();
    let mut next = HashMap::new();
    let mut assign = |node: &NodeRef<'_>| {
        if node.is_element() && node.attr("id").is_none_or(|id| id.is_empty()) {
            let text = node.text();
            let mut label = String::new();
            for word in text.split_whitespace() {
                if !label.is_empty() {
                    label.push('-');
                }
                label.extend(word.chars().take(20).map(|ch| ch.to_ascii_lowercase()));
                if label.chars().count() >= 20 {
                    break;
                }
            }
            let label = label.chars().take(20).collect::<String>();
            let base = format!("bkmrk-{}", utf8_percent_encode(&label, BOOKMARK_ENCODE));
            let mut id = base.clone();
            let index = next.entry(base.clone()).or_insert(1);
            while !existing.insert(id.clone()) {
                id = format!("{base}-{index}");
                *index += 1;
            }
            node.set_attr("id", &id);
        }
    };
    for node in doc.html_root().children() {
        assign(&node);
    }
    for node in doc.select("h1,h2,h3,h4,h5,h6").nodes() {
        assign(node);
    }
}

fn repair_ids(html: &str, mut limit: usize) -> io::Result<String> {
    let doc = Document::fragment(html);
    // Expansion can split paragraphs and introduce headings without IDs.
    generate_bookmarks(&doc);
    let elements = doc.select("[id]");
    let mut reserved: HashSet<_> = elements
        .nodes()
        .iter()
        .filter_map(|node| node.attr("id").map(|id| id.to_string()))
        .collect();
    let mut seen = HashSet::new();
    let mut next = HashMap::new();
    for node in elements.nodes() {
        let Some(id) = node.attr("id") else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            let n = next.entry(id.to_string()).or_insert(1);
            loop {
                let new_id = format!("{id}-{n}");
                *n += 1;
                if reserved.insert(new_id.clone()) {
                    node.set_attr("id", &new_id);
                    break;
                }
            }
        }
    }
    crate::entities::restore_initial_line_feeds(&doc);
    serialize_node(&doc.html_root(), TraversalScope::ChildrenOnly(None), &mut limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn branches_cycles_and_depth() {
        let cache = HashMap::from([
            (2, Some("<p id=\"same\">two {{@3}} finish</p>".into())),
            (3, Some("<p>three {{@2}} {{@4}}</p>".into())),
            (4, Some("<p>four {{@5}}</p>".into())),
        ]);
        let (result, needed) = render_fragment(
            "<p>left <b>{{@2}}</b> right</p><p>{{@2}}</p>",
            1,
            &cache,
            MAX_INCLUDED_BYTES,
        )
        .unwrap();
        assert!(needed.is_empty());
        assert_eq!(result.matches("two").count(), 2);
        assert_eq!(result.matches(">four ").count(), 2);
        assert!(!result.contains("{{@2}}"));
        assert!(result.contains("{{@5}}"));
        assert!(result.starts_with("<p>two "));
        let repaired = repair_ids(&result, MAX_INCLUDED_BYTES).unwrap();
        assert!(repaired.contains("id=\"same-1\""));
    }

    #[test]
    fn bookmarks_cover_source_headings_and_split_paragraphs_after_expansion() {
        let cache = HashMap::from([(2, Some("<p>Inserted</p>".into()))]);
        let (rendered, _) = render_fragment(
            r#"<section id="section"><h2>Same Heading</h2><h2>Same Heading</h2></section><p id="bkmrk-stays">Leading text {{@2}} trailing text</p>"#,
            1,
            &cache,
            MAX_INCLUDED_BYTES,
        )
        .unwrap();
        let repaired = repair_ids(&rendered, MAX_INCLUDED_BYTES).unwrap();
        let doc = Document::fragment(repaired.as_str());
        let ids = |selector| {
            doc.select(selector)
                .nodes()
                .iter()
                .map(|node| node.attr("id").unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("h2"), ["bkmrk-same-heading", "bkmrk-same-heading-1"]);
        assert_eq!(ids("p"), ["bkmrk-leading-text", "bkmrk-inserted", "bkmrk-stays"]);
        let all = ids("[id]");
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());
    }

    #[test]
    fn sections_and_blank() {
        let cache = HashMap::from([
            (
                2,
                Some("<h2 id=\"title\"><strong>Title</strong></h2><ul id=\"list\"><li>row</li></ul>".into()),
            ),
            (3, None),
        ]);
        let (result, _) = render_fragment(
            "<p>{{@2#title}} {{@2#missing}} {{@3}}</p><p>{{@2#list}}</p>",
            1,
            &cache,
            MAX_INCLUDED_BYTES,
        )
        .unwrap();
        assert!(result.contains("<p><strong>Title</strong>  </p>"));
        assert!(result.contains("<ul id=\"list\"><li>row</li></ul>"));
        assert_eq!(blank_include_tags("a{{@3#list}}c"), "ac");
    }
    #[test]
    fn budget_charges_each_clone_of_a_large_wrapper() {
        let attr = "&amp;".repeat(800);
        let source =
            format!(r#"<p title="{attr}">left {{tag}} middle {{tag}} right</p>"#).replace("{tag}", "{{@2}}");
        let inline = "x".repeat(2_200);
        let target = format!(r#"<span title="{inline}">inside block include</span>"#);
        let limit = 9_000;
        assert!(source.len() + target.len() < limit);
        let cache = HashMap::from([(2, Some(target))]);
        assert!(render_fragment(&source, 1, &cache, limit).is_err());
        let (output, _) = render_fragment(&source, 1, &cache, 18_000).unwrap();
        assert_eq!(output.matches(&attr).count(), 3);
        assert_eq!(output.matches(&inline).count(), 2);
        assert!(output.len() <= 18_000);
        assert!(render_fragment(&source, 1, &cache, output.len() - 1).is_err());
        assert_eq!(
            render_fragment(&source, 1, &cache, output.len()).unwrap().0,
            output
        );
    }

    #[test]
    fn nested_blocks_move_whole_paragraphs_and_direct_splits_keep_trailing_id() {
        let cache = HashMap::from([(2, Some("<div><h2>Section Name</h2></div>".into()))]);
        let (out, _) = render_fragment(
            r#"<p id="first"><em><strong>{{@2}} beginning</strong></em> remains intact after include</p><p id="split">left {{@2}} right</p><p id="last">Long text before the <em><strong>end {{@2}}</strong></em></p>"#,
            1, &cache, MAX_INCLUDED_BYTES,
        ).unwrap();
        assert!(out.starts_with(r#"<div id="bkmrk-section-name"><h2 id="bkmrk-section-name-1">Section Name</h2></div><p id="first"><em><strong> beginning</strong></em>"#), "{out}");
        assert!(out.contains(r#"<p>left </p><div"#));
        assert!(out.contains(r#"</div><p id="split"> right</p>"#));
        assert!(out.contains(r#"<strong>end </strong></em></p><div"#));
        let out = repair_ids(&out, MAX_INCLUDED_BYTES).unwrap();
        assert_eq!(out.matches(r#"id="bkmrk-section-name""#).count(), 1);
    }

    #[test]
    fn oversized_include_id_is_ignored_without_a_panic() {
        let input = "start {{@18446744073709551616#section}} end {{@junk}}";
        let (out, needed) = render_fragment(input, 1, &HashMap::new(), MAX_INCLUDED_BYTES).unwrap();
        assert!(needed.is_empty());
        assert_eq!(out, "start  end {{@junk}}");
        let conv = crate::doc::from_html(input);
        assert!(!conv.lossless, "{:?}", conv.warnings);
        assert!(
            conv.warnings
                .iter()
                .any(|w| w.message().contains("Unsupported include tag")),
            "{:?}",
            conv.warnings
        );
    }

    #[test]
    fn render_fragment_and_repair_ids_preserve_pre_leading_blank_lines() {
        let cache = HashMap::from([(2, Some("<pre id=\"snippet\">\n\nIncluded</pre>".into()))]);
        let input = "<pre>\n\nOuter</pre><p>{{@2}}</p><p>{{@2#snippet}}</p>";
        let (rendered, needed) = render_fragment(input, 1, &cache, MAX_INCLUDED_BYTES).unwrap();
        assert!(needed.is_empty());
        assert!(rendered.contains("<pre>\n\nOuter</pre>"), "{rendered}");
        assert_eq!(rendered.matches("\n\nIncluded</pre>").count(), 2, "{rendered}");
        let repaired = repair_ids(&rendered, MAX_INCLUDED_BYTES).unwrap();
        assert!(repaired.contains(">\n\nOuter</pre>"), "{repaired}");
        assert_eq!(repaired.matches("\n\nIncluded</pre>").count(), 2, "{repaired}");
    }
}
