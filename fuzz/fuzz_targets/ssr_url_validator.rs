//! Fuzzes `SsrUrlValidator` host-pattern compilation, URL syntax/scheme validation,
//! shared resolved-socket checks, and redirect resolution without network DNS calls (T14).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    oxshelf_core::fuzzing::ssr_url_validator(data);
});
