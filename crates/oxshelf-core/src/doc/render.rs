use std::fmt::{self, Write};

use sha2::{Digest, Sha256};

use super::schema::{CalloutKind, Doc, DrawingKind, Kind, LinkTarget, Mark, MarkKind, Node};
use crate::{DomainError, DomainResult};

pub(super) const MAX_HTML: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct Output(String);

impl Write for Output {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.0.len() + text.len() > MAX_HTML {
            return Err(fmt::Error);
        }
        self.0.push_str(text);
        Ok(())
    }
}

/// Renders deterministic semantic HTML, always through the wiki purifier.
///
/// Output is capped at 4 MiB. The wiki purifier can additionally reject input
/// that exceeds its own resource limits.
///
/// ```
/// use oxshelf_core::doc::{from_html, render_html};
/// assert_eq!(render_html(&from_html("<p>Welcome</p>").doc)?, "<p>Welcome</p>");
/// # Ok::<(), oxshelf_core::DomainError>(())
/// ```
pub fn render_html(doc: &Doc) -> DomainResult<String> {
    render_html_with(doc, crate::entities::purify_wiki)
}

pub(crate) fn render_html_for_comparison(doc: &Doc) -> DomainResult<String> {
    render_html_with(doc, crate::entities::ContentOptions::sanitize_for_read)
}

pub(crate) fn rendered_html_matches_stored(doc: &Doc, stored_html: &str) -> bool {
    let Ok(rendered) = render_html_for_comparison(doc) else {
        return false;
    };
    if rendered == stored_html {
        return true;
    }
    // Pre-0.4.1 transport pages (checkboxes / drawio diagrams) stored bare void
    // tags (<br>, <img ...>) from dom_query while current rendering keeps the
    // purifier's XHTML-style void tags (<br />, <img ... />). Compare against
    // the exact legacy serialization of the canonical doc so external edits
    // never falsely match.
    crate::entities::legacy_transport_html(&rendered).as_deref() == Some(stored_html)
}

pub(crate) fn render_html_for_rewrite(doc: &Doc) -> DomainResult<String> {
    let mut out = Output::default();
    html(&mut out, &doc.root, false, false, SplitTrailing::default())
        .map_err(|_| DomainError::Html(laravel_rust_purifier::PurifierError::ResourceLimit))?;
    let result = crate::entities::purify_wiki(&out.0)?;
    if result.len() > MAX_HTML {
        return Err(DomainError::Html(
            laravel_rust_purifier::PurifierError::ResourceLimit,
        ));
    }
    Ok(result)
}

fn render_html_with(doc: &Doc, purify: fn(&str) -> DomainResult<String>) -> DomainResult<String> {
    let mut out = Output::default();
    html(&mut out, &doc.root, false, false, SplitTrailing::default())
        .map_err(|_| DomainError::Invalid("rendered HTML byte limit exceeded"))?;
    let result = purify(&out.0).map_err(|err| match err {
        DomainError::Html(laravel_rust_purifier::PurifierError::ResourceLimit) => {
            DomainError::Invalid("wiki purifier resource limit exceeded")
        }
        err => err,
    })?;
    if result.len() > MAX_HTML {
        return Err(DomainError::Invalid("rendered HTML byte limit exceeded"));
    }
    Ok(result)
}

#[derive(Clone, Copy, Default)]
struct SplitTrailing {
    brace: bool,
    bracket: bool,
    backslash: bool,
}

fn escaped(out: &mut Output, value: &str) -> fmt::Result {
    let mut rest = value;
    while let Some(i) = rest.find(['&', '<', '>', '"', '\'']) {
        out.write_str(&rest[..i])?;
        out.write_str(match rest.as_bytes()[i] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            _ => "&#39;",
        })?;
        rest = &rest[i + 1..];
    }
    out.write_str(rest)
}

