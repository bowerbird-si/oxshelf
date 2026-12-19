#![no_main]

use libfuzzer_sys::fuzz_target;
use oxshelf_core::fuzzing;

fuzz_target!(|data: &[u8]| {
    fuzzing::mirror_front_matter(data);
});
