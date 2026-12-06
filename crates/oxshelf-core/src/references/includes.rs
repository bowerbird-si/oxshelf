use crate::{
    DomainResult, auth::UserContext, entities::ContentOptions, models::Page, repository::Repository,
    search::escape_html_into,
};
use dom_query::{Document, NodeRef};
use regex::Regex;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

static TAG: LazyLock<Regex> =
    LazyLock::new(
        || match Regex::new(r"\{\{@\s?([0-9]+)(?:\s*#([^}\r\n]*))?\s*\}\}") {
            Ok(re) => re,
            Err(err) => unreachable!("invalid static include pattern: {err}"),
        },
    );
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

    /// Expands up to three levels, then sanitizes the assembled page.
    /// Missing, forbidden, draft and cyclic targets are indistinguishable.
    pub async fn render(&self, page: &Page) -> DomainResult<String> {
        let options = ContentOptions::default();
        let (_, html) = options.prepare(&page.html)?;
        if !html.contains("{{@") {
            return Ok(html);
        }

        let mut fetched = HashMap::new();
        let mut cache_bytes = 0;
        for _ in 0..MAX_DEPTH {
            let (_, needed) = render_fragment(&html, page.entity.key.id, &fetched);
            if needed.is_empty() {
                break;
            }
            for id in needed.into_iter().take(MAX_TARGETS - fetched.len()) {
                let content = match self
                    .repo
                    .resolve_link(self.viewer, id)
                    .await?
                    .map(|link| link.page)
                {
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
        let (rendered, _) = render_fragment(&html, page.entity.key.id, &fetched);
        let (_, clean) = options.prepare(&repair_ids(&rendered))?;
        Ok(clean)
    }
}

pub(crate) fn blank_include_tags(text: &str) -> Cow<'_, str> {
    TAG.replace_all(text, "")
}

struct Piece {
    html: String,
    block: bool,
}

impl Piece {
    fn inline(html: String) -> Self {
        Self { html, block: false }
    }
}

struct Expansion<'a> {
    fetched: &'a HashMap<u64, Option<String>>,
    needed: Vec<u64>,
    requested: HashSet<u64>,
    ancestry: Vec<u64>,
    budget: usize,
}

fn render_fragment(html: &str, page_id: u64, fetched: &HashMap<u64, Option<String>>) -> (String, Vec<u64>) {
    let mut expansion = Expansion {
        fetched,
        needed: Vec::new(),
        requested: HashSet::new(),
        ancestry: vec![page_id],
        budget: MAX_INCLUDED_BYTES,
    };
    let doc = Document::fragment(html);
    let output = expansion
        .children(&doc.html_root(), 0)
        .into_iter()
        .map(|p| p.html)
        .collect();
    (output, expansion.needed)
}

