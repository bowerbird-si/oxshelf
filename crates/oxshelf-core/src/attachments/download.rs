use std::time::{Duration, SystemTime};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use crate::media::ObjectMeta;

const BINARY: &str = "application/octet-stream";
const ATTR_CHAR: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'!')
    .remove(b'#')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b'-')
    .remove(b'.')
    .remove(b'^')
    .remove(b'_')
    .remove(b'`')
    .remove(b'|')
    .remove(b'~');

/// Number of representation bytes used for MIME detection, starting at offset zero.
pub const SNIFF_BYTES: u64 = 8192;

/// A sniffed type and whether it can be served inline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SniffedMime {
    /// MIME derived from the prefix rather than the submitted filename.
    pub mime: &'static str,
    /// Whether an explicit `open=true` may select inline disposition.
    pub inline: bool,
}

/// Sniffs only browser-safe formats recognized by BookStack's WebSafeMimeSniffer.
///
/// Unlike the PHP implementation, this never upgrades text based on an extension.
/// Plain or downgraded text is always downloaded, including CSS, JavaScript and
/// truncated JSON. HTML and SVG signatures are served as generic binary.
///
/// ```
/// use oxshelf_core::attachments::sniff_prefix;
/// assert_eq!(sniff_prefix(b"<svg/>").mime, "application/octet-stream");
/// assert!(!sniff_prefix(b"Plain text").inline);
/// ```
pub fn sniff_prefix(prefix: &[u8]) -> SniffedMime {
    let candidate = infer::get(prefix).map(|typ| typ.mime_type());
    let binary = SniffedMime {
        mime: BINARY,
        inline: false,
    };
    let allowed = match candidate {
        Some(
            mime @ ("application/pdf" | "audio/aac" | "audio/midi" | "audio/mpeg" | "audio/ogg"
            | "audio/opus" | "audio/wav" | "audio/webm" | "audio/x-m4a" | "image/apng" | "image/bmp"
            | "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "image/avif" | "image/heic"
            | "video/x-msvideo" | "video/mp4" | "video/mpeg" | "video/ogg" | "video/webm"
            | "video/vp9" | "video/h264" | "video/av1"),
        ) => return SniffedMime { mime, inline: true },
        // Normalize detector aliases to BookStack's allowlisted spelling.
        Some("audio/x-wav") => "audio/wav",
        Some("audio/x-midi") => "audio/midi",
        Some("audio/mp4") => "audio/x-m4a",
        Some(_) => return binary,
        None => {
            let text = prefix
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(prefix)
                .trim_ascii_start();
            if text.starts_with(b"<")
                || text.is_empty()
                || !prefix
                    .iter()
                    .all(|&b| b >= 0x20 && b != 0x7f || b"\r\n\t\x0c".contains(&b))
            {
                return binary;
            }
            // Permit a prefix ending between UTF-8 code units, but not other binary data.
            if let Err(error) = std::str::from_utf8(prefix)
                && error.error_len().is_some()
            {
                return binary;
            }
            let mime = if matches!(text.first(), Some(b'[' | b'{'))
                && serde_json::from_slice::<serde_json::Value>(text).is_ok()
            {
                "application/json"
            } else {
                "text/plain"
            };
            return SniffedMime { mime, inline: false };
        }
    };
    SniffedMime {
        mime: allowed,
        inline: true,
    }
}

/// Formats a sanitized fallback and UTF-8 extended filename for HTTP downloads.
///
/// ```
/// use oxshelf_core::attachments::disposition;
/// assert!(disposition("Café.png", false).ends_with("filename*=UTF-8''Caf%C3%A9.png"));
/// ```
pub fn disposition(name: &str, inline: bool) -> String {
    let clean: String = name
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '"' | '/' | '\\'))
        .collect();
    let clean = clean.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let clean = if clean.is_empty() { "download" } else { clean };
    let ascii: String = clean
        .chars()
        .map(|c| if c.is_ascii() && c != '%' { c } else { '_' })
        .collect();
    let kind = if inline { "inline" } else { "attachment" };
    format!(
        "{kind}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        utf8_percent_encode(clean, ATTR_CHAR)
    )
}

/// A selected HTTP representation or a byte range that does not overlap it.
#[derive(Debug, PartialEq, Eq)]
pub enum ByteRange {
    /// Send the whole representation (including ignored Range headers).
    Full,
    /// Send the inclusive first and last byte offsets.
    Partial(u64, u64),
    /// The range was syntactically valid but did not overlap the file.
    Unsatisfiable,
}

