//! Two-phase Markdown rendering and indexed link resolution.
//!
//! ~~~
//! use oxshelf_core::mirror::render::prepare;
//! assert_eq!(prepare("guide.md", "# Guide", None)?.name, "Guide");
//! # Ok::<(), oxshelf_core::mirror::render::RenderError>(())
//! ~~~

use super::{
    scan::{FolderIndex, MAX_HTML_BYTES, MAX_REPORT_ITEMS},
    slug::{IdAllocator, Slugger},
};
use dom_query::{Document, NodeRef};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, percent_encode, utf8_percent_encode};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use url::Url;

/// The written anchor names and their stored IDs.
///
/// ~~~
/// let anchors = oxshelf_core::mirror::render::Anchors::new();
/// assert!(anchors.is_empty());
/// ~~~
pub type Anchors = BTreeMap<String, String>;

/// A rendered page with verified anchors, awaiting link resolution.
///
/// ~~~
/// use oxshelf_core::mirror::render::prepare;
/// assert_eq!(prepare("guide.md", "# Guide", None)?.anchors["guide"], "guide");
/// # Ok::<(), oxshelf_core::mirror::render::RenderError>(())
/// ~~~
#[derive(Debug)]
pub struct Prepared {
    /// Normalized page name.
    ///
    /// ~~~
    /// # fn example(page: &oxshelf_core::mirror::render::Prepared) {
    /// let title = &page.name;
    /// # }
    /// ~~~
    pub name: String,
    /// Anchors available to pages that link here.
    ///
    /// ~~~
    /// # fn example(page: &oxshelf_core::mirror::render::Prepared) {
    /// let top = page.anchors.get("guide");
    /// # }
    /// ~~~
    pub anchors: Anchors,
    html: PreparedHtml,
}

#[derive(Debug)]
enum PreparedHtml {
    Pending(String),
    Clean {
        html: String,
        original_with_links: Option<String>,
    },
}

type AnchorCandidates = BTreeMap<String, Vec<String>>;

const LINK_ATTRIBUTES: &str = "a[href], img[src]";
pub(super) const SANITIZER_MAX_BYTES: usize = crate::entities::WIKI_SANITIZER_MAX_BYTES;
pub(super) const SANITIZER_MAX_NODES: usize = crate::entities::WIKI_SANITIZER_MAX_NODES;

/// Rendering and link configuration errors.
///
/// ~~~
/// use oxshelf_core::mirror::render::BaseUrls;
/// assert!(BaseUrls::new(Some("invalid"), None).is_err());
/// ~~~
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RenderError {
    /// Rendering, name validation, or purification failed for a source path.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::RenderError::Content("guide.md".into(), oxshelf_core::DomainError::Invalid("invalid content"));
    /// ~~~
    #[error("{0}: {1}")]
    Content(String, #[source] crate::DomainError),
    /// The page exceeded a sanitizer resource limit.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::RenderError::TooLarge {
    ///     path: "guide.md".into(), bytes: 2_097_153, nodes: 5,
    /// };
    /// ~~~
    #[error(
        "{path}: too large for the HTML sanitizer: {} bytes (limit {}) and about {} HTML nodes (limit {}){}",
        grouped(*.bytes),
        grouped(SANITIZER_MAX_BYTES),
        grouped(*.nodes),
        grouped(SANITIZER_MAX_NODES),
        other_limit(*.bytes, *.nodes)
    )]
    TooLarge {
        /// Source path relative to the mirror root.
        path: String,
        /// Byte length of the HTML passed to the sanitizer.
        bytes: usize,
        /// Approximate number of nodes in the sanitizer input.
        nodes: usize,
    },
    /// The page's HTML could not be sanitized to stable output.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::RenderError::Unsettled("guide.md".into());
    /// ~~~
    #[error(
        "{0}: the HTML sanitizer could not produce a stable version of this page; close any unclosed tags, fix misnested ones, and split very long text, tables or raw HTML blocks"
    )]
    Unsettled(String),
    /// The sanitized result exceeded the page byte limit.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::RenderError::HtmlLimit("guide.md".into());
    /// ~~~
    #[error("{0}: generated HTML exceeds 2 MiB")]
    HtmlLimit(String),
    /// A named base URL option failed validation.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::RenderError::BaseUrl("files-url");
    /// ~~~
    #[error("{0} must be an absolute HTTP(S) URL ending in / without credentials, query, or fragment")]
    BaseUrl(&'static str),
}

fn root(doc: &Document) -> NodeRef<'_> {
    doc.html_root()
}

