//! Rebuilds the passive SVG subset used by offline image exports.

use std::fmt::Write as _;

const NS: &str = "http://www.w3.org/2000/svg";
const MAX_BYTES: usize = 1024 * 1024;

/// No DTD, foreign content, executable markup, CSS, or subresource loads survive.
/// Keep the passive geometry, text, gradients and local paint references.
pub(crate) fn sanitize(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let xml = std::str::from_utf8(bytes).ok()?;
    if xml.matches("xmlns").nth(256).is_some() {
        return None;
    }
    let doc = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 12_000,
            ..Default::default()
        },
    )
    .ok()?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" || !svg_namespace(root) {
        return None;
    }
    let mut out = String::new();
    emit(root, &mut out, 0).ok()?;
    (out.len() <= MAX_BYTES).then(|| out.into_bytes())
}

fn svg_namespace(node: roxmltree::Node<'_, '_>) -> bool {
    matches!(node.tag_name().namespace(), Some(NS) | None)
}

fn emit(node: roxmltree::Node<'_, '_>, out: &mut String, depth: u8) -> std::fmt::Result {
    if depth > 64 || out.len() > MAX_BYTES {
        return Err(std::fmt::Error);
    }
    if node.is_text() {
        out.push_str(&crate::markdown::escape(node.text().unwrap_or_default()));
        return Ok(());
    }
    if !node.is_element() || !svg_namespace(node) {
        return Ok(());
    }
    let name = node.tag_name().name();
    if !matches!(
        name,
        "svg"
            | "g"
            | "path"
            | "rect"
            | "circle"
            | "ellipse"
            | "line"
            | "polyline"
            | "polygon"
            | "text"
            | "tspan"
            | "title"
            | "desc"
            | "defs"
            | "linearGradient"
            | "radialGradient"
            | "stop"
            | "clipPath"
            | "mask"
            | "pattern"
            | "symbol"
            | "use"
    ) {
        return Ok(());
    }
    write!(out, "<{name}")?;
    if depth == 0 {
        write!(out, " xmlns=\"{NS}\"")?;
    }
    if name == "use" {
        let href = node
            .attribute("href")
            .or_else(|| node.attribute(("http://www.w3.org/1999/xlink", "href")));
        if let Some(href) = href.filter(|value| local_id(value)) {
            write!(out, " href=\"{}\"", crate::markdown::escape(href))?;
        }
    }
    for attr in node.attributes() {
        let v = attr.value();
        let k = attr.name();
        if attr.namespace().is_some() {
            continue;
        }
        let allowed = match k {
            "fill" | "stroke" | "mask" | "clip-path" | "stop-color" => passive_paint(v),
            // These are numeric, path geometry, text properties or presentation keywords.
            "id"
            | "x"
            | "y"
            | "x1"
            | "y1"
            | "x2"
            | "y2"
            | "rx"
            | "ry"
            | "cx"
            | "cy"
            | "r"
            | "fx"
            | "fy"
            | "fr"
            | "width"
            | "height"
            | "viewBox"
            | "preserveAspectRatio"
            | "d"
            | "points"
            | "transform"
            | "opacity"
            | "fill-opacity"
            | "fill-rule"
            | "clip-rule"
            | "stroke-opacity"
            | "stroke-width"
            | "stroke-linecap"
            | "stroke-linejoin"
            | "stroke-miterlimit"
            | "stroke-dasharray"
            | "stroke-dashoffset"
            | "offset"
            | "stop-opacity"
            | "gradientUnits"
            | "gradientTransform"
            | "spreadMethod"
            | "patternUnits"
            | "patternContentUnits"
            | "patternTransform"
            | "clipPathUnits"
            | "maskUnits"
            | "maskContentUnits"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "text-anchor"
            | "dominant-baseline"
            | "dx"
            | "dy" => true,
            _ => false,
        };
        if allowed {
            write!(out, " {k}=\"{}\"", crate::markdown::escape(v))?;
        }
    }
    out.push('>');
    for child in node.children() {
        emit(child, out, depth + 1)?;
    }
    write!(out, "</{name}>")
}

fn local_id(value: &str) -> bool {
    value.strip_prefix('#').is_some_and(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b))
    })
}

