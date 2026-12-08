//! Fuzzes RFC 9110 `Range` / `If-Range` parsing, `WebSafeMimeSniffer` prefix sniffing,
//! and RFC 5987 `Content-Disposition` filename formatting (T9).

#![no_main]
#![forbid(unsafe_code)]

use std::time::{Duration, SystemTime};

use libfuzzer_sys::fuzz_target;
use oxshelf_core::{
    attachments::{ByteRange, disposition, select_range, sniff_prefix},
    media::ObjectMeta,
};

fuzz_target!(|data: &[u8]| {
    if data.len() > 16 * 1024 {
        return;
    }

    let sniffed = sniff_prefix(data);
    assert!(!matches!(
        sniffed.mime,
        "text/html"
            | "image/svg+xml"
            | "application/xhtml+xml"
            | "text/xml"
            | "application/xml"
            | "application/javascript"
            | "text/javascript"
    ));
    if matches!(
        sniffed.mime,
        "application/octet-stream" | "text/plain" | "application/json"
    ) {
        assert!(!sniffed.inline);
    }

    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };

    let mut lines = text.split('\n');
    let range_hdr = lines.next().unwrap_or("");
    let if_range = lines.next().filter(|s| !s.is_empty());
    let filename = lines.next().unwrap_or(text);
    let len = lines
        .next()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(1024);

    let meta = ObjectMeta {
        len,
        etag: Some("\"fixture-etag\"".into()),
        last_modified: Some("Sun, 06 Nov 1994 08:49:37 GMT".into()),
    };
    let response_date = SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_779);

    for cond in [None, if_range] {
        let selected = select_range(&meta, Some(range_hdr), cond, response_date);
        if let ByteRange::Partial(start, end) = selected {
            assert!(start <= end);
            assert!(end < meta.len);
        }
    }

    for inline in [false, true] {
        let header = disposition(filename, inline);
        assert!(!header.contains(['\r', '\n', '\0']));
        assert!(header.contains("filename=\""));
        assert!(header.contains("filename*=UTF-8''"));
    }
});