/// Renders Markdown, names the page, and assigns anchors in document order.
///
/// ~~~
/// use oxshelf_core::mirror::render::prepare;
/// let page = prepare("guide.md", "# Guide\n\n## Install", None)?;
/// assert_eq!(page.anchors["install"], "install");
/// # Ok::<(), oxshelf_core::mirror::render::RenderError>(())
/// ~~~
pub fn prepare(path: &str, body: &str, title: Option<&str>) -> Result<Prepared, RenderError> {
    let error = |error| RenderError::Content(path.into(), error);
    let html = crate::markdown::render_markdown(body).map_err(error)?;
    let (doc, unrepaired) = crate::entities::parse_wiki_source(&html);
    let root = root(&doc);
    let leading = root
        .children()
        .into_iter()
        .find(|node| node.is_element() || (node.is_text() && !node.text().trim().is_empty()))
        .filter(|node| node.has_name("h1"));
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let fallback = file_name.rsplit_once('.').map_or(file_name, |(stem, _)| stem);
    let heading_name = leading.as_ref().map(|node| node.text());
    let name = title.or(heading_name.as_deref()).unwrap_or(fallback).trim();
    crate::entities::validate_name(name).map_err(error)?;

    let mut ids = IdAllocator::default();
    let mut candidates = AnchorCandidates::new();
    reserve_raw(&doc, &mut ids, &mut candidates);
    let mut slugger = Slugger::default();
    for node in doc.select("h1, h2, h3, h4, h5, h6").nodes() {
        let github = slugger.slug(&node.text());
        let stored = node.attr("id").map_or_else(
            || {
                let id = ids.reserve(&github);
                node.set_attr("id", &id);
                id
            },
            |id| id.to_string(),
        );
        candidates.entry(github).or_default().push(stored);
    }
    if let Some(heading) = leading.filter(|node| node.text().trim() == name) {
        let mut markers = String::new();
        if let Some(id) = heading.attr("id") {
            marker(&id, &mut markers);
        }
        for node in heading.descendants_it() {
            if let Some(id) = node.attr("id") {
                marker(&id, &mut markers);
            }
        }
        root.prepend_html(markers.as_str());
        heading.remove_from_parent();
    }
    crate::entities::restore_initial_line_feeds(&doc);
    let original = root.inner_html().to_string();
    let has_links = !candidates.is_empty() && doc.select(LINK_ATTRIBUTES).exists();
    let (html, anchors) = if candidates.is_empty() {
        (PreparedHtml::Pending(original), Anchors::new())
    } else if has_links && unrepaired && !body.contains('<') {
        // With no raw HTML, Markdown generates explicit, independent blocks.
        // Keep each anchor's whole top-level block, including all its wrapper
        // tags. Generated IDs are unique, so omitted blocks cannot claim them.
        // This leaves the expensive full-page pass for after link rewriting.
        let blocks = anchor_blocks(&doc);
        let clean = clean_html(path, &blocks)?;
        (
            PreparedHtml::Pending(original),
            surviving_anchors(&clean, candidates),
        )
    } else {
        let html = clean_html(path, &original)?;
        let anchors = surviving_anchors(&html, candidates);
        let original_with_links = has_links.then_some(original);
        (
            PreparedHtml::Clean {
                html,
                original_with_links,
            },
            anchors,
        )
    };
    Ok(Prepared {
        name: name.into(),
        anchors,
        html,
    })
}

fn marker(id: &str, output: &mut String) {
    // All IDs passed here come from IdAllocator's purifier-compatible alphabet.
    output.push_str("<span id=\"");
    output.push_str(id);
    output.push_str("\"></span>");
}

fn reserve_raw(doc: &Document, ids: &mut IdAllocator, anchors: &mut AnchorCandidates) {
    for node in doc.select("[id], a[name]").nodes() {
        let id = node.attr("id");
        if !node.has_name("a") {
            if let Some(id) = id {
                let stored = ids.reserve(&id);
                node.set_attr("id", &stored);
                anchors.entry(id.to_string()).or_default().push(stored);
            }
            continue;
        }
        let name = node.attr("name");
        let mut markers = String::new();
        for written in id
            .iter()
            .chain(name.iter().filter(|name| Some(*name) != id.as_ref()))
        {
            let stored = ids.reserve(written);
            marker(&stored, &mut markers);
            anchors.entry(written.to_string()).or_default().push(stored);
        }
        node.remove_attr("id");
        node.remove_attr("name");
        node.before_html(markers.as_str());
        if !node.has_attr("href") {
            node.unwrap_node();
        }
    }
}

fn anchor_blocks(doc: &Document) -> String {
    let root = root(doc);
    let blocks: HashSet<_> = doc
        .select("[id]")
        .nodes()
        .iter()
        .map(|node| {
            node.ancestors_it(None)
                .take_while(|ancestor| ancestor.id != root.id)
                .last()
                .unwrap_or(*node)
                .id
        })
        .collect();
    let mut html = String::new();
    for block in root.children_it(false).filter(|child| blocks.contains(&child.id)) {
        html.push_str(&block.html());
    }
    html
}

fn surviving_anchors(html: &str, candidates: AnchorCandidates) -> Anchors {
    let stored_ids: HashSet<_> = crate::entities::retained_wiki_ids(html).collect();
    candidates
        .into_iter()
        .filter_map(|(written, ids)| {
            let stored = ids.into_iter().find(|id| stored_ids.contains(id.as_str()))?;
            Some((written, stored))
        })
        .collect()
}

pub(super) fn grouped(value: usize) -> String {
    let digits = value.to_string();
    let mut formatted = String::new();
    for (index, digit) in digits.bytes().enumerate() {
        if index != 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(char::from(digit));
    }
    formatted
}

