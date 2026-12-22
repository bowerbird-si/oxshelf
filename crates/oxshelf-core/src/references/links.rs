use crate::{config::OxShelfConfig, models::EntityType};
use dom_query::Document;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use regex::Regex;
use std::{collections::HashMap, ops::Range, sync::LazyLock};
use url::Url;

/// A recognized internal wiki link destination (entity slug path or `/link/{id}` permalink).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum CrossLinkTarget {
    /// A `/link/{id}` page permalink.
    Permalink(u64),
    /// A `/shelves/{slug}` bookshelf URL.
    Shelf(String),
    /// A `/books/{slug}` book URL.
    Book(String),
    /// A `/books/{book}/{chapter|page}/{slug}` child entity URL.
    Child {
        /// Parent book slug.
        book: String,
        /// Child entity kind (`EntityType::Chapter` or `EntityType::Page`).
        kind: EntityType,
        /// Child entity slug.
        slug: String,
    },
}

pub(super) type Target = CrossLinkTarget;

impl Target {
    pub(super) fn identity(self) -> Self {
        match self {
            Self::Shelf(s) => Self::Shelf(s.to_lowercase()),
            Self::Book(s) => Self::Book(s.to_lowercase()),
            Self::Child { book, kind, slug } => Self::Child {
                book: book.to_lowercase(),
                kind,
                slug: slug.to_lowercase(),
            },
            id => id,
        }
    }

    fn path(&self) -> String {
        match self {
            Self::Permalink(id) => format!("/link/{id}"),
            Self::Shelf(slug) => format!("/shelves/{}", part(slug)),
            Self::Book(slug) => format!("/books/{}", part(slug)),
            Self::Child { book, kind, slug } => {
                format!("/books/{}/{}/{}", part(book), kind.as_str(), part(slug))
            }
        }
    }
}

fn part(slug: &str) -> String {
    const ENCODE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    utf8_percent_encode(slug, ENCODE).to_string()
}

fn segment(input: &str) -> Option<String> {
    let decoded = percent_decode_str(input).decode_utf8().ok()?;
    (!decoded.is_empty()
        && !matches!(decoded.as_ref(), "." | "..")
        && !decoded.contains(['/', '\\'])
        && !decoded.chars().any(char::is_control))
    .then(|| decoded.into_owned())
}

struct Parsed<'a> {
    target: Target,
    prefix: &'a str,
    suffix: &'a str,
}

/// Recognizes entity URLs and page permalinks in anchor tags, scoped to this app.
///
/// ```
/// use oxshelf_core::references::CrossLinkParser;
/// let parser = CrossLinkParser::default();
/// assert_eq!(parser.links(r#"<a href="/link/12">A</a><img src="/link/5">"#), ["/link/12"]);
/// ```
#[derive(Clone, Default)]
pub struct CrossLinkParser {
    origin: Option<Url>,
    mount: String,
}

impl CrossLinkParser {
    /// Configures the origin and mount used to recognize internal URLs.
    pub fn from_config(config: &OxShelfConfig) -> Self {
        Self {
            origin: config.url(&[]).ok(),
            mount: config.mount_path().to_owned(),
        }
    }

