use crate::{config::OxShelfConfig, models::EntityType};
use dom_query::Document;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use regex::Regex;
use std::{collections::HashMap, sync::LazyLock};
use url::Url;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum Target {
    Permalink(u64),
    Shelf(String),
    Book(String),
    Child {
        book: String,
        kind: EntityType,
        slug: String,
    },
}

impl Target {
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

    /// Lists the hrefs of anchors that use a supported local entity URL shape.
    ///
    /// The reference store additionally resolves these paths to published rows.
    pub fn links(&self, html: &str) -> Vec<String> {
        hrefs(html)
            .into_iter()
            .filter(|href| self.parse(href).is_some())
            .collect()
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
            ["link", id] | ["link", id, ""] => (Target::Permalink(id.parse().ok()?), 5 + id.len()),
            ["shelves", slug] | ["shelves", slug, ""] => (Target::Shelf(segment(slug)?), 8 + slug.len()),
            ["books", slug] | ["books", slug, ""] => (Target::Book(segment(slug)?), 6 + slug.len()),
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
            _ => return None,
        };
        let prefix_end = start + self.mount.len();
        let suffix = path.get(consumed..)?;
        Some(Parsed {
            target,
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
        changed.then(|| doc.html_root().inner_html().to_string())
    }

    pub(super) fn rewrite_markdown(&self, markdown: &str, paths: &HashMap<Target, Target>) -> Option<String> {
        static LINKS: LazyLock<Regex> = LazyLock::new(|| {
            match Regex::new(
                r#"(?m)(?<left>\]\([ \t]*<?|^[ \t]{0,3}\[[^\]\n]+\]:[ \t]*<?|<|\bhref=["'])(?<url>(?:https?://|/)[^\s<>"'\)]+)"#,
            ) {
                Ok(re) => re,
                Err(err) => unreachable!("invalid static link pattern: {err}"),
            }
        });
        let mut changed = false;
        let output = LINKS.replace_all(markdown, |caps: &regex::Captures<'_>| {
            if let Some(url) = self.rewrite(&caps["url"], paths) {
                changed = true;
                format!("{}{url}", &caps["left"])
            } else {
                caps[0].to_owned()
            }
        });
        changed.then(|| output.into_owned())
    }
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
}
