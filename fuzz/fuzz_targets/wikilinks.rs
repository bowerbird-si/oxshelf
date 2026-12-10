#![no_main]

use libfuzzer_sys::fuzz_target;
use oxshelf_core::knowledge_graph::parse_wikilinks;

fuzz_target!(|data: &str| {
    let links = parse_wikilinks(data);
    assert!(links.len() <= 256);
    for link in links {
        assert!(!link.page_name().is_empty());
        assert!(link.raw_target().len() <= 512);
    }
});