    /// Configures the origin and mount directly from an `http://` or `https://` application URL,
    /// without invoking server startup or transport-security validation.
    ///
    /// ```
    /// use oxshelf_core::references::{CrossLinkParser, CrossLinkTarget};
    /// let parser = CrossLinkParser::from_app_url("http://localhost:8080/kb").unwrap();
    /// assert_eq!(
    ///     parser.parse_target("http://localhost:8080/kb/link/42"),
    ///     Some(CrossLinkTarget::Permalink(42))
    /// );
    /// ```
    pub fn from_app_url(raw: &str) -> Result<Self, &'static str> {
        let trimmed = raw.trim();
        let url = Url::parse(trimmed).map_err(|_| "invalid application URL")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("invalid application URL");
        }
        let mount = url.path().trim_end_matches('/').to_owned();
        Ok(Self {
            origin: Some(url),
            mount,
        })
    }

    /// Lists the hrefs of anchors that use a supported local entity URL shape.
    ///
    /// The reference store additionally resolves these paths to published rows.
    pub fn links(&self, html: &str) -> Vec<String> {
        hrefs(html)
            .into_iter()
            .filter(|href| self.parse(href).is_some())
            .collect()
    }

    /// Parses a single `href` into a normalized internal link target, if it stays within this app.
    ///
    /// ```
    /// use oxshelf_core::references::{CrossLinkParser, CrossLinkTarget};
    /// let parser = CrossLinkParser::default();
    /// assert_eq!(parser.parse_target("/link/42#top"), Some(CrossLinkTarget::Permalink(42)));
    /// ```
    pub fn parse_target(&self, href: &str) -> Option<CrossLinkTarget> {
        self.target(href)
    }

    /// Rewrites matching internal anchor `href` attributes in an HTML fragment.
    ///
    /// Returns `None` when no anchor required rewriting.
    pub fn rewrite_html_links(
        &self,
        html: &str,
        paths: &HashMap<CrossLinkTarget, CrossLinkTarget>,
    ) -> Option<String> {
        self.rewrite_html(html, paths)
    }

    /// Rewrites matching internal Markdown links, autolinks, reference definitions, and inline HTML
    /// anchors while preserving code blocks and spans verbatim.
    ///
    /// Returns `None` when no destination required rewriting.
    pub fn rewrite_markdown_links(
        &self,
        markdown: &str,
        paths: &HashMap<CrossLinkTarget, CrossLinkTarget>,
    ) -> Option<String> {
        self.rewrite_markdown(markdown, paths)
    }

    pub(super) fn target(&self, href: &str) -> Option<Target> {
        self.parse(href).map(|p| p.target)
    }

    fn parse<'a>(&self, href: &'a str) -> Option<Parsed<'a>> {
        if href.contains('\\') || href.chars().any(char::is_control) {
            return None;
        }
        let start = if href.starts_with('/') && !href.starts_with("//") {
            0
        } else {
            let origin = self.origin.as_ref()?;
            let parsed = if href.starts_with("//") {
                origin.join(href).ok()?
            } else {
                Url::parse(href).ok()?
            };
            if parsed.scheme() != origin.scheme()
                || parsed.origin() != origin.origin()
                || !parsed.username().is_empty()
                || parsed.password().is_some()
            {
                return None;
            }
            let host_start = if href.starts_with("//") {
                2
            } else {
                href.find("://")? + 3
            };
            let host_end = href[host_start..].find(['/', '?', '#'])? + host_start;
            if href.as_bytes()[host_end] != b'/' {
                return None;
            }
            host_end
        };
        let path = href[start..].strip_prefix(&self.mount)?.strip_prefix('/')?;
        let path_end = path.find(['?', '#']).unwrap_or(path.len());
        let parts: Vec<_> = path[..path_end].splitn(5, '/').collect();
        let (target, consumed) = match parts.as_slice() {
            ["link", id, ..] => {
                let digits = id.bytes().take_while(u8::is_ascii_digit).count();
                (Target::Permalink(id[..digits].parse().ok()?), 5 + digits)
            }
            ["shelves", slug, ..] => (Target::Shelf(segment(slug)?), 8 + slug.len()),
            ["books", book, kind @ ("page" | "chapter"), slug, ..] => (
                Target::Child {
                    book: segment(book)?,
                    kind: if *kind == "page" {
                        EntityType::Page
                    } else {
                        EntityType::Chapter
                    },
                    slug: segment(slug)?,
                },
                8 + book.len() + kind.len() + slug.len(),
            ),
            ["books", slug, ..] => (Target::Book(segment(slug)?), 6 + slug.len()),
            _ => return None,
        };
        let prefix_end = start + self.mount.len();
        let suffix = path.get(consumed..)?;
        Some(Parsed {
            target: target.identity(),
            prefix: &href[..prefix_end],
            suffix,
        })
    }

    fn rewrite(&self, href: &str, paths: &HashMap<Target, Target>) -> Option<String> {
        let parsed = self.parse(href)?;
        let replacement = paths.get(&parsed.target)?;
        Some(format!(
            "{}{}{}",
            parsed.prefix,
            replacement.path(),
            parsed.suffix
        ))
    }

    pub(super) fn rewrite_href(&self, href: &str, paths: &HashMap<Target, Target>) -> Option<String> {
        self.rewrite(href, paths)
    }

    pub(super) fn rewrite_html(&self, html: &str, paths: &HashMap<Target, Target>) -> Option<String> {
        let doc = Document::fragment(html);
        let mut changed = false;
        for anchor in doc.select("a[href]").nodes() {
            if let Some(href) = anchor.attr("href")
                && let Some(url) = self.rewrite(&href, paths)
            {
                anchor.set_attr("href", &url);
                changed = true;
            }
        }
        changed.then(|| {
            crate::entities::restore_initial_line_feeds(&doc);
            doc.html_root().inner_html().to_string()
        })
    }

    pub(super) fn rewrite_markdown(&self, markdown: &str, paths: &HashMap<Target, Target>) -> Option<String> {
        let parser = Parser::new_ext(markdown, Options::ENABLE_TABLES | Options::ENABLE_FOOTNOTES);
        let mut edits = Vec::new();
        for (_, definition) in parser.reference_definitions().iter() {
            if let Some(raw) = markdown.get(definition.span.clone())
                && let Some(marker) = reference_marker(raw)
                && let Some(range) = markdown_destination(raw, marker)
            {
                let base = definition.span.start;
                self.markdown_edit(
                    markdown,
                    base + range.start..base + range.end,
                    &definition.dest,
                    paths,
                    &mut edits,
                );
            }
        }
        let mut inline_link = None;
        for (event, span) in parser.into_offset_iter() {
            match event {
                Event::Start(Tag::Link {
                    link_type: LinkType::Inline,
                    dest_url,
                    ..
                }) => {
                    let start = span.start;
                    inline_link = Some((span, start, dest_url));
                }
                Event::Start(Tag::Link {
                    link_type: LinkType::Autolink,
                    ..
                }) => {
                    if let Some(raw) = markdown.get(span.clone())
                        && let Some(inner) = raw.strip_prefix('<').and_then(|s| s.strip_suffix('>'))
                        && let Some(url) = self.rewrite(inner, paths)
                    {
                        edits.push((span.start + 1..span.end - 1, url));
                    }
                }
                Event::End(TagEnd::Link) => {
                    if let Some((link, label_end, dest)) = inline_link.take()
                        && let Some(raw) = markdown.get(link.clone())
                        && let Some(tail) = markdown.get(label_end..link.end)
                        && let Some(marker) = tail.find("](")
                        && let Some(range) = markdown_destination(raw, label_end - link.start + marker + 2)
                    {
                        self.markdown_edit(
                            markdown,
                            link.start + range.start..link.start + range.end,
                            &dest,
                            paths,
                            &mut edits,
                        );
                    }
                }
                event => {
                    if let Some((link, label_end, _)) = &mut inline_link {
                        *label_end = (*label_end).max(span.end.min(link.end));
                    }
                    if matches!(event, Event::Html(_) | Event::InlineHtml(_))
                        && let Some(raw) = markdown.get(span.clone())
                    {
                        for range in html_href_ranges(raw) {
                            if let Some(url) = self.rewrite(&raw[range.clone()], paths) {
                                edits.push((span.start + range.start..span.start + range.end, url));
                            }
                        }
                    }
                }
            }
        }
        if edits.is_empty() {
            return None;
        }
        edits.sort_unstable_by_key(|(range, _)| range.start);
        let mut result = String::new();
        let mut last = 0;
        for (range, url) in edits {
            if range.start >= last {
                result.push_str(&markdown[last..range.start]);
                result.push_str(&url);
                last = range.end;
            }
        }
        result.push_str(&markdown[last..]);
        Some(result)
    }

    fn markdown_edit(
        &self,
        markdown: &str,
        range: Range<usize>,
        decoded: &str,
        paths: &HashMap<Target, Target>,
        edits: &mut Vec<(Range<usize>, String)>,
    ) {
        let Some(url) = self.rewrite(decoded, paths) else {
            return;
        };
        // Use the parser's decoded destination for matching. If decoding changed
        // the spelling, escape the replacement for its original Markdown syntax.
        let angle = markdown.as_bytes().get(range.start.wrapping_sub(1)) == Some(&b'<');
        let url = if markdown.get(range.clone()) == Some(decoded) {
            url
        } else {
            let mut escaped = String::new();
            for c in url.chars() {
                match c {
                    '&' => escaped.push_str("&amp;"),
                    ' ' if !angle => escaped.push_str("&#32;"),
                    '<' | '>' | '|' => {
                        escaped.push('\\');
                        escaped.push(c);
                    }
                    '(' | ')' if !angle => {
                        escaped.push('\\');
                        escaped.push(c);
                    }
                    _ => escaped.push(c),
                }
            }
            escaped
        };
        edits.push((range, url));
    }
}

