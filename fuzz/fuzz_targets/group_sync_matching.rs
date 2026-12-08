//! Fuzzes `GroupSyncService` IdP group normalization, escaped-comma `external_auth_id`
//! splitting, and byte-strict role matching (T24).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use oxshelf_core::access::group_sync::{
    normalize_group_name, parse_role_external_auth_id, role_matches_group_names,
};

fuzz_target!(|data: &[u8]| {
    if data.len() > 16 * 1024 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    let mut lines = input.split('\n');
    let external_auth_id = lines.next().unwrap_or("");
    let display_name = lines.next();
    let groups: Vec<String> = lines.map(normalize_group_name).collect();

    for group in &groups {
        assert!(!group.bytes().any(|b| b == b' ' || b.is_ascii_uppercase()));
    }

    let parsed = parse_role_external_auth_id(external_auth_id);
    assert!(!parsed.is_empty());
    for entry in &parsed {
        assert!(!entry.bytes().any(|b| b.is_ascii_uppercase()));
    }

    let _ = role_matches_group_names(external_auth_id, display_name, &groups);
    let _ = role_matches_group_names("", display_name, &groups);
    let _ = role_matches_group_names("0", display_name, &groups);
});
