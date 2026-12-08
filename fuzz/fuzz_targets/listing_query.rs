//! Fuzzes REST API `ListingQuery` (`count`, `offset`, `sort`, `filter[field:op]`) parsing
//! and allowlisted SQL `QueryBuilder` generation (T13).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    oxshelf_core::fuzzing::listing_query(data);
});