fn reference_marker(raw: &str) -> Option<usize> {
    static LABEL: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?s)^\s*\[(?:\\.|[^\]\\])*\]:").ok());
    LABEL.as_ref()?.find(raw).map(|m| m.end())
}

// pulldown-cmark has already recognized the enclosing link/definition. Locate
// just its destination in the original bytes so formatting and code stay intact.
fn markdown_destination(raw: &str, mut start: usize) -> Option<Range<usize>> {
    let bytes = raw.as_bytes();
    while bytes
        .get(start)
        .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
    {
        start += 1;
    }
    if bytes.get(start) == Some(&b'<') {
        start += 1;
        let mut end = start;
        while let Some(&byte) = bytes.get(end) {
            match byte {
                b'>' => return Some(start..end),
                b'\\' if bytes.get(end + 1).is_some_and(u8::is_ascii_punctuation) => end += 1,
                _ => {}
            }
            end += 1;
        }
        return None;
    }
    let mut end = start;
    let mut parens = 0;
    while let Some(&byte) = bytes.get(end) {
        match byte {
            _ if byte.is_ascii_whitespace() => break,
            b'(' => parens += 1,
            b')' if parens == 0 => break,
            b')' => parens -= 1,
            b'\\' if bytes.get(end + 1).is_some_and(u8::is_ascii_punctuation) => end += 1,
            _ => {}
        }
        end += 1;
    }
    (end > start).then_some(start..end)
}