fn escaped_markdown_plain(out: &mut Output, value: &str) -> fmt::Result {
    let mut rest = value;
    while let Some(i) = rest.find(['&', '<', '>', '"', '\'', '[', '{', '\\', '\n', '\r']) {
        out.write_str(&rest[..i])?;
        out.write_str(match rest.as_bytes()[i] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            b'[' => "&#91;",
            b'{' => "&#123;",
            b'\\' => "&#92;",
            b'\n' => "&#10;",
            _ => "&#13;",
        })?;
        rest = &rest[i + 1..];
    }
    out.write_str(rest)
}

fn escaped_with_newlines(out: &mut Output, value: &str) -> fmt::Result {
    let mut rest = value;
    while let Some(i) = rest.find(['&', '<', '>', '"', '\'', '\n', '\r']) {
        out.write_str(&rest[..i])?;
        out.write_str(match rest.as_bytes()[i] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            b'\n' => "&#10;",
            _ => "&#13;",
        })?;
        rest = &rest[i + 1..];
    }
    out.write_str(rest)
}

/// Escapes literal text while splitting `{{@` (and optionally `[[`) across
/// neutral `<span>` elements so `PageIncludeParser`, `parse_wikilinks`, and
/// HTML/Markdown re-import never promote literal text into active symbols.
fn write_guarded_text(
    out: &mut Output,
    value: &str,
    split_brackets: bool,
    split_trailing: SplitTrailing,
    markdown_html: bool,
    escape_newlines: bool,
) -> fmt::Result {
    let write_plain = if markdown_html {
        escaped_markdown_plain
    } else if escape_newlines {
        escaped_with_newlines
    } else {
        escaped
    };
    let brace_guard = if markdown_html {
        "<span>&#123;</span>"
    } else {
        "<span>{</span>"
    };
    let bracket_guard = if markdown_html {
        "<span>&#91;</span>"
    } else {
        "<span>[</span>"
    };
    let backslash_guard = if markdown_html {
        "<span>&#92;</span>"
    } else {
        "<span>\\</span>"
    };
    let bytes = value.as_bytes();
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"{{@") {
            write_plain(out, &value[last..i])?;
            out.write_str(brace_guard)?;
            i += 1;
            last = i;
        } else if split_brackets && bytes[i..].starts_with(b"[[") {
            write_plain(out, &value[last..i])?;
            out.write_str(bracket_guard)?;
            i += 1;
            last = i;
        } else {
            i += 1;
        }
    }
    let rest = &value[last..];
    if split_trailing.brace
        && let Some(prefix) = rest.strip_suffix('{')
    {
        write_plain(out, prefix)?;
        out.write_str(brace_guard)
    } else if split_brackets
        && split_trailing.bracket
        && let Some(prefix) = rest.strip_suffix('[')
    {
        write_plain(out, prefix)?;
        out.write_str(bracket_guard)
    } else if split_brackets
        && split_trailing.backslash
        && let Some(prefix) = rest.strip_suffix('\\')
    {
        write_plain(out, prefix)?;
        out.write_str(backslash_guard)
    } else {
        write_plain(out, rest)
    }
}

fn attribute(out: &mut Output, key: &str, value: Option<&str>, escape_newlines: bool) -> fmt::Result {
    if let Some(value) = value {
        write!(out, " {key}=\"")?;
        if escape_newlines {
            escaped_with_newlines(out, value)?;
        } else {
            escaped(out, value)?;
        }
        out.write_char('"')?;
    }
    Ok(())
}

fn escaped_text(out: &mut Output, value: &str) -> fmt::Result {
    let mut rest = value;
    while let Some(i) = rest.find(['&', '<', '>']) {
        out.write_str(&rest[..i])?;
        out.write_str(match rest.as_bytes()[i] {
            b'&' => "&amp;",
            b'<' => "&lt;",
            _ => "&gt;",
        })?;
        rest = &rest[i + 1..];
    }
    out.write_str(rest)
}