pub(super) fn other_limit(bytes: usize, nodes: usize) -> &'static str {
    if bytes <= SANITIZER_MAX_BYTES && nodes <= SANITIZER_MAX_NODES {
        "; another sanitizer limit, such as nesting depth, was reached"
    } else {
        ""
    }
}

fn purification_error(file: &str, html: &str, error: crate::DomainError) -> RenderError {
    use crate::DomainError::Html;
    use laravel_rust_purifier::PurifierError;

    match error {
        Html(PurifierError::ResourceLimit) => RenderError::TooLarge {
            path: file.into(),
            bytes: html.len(),
            nodes: crate::entities::approximate_wiki_nodes(html),
        },
        Html(PurifierError::UnstableFragment) => RenderError::Unsettled(file.into()),
        error => RenderError::Content(file.into(), error),
    }
}

fn clean_html(file: &str, html: &str) -> Result<String, RenderError> {
    let html = crate::entities::purify_wiki(html).map_err(|error| purification_error(file, html, error))?;
    if html.len() > MAX_HTML_BYTES {
        return Err(RenderError::HtmlLimit(file.into()));
    }
    Ok(html)
}

/// Validated base URLs for supplementary files and images.
///
/// ~~~
/// use oxshelf_core::mirror::render::BaseUrls;
/// let bases = BaseUrls::new(Some("https://example.test/docs/"), None)?;
/// assert_eq!(bases.source_url("read me.md").as_deref(), Some("https://example.test/docs/read%20me.md"));
/// # Ok::<(), oxshelf_core::mirror::render::RenderError>(())
/// ~~~
#[derive(Debug, Default)]
pub struct BaseUrls {
    files: Option<Url>,
    images: Option<Url>,
}

impl BaseUrls {
    /// Validates each supplied base, defaulting the image base to the file base.
    ///
    /// ~~~
    /// use oxshelf_core::mirror::render::BaseUrls;
    /// assert!(BaseUrls::new(None, Some("https://example.test/images/")).is_ok());
    /// ~~~
    pub fn new(files: Option<&str>, images: Option<&str>) -> Result<Self, RenderError> {
        fn parse(value: &str, option: &'static str) -> Result<Url, RenderError> {
            let authority = value
                .split_once("://")
                .filter(|(scheme, _)| {
                    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
                })
                .and_then(|(_, rest)| rest.split('/').next());
            let url = Url::parse(value).map_err(|_| RenderError::BaseUrl(option))?;
            if !matches!(url.scheme(), "http" | "https")
                || authority.is_none_or(|authority| authority.is_empty() || authority.contains('@'))
                || !url.username().is_empty()
                || url.password().is_some()
                || !value.ends_with('/')
                || !url.path().ends_with('/')
                || url.query().is_some()
                || url.fragment().is_some()
                || value.chars().any(|ch| ch.is_control() || ch == '\\')
            {
                return Err(RenderError::BaseUrl(option));
            }
            Ok(url)
        }
        Ok(Self {
            files: files.map(|url| parse(url, "files-url")).transpose()?,
            images: images.map(|url| parse(url, "images-url")).transpose()?,
        })
    }

    /// Builds the source note's URL for a scanned relative path.
    ///
    /// ~~~
    /// let bases = oxshelf_core::mirror::render::BaseUrls::default();
    /// assert_eq!(bases.source_url("guide.md"), None);
    /// ~~~
    pub fn source_url(&self, path: &str) -> Option<String> {
        join(self.files.as_ref()?, &encode_path(path), None, None).ok()
    }

    fn for_link(&self, image: bool) -> Option<&Url> {
        if image {
            self.images.as_ref().or(self.files.as_ref())
        } else {
            self.files.as_ref()
        }
    }
}

/// A resolved page or chapter and its caller-provided URL.
///
/// ~~~
/// let target = oxshelf_core::mirror::render::Target::chapter("/books/manual/chapter/install".into());
/// ~~~
pub struct Target<'a> {
    url: String,
    anchors: Option<&'a Anchors>,
}

impl<'a> Target<'a> {
    /// Resolves to a page that supports named fragments.
    ///
    /// ~~~
    /// use oxshelf_core::mirror::render::{Anchors, Target};
    /// let anchors = Anchors::new();
    /// let target = Target::page("/link/7".into(), &anchors);
    /// ~~~
    pub fn page(url: String, anchors: &'a Anchors) -> Self {
        Self {
            url,
            anchors: Some(anchors),
        }
    }

    /// Resolves to a chapter without named fragments.
    ///
    /// ~~~
    /// let target = oxshelf_core::mirror::render::Target::chapter("/chapter/start".into());
    /// ~~~
    pub fn chapter(url: String) -> Self {
        Self { url, anchors: None }
    }
}

