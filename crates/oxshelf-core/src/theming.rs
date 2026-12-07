//! Shared theme discovery and web/export custom head preparation.

mod modules;

pub use modules::{ThemeModule, ThemeModuleError, ThemeModuleManager};

use dom_query::Document;

/// A prepared web head with insertion points for a per-request nonce.
pub struct PreparedHtmlHead {
    html: String,
    marker: Option<String>,
}

/// Adds CSP nonces to scripts and styles without changing existing nonce attributes.
///
/// ```
/// use oxshelf_core::theming::HtmlNonceApplicator;
/// let prepared = HtmlNonceApplicator::prepare("<style>p{color:red}</style>");
/// let html = HtmlNonceApplicator::apply(&prepared, "request-nonce");
/// assert!(html.contains(r#"<style nonce="request-nonce">"#));
/// ```
pub struct HtmlNonceApplicator;

impl HtmlNonceApplicator {
    /// Parses a head fragment and marks nonce insertion points on script and style tags.
    pub fn prepare(html: &str) -> PreparedHtmlHead {
        let doc = Document::fragment(html);
        let targets = doc.select("script:not([nonce]), style:not([nonce])");
        if targets.is_empty() {
            return PreparedHtmlHead {
                html: html.to_owned(),
                marker: None,
            };
        }
        let root = doc.html_root();
        // Compare with the serialized original, so a marker encoded as an HTML
        // character reference in the source cannot masquerade as an insertion.
        let normalized = root.inner_html();
        let marker = (0..)
            .map(|index| format!("[CSP_NONCE_{index}]"))
            .find(|marker| !normalized.contains(marker.as_str()));
        if let Some(marker) = &marker {
            targets.set_attr("nonce", marker);
        }
        PreparedHtmlHead {
            html: root.inner_html().to_string(),
            marker,
        }
    }

    /// Fills the prepared insertion points with an HTML attribute-escaped nonce.
    pub fn apply(prepared: &PreparedHtmlHead, nonce: &str) -> String {
        match &prepared.marker {
            Some(marker) => prepared.html.replace(
                marker,
                &nonce
                    .replace('&', "&amp;")
                    .replace('"', "&quot;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;"),
            ),
            None => prepared.html.clone(),
        }
    }
}

/// Prepares operator-supplied custom head markup differently for web and exported HTML.
///
/// ```
/// use oxshelf_core::theming::CustomHtmlHeadContentProvider;
/// let head = "<style>p{color:red}</style><script>init()</script>";
/// assert!(CustomHtmlHeadContentProvider::for_web(head, &[], "nonce").contains("init()"));
/// assert!(!CustomHtmlHeadContentProvider::for_export(head).contains("init()"));
/// ```
pub struct CustomHtmlHeadContentProvider;

impl CustomHtmlHeadContentProvider {
    /// Appends the loaded module fragments in folder/file order and injects CSP nonces.
    pub fn for_web(custom_head: &str, modules: &[ThemeModule], nonce: &str) -> String {
        let mut content = custom_head.to_owned();
        let mut modules: Vec<_> = modules.iter().collect();
        modules.sort_by(|left, right| left.folder_name().cmp(right.folder_name()));
        for module in modules {
            for html in &module.head {
                content.push('\n');
                content.push_str(html);
            }
        }
        HtmlNonceApplicator::apply(&HtmlNonceApplicator::prepare(&content), nonce)
    }

