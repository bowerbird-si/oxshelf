//! Fuzzes `OxShelfConfig` `APP_URL` mount parsing, URL segment confinement,
//! CSP source filtering, and `intended`/`_return` redirect confinement (T7).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    oxshelf_core::fuzzing::url_mount_confinement(data);
});
