/// A parsed wiki reference, with a byte-bounded target and optional display text.
///
/// ```
/// use oxshelf_core::knowledge_graph::parse_wikilinks;
/// assert_eq!(parse_wikilinks("[[Guide#Start|Read this]]")[0].page_name(), "Guide");
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WikiLink {
    pub(super) raw: String,
    pub(super) book: Option<String>,
    pub(super) page: String,
    pub(super) heading: Option<String>,
    pub(super) alias: Option<String>,
}

impl WikiLink {
    /// Target as written, without the alias.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::knowledge_graph::parse_wikilinks("[[Guide#Start|Read]]")[0].raw_target(), "Guide#Start");
    /// ```
    pub fn raw_target(&self) -> &str {
        &self.raw
    }

    /// Book slug or name, if qualified.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::knowledge_graph::parse_wikilinks("[[Handbook/Guide]]")[0].book(), Some("Handbook"));
    /// ```
    pub fn book(&self) -> Option<&str> {
        self.book.as_deref()
    }

    /// The page name.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::knowledge_graph::parse_wikilinks("[[Handbook/Guide]]")[0].page_name(), "Guide");
    /// ```
    pub fn page_name(&self) -> &str {
        &self.page
    }

    /// Optional heading.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::knowledge_graph::parse_wikilinks("[[Guide#Start]]")[0].heading(), Some("Start"));
    /// ```
    pub fn heading(&self) -> Option<&str> {
        self.heading.as_deref()
    }

    /// Optional display label.
    ///
    /// ```
    /// assert_eq!(oxshelf_core::knowledge_graph::parse_wikilinks("[[Guide|Read]]")[0].alias(), Some("Read"));
    /// ```
    pub fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }
}

const MAX_LINKS: usize = 256;
const MAX_TARGET: usize = 512;
const MAX_SCAN_BYTES: usize = 4 * 1024 * 1024;

fn part(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty()
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, '[' | ']' | '<' | '>')))
    .then_some(s)
}

fn decode_html_text(raw: &str) -> std::borrow::Cow<'_, str> {
    if !raw.contains('&') {
        return std::borrow::Cow::Borrowed(raw);
    }
    let safe = raw.replace('<', "&lt;").replace('>', "&gt;");
    let decoded = dom_query::Document::fragment(format!("<p>{safe}</p>"))
        .select("p")
        .text()
        .to_string();
    std::borrow::Cow::Owned(decoded)
}

fn target(s: &str) -> Option<WikiLink> {
    target_with_decode(s, false)
}

fn is_numeric_char_ref_hash(s: &str, hash_idx: usize) -> bool {
    if hash_idx == 0 || s.as_bytes().get(hash_idx - 1) != Some(&b'&') {
        return false;
    }
    let rest = &s[hash_idx + 1..];
    let (digits, hex) = if let Some(after_x) = rest.strip_prefix(['x', 'X']) {
        (after_x, true)
    } else {
        (rest, false)
    };
    let Some(semi) = digits.find(';') else {
        return false;
    };
    let body = &digits[..semi];
    !body.is_empty()
        && body.len() <= 8
        && if hex {
            body.bytes().all(|b| b.is_ascii_hexdigit())
        } else {
            body.bytes().all(|b| b.is_ascii_digit())
        }
}

fn split_once_heading(s: &str, decode_html: bool) -> (&str, Option<&str>) {
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'#' && !(decode_html && is_numeric_char_ref_hash(s, idx)) {
            return (&s[..idx], Some(&s[idx + 1..]));
        }
    }
    (s, None)
}

fn maybe_decode(input: &str, decode_html: bool) -> std::borrow::Cow<'_, str> {
    if decode_html {
        decode_html_text(input)
    } else {
        std::borrow::Cow::Borrowed(input)
    }
}

fn target_with_decode(s: &str, decode_html: bool) -> Option<WikiLink> {
    let (raw_part, alias_part) = match s.split_once('|') {
        Some((raw, alias)) => (raw, Some(alias)),
        None => (s, None),
    };
    let (path_part, heading_part) = split_once_heading(raw_part, decode_html);
    let (book_part, page_part) = match path_part.split_once('/') {
        Some((book, page)) => (Some(book), page),
        None => (None, path_part),
    };

    let raw_dec = maybe_decode(raw_part, decode_html);
    let raw = part(&raw_dec)?.to_owned();
    let alias = match alias_part {
        Some(a) => Some(part(&maybe_decode(a, decode_html))?.to_owned()),
        None => None,
    };
    let heading = match heading_part {
        Some(h) => Some(part(&maybe_decode(h, decode_html))?.to_owned()),
        None => None,
    };
    let book = match book_part {
        Some(b) => Some(part(&maybe_decode(b, decode_html))?.to_owned()),
        None => None,
    };
    let page = part(&maybe_decode(page_part, decode_html))?.to_owned();

    // Prevent HTML character references (&sol;, &num;, &vert;) from silently turning
    // ordinary text into structural wikilink delimiters.
    if decode_html
        && (raw.contains('|')
            || book.as_deref().is_some_and(|b| b.contains(['/', '#', '|']))
            || page.contains(['/', '#', '|']))
    {
        return None;
    }

    if raw.len() + alias.as_ref().map_or(0, |a| a.len() + 1) > MAX_TARGET {
        return None;
    }
    Some(WikiLink {
        raw,
        book,
        page,
        heading,
        alias,
    })
}