impl Expansion<'_> {
    fn children(&mut self, node: &NodeRef<'_>, depth: usize) -> Vec<Piece> {
        node.children()
            .iter()
            .flat_map(|child| self.node(child, depth + 1))
            .collect()
    }

    fn node(&mut self, node: &NodeRef<'_>, depth: usize) -> Vec<Piece> {
        if depth > MAX_ELEMENT_DEPTH {
            return vec![Piece::inline(node.html().to_string())];
        }
        if node.is_text() {
            let text = node.text();
            if self.ancestry.len() > MAX_DEPTH || !text.contains("{{@") {
                return vec![Piece::inline(node.html().to_string())];
            }
            let mut pieces = Vec::new();
            let mut last = 0;
            for captures in TAG.captures_iter(&text) {
                let Some(tag) = captures.get(0) else {
                    continue;
                };
                push_text(&mut pieces, &text[last..tag.start()]);
                if let Ok(id) = captures[1].parse::<u64>() {
                    let section = captures
                        .get(2)
                        .map(|s| s.as_str().trim())
                        .filter(|s| !s.is_empty());
                    pieces.extend(self.include(id, section));
                }
                last = tag.end();
            }
            push_text(&mut pieces, &text[last..]);
            return pieces;
        }
        let Some(name) = node.node_name() else {
            return vec![Piece::inline(node.html().to_string())];
        };
        if !node.text().contains("{{@") || self.ancestry.len() > MAX_DEPTH {
            return vec![Piece::inline(node.html().to_string())];
        }
        let children = self.children(node, depth);
        let split = matches!(
            name.as_ref(),
            "p" | "a"
                | "b"
                | "code"
                | "em"
                | "i"
                | "mark"
                | "span"
                | "strong"
                | "sub"
                | "sup"
                | "u"
                | "del"
                | "s"
                | "small"
                | "abbr"
                | "ins"
                | "kbd"
                | "q"
                | "samp"
                | "var"
        );
        if !split || !children.iter().any(|piece| piece.block) {
            let html: String = children.into_iter().map(|p| p.html).collect();
            // Empty wrappers left behind by a blank include aren't meaningful.
            if html.is_empty() && split {
                return Vec::new();
            }
            return vec![Piece::inline(wrap(node, &name, &html, false))];
        }
        let mut pieces = Vec::new();
        let mut pending = String::new();
        let mut wrapped = false;
        for child in children {
            if child.block {
                if !pending.is_empty() {
                    pieces.push(Piece::inline(wrap(node, &name, &pending, wrapped)));
                    pending.clear();
                    wrapped = true;
                }
                pieces.push(child);
            } else {
                pending.push_str(&child.html);
            }
        }
        if !pending.is_empty() {
            pieces.push(Piece::inline(wrap(node, &name, &pending, wrapped)));
        }
        pieces
    }

    fn include(&mut self, id: u64, section: Option<&str>) -> Vec<Piece> {
        if self.ancestry.contains(&id) {
            return Vec::new();
        }
        let Some(found) = self.fetched.get(&id) else {
            if self.needed.len() < MAX_TARGETS && self.requested.insert(id) {
                self.needed.push(id);
            }
            return Vec::new();
        };
        let Some(html) = found else {
            return Vec::new();
        };
        if html.len() > self.budget {
            return Vec::new();
        }
        self.budget -= html.len();
        self.ancestry.push(id);
        let doc = Document::fragment(html.as_str());
        let (mut pieces, block) = match section {
            None => (self.children(&doc.html_root(), 0), true),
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
                        (self.node(node, 0), true)
                    }
                    Some(node) => (self.children(node, 0), false),
                    None => (Vec::new(), false),
                }
            }
        };
        self.ancestry.pop();
        if block {
            for piece in &mut pieces {
                piece.block = true;
            }
        }
        pieces
    }
}

fn push_text(pieces: &mut Vec<Piece>, text: &str) {
    if !text.is_empty() {
        let mut escaped = String::new();
        escape_html_into(text, &mut escaped);
        pieces.push(Piece::inline(escaped));
    }
}

fn wrap(node: &NodeRef<'_>, name: &str, html: &str, drop_id: bool) -> String {
    // All document inputs are purified and these parsed attributes are escaped again.
    let mut out = format!("<{name}");
    for attr in node.attrs() {
        if drop_id && &*attr.name.local == "id" {
            continue;
        }
        out.push(' ');
        out.push_str(&attr.name.local);
        out.push_str("=\"");
        escape_html_into(&attr.value, &mut out);
        out.push('"');
    }
    out.push('>');
    out.push_str(html);
    out.push_str("</");
    out.push_str(name);
    out.push('>');
    out
}

fn repair_ids(html: &str) -> String {
    let doc = Document::fragment(html);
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
    doc.html_root().inner_html().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn branches_cycles_and_depth() {
        let cache = HashMap::from([
            (2, Some("<p id=\"same\">two {{@3}}</p>".into())),
            (3, Some("<p>three {{@2}} {{@4}}</p>".into())),
            (4, Some("<p>four {{@5}}</p>".into())),
        ]);
        let (result, needed) = render_fragment("<p>left <b>{{@2}}</b> right</p><p>{{@2}}</p>", 1, &cache);
        assert!(needed.is_empty());
        assert_eq!(result.matches("two").count(), 2);
        assert_eq!(result.matches("four").count(), 2);
        assert!(!result.contains("{{@2}}"));
        assert!(result.contains("{{@5}}"));
        assert!(result.starts_with("<p>left </p><p"));
        let repaired = repair_ids(&result);
        assert!(repaired.contains("id=\"same-1\""));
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
        );
        assert!(result.contains("<p><strong>Title</strong>  </p>"));
        assert!(result.contains("<ul id=\"list\"><li>row</li></ul>"));
        assert_eq!(blank_include_tags("a{{@3#list}}c"), "ac");
    }
}
