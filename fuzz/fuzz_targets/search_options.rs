//! Fuzzes BookStack search query syntax, form-pair parsing, tag filter splitting, and caps (T11).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    oxshelf_core::fuzzing::search_options(data);
});