/// Reason a link could not be fully resolved.
///
/// ~~~
/// use oxshelf_core::mirror::render::LinkKind;
/// assert_ne!(LinkKind::Missing, LinkKind::Skipped);
/// ~~~
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum LinkKind {
    /// The target has no such anchor.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::LinkKind::Anchor;
    /// ~~~
    Anchor,
    /// Query dropped from a wiki URL.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::LinkKind::Query;
    /// ~~~
    Query,
    /// A repository-root-relative path.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::LinkKind::RootRelative;
    /// ~~~
    RootRelative,
    /// Invalid relative path or empty query target.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::LinkKind::Invalid;
    /// ~~~
    Invalid,
    /// Target cannot be represented as this kind of link.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::LinkKind::Unmirrored;
    /// ~~~
    Unmirrored,
    /// Path leaves the mirrored root.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::LinkKind::Outside;
    /// ~~~
    Outside,
    /// Path was absent from the scan.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::LinkKind::Missing;
    /// ~~~
    Missing,
    /// Path points into a skipped entry.
    ///
    /// ~~~
    /// let _ = oxshelf_core::mirror::render::LinkKind::Skipped;
    /// ~~~
    Skipped,
}

/// One unresolved link or dropped component.
///
/// ~~~
/// # fn example(report: &oxshelf_core::mirror::render::LinkIssue) {
/// let _ = report;
/// # }
/// ~~~
#[derive(Debug, Serialize)]
pub struct LinkIssue {
    /// Relative path of the linking document.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::render::LinkIssue) {
    /// let _ = &value.file;
    /// # }
    /// ~~~
    pub file: String,
    /// Link value as written in the rendered document.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::render::LinkIssue) {
    /// let _ = &value.link;
    /// # }
    /// ~~~
    pub link: String,
    /// Why resolution was incomplete.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::render::LinkIssue) {
    /// let _ = &value.kind;
    /// # }
    /// ~~~
    pub kind: LinkKind,
}

/// Link statistics and bounded diagnostic lists.
///
/// ~~~
/// # fn example(report: &oxshelf_core::mirror::render::LinkReport) {
/// let _ = report;
/// # }
/// ~~~
#[derive(Debug, Default, Serialize)]
pub struct LinkReport {
    /// Links rewritten to a wiki page or chapter.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::render::LinkReport) {
    /// let _ = &value.page_links;
    /// # }
    /// ~~~
    pub page_links: usize,
    /// Links rewritten using a file or image base URL.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::render::LinkReport) {
    /// let _ = &value.file_links;
    /// # }
    /// ~~~
    pub file_links: usize,
    /// Unresolved targets and fragments.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::render::LinkReport) {
    /// let _ = &value.unresolved;
    /// # }
    /// ~~~
    pub unresolved: Vec<LinkIssue>,
    /// Unresolved diagnostics beyond the cap.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::render::LinkReport) {
    /// let _ = &value.unresolved_omitted;
    /// # }
    /// ~~~
    pub unresolved_omitted: usize,
    /// Dropped query warnings.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::render::LinkReport) {
    /// let _ = &value.queries;
    /// # }
    /// ~~~
    pub queries: Vec<LinkIssue>,
    /// Query warnings beyond the cap.
    ///
    /// ~~~
    /// # fn example(value: &oxshelf_core::mirror::render::LinkReport) {
    /// let _ = &value.queries_omitted;
    /// # }
    /// ~~~
    pub queries_omitted: usize,
}

impl LinkReport {
    fn issue(&mut self, file: &str, link: &str, kind: LinkKind) {
        let (items, omitted) = if kind == LinkKind::Query {
            (&mut self.queries, &mut self.queries_omitted)
        } else {
            (&mut self.unresolved, &mut self.unresolved_omitted)
        };
        if items.len() < MAX_REPORT_ITEMS {
            items.push(LinkIssue {
                file: file.into(),
                link: link.into(),
                kind,
            });
        } else {
            *omitted += 1;
        }
    }
}

// Encode ':' too, so a first segment cannot be parsed as a URL scheme.
// Dot segments are retained for URL resolution and never emitted as file names.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub(super) fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|part| utf8_percent_encode(part, SEGMENT).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

fn join(base: &Url, path: &str, query: Option<&str>, fragment: Option<&str>) -> Result<String, LinkKind> {
    let mut url = base.join(path).map_err(|_| LinkKind::Invalid)?;
    if url.origin() != base.origin() {
        return Err(LinkKind::Outside);
    }
    url.set_query(query);
    url.set_fragment(fragment);
    Ok(url.into())
}

fn has_scheme(value: &str) -> bool {
    value.split_once(':').is_some_and(|(scheme, _)| {
        scheme.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
    })
}

fn mapped_fragment<'a>(anchors: &'a Anchors, written: &str) -> Option<&'a str> {
    let decoded = percent_decode_str(written).decode_utf8().ok()?;
    anchors.get(decoded.as_ref()).map(String::as_str)
}

fn decoded_path(path: &str) -> Result<Vec<Vec<u8>>, LinkKind> {
    path.split('/')
        .map(|segment| {
            let decoded = percent_decode_str(segment).collect::<Vec<_>>();
            if decoded.iter().any(|b| matches!(b, b'/' | b'\\' | 0)) {
                return Err(LinkKind::Invalid);
            }
            Ok(decoded)
        })
        .collect()
}

fn normalized_path(folder: &str, parts: &[Vec<u8>]) -> (Vec<u8>, bool) {
    let mut segments: Vec<_> = folder
        .as_bytes()
        .split(|&byte| byte == b'/')
        .filter(|part| !part.is_empty())
        .collect();
    let mut outside = false;
    for segment in parts {
        match segment.as_slice() {
            b"" | b"." => {}
            b".." => outside |= segments.pop().is_none(),
            part => segments.push(part),
        }
    }
    (segments.join(&b'/'), outside)
}