fn html_href_ranges(html: &str) -> Vec<Range<usize>> {
    static ELEMENT: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
        r#"(?is)<!--.*?(?:-->|$)|<(?:script|style|textarea|title)(?:\s[^>]*)?>.*?(?:</(?:script|style|textarea|title)\s*>|$)|<(?<name>[a-z][a-z0-9:-]*)(?<attrs>(?:[^<>"']|"[^"]*"|'[^']*')*)>"#
    ).ok()
    });
    static ATTR: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
        r#"(?is)\s+(?<name>[^\s=<>/"']+)(?:\s*=\s*(?:"(?<double>[^"]*)"|'(?<single>[^']*)'|(?<bare>[^\s<>"'=`]+)))?"#
    ).ok()
    });
    let mut ranges = Vec::new();
    if let (Some(elements), Some(attributes)) = (ELEMENT.as_ref(), ATTR.as_ref()) {
        for tag in elements.captures_iter(html) {
            if !tag
                .name("name")
                .is_some_and(|name| name.as_str().eq_ignore_ascii_case("a"))
            {
                continue;
            }
            if let Some(attrs) = tag.name("attrs")
                && let Some(href) = attributes.captures_iter(attrs.as_str()).find(|attr| {
                    attr.name("name")
                        .is_some_and(|name| name.as_str().eq_ignore_ascii_case("href"))
                })
                && let Some(value) = ["double", "single", "bare"]
                    .iter()
                    .find_map(|name| href.name(name))
            {
                ranges.push(attrs.start() + value.start()..attrs.start() + value.end());
            }
        }
    }
    ranges
}

