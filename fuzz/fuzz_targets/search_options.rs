//! Fuzzes BookStack search query syntax, form-pair parsing, tag filter splitting, and caps (T11).

#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use oxshelf_core::{models::EntityType, search::SearchOptions};

fuzz_target!(|data: &[u8]| {
    if data.len() > 16 * 1024 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    for (signed_in, limits) in [(true, [10, 4, 8, 10]), (false, [5, 2, 4, 5])] {
        let opts = SearchOptions::parse(input, signed_in);
        let counts = opts.counts();
        for (actual, max) in counts.into_iter().zip(limits) {
            assert!(actual <= max);
        }

        let rendered = opts.to_string();
        let reparsed = SearchOptions::parse(&rendered, signed_in);
        for (actual, max) in reparsed.counts().into_iter().zip(limits) {
            assert!(actual <= max);
        }

        let fields = opts.form_fields();
        let from_fields =
            SearchOptions::from_pairs(fields.iter().map(|(k, v)| (k.as_str(), v.as_str())), signed_in);
        for (actual, max) in from_fields.counts().into_iter().zip(limits) {
            assert!(actual <= max);
        }

        let raw_pairs: Vec<(&str, &str)> = input.lines().filter_map(|line| line.split_once('=')).collect();
        let from_raw = SearchOptions::from_pairs(raw_pairs, signed_in);
        for (actual, max) in from_raw.counts().into_iter().zip(limits) {
            assert!(actual <= max);
        }

        let _ = opts.for_types(&[EntityType::Page, EntityType::Book]);
    }

    let (_, op, _) = SearchOptions::parse_tag_filter(input);
    assert!(matches!(op, "=" | "!=" | ">" | "<" | ">=" | "<=" | "LIKE"));
});