fn symbol(out: &mut Output, node: &Node, escape: bool) -> fmt::Result {
    let put = if escape {
        escaped_text
    } else {
        |out: &mut Output, text: &str| out.write_str(text)
    };
    let target = node.attrs.target.as_deref().unwrap_or_default();
    if node.kind == Kind::IncludeTag {
        return put(out, target);
    }
    out.write_str("[[")?;
    put(out, target)?;
    if let Some(label) = node.attrs.label.as_deref() {
        out.write_char('|')?;
        put(out, label)?;
    }
    out.write_str("]]")
}

fn tag(mark: &Mark) -> &'static str {
    match mark.kind {
        MarkKind::Bold => "strong",
        MarkKind::Italic => "em",
        MarkKind::Strike => "s",
        MarkKind::Code => "code",
        MarkKind::Underline => "u",
        MarkKind::Link => "a",
    }
}

fn html(
    out: &mut Output,
    node: &Node,
    escape_symbols: bool,
    in_code: bool,
    split_trailing: SplitTrailing,
) -> fmt::Result {
    use Kind::*;
    let element = match node.kind {
        Doc => return children(out, node, escape_symbols, in_code),
        Text => {
            for mark in &node.marks {
                write!(out, "<{}", tag(mark))?;
                if let Some(link) = &mark.link {
                    attribute(out, "href", link.href.as_deref(), escape_symbols)?;
                    attribute(out, "title", link.title.as_deref(), escape_symbols)?;
                    attribute(out, "target", link.target.map(LinkTarget::as_str), escape_symbols)?;
                    if link.target == Some(LinkTarget::Blank) {
                        out.write_str(" rel=\"noopener noreferrer\"")?;
                    }
                }
                out.write_char('>')?;
            }
            let has_code = in_code || node.marks.iter().any(|mark| mark.kind == MarkKind::Code);
            write_guarded_text(
                out,
                &node.text,
                !has_code,
                split_trailing,
                escape_symbols && !has_code,
                escape_symbols,
            )?;
            for mark in node.marks.iter().rev() {
                write!(out, "</{}>", tag(mark))?;
            }
            return Ok(());
        }
        HardBreak => return out.write_str("<br>"),
        HorizontalRule => return out.write_str("<hr>"),
        IncludeTag | Wikilink => return symbol(out, node, true),
        Mention => {
            write!(
                out,
                "<span class=\"ox-mention ox-user-{}\">",
                node.attrs.user_id.unwrap_or_default()
            )?;
            let label = node.attrs.label.as_deref().unwrap_or_default();
            write_guarded_text(
                out,
                label,
                true,
                SplitTrailing::default(),
                escape_symbols,
                escape_symbols,
            )?;
            return out.write_str("</span>");
        }
        Image => return image(out, node, escape_symbols),
        Drawing => {
            write!(
                out,
                "<div class=\"ox-drawing {}\"",
                node.attrs.drawing.map(DrawingKind::as_str).unwrap_or("drawio")
            )?;
            attribute(out, "id", node.attrs.id.as_deref(), escape_symbols)?;
            attribute(
                out,
                "drawio-diagram",
                node.attrs.diagram_id.as_deref(),
                escape_symbols,
            )?;
            out.write_char('>')?;
            if node.attrs.src.as_deref().is_some() {
                image(out, node, escape_symbols)?;
            } else {
                let alt = node.attrs.alt.as_deref().unwrap_or_default();
                write_guarded_text(
                    out,
                    alt,
                    true,
                    SplitTrailing::default(),
                    escape_symbols,
                    escape_symbols,
                )?;
            }
            return out.write_str("</div>");
        }
        Mermaid => {
            out.write_str("<pre class=\"ox-mermaid\"><code>")?;
            write_guarded_text(
                out,
                node.attrs.code.as_deref().unwrap_or_default(),
                false,
                SplitTrailing::default(),
                false,
                escape_symbols,
            )?;
            return out.write_str("</code></pre>");
        }
        Heading => match node.attrs.level.unwrap_or(1) {
            1 => "h1",
            2 => "h2",
            3 => "h3",
            4 => "h4",
            5 => "h5",
            _ => "h6",
        },
        Paragraph => "p",
        BulletList | TaskList => "ul",
        OrderedList => "ol",
        ListItem | TaskItem => "li",
        Blockquote => "blockquote",
        CodeBlock => "pre",
        Table => "table",
        TableRow => "tr",
        TableHeader => "th",
        TableCell => "td",
        Callout => "div",
        Details => "details",
    };
    write!(out, "<{element}")?;
    attribute(out, "id", node.attrs.id.as_deref(), escape_symbols)?;
    match node.kind {
        Callout => write!(
            out,
            " class=\"callout {}\"",
            node.attrs.callout.map(CalloutKind::as_str).unwrap_or("info")
        )?,
        Details if node.attrs.open => out.write_str(" open")?,
        TaskList => out.write_str(" class=\"task-list\"")?,
        TaskItem => out.write_str(" class=\"task-list-item\"")?,
        OrderedList => {
            if let Some(start) = node.attrs.start {
                write!(out, " start=\"{start}\"")?;
            }
        }
        TableCell | TableHeader => {
            for (key, value) in [("colspan", node.attrs.colspan), ("rowspan", node.attrs.rowspan)] {
                if let Some(value) = value {
                    write!(out, " {key}=\"{value}\"")?;
                }
            }
        }
        _ => {}
    }
    out.write_char('>')?;
    match node.kind {
        CodeBlock => {
            out.write_str("<code")?;
            if let Some(lang) = node.attrs.language.as_deref() {
                write!(out, " class=\"language-{lang}\"")?;
            }
            out.write_char('>')?;
        }
        Table => out.write_str("<tbody>")?,
        Details => {
            out.write_str("<summary>")?;
            let summary = node.attrs.summary.as_deref().unwrap_or_default();
            write_guarded_text(
                out,
                summary,
                true,
                SplitTrailing::default(),
                escape_symbols,
                escape_symbols,
            )?;
            out.write_str("</summary>")?;
        }
        TaskItem => out.write_str(if node.attrs.checked {
            "<input type=\"checkbox\" checked disabled>"
        } else {
            "<input type=\"checkbox\" disabled>"
        })?,
        _ => {}
    }
    children(out, node, escape_symbols, in_code || node.kind == CodeBlock)?;
    match node.kind {
        CodeBlock => out.write_str("</code>")?,
        Table => out.write_str("</tbody>")?,
        _ => {}
    }
    write!(out, "</{element}>")
}