struct Rewrite<'a, F> {
    file: &'a str,
    folder: &'a str,
    page: &'a Prepared,
    index: &'a FolderIndex,
    bases: &'a BaseUrls,
    resolve: F,
    report: &'a mut LinkReport,
}

impl<'a, 'target, F: Fn(&str) -> Option<Target<'target>>> Rewrite<'a, F> {
    fn issue(&mut self, written: &str, kind: LinkKind) {
        self.report.issue(self.file, written, kind);
    }

    fn link(&mut self, written: &str, image: bool) -> Result<String, LinkKind> {
        if written.starts_with("//") || has_scheme(written) {
            return Ok(written.into());
        }
        let (path_query, fragment) = written
            .split_once('#')
            .map_or((written, None), |(path, frag)| (path, Some(frag)));
        let (path, query) = path_query
            .split_once('?')
            .map_or((path_query, None), |(path, query)| (path, Some(query)));
        if path.starts_with('/') {
            return Err(LinkKind::RootRelative);
        }
        if path.is_empty() {
            if query.is_some() || fragment.is_none() {
                return Err(LinkKind::Invalid);
            }
            if image {
                return Err(LinkKind::Unmirrored);
            }
            if let Some(stored) = fragment.and_then(|frag| mapped_fragment(&self.page.anchors, frag)) {
                return Ok(format!("#{stored}"));
            }
            self.issue(written, LinkKind::Anchor);
            return Ok(written.into());
        }

        let parts = decoded_path(path)?;
        let (target_path, outside) = normalized_path(self.folder, &parts);
        let base = self.bases.for_link(image);
        if outside {
            let base = base.ok_or(LinkKind::Outside)?;
            let relative = parts
                .iter()
                .map(|segment| percent_encode(segment, SEGMENT).to_string())
                .collect::<Vec<_>>()
                .join("/");
            let full = if self.folder.is_empty() {
                relative
            } else {
                format!("{}/{relative}", encode_path(self.folder))
            };
            let url = join(base, &full, query, fragment)?;
            self.report.file_links += 1;
            return Ok(url);
        }
        let mut ancestor = target_path.as_slice();
        loop {
            if self.index.skipped.contains_key(ancestor) {
                return Err(LinkKind::Skipped);
            }
            let Some(slash) = ancestor.iter().rposition(|&byte| byte == b'/') else {
                break;
            };
            ancestor = &ancestor[..slash];
        }
        let target_path = std::str::from_utf8(&target_path).map_err(|_| LinkKind::Missing)?;
        let folder = target_path.is_empty() || self.index.folders.contains(target_path);
        let directory_syntax = parts
            .last()
            .is_some_and(|part| matches!(part.as_slice(), b"" | b"." | b".."));
        if folder || (!directory_syntax && self.index.markdown.contains_key(target_path)) {
            if image {
                return Err(LinkKind::Unmirrored);
            }
            let target = (self.resolve)(target_path).ok_or(LinkKind::Unmirrored)?;
            return Ok(self.wiki_link(written, query, fragment, target));
        }
        if !directory_syntax && self.index.files.contains(target_path) {
            let base = base.ok_or(LinkKind::Unmirrored)?;
            let url = join(base, &encode_path(target_path), query, fragment)?;
            self.report.file_links += 1;
            return Ok(url);
        }
        Err(LinkKind::Missing)
    }

    fn wiki_link(
        &mut self,
        written: &str,
        query: Option<&str>,
        fragment: Option<&str>,
        target: Target<'target>,
    ) -> String {
        if query.is_some() {
            self.issue(written, LinkKind::Query);
        }
        let mut url = target.url;
        if let Some(fragment) = fragment {
            if let Some(stored) = target
                .anchors
                .and_then(|anchors| mapped_fragment(anchors, fragment))
            {
                url.push('#');
                url.push_str(stored);
            } else {
                self.issue(written, LinkKind::Anchor);
            }
        }
        self.report.page_links += 1;
        url
    }
}

