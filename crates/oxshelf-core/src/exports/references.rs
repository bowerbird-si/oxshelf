use regex::{Captures, Regex};
use std::sync::LazyLock;

static REFERENCE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\[\[bsexport:(book|chapter|page|image|attachment):([0-9]+)\]\]").ok());
static DRAWING: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?-u:\s)drawio-diagram=(?:"([0-9]+)"|'([0-9]+)')"#).ok());

/// Portable cross-reference detection and rewriting in HTML or Markdown.
///
/// ```
/// use oxshelf_core::exports::ZipReferenceParser;
/// let text = ZipReferenceParser::parse_references("[[bsexport:page:2]]", |kind, id| {
///     (kind == "page" && id == 2).then(|| "/link/7".to_owned())
/// });
/// assert_eq!(text, "/link/7");
/// ```
pub struct ZipReferenceParser;

impl ZipReferenceParser {
    /// Visits every supported token. Return its replacement, or `None` to preserve it.
    /// Newly inserted strings are not scanned again.
    pub fn parse_references(content: &str, mut resolve: impl FnMut(&str, i64) -> Option<String>) -> String {
        replace(REFERENCE.as_ref(), content, |caps| {
            resolve(caps.get(1)?.as_str(), caps.get(2)?.as_str().parse().ok()?)
        })
    }

    /// Rewrites numeric draw.io IDs on the chosen page body. The caller should only
    /// return new IDs for images known to be of type `drawio`.
    ///
    /// ```
    /// use oxshelf_core::exports::ZipReferenceParser;
    /// assert_eq!(
    ///     ZipReferenceParser::replace_drawing_ids("<img drawio-diagram='2'>", |id| (id == 2).then_some(5)),
    ///     r#"<img drawio-diagram="5">"#
    /// );
    /// ```
    pub fn replace_drawing_ids(content: &str, mut resolve: impl FnMut(i64) -> Option<i64>) -> String {
        replace(DRAWING.as_ref(), content, |caps| {
            let id = caps.get(1).or_else(|| caps.get(2))?.as_str().parse().ok()?;
            Some(format!(r#" drawio-diagram="{}""#, resolve(id)?))
        })
    }
}

fn replace(
    pattern: Option<&Regex>,
    content: &str,
    mut replacement: impl FnMut(&Captures<'_>) -> Option<String>,
) -> String {
    match pattern {
        Some(pattern) => pattern
            .replace_all(content, |caps: &Captures<'_>| {
                replacement(caps).unwrap_or_else(|| caps[0].to_owned())
            })
            .into_owned(),
        None => content.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exports::php_truthy;

    #[test]
    fn known_references_resolve_once_and_unknowns_stay_literal() {
        let input = "[[bsexport:book:2]] [[bsexport:chapter:2]] [[bsexport:page:002]] [[bsexport:image:2]] [[bsexport:attachment:2]]";
        let result = ZipReferenceParser::parse_references(input, |kind, id| Some(format!("{kind}/{id}")));
        assert_eq!(result, "book/2 chapter/2 page/2 image/2 attachment/2");
        let unchanged = "[[bsexport:unknown:2]] [[bsexport:page:-2]] [[bsexport:page:٢]] [[bsexport:page:9999999999999999999]]";
        assert_eq!(
            ZipReferenceParser::parse_references(unchanged, |_, _| unreachable!()),
            unchanged
        );
        assert_eq!(
            ZipReferenceParser::parse_references("[[bsexport:book:1]] [[bsexport:page:2]]", |kind, _| (kind
                == "book")
                .then(|| "[[bsexport:page:2]]".to_owned())),
            "[[bsexport:page:2]] [[bsexport:page:2]]"
        );
    }

    #[test]
    fn drawings_accept_both_quotes_but_not_partial_attributes() {
        let input = "<img drawio-diagram='1'\tdrawio-diagram=\"1\" data-drawio-diagram='1' drawio-diagram=1 drawio-diagram='1\" drawio-diagram='2'>";
        let expected = "<img drawio-diagram=\"9\" drawio-diagram=\"9\" data-drawio-diagram='1' drawio-diagram=1 drawio-diagram='1\" drawio-diagram='2'>";
        assert_eq!(
            ZipReferenceParser::replace_drawing_ids(input, |id| (id == 1).then_some(9)),
            expected
        );
    }

    #[test]
    fn only_empty_and_exact_zero_are_false() {
        for input in ["", "0"] {
            assert!(!php_truthy(input));
        }
        for input in ["00", " 0", "false", "0.0", " "] {
            assert!(php_truthy(input));
        }
    }
}