    /// Drops active markup from the settings-provided head. Module fragments are never used.
    ///
    /// Passive styling is retained. The renderer still owns the policy for resolving
    /// stylesheet links and other asset references.
    pub fn for_export(custom_head: &str) -> String {
        let doc = Document::fragment(custom_head);
        doc.select("script, iframe, frame, frameset, object, embed, base, template, noscript, plaintext, svg, math, form, fieldset, button, textarea, select")
            .remove();
        for element in doc.select("*").nodes() {
            let attrs = element.attrs();
            let attr = |name| element.attr(name);
            if attrs.iter().any(|a| {
                let name: &str = a.name.local.as_ref();
                name == "srcdoc"
                    || (matches!(name, "href" | "src" | "action" | "formaction" | "data")
                        && is_active_url(&a.value))
            }) || (element.has_name("input")
                && !attr("type").is_some_and(|ty| ty.eq_ignore_ascii_case("checkbox")))
                || (element.has_name("meta")
                    && (attr("http-equiv").is_some()
                        || attr("content").is_some_and(|value| value.to_ascii_lowercase().contains("url"))))
            {
                element.remove_from_parent();
                continue;
            }
            for a in &attrs {
                let name: &str = a.name.local.as_ref();
                if name.starts_with("on")
                    || matches!(name, "form" | "formaction" | "formmethod" | "formtarget")
                    || a.name.prefix.as_ref().is_some_and(|prefix| &**prefix == "xlink")
                    || name == "xlink:href"
                {
                    element.remove_attr(name);
                }
            }
        }
        doc.html_root().inner_html().to_string()
    }
}

fn is_active_url(value: &str) -> bool {
    let normalized = value
        .trim_matches(|ch: char| ch <= ' ')
        .replace(['\t', '\r', '\n'], "");
    normalized.split_once(':').is_some_and(|(scheme, _)| {
        ["javascript", "vbscript", "data"]
            .iter()
            .any(|bad| scheme.eq_ignore_ascii_case(bad))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_keeps_raw_text_existing_nonces_and_attribute_values_intact() {
        let html = r#"<!-- <style>fake</style> --><script data-test="x > y">if (x < 3) x = "<style>";</script>
<style>.a::before{content:"<script>"}</style><SCRIPT NONCE="keep">ok</SCRIPT>
<script nonce="[CSP_NONCE_0]">[CSP_NONCE_0]</script>"#;
        let prepared = HtmlNonceApplicator::prepare(html);
        let result = HtmlNonceApplicator::apply(&prepared, r#"safe"&<"#);
        let doc = Document::fragment(result.as_str());
        assert_eq!(doc.select(r#"[nonce='safe"&<']"#).length(), 2);
        assert!(result.contains(r#"if (x < 3) x = "<style>";"#));
        assert!(result.contains(r#".a::before{content:"<script>"}"#));
        assert_eq!(
            doc.select("script[data-test]").attr("data-test").as_deref(),
            Some("x > y")
        );
        assert!(result.contains(r#"nonce="keep""#));
        assert!(result.contains(r#"nonce="[CSP_NONCE_0]">[CSP_NONCE_0]"#));
        assert!(result.contains("<!-- <style>fake</style> -->"));
        assert!(HtmlNonceApplicator::apply(&prepared, "second").contains(r#"nonce="second""#));
        assert_eq!(CustomHtmlHeadContentProvider::for_web("", &[], "nonce"), "");
    }

    #[test]
    fn export_cannot_consume_the_following_document_as_plaintext() {
        let html = "<style>p{color:red}</style><plaintext>text";
        assert_eq!(
            CustomHtmlHeadContentProvider::for_export(html),
            "<style>p{color:red}</style>"
        );
    }

    #[test]
    fn export_preserves_passive_head_content_but_removes_active_markup() {
        let html = r#"<style>p{color:red}</style><link rel="stylesheet" href="/local.css" onload="bad()">
<meta charset="UTF-8"><meta http-equiv="refresh" content="0; /"><base href="https://other.test/">
<SCRIPT>bad()</SCRIPT><svg><script>bad()</script></svg><iframe srcdoc="nested"></iframe>
<a href="java&#x09;SCRIPT:bad()">bad link</a><object data="/file"></object>
<form><input><button>bad</button></form><input type="checkbox" onclick="bad()" form="outside">"#;
        let result = CustomHtmlHeadContentProvider::for_export(html);
        let doc = Document::fragment(result.as_str());
        assert_eq!(doc.select("style, link, meta, input[type=checkbox]").length(), 4);
        for bad in [
            "bad", "script", "refresh", "onload", "<base", "<svg", "<iframe", "<object", "form=",
        ] {
            assert!(!result.contains(bad), "{bad}: {result}");
        }
    }
}