fn next_unmarked_text_prefix(siblings: &[Node]) -> ([u8; 2], usize) {
    let mut buf = [0u8; 2];
    let mut len = 0;
    for node in siblings {
        if node.kind != Kind::Text || !node.marks.is_empty() {
            break;
        }
        for &b in node.text.as_bytes() {
            buf[len] = b;
            len += 1;
            if len == 2 {
                return (buf, len);
            }
        }
    }
    (buf, len)
}

fn children(out: &mut Output, node: &Node, escape_symbols: bool, in_code: bool) -> fmt::Result {
    let mut open_braces = 0usize;
    for (idx, child) in node.children.iter().enumerate() {
        let mut split = SplitTrailing::default();
        if child.kind == Kind::Text && child.marks.is_empty() {
            let trailing_braces = child
                .text
                .as_bytes()
                .iter()
                .rev()
                .take_while(|&&b| b == b'{')
                .count();
            let run_braces = if trailing_braces == child.text.len() {
                open_braces.saturating_add(trailing_braces)
            } else {
                trailing_braces
            };
            let (next_bytes, next_len) = next_unmarked_text_prefix(&node.children[idx + 1..]);
            if trailing_braces > 0 {
                split.brace = (next_len >= 2 && &next_bytes[..2] == b"{@")
                    || (run_braces >= 2 && next_len >= 1 && next_bytes[0] == b'@');
            }
            let next_node = node.children.get(idx + 1);
            if !in_code
                && child.text.ends_with('[')
                && ((next_len >= 1 && next_bytes[0] == b'[')
                    || next_node.is_some_and(|next| next.kind == Kind::Wikilink))
            {
                split.bracket = true;
            }
            if !in_code
                && child.text.ends_with('\\')
                && next_node.is_some_and(|next| matches!(next.kind, Kind::Wikilink | Kind::IncludeTag))
            {
                split.backslash = true;
            }
            open_braces = if split.brace { 0 } else { run_braces };
        } else {
            open_braces = 0;
        }
        html(out, child, escape_symbols, in_code, split)?;
    }
    Ok(())
}