#[derive(Default)]
struct HtmlState {
    tag: bool,
    quote: Option<u8>,
    comment: bool,
    // Code and pre can be nested. Track the outer element without allocating.
    blocked: Option<&'static str>,
    depth: usize,
}

impl HtmlState {
    fn active(&self) -> bool {
        self.tag || self.comment || self.blocked.is_some()
    }

    // Finish an already-open multiline tag or comment across skipped Markdown
    // block markers (such as `>` on a split closing tag), stopping as soon as
    // that delimiter closes or a blank line terminates an incomplete tag.
    fn finish_delimited_gap(&mut self, gap: &str) {
        let bytes = gap.as_bytes();
        let mut i = 0;
        while i < bytes.len() && (self.tag || self.comment) {
            if !bytes[i].is_ascii() {
                i += 1;
                continue;
            }
            if self.tag && starts_blank_line(bytes, i) {
                self.tag = false;
                self.quote = None;
                break;
            }
            let Some(n) = self.consume(&gap[i..]) else {
                break;
            };
            i += n;
        }
    }

    fn consume(&mut self, tail: &str) -> Option<usize> {
        let bytes = tail.as_bytes();
        let byte = *bytes.first()?;
        if self.comment {
            if tail.starts_with("-->") {
                self.comment = false;
                return Some(3);
            }
            return Some(1);
        }
        if self.tag {
            if let Some(q) = self.quote {
                if byte == q {
                    self.quote = None;
                }
            } else if matches!(byte, b'\'' | b'"') {
                self.quote = Some(byte);
            } else if byte == b'>' {
                self.tag = false;
            }
            return Some(1);
        }
        let raw_text = matches!(self.blocked, Some("script" | "style"));
        if tail.starts_with("<!--") && !raw_text {
            self.comment = true;
            return Some(4);
        }
        if byte == b'<' {
            let close = bytes.get(1) == Some(&b'/');
            let name = &tail[1 + usize::from(close)..];
            if name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
                let code_tag = [
                    "pre", "code", "script", "style", "a", "textarea", "title", "select", "svg", "math",
                ]
                .into_iter()
                .find(|tag| {
                    name.get(..tag.len()).is_some_and(|s| s.eq_ignore_ascii_case(tag))
                        && name
                            .as_bytes()
                            .get(tag.len())
                            .is_some_and(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'))
                });
                if raw_text && !(close && code_tag == self.blocked) {
                    return Some(1);
                }
                if let Some(tag) = code_tag {
                    if close && self.blocked == Some(tag) {
                        self.depth -= 1;
                        if self.depth == 0 {
                            self.blocked = None;
                        }
                    } else if !close
                        && (self.blocked.is_none()
                            || (self.blocked == Some(tag) && matches!(tag, "code" | "pre")))
                    {
                        self.blocked = Some(tag);
                        self.depth += 1;
                    }
                }
                self.tag = true;
                return Some(1);
            }
        }
        self.blocked.map(|_| 1)
    }
}

fn starts_blank_line(bytes: &[u8], i: usize) -> bool {
    if bytes.get(i) != Some(&b'\n') {
        return false;
    }
    let mut j = i + 1;
    while matches!(bytes.get(j), Some(b' ' | b'\t' | b'\r')) {
        j += 1;
    }
    bytes.get(j) == Some(&b'\n')
}

/// Parses wiki references outside code, HTML attributes, and escaped openers.
///
/// Scans at most 4 MiB and returns at most 256 links. A complete target and alias
/// must fit within 512 UTF-8 bytes between the brackets.
///
/// ```
/// use oxshelf_core::knowledge_graph::parse_wikilinks;
/// let links = parse_wikilinks(r"\[[Ignored]] and [[Manual/Guide#Start|Open guide]]");
/// assert_eq!(links.len(), 1);
/// assert_eq!(links[0].alias(), Some("Open guide"));
/// ```
pub fn parse_wikilinks(input: &str) -> Vec<WikiLink> {
    parse(input, true)
}

pub(super) fn parse(input: &str, markdown: bool) -> Vec<WikiLink> {
    wikilink_spans(input, markdown)
        .into_iter()
        .map(|(_, link)| link)
        .collect()
}

