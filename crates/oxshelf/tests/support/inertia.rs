//! Shared helpers for inspecting Inertia.js v3 HTML/JSON responses in integration tests.

#![allow(dead_code)]

use serde_json::Value;

/// Extracts the CSRF token from either an Inertia `<meta name="csrf-token" content="...">`
/// tag or a legacy `<input name="_token" value="...">` tag.
pub(crate) fn extract_csrf(html: &str) -> Option<&str> {
    for marker in ["name=\"csrf-token\" content=\"", "name=\"_token\" value=\""] {
        if let Some((_, tail)) = html.split_once(marker)
            && let Some((token, _)) = tail.split_once('"')
        {
            return Some(token);
        }
    }
    None
}

/// Parses the Inertia v3 page object from `<script id="app-page" data-page="app" type="application/json">...</script>`
/// or directly as JSON when the response came from an `X-Inertia: true` visit.
pub(crate) fn parse_page(body: &str) -> Option<Value> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).ok();
    }
    let marker = "<script id=\"app-page\" data-page=\"app\" type=\"application/json\">";
    let (_, tail) = body.split_once(marker)?;
    let (json_raw, _) = tail.split_once("</script>")?;
    let unescaped = json_raw.replace("<\\/", "</").replace("<\\!--", "<!--");
    serde_json::from_str(&unescaped).ok()
}

/// Returns the `props` object of an Inertia response, or `None` if not an Inertia payload.
pub(crate) fn parse_props(body: &str) -> Option<Value> {
    parse_page(body).and_then(|mut page| page.get_mut("props").map(Value::take))
}