fn hrefs(html: &str) -> Vec<String> {
    Document::fragment(html)
        .select("a[href]")
        .nodes()
        .iter()
        .filter_map(|anchor| anchor.attr("href").map(|href| href.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_and_rewrites_only_internal_destinations() -> Result<(), crate::config::ConfigError> {
        let config = OxShelfConfig::from_pairs([("APP_URL", "https://example.test/wiki")])?;
        let parser = CrossLinkParser::from_config(&config);
        let html = r#"<img src="/wiki/link/2"><a href="https://else.test/wiki/link/2">external</a>
        <a href="/wiki/link/2">permalink</a><a href="https://example.test/wiki/books/old/page/a?q=1&amp;a=2#x">article</a>"#;
        assert_eq!(parser.links(html).len(), 2);
        let old = Target::Child {
            book: "old".into(),
            kind: EntityType::Page,
            slug: "a".into(),
        };
        let new = Target::Child {
            book: "new".into(),
            kind: EntityType::Page,
            slug: "a".into(),
        };
        let replacements = HashMap::from([(old, new), (Target::Permalink(2), Target::Permalink(5))]);
        let updated = parser.rewrite_html(html, &replacements).unwrap_or_default();
        assert!(updated.contains("https://example.test/wiki/books/new/page/a?q=1&amp;a=2#x"));
        assert!(updated.contains("https://else.test/wiki/link/2"));
        assert!(updated.contains("src=\"/wiki/link/2\""));
        assert!(updated.contains("href=\"/wiki/link/5\""));
        assert_eq!(
            parser
                .rewrite_markdown("[a](/wiki/link/2#x)\n\n[b]: /wiki/link/2", &replacements)
                .as_deref(),
            Some("[a](/wiki/link/5#x)\n\n[b]: /wiki/link/5")
        );
        Ok(())
    }
    #[test]
    fn book_and_shelf_subpaths_and_decoded_mixed_case_identity() {
        let parser = CrossLinkParser::default();
        let paths = HashMap::from([
            (Target::Book("my-book".into()), Target::Book("renamed".into())),
            (
                Target::Shelf("my-shelf".into()),
                Target::Shelf("new-shelf".into()),
            ),
            (
                Target::Child {
                    book: "my-book".into(),
                    kind: EntityType::Page,
                    slug: "my-page".into(),
                },
                Target::Child {
                    book: "renamed".into(),
                    kind: EntityType::Page,
                    slug: "new-page".into(),
                },
            ),
        ]);
        for (old, new) in [
            (
                "/books/My-Book/references?order=1#counts",
                "/books/renamed/references?order=1#counts",
            ),
            ("/shelves/My-Shelf/references", "/shelves/new-shelf/references"),
            (
                "/books/%4Dy-Book/page/My-Page/revisions#old",
                "/books/renamed/page/new-page/revisions#old",
            ),
        ] {
            assert!(parser.target(old).is_some());
            assert_eq!(parser.rewrite(old, &paths).as_deref(), Some(new));
        }
    }

    #[test]
    fn permalink_rewriting_preserves_subpaths_and_suffixes() {
        let parser = CrossLinkParser::default();
        let routes = HashMap::from([(Target::Permalink(42), Target::Permalink(85))]);
        let old = "/link/42/extra/path?q=1#frag";
        let new = "/link/85/extra/path?q=1#frag";
        let html = format!("<a href=\"{old}\">permalink</a>");
        assert_eq!(parser.links(&html), [old]);
        assert_eq!(parser.target(old), Some(Target::Permalink(42)));
        assert_eq!(
            parser.rewrite_html(&html, &routes).unwrap(),
            html.replace(old, new)
        );
        let markdown = format!("[permalink]({old})");
        assert_eq!(
            parser.rewrite_markdown(&markdown, &routes).unwrap(),
            markdown.replace(old, new)
        );
        assert_eq!(parser.target("/link/invalid/extra"), None);
    }

    #[test]
    fn escaped_markdown_destinations_match_decoded_urls_and_round_trip() {
        let parser = CrossLinkParser::default();
        let routes = HashMap::from([
            (Target::Book("my-book".into()), Target::Book("new".into())),
            (
                Target::Child {
                    book: "my-book".into(),
                    kind: EntityType::Page,
                    slug: "a_b".into(),
                },
                Target::Child {
                    book: "new".into(),
                    kind: EntityType::Page,
                    slug: "new-page".into(),
                },
            ),
        ]);
        let ordinary = r#"[Book](/books/my\-book) [Page](/books/my\-book/page/a\_b) [Ref][id]
[Angle](</books/my&#45;book/extra?q=one two&amp;x=\>> "title")
[Bare](/books/my\-book/extra?q=a&#32;b&amp;x=\))

[id]: /books/my&#45;book#frag

"#;
        let code = "~~~md\n[Code](/books/my\\-book)\n~~~\n\n    [Code](/books/my\\-book)\n\n`[Code](/books/my\\-book)`\n";
        let markdown = format!("{ordinary}{code}");
        let rendered = |md| crate::markdown::render_markdown(md).unwrap();
        let original = parser.links(&rendered(&markdown));
        assert_eq!(original.len(), 5);
        assert_eq!(original[0], "/books/my-book");
        assert_eq!(original[1], "/books/my-book/page/a_b");
        let updated = parser.rewrite_markdown(&markdown, &routes).unwrap();
        assert!(updated.ends_with(code));
        assert!(updated.contains("[Book](/books/new) [Page](/books/new/page/new-page)"));
        assert!(updated.contains("[id]: /books/new#frag"));
        assert!(updated.contains(r#"[Angle](</books/new/extra?q=one two&amp;x=\>> "title")"#));
        let links = parser.links(&rendered(&updated));
        assert_eq!(links.len(), original.len());
        assert_eq!(
            links,
            original
                .iter()
                .map(|href| parser.rewrite(href, &routes).unwrap())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn markdown_rewrites_destinations_but_preserves_code_and_nonlinks_byte_for_byte() {
        let config = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.test")]).unwrap();
        let parser = CrossLinkParser::from_config(&config);
        let paths = HashMap::from([(Target::Book("old".into()), Target::Book("new".into()))]);
        let url = "https://wiki.test/books/old";
        let ordinary = format!(
            "[Docs]({url}) [**Title**](<{url}> \"hint\") <{url}>\n\n[ref]: {url} \"title\"\n\n<a class='x' HREF='{url}'>Docs</a>\n\n"
        );
        let code = format!(
            "```md\n[Docs]({url})\n```\n\n~~~\n<a href='{url}'>Docs</a>\n[ref2]: {url}\n~~~\n\n    [Docs]({url})\n\n``[Docs]({url}) `single tick `` and \\[Docs]({url})\n\n<div href='{url}'>Not an anchor</div>\n"
        );
        let updated = parser
            .rewrite_markdown(&format!("{ordinary}{code}"), &paths)
            .unwrap();
        assert_eq!(
            updated,
            format!("{}{code}", ordinary.replace("/books/old", "/books/new"))
        );
    }

    #[test]
    fn rewrite_html_preserves_pre_leading_blank_lines() {
        let config = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.test")]).unwrap();
        let parser = CrossLinkParser::from_config(&config);
        let paths = HashMap::from([(Target::Book("old".into()), Target::Book("new".into()))]);
        let html = r#"<p><a href="/books/old">Docs</a></p><pre>\n\nNotes</pre>"#;
        let html = html.replace("\\n", "\n");
        let updated = parser.rewrite_html(&html, &paths).unwrap();
        assert_eq!(
            updated,
            "<p><a href=\"/books/new\">Docs</a></p><pre>\n\nNotes</pre>"
        );
    }
}