fn passive_paint(value: &str) -> bool {
    let v = value.trim();
    if let Some(id) = v.strip_prefix("url(").and_then(|v| v.strip_suffix(')')) {
        return local_id(id);
    }
    if let Some(hex) = v.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    // Color keywords and functional color notation, not CSS escapes or URL functions.
    if let Some((func, tail)) = v.split_once('(') {
        if !matches!(func, "rgb" | "rgba" | "hsl" | "hsla") {
            return false;
        }
        return tail.strip_suffix(')').is_some_and(valid_color_args);
    }
    !v.is_empty() && v.as_bytes()[0].is_ascii_alphabetic() && v.bytes().all(|b| b.is_ascii_alphabetic())
}

fn valid_color_args(args: &str) -> bool {
    let parts: Vec<&str> = args.split('/').collect();
    if parts.len() > 2 {
        return false;
    }
    let mut count = 0usize;
    for (idx, part) in parts.iter().enumerate() {
        let mut tokens = 0usize;
        for token in part.split(|c: char| c.is_ascii_whitespace() || c == ',') {
            if token.is_empty() {
                continue;
            }
            if !valid_color_component(token) {
                return false;
            }
            tokens += 1;
        }
        if idx == 0 && !(3..=4).contains(&tokens) {
            return false;
        }
        if idx == 1 && (tokens != 1 || count != 3) {
            return false;
        }
        count += tokens;
    }
    (3..=4).contains(&count)
}

fn valid_color_component(token: &str) -> bool {
    let token = token
        .strip_prefix('+')
        .or_else(|| token.strip_prefix('-'))
        .unwrap_or(token);
    let token = token.strip_suffix('%').unwrap_or(token);
    let mut dots = 0usize;
    let mut digits = 0usize;
    for b in token.bytes() {
        if b.is_ascii_digit() {
            digits += 1;
        } else if b == b'.' {
            dots += 1;
        } else {
            return false;
        }
    }
    digits > 0 && dots <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_xml_namespace_declarations() {
        let declarations = (0..256)
            .map(|i| format!(" xmlns:p{i}='urn:{i}'"))
            .collect::<String>();
        assert!(sanitize(format!("<svg{declarations}/>").as_bytes()).is_some());
        assert!(sanitize(format!("<svg{declarations} xmlns:q='q'/>").as_bytes()).is_none());
    }

    #[test]
    fn use_prefers_unqualified_href_and_emits_it_once() -> Result<(), Box<dyn std::error::Error>> {
        let source = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><defs><rect id="shape"/></defs><use href="#shape" xlink:href="#shape"/><use href="#shape" xlink:href="#other"/><use xlink:href="#shape"/></svg>"##;
        let clean = String::from_utf8(sanitize(source).ok_or("SVG missing")?)?;
        let doc = roxmltree::Document::parse(&clean)?;
        let uses: Vec<_> = doc
            .descendants()
            .filter(|n| n.has_tag_name((NS, "use")))
            .collect();
        assert_eq!(uses.len(), 3);
        for node in uses {
            assert_eq!(node.attribute("href"), Some("#shape"));
            assert_eq!(node.attributes().len(), 1);
        }
        Ok(())
    }

    #[test]
    fn keeps_geometry_without_active_or_external_content() -> Result<(), Box<dyn std::error::Error>> {
        let xml = br##"<svg xmlns="http://www.w3.org/2000/svg" onload="bad()"><script>bad()</script><rect width="8" fill="url(https://remote.invalid/a)"/><use href="file:///tmp/a"/><path d="M0 0L8 8" stroke="#000"/><rect fill="#" stroke="rgb( )" mask="hsl(,)"/><rect fill="rgb(10, 20, 30)" stroke="rgba(10, 20, 30, 0.5)"/></svg>"##;
        let clean = String::from_utf8(sanitize(xml).ok_or("SVG missing")?)?;
        assert!(clean.contains("M0 0L8 8"));
        assert!(!clean.contains("remote.invalid"));
        assert!(!clean.contains("file:"));
        assert!(!clean.contains("bad()"));
        assert!(!clean.contains("fill=\"#\""));
        assert!(!clean.contains("rgb( )"));
        assert!(!clean.contains("hsl(,)"));
        assert!(clean.contains("fill=\"rgb(10, 20, 30)\""));
        assert!(clean.contains("stroke=\"rgba(10, 20, 30, 0.5)\""));
        assert!(sanitize(br#"<!DOCTYPE svg [<!ENTITY x SYSTEM "file:///tmp/a">]><svg>&x;</svg>"#).is_none());
        Ok(())
    }
}
