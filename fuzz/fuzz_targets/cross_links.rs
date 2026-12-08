//! Fuzzes `CrossLinkParser` HTML anchor extraction, permalink/slug parsing, and HTML/Markdown
//! internal link rewriting (T10).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    oxshelf_core::fuzzing::cross_links(data);
});