/// Locates wiki references in prose outside tags, code and escaped openers.
///
/// ```
/// use oxshelf_core::knowledge_graph::wikilink_spans;
/// assert_eq!(wikilink_spans("<p>[[Guide]]</p>", false)[0].0, 3..12);
/// ```
pub fn wikilink_spans(input: &str, markdown: bool) -> Vec<(std::ops::Range<usize>, WikiLink)> {
    wikilink_spans_with_limit(input, markdown, MAX_LINKS)
}

pub(crate) fn wikilink_spans_with_limit(
    input: &str,
    markdown: bool,
    limit: usize,
) -> Vec<(std::ops::Range<usize>, WikiLink)> {
    let end = input.floor_char_boundary(input.len().min(MAX_SCAN_BYTES));
    let input = &input[..end];
    let mut links = Vec::new();
    if markdown {
        markdown_spans(input, &mut links, limit);
    } else {
        scan_prose(input, 0..end, Some(&mut HtmlState::default()), &mut links, limit);
    }
    links
}

type Spans = Vec<(std::ops::Range<usize>, WikiLink)>;

fn markdown_spans(input: &str, links: &mut Spans, limit: usize) {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    let mut html = HtmlState::default();
    let mut blocked = 0;
    let mut html_end = 0;
    let mut prose: Option<std::ops::Range<usize>> = None;
    // Keep wiki syntax as text so OxShelf, not the Markdown parser, owns
    // target grammar, escapes and source byte spans.
    let options = Options::all() - Options::ENABLE_WIKILINKS;
    for (event, range) in Parser::new_ext(input, options).into_offset_iter() {
        let text_or_html = matches!(event, Event::Text(_) | Event::Html(_) | Event::InlineHtml(_));
        let opaque_leaf = matches!(
            event,
            Event::Code(_) | Event::InlineMath(_) | Event::DisplayMath(_)
        );
        let opaque_start = matches!(
            event,
            Event::Start(Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. })
        );
        if (text_or_html || opaque_leaf || opaque_start)
            && blocked == 0
            && (html.tag || html.comment)
            && html_end < range.start
        {
            // CommonMark can interpret a line of a multiline closing tag as a
            // block marker. Finish only the already-open tag or comment without
            // scanning skipped Markdown blocks such as reference definitions.
            html.finish_delimited_gap(&input[html_end..range.start]);
            html_end = range.start;
        }
        if matches!(event, Event::Text(_)) && blocked == 0 && !html.active() {
            if let Some(previous) = &mut prose
                && previous.end == range.start
            {
                previous.end = range.end;
                continue;
            }
            if let Some(previous) = prose.replace(range) {
                scan_prose(input, previous, None, links, limit);
            }
        } else {
            if let Some(previous) = prose.take() {
                scan_prose(input, previous, None, links, limit);
            }
            match event {
                Event::Start(Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. }) => {
                    html_end = html_end.max(range.end);
                    blocked += 1;
                }
                Event::End(TagEnd::CodeBlock | TagEnd::Link | TagEnd::Image) => {
                    html_end = html_end.max(range.end);
                    blocked -= 1;
                }
                Event::Code(_) | Event::InlineMath(_) | Event::DisplayMath(_) => {
                    html_end = html_end.max(range.end);
                }
                // Raw HTML blocks can also contain ordinary prose after
                // a closing tag. Track their HTML context across events.
                Event::Html(_) | Event::InlineHtml(_) if blocked == 0 => {
                    html_end = html_end.max(range.end);
                    scan_prose(input, range, Some(&mut html), links, limit);
                }
                Event::Text(_) if blocked == 0 && html.active() => {
                    html_end = html_end.max(range.end);
                    scan_prose(input, range, Some(&mut html), links, limit);
                }
                _ if blocked > 0 => {
                    html_end = html_end.max(range.end);
                }
                _ => {}
            }
        }
        if links.len() >= limit {
            return;
        }
    }
    if links.len() < limit
        && let Some(previous) = prose
    {
        scan_prose(input, previous, None, links, limit);
    }
}

