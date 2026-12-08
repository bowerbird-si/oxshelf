//! Fuzzes `PageIncludeParser` `{{@id#section}}` fragment expansion, cycle/depth guards,
//! bookmark generation, and duplicate ID repair (T10).

#![no_main]
#![forbid(unsafe_code)]

use std::collections::HashMap;

use libfuzzer_sys::fuzz_target;
use oxshelf_core::references::PageIncludeParser;

const LIMIT: usize = 16 * 1024;

fuzz_target!(|data: &[u8]| {
    if data.len() > LIMIT {
        return;
    }
    let Ok(input) = std::str::from_utf8(data) else {
        return;
    };

    let _ = PageIncludeParser::blank(input);

    let mut parts = input.split('\0');
    let main_html = parts.next().unwrap_or("");
    let page2 = parts
        .next()
        .map(str::to_owned)
        .unwrap_or_else(|| r#"<h2 id="sec">Title</h2><ul id="list"><li>item {{@3}}</li></ul>"#.into());
    let page3 = parts
        .next()
        .map(str::to_owned)
        .unwrap_or_else(|| r#"<p id="sec">nested {{@2}} {{@4}}</p>"#.into());
    let page4 = parts
        .next()
        .map(str::to_owned)
        .unwrap_or_else(|| r#"<pre id="code">leaf</pre>"#.into());

    let cache = HashMap::from([
        (2u64, Some(page2)),
        (3u64, Some(page3)),
        (4u64, Some(page4)),
        (5u64, None),
    ]);

    if let Ok((rendered, _needed)) = PageIncludeParser::render_fragment(main_html, 1, &cache, LIMIT) {
        assert!(rendered.len() <= LIMIT);
        if let Ok(repaired) = PageIncludeParser::repair_ids(&rendered, LIMIT) {
            assert!(repaired.len() <= LIMIT);
        }
    }
});