fn image(out: &mut Output, node: &Node, escape_newlines: bool) -> fmt::Result {
    out.write_str("<img")?;
    attribute(out, "src", node.attrs.src.as_deref(), escape_newlines)?;
    attribute(out, "alt", node.attrs.alt.as_deref(), escape_newlines)?;
    attribute(out, "title", node.attrs.title.as_deref(), escape_newlines)?;
    out.write_char('>')
}

/// Renders derived Markdown, using semantic HTML for constructs without a
/// faithful Markdown spelling. Include tags and wikilinks stay symbolic.
///
/// Output is capped at 4 MiB.
///
/// ```
/// use oxshelf_core::doc::{from_html, render_markdown};
/// assert_eq!(render_markdown(&from_html("<p>{{@123#section}}</p>").doc)?, "{{@123#section}}");
/// # Ok::<(), oxshelf_core::DomainError>(())
/// ```
pub fn render_markdown(doc: &Doc) -> DomainResult<String> {
    let mut out = Output::default();
    for child in &doc.root.children {
        let checkpoint = out.0.len();
        let result = if checkpoint > 0 {
            out.write_str("\n\n")
        } else {
            Ok(())
        }
        .and_then(|()| markdown_block(&mut out, child));
        if result.is_err() {
            return Err(DomainError::Invalid("rendered Markdown byte limit exceeded"));
        }
    }
    Ok(out.0)
}

fn children_form_include_opener(children: &[Node]) -> bool {
    let mut open_braces = 0usize;
    for child in children {
        if child.kind == Kind::Text && child.marks.is_empty() {
            for &b in child.text.as_bytes() {
                if b == b'{' {
                    open_braces = open_braces.saturating_add(1);
                } else if b == b'@' && open_braces >= 2 {
                    return true;
                } else {
                    open_braces = 0;
                }
            }
        } else {
            open_braces = 0;
        }
    }
    false
}

fn safe_native_md_symbol_str(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '/' | '#' | ','))
}

