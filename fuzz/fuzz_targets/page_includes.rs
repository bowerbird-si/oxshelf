//! Fuzzes `PageIncludeParser` `{{@id#section}}` fragment expansion, cycle/depth guards,
//! bookmark generation, and duplicate ID repair (T10).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    oxshelf_core::fuzzing::page_includes(data);
});
