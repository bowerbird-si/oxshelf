//! Fuzzes `CrossLinkParser` HTML anchor extraction, permalink/slug parsing, and HTML/Markdown
//! internal link rewriting (T10).

#![no_main]
#![forbid(unsafe_code)]

use std::collections::HashMap;

use libfuzzer_sys::fuzz_target;
use oxshelf_core::{
    config::OxShelfConfig,
    models::EntityType,
    references::{CrossLinkParser, CrossLinkTarget},
};

fuzz_target!(|data: &[u8]| {
    if data.len() > 16 * 1024 {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    let root_parser = CrossLinkParser::default();
    let mounted_parser =
        OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_URL", "https://wiki.example.test/kb")])
            .map(|cfg| CrossLinkParser::from_config(&cfg))
            .unwrap_or_default();

    let paths = HashMap::from([
        (CrossLinkTarget::Permalink(42), CrossLinkTarget::Permalink(99)),
        (
            CrossLinkTarget::Shelf("old-shelf".into()),
            CrossLinkTarget::Shelf("new-shelf".into()),
        ),
        (
            CrossLinkTarget::Book("old-book".into()),
            CrossLinkTarget::Book("new-book".into()),
        ),
        (
            CrossLinkTarget::Child {
                book: "old-book".into(),
                kind: EntityType::Page,
                slug: "old-page".into(),
            },
            CrossLinkTarget::Child {
                book: "new-book".into(),
                kind: EntityType::Page,
                slug: "new-page".into(),
            },
        ),
    ]);

    for parser in [&root_parser, &mounted_parser] {
        let _ = parser.parse_target(input);
        for href in parser.links(input) {
            assert!(parser.parse_target(&href).is_some());
        }
        let _ = parser.rewrite_html_links(input, &paths);
        let _ = parser.rewrite_markdown_links(input, &paths);
    }
});
