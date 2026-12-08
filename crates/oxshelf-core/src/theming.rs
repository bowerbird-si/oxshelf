//! Shared theme discovery and web/export custom head preparation.

mod block_content;
pub use block_content::{PageHeading, ViewBlockActivity, ViewBlockContent, page_headings};
mod blocks;
pub use blocks::{ViewBlock, ViewBlockManager, ViewBlockPreferences};
mod install;
mod modules;
pub use install::{ModuleCollision, ModuleInstall, ModulePackage};
mod preflight;
pub use preflight::{ThemeDiagnostic, ThemePreflight};

pub use modules::{ThemeModule, ThemeModuleError, ThemeModuleManager};

use dom_query::Document;

/// A prepared web head with insertion points for a per-request nonce.
pub struct PreparedHtmlHead {
    html: String,
    marker: Option<String>,
}

/// Sets the request CSP nonce on scripts and styles, replacing any existing nonce.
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
        let root = doc.html_root();
        let mut pending = vec![root];
        let mut targets = Vec::new();
        while let Some(node) = pending.pop() {
            if node.has_name("script") || node.has_name("style") {
                targets.push(node);
            }
            pending.extend(node.children_it(false));
            // HTML5 keeps template contents in separate fragments, outside CSS selection.
            if let Some(fragment) = node.element_ref().and_then(|element| element.template_contents) {
                pending.push(doc.tree.get_unchecked(&fragment));
            }
        }
        if targets.is_empty() {
            return PreparedHtmlHead {
                html: html.to_owned(),
                marker: None,
            };
        }
        // Compare with the serialized original, so a marker encoded as an HTML
        // character reference in the source cannot masquerade as an insertion.
        let normalized = root.inner_html();
        let marker = (0..)
            .map(|index| format!("[CSP_NONCE_{index}]"))
            .find(|marker| !normalized.contains(marker.as_str()));
        if let Some(marker) = &marker {
            for target in targets {
                target.set_attr("nonce", marker);
            }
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

/// Verifies a directory and every ancestor can be opened without following symlinks.
///
/// ```
/// oxshelf_core::theming::confined_directory(std::path::Path::new("."))?;
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn confined_directory(path: &std::path::Path) -> std::io::Result<()> {
    modules::open_dir(path).map(drop)
}

/// Resolves an optional, single-component `APP_THEME` name beneath the deployment root.
///
/// ```
/// use std::path::Path;
/// use oxshelf_core::theming::active_theme_path;
/// assert_eq!(active_theme_path(Path::new("."), Some("custom"))?, Some("./themes/custom".into()));
/// assert!(active_theme_path(Path::new("."), Some("../elsewhere")).is_err());
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn active_theme_path(
    root: &std::path::Path,
    name: Option<&str>,
) -> std::io::Result<Option<std::path::PathBuf>> {
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return Ok(None);
    };
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid theme name",
        ));
    }
    Ok(Some(root.join("themes").join(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_keeps_raw_text_and_unrelated_attribute_values_intact() {
        let html = r#"<!-- <style>fake</style> --><script data-test="x > y">if (x < 3) x = "<style>";</script>
<style>.a::before{content:"<script>"}</style>
<script>[CSP_NONCE_0]</script>"#;
        let prepared = HtmlNonceApplicator::prepare(html);
        let result = HtmlNonceApplicator::apply(&prepared, r#"safe"&<"#);
        let doc = Document::fragment(result.as_str());
        assert_eq!(doc.select(r#"[nonce='safe"&<']"#).length(), 3);
        assert!(result.contains(r#"if (x < 3) x = "<style>";"#));
        assert!(result.contains(r#".a::before{content:"<script>"}"#));
        assert_eq!(
            doc.select("script[data-test]").attr("data-test").as_deref(),
            Some("x > y")
        );
        assert!(result.contains(">[CSP_NONCE_0]</script>"));
        assert!(result.contains("<!-- <style>fake</style> -->"));
        assert!(HtmlNonceApplicator::apply(&prepared, "second").contains(r#"nonce="second""#));
        assert_eq!(CustomHtmlHeadContentProvider::for_web("", &[], "nonce"), "");
    }

    #[test]
    fn request_nonce_overwrites_empty_and_stale_nonces() {
        let html = r#"<script nonce=""></script><SCRIPT NONCE="old"></SCRIPT>
<style nonce=""></style><style nonce="old"></style>"#;
        let prepared = HtmlNonceApplicator::prepare(html);
        let result = HtmlNonceApplicator::apply(&prepared, "active");
        let doc = Document::fragment(result.as_str());
        for tag in ["script", "style"] {
            assert_eq!(doc.select(tag).length(), 2);
            assert_eq!(doc.select(&format!(r#"{tag}[nonce="active"]"#)).length(), 2);
        }
    }

    #[test]
    fn request_nonce_also_reaches_scripts_and_styles_in_templates() {
        let html = r#"<template><script nonce="old"></script><template><style nonce=""></style></template></template>"#;
        let prepared = HtmlNonceApplicator::prepare(html);
        let result = HtmlNonceApplicator::apply(&prepared, "active");
        assert_eq!(
            result,
            r#"<template><script nonce="active"></script><template><style nonce="active"></style></template></template>"#
        );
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