fn safe_native_md_include_target(target: &str) -> bool {
    let Some(inner) = target.strip_prefix("{{@").and_then(|s| s.strip_suffix("}}")) else {
        return false;
    };
    let (digits, section) = match inner.split_once('#') {
        Some((digits, section)) => (digits, Some(section)),
        None => (inner, None),
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && section.is_none_or(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

fn symbol_needs_html_in_markdown(node: &Node) -> bool {
    match node.kind {
        Kind::Wikilink => {
            node.attrs
                .target
                .as_deref()
                .is_some_and(|s| !safe_native_md_symbol_str(s))
                || node
                    .attrs
                    .label
                    .as_deref()
                    .is_some_and(|s| !safe_native_md_symbol_str(s))
        }
        Kind::IncludeTag => node
            .attrs
            .target
            .as_deref()
            .is_none_or(|s| !safe_native_md_include_target(s)),
        _ => false,
    }
}

fn children_have_symbol_boundary(children: &[Node]) -> bool {
    children.windows(2).any(|pair| {
        pair[0].kind == Kind::Text
            && pair[0].marks.is_empty()
            && ((pair[0].text.ends_with('[') && pair[1].kind == Kind::Wikilink)
                || (pair[0].text.ends_with('{') && pair[1].kind == Kind::IncludeTag))
    })
}

fn markdown_block(out: &mut Output, node: &Node) -> fmt::Result {
    use Kind::*;
    match node.kind {
        Paragraph | Heading
            if node.attrs.id.as_deref().is_none()
                && !node.children.is_empty()
                && !children_form_include_opener(&node.children)
                && !children_have_symbol_boundary(&node.children)
                && !node.children.iter().any(symbol_needs_html_in_markdown)
                && node.children.iter().all(|n| {
                    matches!(n.kind, IncludeTag | Wikilink)
                        || (n.kind == Text
                            && n.marks.is_empty()
                            && !n.text.starts_with(char::is_whitespace)
                            && !n.text.ends_with(char::is_whitespace)
                            && !n.text.contains(['\n', '\r']))
                }) =>
        {
            if node.kind == Heading {
                for _ in 0..node.attrs.level.unwrap_or(1) {
                    out.write_char('#')?;
                }
                out.write_char(' ')?;
            }
            for child in &node.children {
                match child.kind {
                    IncludeTag | Wikilink => symbol(out, child, false)?,
                    _ => {
                        for c in child.text.chars() {
                            if c.is_ascii_punctuation() && !matches!(c, '&' | '<' | '>') {
                                out.write_char('\\')?;
                            }
                            match c {
                                '&' => out.write_str("&amp;")?,
                                '<' => out.write_str("&lt;")?,
                                '>' => out.write_str("&gt;")?,
                                _ => out.write_char(c)?,
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        HorizontalRule => out.write_str("---"),
        _ => html(out, node, true, false, SplitTrailing::default()),
    }
}

/// Extracts readable text without rendering or expanding includes.
///
/// ```
/// use oxshelf_core::doc::{from_html, render_plain_text};
/// assert_eq!(render_plain_text(&from_html("<p>Hello {{@123#section}}</p>").doc), "Hello {{@123#section}}");
/// ```
pub fn render_plain_text(doc: &Doc) -> String {
    fn plain(out: &mut Output, node: &Node) -> fmt::Result {
        use Kind::*;
        match node.kind {
            Text => return out.write_str(&node.text),
            HardBreak => return out.write_char('\n'),
            IncludeTag | Wikilink => return symbol(out, node, false),
            Mention => return out.write_str(node.attrs.label.as_deref().unwrap_or_default()),
            Image | Drawing => return out.write_str(node.attrs.alt.as_deref().unwrap_or_default()),
            Mermaid => return out.write_str(node.attrs.code.as_deref().unwrap_or_default()),
            Details => {
                out.write_str(node.attrs.summary.as_deref().unwrap_or_default())?;
                out.write_char('\n')?;
            }
            _ => {}
        }
        for (i, child) in node.children.iter().enumerate() {
            if i > 0 && !matches!(node.kind, Paragraph | Heading | CodeBlock) {
                out.write_char(if node.kind == TableRow { '\t' } else { '\n' })?;
            }
            plain(out, child)?;
        }
        Ok(())
    }
    let mut out = Output::default();
    // Text and attribute bytes already fit into the validated JSON byte budget.
    let _ = plain(&mut out, &doc.root);
    out.0
}

/// SHA-256 of the length-delimited HTML and Markdown pair, in lowercase hex.
///
/// ```
/// use oxshelf_core::doc::source_hash;
/// assert_ne!(source_hash("ab", "c"), source_hash("a", "bc"));
/// ```
pub fn source_hash(html: &str, markdown: &str) -> String {
    let mut digest = Sha256::new();
    digest.update((html.len() as u64).to_be_bytes());
    digest.update(html.as_bytes());
    digest.update((markdown.len() as u64).to_be_bytes());
    digest.update(markdown.as_bytes());
    hex::encode(digest.finalize())
}