/// Rewrites links using the complete index and returns sanitized HTML.
///
/// The resolver receives a normalized Markdown or folder path. Return the final
/// wiki URL (or a symbolic URL for a dry run) with the target page's anchors.
///
/// ~~~
/// use oxshelf_core::mirror::{render::{BaseUrls, LinkReport, prepare, rewrite}, scan::FolderIndex};
/// let page = prepare("guide.md", "# Guide", None)?;
/// let html = rewrite("guide.md", "", &page, &FolderIndex::default(), &BaseUrls::default(), |_| None, &mut LinkReport::default())?;
/// assert!(html.contains("id=\"guide\""));
/// # Ok::<(), oxshelf_core::mirror::render::RenderError>(())
/// ~~~
pub fn rewrite<'target>(
    file: &str,
    folder: &str,
    page: &Prepared,
    index: &FolderIndex,
    bases: &BaseUrls,
    resolve: impl Fn(&str) -> Option<Target<'target>>,
    report: &mut LinkReport,
) -> Result<String, RenderError> {
    let (input, clean) = match &page.html {
        PreparedHtml::Pending(input) => (input, None),
        PreparedHtml::Clean {
            html,
            original_with_links: Some(input),
        } => (input, Some(html)),
        PreparedHtml::Clean {
            html,
            original_with_links: None,
        } => return Ok(html.clone()),
    };
    let mut context = Rewrite {
        file,
        folder,
        page,
        index,
        bases,
        resolve,
        report,
    };
    let doc = Document::fragment(input.as_str());
    let mut changed = false;
    for node in doc.select(LINK_ATTRIBUTES).nodes() {
        let image = node.has_name("img");
        let attr = if image { "src" } else { "href" };
        if let Some(written) = node.attr(attr) {
            match context.link(&written, image) {
                Ok(url) if url == written.as_ref() => {}
                Ok(url) => {
                    changed = true;
                    node.set_attr(attr, &url);
                }
                Err(kind) => {
                    changed = true;
                    context.issue(&written, kind);
                    if image {
                        node.replace_with(&doc.tree.new_text(node.attr("alt").unwrap_or_default()));
                    } else {
                        node.remove_attr(attr);
                    }
                }
            }
        }
    }
    if !changed && let Some(html) = clean {
        return Ok(html.clone());
    }
    // Link edits can replace images with text and change URL attributes.
    // The wiki policy permits IDs on neither links nor images.
    crate::entities::restore_initial_line_feeds(&doc);
    clean_html(file, &root(&doc).inner_html())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purification_reports_the_byte_limit() {
        let below_limit = format!("<p>{}</p>", "x".repeat(SANITIZER_MAX_BYTES - 8));
        assert!(clean_html("guide.md", &below_limit).is_ok());

        let opening = "<p><!-- draft -->";
        let above_limit = format!(
            "{opening}{}</p>",
            "x".repeat(SANITIZER_MAX_BYTES - opening.len() - 3)
        );
        let error = clean_html("guide.md", &above_limit).expect_err("page exceeds the byte limit");
        assert!(matches!(
            &error,
            RenderError::TooLarge { path, bytes: 2_097_153, nodes: 6 } if path == "guide.md"
        ));
        assert_eq!(
            error.to_string(),
            "guide.md: too large for the HTML sanitizer: 2,097,153 bytes (limit 2,097,152) and about 6 HTML nodes (limit 131,072)"
        );
    }

    #[test]
    fn purification_reports_the_node_limit() {
        // The text runs count as nodes, as do the document, context and fragment root.
        let pairs = (SANITIZER_MAX_NODES - 4) / 2;
        let below_limit = "<p>x</p>".repeat(pairs);
        assert!(clean_html("inventory.md", &below_limit).is_ok());

        let above_limit = format!("{below_limit}<p>x</p>");
        let error = clean_html("inventory.md", &above_limit).expect_err("page exceeds the node limit");
        assert!(matches!(
            &error,
            RenderError::TooLarge { path, bytes: 524_280, nodes: 131_073 } if path == "inventory.md"
        ));
        assert_eq!(
            error.to_string(),
            "inventory.md: too large for the HTML sanitizer: 524,280 bytes (limit 2,097,152) and about 131,073 HTML nodes (limit 131,072)"
        );
    }

    #[test]
    fn purification_reports_other_limits() {
        let html = format!("{}x{}", "<div>".repeat(256), "</div>".repeat(256));
        let error = clean_html("guide.md", &html).expect_err("page exceeds the nesting limit");
        assert!(matches!(
            &error,
            RenderError::TooLarge {
                bytes: 2_817,
                nodes: 260,
                ..
            }
        ));
        assert_eq!(
            error.to_string(),
            "guide.md: too large for the HTML sanitizer: 2,817 bytes (limit 2,097,152) and about 260 HTML nodes (limit 131,072); another sanitizer limit, such as nesting depth, was reached"
        );
    }

    #[test]
    fn purification_reports_markup_and_attribute_limits() {
        for html in [
            "</b>".repeat(crate::entities::WIKI_SANITIZER_MAX_MARKUP + 1),
            format!("<p{}>Note</p>", " title='a'".repeat(129)),
        ] {
            let error = clean_html("guide.md", &html).expect_err("page exceeds another sanitizer limit");
            assert!(matches!(
                &error,
                RenderError::TooLarge { bytes, nodes, .. }
                    if *bytes < SANITIZER_MAX_BYTES && *nodes < SANITIZER_MAX_NODES
            ));
            assert!(
                error
                    .to_string()
                    .ends_with("; another sanitizer limit, such as nesting depth, was reached")
            );
        }
    }

    #[test]
    fn unstable_fragment_names_the_file() {
        let error = purification_error(
            "guide.md",
            "",
            laravel_rust_purifier::PurifierError::UnstableFragment.into(),
        );
        assert!(matches!(&error, RenderError::Unsettled(file) if file == "guide.md"));
        assert_eq!(
            error.to_string(),
            "guide.md: the HTML sanitizer could not produce a stable version of this page; close any unclosed tags, fix misnested ones, and split very long text, tables or raw HTML blocks"
        );
    }

    #[test]
    fn reserves_raw_ids_and_preserves_a_removed_title() {
        let page = prepare("a.md", "# Start\n\n## Über uns\n\n## Start\n\n<a id=\"start\" name=\"old\" href=\"#start-1\">other</a>\n", None).unwrap();
        assert_eq!(page.name, "Start");
        assert_eq!(page.anchors["start"], "start");
        assert_eq!(page.anchors["start-1"], "start-1-1");
        assert_eq!(page.anchors["über-uns"], "h-.c3.bcber-uns");
        let PreparedHtml::Clean { html, .. } = &page.html else {
            panic!("expected purified anchors");
        };
        assert!(html.starts_with("<span id=\"start-1\"></span>"), "{html}");
        assert!(html.contains("<span id=\"old\"></span><a href=\"#start-1\">other</a>"));
    }

    #[test]
    fn stripped_same_page_anchor_is_retained_and_reported() {
        let page = prepare("guide.md", "<em id=\"topic\">Topic</em>\n\n[Jump](#topic)", None).unwrap();
        assert!(!page.anchors.contains_key("topic"));
        let mut report = LinkReport::default();
        let html = rewrite(
            "guide.md",
            "",
            &page,
            &FolderIndex::default(),
            &BaseUrls::default(),
            |_| None,
            &mut report,
        )
        .unwrap();
        assert!(html.contains("<em>Topic</em>"), "{html}");
        assert!(html.contains(r##"<a href="#topic">Jump</a>"##), "{html}");
        assert_eq!(report.unresolved.len(), 1);
        assert_eq!(report.unresolved[0].kind, LinkKind::Anchor);
        assert_eq!(report.unresolved[0].link, "#topic");
    }

    #[test]
    fn cross_page_links_use_only_surviving_anchor_candidates() {
        let target = prepare(
            "other.md",
            concat!(
                "<em id='topic'>Topic</em>\n\n",
                "<form><h2 id='form-heading'>Form heading</h2></form>\n\n",
                "<em id='duplicate'>First</em><span id='duplicate'>Second</span>\n\n",
                "<p id='2-valid'>Encoded</p>\n\n",
                "## Kept heading\n",
            ),
            None,
        )
        .unwrap();
        let page = prepare(
            "guide.md",
            "[Topic](other.md#topic) [Form](other.md#form-heading) [Duplicate](other.md#duplicate) [Encoded](other.md#2-valid) [Heading](other.md#kept-heading)",
            None,
        ).unwrap();
        let mut index = FolderIndex::default();
        index.markdown.insert(
            "other.md".into(),
            super::super::scan::MarkdownFile {
                bytes: Vec::new(),
                hash: [0; 32],
            },
        );
        let mut report = LinkReport::default();
        let html = rewrite(
            "guide.md",
            "",
            &page,
            &index,
            &BaseUrls::default(),
            |_| Some(Target::page("/link/7".into(), &target.anchors)),
            &mut report,
        )
        .unwrap();
        assert!(html.contains(r#"<a href="/link/7">Topic</a>"#), "{html}");
        assert!(html.contains(r#"<a href="/link/7">Form</a>"#), "{html}");
        assert!(
            html.contains(r#"<a href="/link/7#duplicate-1">Duplicate</a>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<a href="/link/7#h-2-valid">Encoded</a>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<a href="/link/7#kept-heading">Heading</a>"#),
            "{html}"
        );
        assert_eq!(report.unresolved.len(), 2);
        assert!(
            report
                .unresolved
                .iter()
                .all(|issue| issue.kind == LinkKind::Anchor)
        );
    }

    #[test]
    fn generated_anchor_blocks_match_the_rewritten_body() {
        let body = concat!(
            "# Guide\n\n",
            "[Nested](#%6eested) [Title](#guide)\n\n",
            "> ## Nested\n>\n> - [x] A task\n\n",
            "| Stock | Count |\n| --- | --- |\n| Trays | 4 |\n",
        );
        let page = prepare("guide.md", body, None).unwrap();
        assert!(matches!(&page.html, PreparedHtml::Pending(_)));
        let mut report = LinkReport::default();
        let html = rewrite(
            "guide.md",
            "",
            &page,
            &FolderIndex::default(),
            &BaseUrls::default(),
            |_| None,
            &mut report,
        )
        .unwrap();
        assert!(report.unresolved.is_empty());
        assert!(html.contains(r##"<a href="#nested">Nested</a>"##), "{html}");
        assert!(html.contains(r##"<a href="#guide">Title</a>"##), "{html}");
        let stored_ids: HashSet<_> = crate::entities::retained_wiki_ids(&html).collect();
        assert_eq!(
            page.anchors.values().map(String::as_str).collect::<HashSet<_>>(),
            stored_ids
        );
    }

    #[test]
    fn repaired_raw_html_respects_the_sanitizer_limit() -> Result<(), RenderError> {
        let render = |paragraphs| {
            let body = format!(
                "# Inventory\n\n<div><table>caption<tr><td>cell</table></div>\n\n{}",
                "Paragraph.\n\n".repeat(paragraphs)
            );
            let page = prepare("inventory.md", &body, None)?;
            rewrite(
                "inventory.md",
                "",
                &page,
                &FolderIndex::default(),
                &BaseUrls::default(),
                |_| None,
                &mut LinkReport::default(),
            )
        };
        let html = render(4_300)?;
        assert_eq!(html.matches("<p>Paragraph.</p>").count(), 4_300);
        assert!(html.contains("<td>cell</td>"));
        assert!(matches!(
            render(66_000),
            Err(RenderError::TooLarge { path, nodes, .. })
                if path == "inventory.md" && nodes > SANITIZER_MAX_NODES
        ));
        Ok(())
    }

    #[test]
    fn mirror_preserves_blank_lines_in_literal_blocks() -> Result<(), RenderError> {
        for (markdown, expected) in [
            ("<pre>\n\nNotes</pre>", "<pre>\n\nNotes</pre>"),
            ("~~~\n\nNotes\n~~~", "<pre><code>\nNotes\n</code></pre>"),
        ] {
            let page = prepare("notes.md", markdown, None)?;
            let PreparedHtml::Pending(original) = &page.html else {
                panic!("expected the page to be serialized again during rewrite");
            };
            assert!(original.contains(expected), "{original:?}");
            let stored = rewrite(
                "notes.md",
                "",
                &page,
                &FolderIndex::default(),
                &BaseUrls::default(),
                |_| None,
                &mut LinkReport::default(),
            )?;
            assert!(stored.contains(expected), "{stored:?}");
        }
        Ok(())
    }

    #[test]
    fn mermaid_classes_survive_sanitizing() {
        for diagram in [
            "flowchart TD",
            "sequenceDiagram",
            "stateDiagram-v2",
            "xychart-beta",
            "gantt",
            "erDiagram",
            "timeline",
        ] {
            let input = format!("~~~mermaid\n{diagram}\n~~~");
            let page = prepare("guide.md", &input, None).unwrap();
            let html = rewrite(
                "guide.md",
                "",
                &page,
                &FolderIndex::default(),
                &BaseUrls::default(),
                |_| None,
                &mut LinkReport::default(),
            )
            .unwrap();
            assert!(html.contains("<pre><code class=\"language-mermaid\">"), "{html}");
            assert!(html.contains(diagram), "{html}");
        }
    }

    #[test]
    fn rewrites_links_without_reinterpreting_encoded_separators() {
        let page = prepare("a.md", "# One\n\n[ok](b.md?x#%C3%BC) [gone](b.md#no) [same](#no) [empty](?x) [slash](b%2f.md) [stay](//other.test/x) [up](../image.png) ![<alt>](oops.png)", None).unwrap();
        let base = BaseUrls::new(Some("https://assets.test/root/"), None).unwrap();
        let target_anchors = BTreeMap::from([("ü".into(), "h-.c3.bc".into())]);
        let mut index = FolderIndex::default();
        index.markdown.insert(
            "b.md".into(),
            super::super::scan::MarkdownFile {
                bytes: vec![],
                hash: [0; 32],
            },
        );
        let mut report = LinkReport::default();
        let html = rewrite(
            "a.md",
            "",
            &page,
            &index,
            &base,
            |path| {
                (path == "b.md")
                    .then(|| Target::page("https://wiki.test/mount/link/2".into(), &target_anchors))
            },
            &mut report,
        )
        .unwrap();
        assert!(html.contains("https://wiki.test/mount/link/2#h-.c3.bc"), "{html}");
        assert!(html.contains("https://assets.test/image.png"), "{html}");
        assert!(html.contains("href=\"#no\""), "{html}");
        assert!(!html.contains("href=\"b%2f.md\""), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert_eq!(report.page_links, 2);
        assert_eq!(report.file_links, 1);
        assert_eq!(report.unresolved.len(), 5);
    }

    #[test]
    fn distinguishes_indexed_and_missing_non_utf8_paths() {
        let page = prepare(
            "a.md",
            "[skipped](bad%FF.md) [missing](other%FF.md) [literal](bad%25FF.md)",
            None,
        )
        .unwrap();
        let mut index = FolderIndex::default();
        index
            .skipped
            .insert(b"bad\xff.md".to_vec(), super::super::scan::SkipReason::NotUtf8);
        index.files.insert("bad%FF.md".into());
        let mut report = LinkReport::default();
        let bases = BaseUrls::new(Some("https://assets.test/"), None).unwrap();
        let html = rewrite("a.md", "", &page, &index, &bases, |_| None, &mut report).unwrap();
        assert_eq!(
            report
                .unresolved
                .iter()
                .map(|issue| issue.kind)
                .collect::<Vec<_>>(),
            [LinkKind::Skipped, LinkKind::Missing]
        );
        assert!(html.contains("https://assets.test/bad%25FF.md"), "{html}");
    }

    #[test]
    fn validates_base_urls() {
        for base in [
            "//assets.test/",
            "http://assets.test",
            "http:https://assets.test/",
            "https://assets.test/some",
            "https://user@assets.test/",
            "https://assets.test/?",
            "https://assets.test/#",
            "ftp://assets.test/",
        ] {
            assert!(BaseUrls::new(Some(base), None).is_err(), "{base}");
        }
    }
}