/// Selects a single RFC 9110 byte range. Unknown units, malformed headers, and
/// multiple ranges are ignored. Call only for GET, since HEAD ignores Range.
///
/// ```
/// use oxshelf_core::{attachments::{select_range, ByteRange}, media::ObjectMeta};
/// let obj = ObjectMeta { len: 8, etag: None, last_modified: None };
/// assert_eq!(select_range(&obj, Some("bytes=-2"), None, std::time::SystemTime::now()), ByteRange::Partial(6,7));
/// ```
pub fn select_range(
    meta: &ObjectMeta,
    range: Option<&str>,
    if_range: Option<&str>,
    response_date: SystemTime,
) -> ByteRange {
    let Some((unit, raw)) = range.and_then(|r| r.trim().split_once('=')) else {
        return ByteRange::Full;
    };
    if !unit.eq_ignore_ascii_case("bytes") || raw.contains(',') {
        return ByteRange::Full;
    }
    if let Some(condition) = if_range {
        let condition = condition.trim();
        let valid = if condition.starts_with('"') {
            meta.etag.as_deref() == Some(condition)
        } else {
            // HTTP-date comparison is exact, unlike If-Unmodified-Since.
            let expected = meta
                .last_modified
                .as_deref()
                .and_then(|d| httpdate::parse_http_date(d).ok());
            expected.is_some_and(|modified| {
                httpdate::parse_http_date(condition).ok() == Some(modified)
                    && response_date
                        .duration_since(modified)
                        .is_ok_and(|age| age >= Duration::from_secs(1))
            })
        };
        if !valid {
            return ByteRange::Full;
        }
    }
    let Some((first, last)) = raw.split_once('-') else {
        return ByteRange::Full;
    };
    if first.is_empty() {
        let Some(suffix) = decimal(last) else {
            return ByteRange::Full;
        };
        return if suffix == 0 || meta.len == 0 {
            ByteRange::Unsatisfiable
        } else {
            ByteRange::Partial(meta.len.saturating_sub(suffix), meta.len - 1)
        };
    }
    let Some(start) = decimal(first) else {
        return ByteRange::Full;
    };
    let end = if last.is_empty() {
        u64::MAX
    } else {
        let Some(end) = decimal(last) else {
            return ByteRange::Full;
        };
        // Compare decimal strings as well, so huge but reversed numbers are invalid.
        let first = first.trim_start_matches('0');
        let last = last.trim_start_matches('0');
        if (last.len(), last) < (first.len(), first) {
            return ByteRange::Full;
        }
        end
    };
    if start >= meta.len {
        ByteRange::Unsatisfiable
    } else {
        ByteRange::Partial(start, end.min(meta.len - 1))
    }
}

fn decimal(input: &str) -> Option<u64> {
    if input.is_empty() || input.bytes().any(|b| !b.is_ascii_digit()) {
        return None;
    }
    Some(input.bytes().fold(0u64, |value, digit| {
        value.saturating_mul(10).saturating_add(u64::from(digit - b'0'))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranges_and_validators() {
        let meta = ObjectMeta {
            len: 8,
            etag: Some("\"tag\"".into()),
            last_modified: Some("Sun, 06 Nov 1994 08:49:37 GMT".into()),
        };
        let date = SystemTime::UNIX_EPOCH + Duration::from_secs(784111779);
        for (range, condition, expected) in [
            ("bytes=2-4", Some("\"tag\""), ByteRange::Partial(2, 4)),
            ("bytes=2-4", Some("W/\"tag\""), ByteRange::Full),
            (
                "bytes=2-4",
                Some("Sun, 06 Nov 1994 08:49:37 GMT"),
                ByteRange::Partial(2, 4),
            ),
            (
                "bytes=2-4",
                Some("Sun, 06 Nov 1994 08:49:38 GMT"),
                ByteRange::Full,
            ),
            ("bytes=9-", None, ByteRange::Unsatisfiable),
            ("bytes=2-", None, ByteRange::Partial(2, 7)),
            ("bytes=-0", None, ByteRange::Unsatisfiable),
            ("bytes=-18", None, ByteRange::Partial(0, 7)),
            ("bytes=2-99999999999999999999999", None, ByteRange::Partial(2, 7)),
            ("bytes=99999999999999999999999-", None, ByteRange::Unsatisfiable),
            ("bytes=4-2", None, ByteRange::Full),
            ("bytes=2-4,6-7", None, ByteRange::Full),
            ("words=2-4", None, ByteRange::Full),
        ] {
            assert_eq!(
                select_range(&meta, Some(range), condition, date),
                expected,
                "{range}"
            );
        }
    }

    #[test]
    fn sniffing_does_not_promote_active_text_or_use_filename() {
        assert_eq!(sniff_prefix(b"GIF89a").mime, "image/gif");
        assert_eq!(sniff_prefix(b"<script>alert(1)</script>").mime, BINARY);
        assert_eq!(
            sniff_prefix(b"\xef\xbb\xbf  <?xml version='1.0'?><svg/>").mime,
            BINARY
        );
        assert_eq!(sniff_prefix(b"alert(1);").mime, "text/plain");
        assert!(!sniff_prefix(b"alert(1);").inline);
        assert_eq!(
            disposition("f/öo\\\"\r\n.pdf", true),
            "inline; filename=\"f_o.pdf\"; filename*=UTF-8''f%C3%B6o.pdf"
        );
    }
}
