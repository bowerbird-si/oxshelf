//! Fuzzes parsing and authentication of operator sign-in codes with a fixed test key (T39).
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = oxshelf_core::fuzzing::sign_in_code(data);
});
