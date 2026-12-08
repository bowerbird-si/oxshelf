//! Fuzzes `GroupSyncService` IdP group normalization, escaped-comma `external_auth_id`
//! splitting, and byte-strict role matching (T24).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    oxshelf_core::fuzzing::group_sync_matching(data);
});
