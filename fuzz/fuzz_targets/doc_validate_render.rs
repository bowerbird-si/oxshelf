#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| oxshelf_core::fuzzing::doc_validate_render(data));
