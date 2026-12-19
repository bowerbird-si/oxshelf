//! Fuzzes GitHub's verified primary email lookup (T39).
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = oxshelf_core::fuzzing::github_emails(data);
});
