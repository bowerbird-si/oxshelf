//! Fuzzes RFC 9110 `Range` / `If-Range` parsing, `WebSafeMimeSniffer` prefix sniffing,
//! and RFC 5987 `Content-Disposition` filename formatting (T9).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    oxshelf_core::fuzzing::http_range_mime(data);
});