fn scan_prose(
    input: &str,
    range: std::ops::Range<usize>,
    mut html: Option<&mut HtmlState>,
    links: &mut Spans,
    limit: usize,
) {
    let offset = range.start;
    let line = &input[range];
    let bytes = line.as_bytes();
    // Offset events can omit the escape byte immediately before an opener.
    let mut escaped = input.as_bytes()[..offset]
        .iter()
        .rev()
        .take_while(|&&b| b == b'\\')
        .count()
        % 2
        == 1;
    let mut opener = None;
    let mut i = 0;
    while i < bytes.len() && links.len() < limit {
        if !bytes[i].is_ascii() {
            escaped = false;
            i += 1;
            continue;
        }
        let tail = &line[i..];
        if let Some(n) = html
            .as_deref_mut()
            .and_then(|state| state.consume(&input[offset + i..]))
        {
            opener = None;
            escaped = false;
            i += n;
            continue;
        }
        if matches!(bytes[i], b'\n' | b'\r') {
            opener = None;
        }
        if tail.starts_with("[[") {
            opener = (!escaped).then_some(i + 2);
            escaped = false;
            i += 2;
            continue;
        }
        if !escaped && tail.starts_with("]]") {
            let decode_html = html.is_some();
            let raw_cap = if decode_html { MAX_TARGET * 6 } else { MAX_TARGET };
            if let Some(start) = opener.take()
                && i - start <= raw_cap
                && let Some(link) = target_with_decode(&line[start..i], decode_html)
            {
                links.push((offset + start - 2..offset + i + 2, link));
            }
            i += 2;
            continue;
        }
        escaped = bytes[i] == b'\\' && !escaped;
        i += 1;
    }
}

pub(crate) fn is_graph_wikilink(raw: &str) -> bool {
    raw.len() <= MAX_TARGET && target(raw).is_some()
}

pub(crate) fn valid_doc_wikilink(raw: &str, label: Option<&str>) -> bool {
    !raw.chars().any(char::is_control)
        && !raw.contains('|')
        && !raw.contains('\\')
        && !raw.contains('&')
        && !raw.contains("{{@")
        && label.is_none_or(|s| {
            !s.chars().any(char::is_control)
                && !s.contains('|')
                && !s.contains('\\')
                && !s.contains('&')
                && !s.contains("{{@")
                && part(s).is_some()
        })
        && raw.len() + label.map_or(0, |s| s.len() + 1) <= MAX_TARGET
        && target(raw).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_html_does_not_index_blocked_wikilinks() {
        let input = r#"<code
  class="x">[[ignored]]</code
 >
<pre
>[[ignored]]</pre>
<a
 href="/example">[[ignored]]</a>
<!--
 [[ignored]]
-->
[[visible]]"#;
        for markdown in [false, true] {
            let links = wikilink_spans(input, markdown);
            assert_eq!(
                links.iter().map(|(_, link)| link.page_name()).collect::<Vec<_>>(),
                ["visible"]
            );
        }
        assert!(
            wikilink_spans(
                "[[not
a link]]",
                false
            )
            .is_empty()
        );
    }

    #[test]
    fn markdown_opaque_spans_do_not_close_html_code_suppression() {
        let cases = [
            ("<code>`</code>` [[Ignored]]</code> [[Visible]]", vec!["Visible"]),
            ("<code> `</code>` [[Ignored]]</code> [[Visible]]", vec!["Visible"]),
            (
                "<code>\n\n```html\n</code>\n```\n\n[[Ignored]]\n</code> [[Visible]]",
                vec!["Visible"],
            ),
            (
                "<code>[</code>](https://example.test) [[Ignored]]</code> [[Visible]]",
                vec!["Visible"],
            ),
            (
                "<code\n  class=\"x\">[[Ignored]]</code\n >\n`[[CodeSpan]]` [[Visible]]",
                vec!["Visible"],
            ),
            (
                "<code>start\n\n[ref]: /url \"</code>\"\n\n[[Hidden]]</code> [[Visible]]",
                vec!["Visible"],
            ),
            (
                "<code>\n<span\n\n[ref]: /url '></code>'\n\n[[Hidden]]</code> [[Visible]]",
                vec!["Visible"],
            ),
            (
                "<code\n  title=\"café\">[[Hidden]]</code\n  café 🎉\n >\n[[Visible]]",
                vec!["Visible"],
            ),
            (
                "<code>\n<span title=\"café 🎉\"\n\n[ref]: /url 'é></code>'\n\n[[Hidden]]</code> [[Visible]]",
                vec!["Visible"],
            ),
            ("<code>`</code>` [[Ignored]]</code>", vec![]),
        ];
        for (input, expected) in cases {
            let names: Vec<_> = wikilink_spans(input, true)
                .into_iter()
                .map(|(_, link)| link.page_name().to_owned())
                .collect();
            assert_eq!(names, expected, "input: {input:?}");
        }

        let mut tag_state = HtmlState {
            tag: true,
            ..Default::default()
        };
        tag_state.finish_delimited_gap(" café 🎉 > trailing");
        assert!(!tag_state.tag);

        let mut blank_state = HtmlState {
            tag: true,
            quote: Some(b'"'),
            ..Default::default()
        };
        blank_state.finish_delimited_gap(" café 🎉\n\n> after blank");
        assert!(!blank_state.tag && blank_state.quote.is_none());

        let mut comment_state = HtmlState {
            comment: true,
            ..Default::default()
        };
        comment_state.finish_delimited_gap(" café 🎉 --> trailing");
        assert!(!comment_state.comment);
    }
}
