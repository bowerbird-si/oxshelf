//! Wave 3 document authority and migration acceptance tests.

#[path = "common/multi_engine.rs"]
mod multi_engine;

use futures_util::FutureExt;
use multi_engine::{Namespace, close};
use oxshelf_core::{
    DomainError,
    auth::UserContext,
    db::{
        DbKind, DbPool, PageContent, Sql,
        cutover::{Mode, cutover},
    },
    doc::{
        PageDocDraftInput, PageDocPublishInput, from_html, from_markdown, parse_and_validate, render_html,
        render_markdown, render_plain_text, source_hash, validate,
    },
    entities::ContainerInput,
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    references::{CrossLinkParser, ReferenceUpdater},
    repository::Repository,
    revisions::{PageInput, SavedDraft},
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::SearchIndex,
    trash::TrashCan,
    users::UserInput,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::panic::{AssertUnwindSafe, resume_unwind};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const BATCH: &str = "2026_12_10_000003_add_block_editor_docs";

fn autosave(doc: Value, revision_count: u32, generation: u64) -> Result<PageDocDraftInput> {
    Ok(PageDocDraftInput::new(
        doc,
        i32::try_from(revision_count)?,
        generation,
    ))
}

fn root(nodes: Vec<Value>) -> Value {
    json!({"type":"doc","content":nodes})
}

fn p(text: &str) -> Value {
    json!({"type":"paragraph","content":[{"type":"text","text":text}]})
}

#[test]
fn rejects_unknown_fields_and_types_and_unsafe_values() {
    for bad in [
        json!({"type":"bogus"}),
        json!({"type":"paragraph","attrs":{"style":"color:red"}}),
        json!({"type":"text","text":"not a block"}),
        json!({"type":"tableCell","content":[p("outside row")]}),
        json!({"type":"listItem","content":[p("outside list")]}),
        json!({"type":"heading","attrs":{"level":7}}),
        json!({"type":"heading","attrs":{"level":"2"}}),
        json!({"type":"heading","attrs":{"level":2, "id":"a bad ID"}}),
        json!({"type":"details","attrs":{"summary":"Info","open":1},"content":[p("x")]}),
        json!({"type":"callout","attrs":{"kind":"unknown"},"content":[p("x")]}),
        json!({"type":"image","attrs":{"src":"data:image/svg+xml,bad"}}),
        json!({"type":"image","attrs":{"src":"//example.test/x"}}),
        json!({"type":"paragraph","content":[{"type":"includeTag","attrs":{"target":"{{@1#bad section}}"}}]}),
        json!({"type":"paragraph","content":[{"type":"wikilink","attrs":{"target":"Name|Fake"}}]}),
        json!({"type":"paragraph","content":[{"type":"text","text":"a","marks":[{"type":"color"}]}]}),
        json!({"type":"paragraph","content":[{"type":"text","text":"a","marks":[{"type":"bold","attrs":{"extra":1}}]}]}),
        json!({"type":"paragraph","content":[{"type":"text","text":"a","marks":[{"type":"link","attrs":{"href":"/okay","target":"named"}}]}]}),
    ] {
        let doc = root(vec![bad]);
        assert!(validate(&doc).is_err(), "{doc}");
    }
    for href in [
        "javascript:alert(1)",
        "vbscript:x",
        "java\tscript:x",
        " https://example.test",
        "https:///not-a-host",
        "data:text/html,bad",
        "/\\example.test",
    ] {
        let doc = root(vec![
            json!({"type":"paragraph","content":[{"type":"text","text":"a","marks":[{"type":"link","attrs":{"href":href}}]}]}),
        ]);
        assert!(validate(&doc).is_err(), "{href}");
    }
    assert!(parse_and_validate(&[0xff]).is_err());
    assert!(validate(&root(vec![root(vec![])])).is_err());
}

#[test]
fn enforces_resource_limits() -> Result {
    // Valid JSON padded with spaces to the exact 2 MiB byte cap succeeds; +1 byte hits byte limit.
    let base = br#"{"type":"doc","content":[]}"#;
    let mut at_cap = Vec::with_capacity(2 * 1024 * 1024);
    at_cap.extend_from_slice(base);
    at_cap.resize(2 * 1024 * 1024, b' ');
    assert!(parse_and_validate(&at_cap).is_ok());
    let mut over_cap = at_cap;
    over_cap.push(b' ');
    assert_eq!(
        parse_and_validate(&over_cap).unwrap_err().reason(),
        "JSON byte limit exceeded"
    );

    let nested = (0..32).fold(p("x"), |child, _| json!({"type":"blockquote","content":[child]}));
    assert_eq!(
        validate(&root(vec![nested])).unwrap_err().reason(),
        "node count or nesting limit exceeded"
    );
    assert_eq!(
        validate(&root(vec![p("x"); 5_000])).unwrap_err().reason(),
        "node count or nesting limit exceeded"
    );
    assert_eq!(
        validate(&root(vec![p(&"é".repeat(65_537))]))
            .unwrap_err()
            .reason(),
        "text byte limit exceeded"
    );
    assert_eq!(
        validate(&root(vec![p(&"x".repeat(128 * 1024)); 17]))
            .unwrap_err()
            .reason(),
        "JSON byte limit exceeded"
    );
    assert_eq!(
        validate(&root(vec![
            json!({"type":"mermaid","attrs":{"code":"x".repeat(64*1024+1)}})
        ]))
        .unwrap_err()
        .reason(),
        "unknown or invalid node attribute"
    );
    assert_eq!(
        validate(&root(vec![
            json!({"type":"drawing","attrs":{"kind":"drawio","scene":{"data":"x".repeat(512*1024)}}})
        ]))
        .unwrap_err()
        .reason(),
        "unknown or invalid node attribute"
    );
    let cell = |colspan, rowspan| json!({"type":"tableCell","attrs":{"colspan":colspan,"rowspan":rowspan},"content":[{"type":"paragraph"}]});
    let row = |cells| json!({"type":"tableRow","content":cells});
    let table = |rows| root(vec![json!({"type":"table","content":rows})]);
    assert_eq!(
        validate(&table(vec![row(vec![cell(1, 1)]); 501]))
            .unwrap_err()
            .reason(),
        "table row limit exceeded"
    );
    assert_eq!(
        validate(&table(vec![row(vec![cell(1, 1); 65])]))
            .unwrap_err()
            .reason(),
        "table geometry exceeds bounds"
    );
    assert_eq!(
        validate(&table(vec![row(vec![cell(65, 1)])]))
            .unwrap_err()
            .reason(),
        "unknown or invalid node attribute"
    );
    assert_eq!(
        validate(&table(vec![row(vec![cell(1, 65)]); 65]))
            .unwrap_err()
            .reason(),
        "unknown or invalid node attribute"
    );
    // 81 rows * 50 cols = 4,050 cells (8,183 nodes <= 10,000) succeeds, preserving 0.2.x
    // compatibility under MAX_CELLS = 5,000; 101 * 50 = 5,050 cells exceeds MAX_NODES = 10,000.
    assert!(validate(&table(vec![row(vec![cell(1, 1); 50]); 81])).is_ok());
    assert_eq!(
        validate(&table(vec![row(vec![cell(1, 1); 50]); 101]))
            .unwrap_err()
            .reason(),
        "node count or nesting limit exceeded"
    );
    assert!(validate(&table(vec![row(vec![cell(64, 1)])])).is_ok());
    let html_overflow = validate(&root(vec![p(&"&".repeat(128 * 1024)); 7]))?;
    assert!(matches!(
        render_html(&html_overflow),
        Err(DomainError::Invalid("rendered HTML byte limit exceeded"))
    ));
    Ok(())
}

#[test]
fn legacy_conversions_keep_symbolic_content_and_report_loss() -> Result {
    let lexical = from_html(concat!(
        "<h2 id=\"bkmrk-resume\">Résumé</h2>",
        "<p><strong>Bonjour</strong> {{@123#section}} [[Guide|Read]]</p>",
        "<p class=\"callout info\">Notice</p>"
    ));
    assert!(lexical.lossless, "{:?}", lexical.warnings);
    let html = render_html(&lexical.doc)?;
    assert!(
        html.contains("id=\"bkmrk-resume\"") && html.contains("class=\"callout info\""),
        "{html}"
    );
    for projection in [
        html,
        render_markdown(&lexical.doc)?,
        render_plain_text(&lexical.doc),
    ] {
        assert!(
            projection.contains("{{@123#section}}") && projection.contains("[[Guide|Read]]"),
            "{projection}"
        );
    }
    let tiny = from_html(concat!(
        "<details open><summary>More</summary><p id=\"bkmrk-body\">Body</p></details>",
        "<div drawio-diagram=\"42\"><img src=\"/uploads/gallery/example.png\" alt=\"Diagram\"></div>",
        "<table><tr><th colspan=\"2\">Head</th></tr><tr><td rowspan=\"2\">A</td><td>B</td></tr><tr><td>C</td></tr></table>",
        "<pre><code class=\"language-rust\">let x = 1;</code></pre>"
    ));
    assert!(tiny.lossless, "{:?}", tiny.warnings);
    assert_eq!(tiny.doc.as_json()["content"][1]["attrs"]["scene"], "42");
    let tiny_html = render_html(&tiny.doc)?;
    for marker in [
        "<summary>More</summary>",
        "id=\"bkmrk-body\"",
        "/uploads/gallery/example.png",
        "colspan=\"2\"",
        "rowspan=\"2\"",
        "language-rust",
    ] {
        assert!(tiny_html.contains(marker), "missing {marker} in {tiny_html}");
    }
    let markdown = from_markdown(
        "<h2 id=\"bkmrk-notes\">Notes</h2>\n\n- [x] résumé\n- [ ] {{@123#section}}\n\n| A | B |\n|---|---|\n| [[Guide]] | data |",
    );
    assert!(markdown.lossless, "{:?}", markdown.warnings);
    let markdown_html = render_html(&markdown.doc)?;
    for marker in [
        "id=\"bkmrk-notes\"",
        "type=\"checkbox\"",
        "checked",
        "disabled",
        "{{@123#section}}",
        "[[Guide]]",
        "<table>",
    ] {
        assert!(
            markdown_html.contains(marker),
            "missing {marker} in {markdown_html}"
        );
    }
    let reimport = from_html(&markdown_html);
    assert!(reimport.lossless, "{:?}", reimport.warnings);
    assert_eq!(render_html(&reimport.doc)?, markdown_html);

    // Legacy BookStack Markdown does not enable Pandoc heading attributes:
    // `## Notes {#section}` keeps `{#section}` as visible heading text, matching
    // `oxshelf_core::markdown::markdown_to_html`.
    let legacy_heading_md = "## Notes {#section}";
    let live_heading_html = oxshelf_core::markdown::markdown_to_html(legacy_heading_md)?;
    assert_eq!(live_heading_html.trim(), "<h2>Notes {#section}</h2>");
    let imported_heading = from_markdown(legacy_heading_md);
    assert!(imported_heading.lossless, "{:?}", imported_heading.warnings);
    assert_eq!(render_html(&imported_heading.doc)?, live_heading_html.trim());
    assert!(
        imported_heading.doc.as_json()["content"][0]["attrs"]
            .get("id")
            .is_none()
    );

    // Formatting marks inside headings and paragraphs (e.g., bold `*draft*`)
    // must survive Markdown roundtrip verbatim without CommonMark reparsing
    // inline punctuation as nested emphasis.
    let formatted_punct = validate(&root(vec![
        json!({
            "type": "heading",
            "attrs": {"level": 1},
            "content": [{"type": "text", "text": "*draft*", "marks": [{"type": "bold"}]}]
        }),
        json!({
            "type": "paragraph",
            "content": [
                {"type": "text", "text": "_alpha_ `code` ~~old~~", "marks": [{"type": "bold"}]},
                {"type": "text", "text": " "},
                {"type": "wikilink", "attrs": {"target": "Guide"}}
            ]
        }),
    ]))?;
    let formatted_md = render_markdown(&formatted_punct)?;
    let formatted_rt = from_markdown(&formatted_md);
    assert!(formatted_rt.lossless, "{:?}", formatted_rt.warnings);
    assert_eq!(formatted_rt.doc, formatted_punct, "{formatted_md}");
    assert_eq!(
        oxshelf_core::knowledge_graph::wikilink_spans(&formatted_md, true).len(),
        1
    );

    // Standalone block-level images directly under `doc`, `blockquote`,
    // `listItem`, or `taskItem` must preserve their exact parent across both
    // HTML and Markdown roundtrips, while inline images inside paragraphs or
    // mixed inline runs (including multi-image runs followed by caption text)
    // stay inline inside a single paragraph.
    let image_placement = validate(&root(vec![
        json!({"type": "image", "attrs": {"src": "/uploads/a.png", "alt": "Block hero"}}),
        json!({"type": "image", "attrs": {"src": "/uploads/a2.png", "alt": "Second hero"}}),
        json!({
            "type": "paragraph",
            "content": [{"type": "image", "attrs": {"src": "/uploads/b.png", "alt": "Inline img"}}]
        }),
        json!({
            "type": "blockquote",
            "content": [
                {"type": "image", "attrs": {"src": "/uploads/c.png", "alt": "Quoted img"}},
                {"type": "paragraph", "content": [{"type": "text", "text": "Caption"}]}
            ]
        }),
        json!({
            "type": "bulletList",
            "content": [
                {
                    "type": "listItem",
                    "content": [
                        {"type": "image", "attrs": {"src": "/uploads/list-block.png", "alt": "List block img"}}
                    ]
                },
                {
                    "type": "listItem",
                    "content": [{
                        "type": "paragraph",
                        "content": [
                            {"type": "text", "text": "See "},
                            {"type": "image", "attrs": {"src": "/uploads/d.png", "alt": "Badge"}},
                            {"type": "text", "text": " here"}
                        ]
                    }]
                }
            ]
        }),
        json!({
            "type": "taskList",
            "content": [{
                "type": "taskItem",
                "attrs": {"checked": true},
                "content": [
                    {"type": "image", "attrs": {"src": "/uploads/task-block.png", "alt": "Task block img"}}
                ]
            }]
        }),
    ]))?;
    let image_html = render_html(&image_placement)?;
    let image_md = render_markdown(&image_placement)?;
    for (format, rt) in [
        ("html", from_html(&image_html)),
        ("markdown", from_markdown(&image_md)),
    ] {
        assert!(rt.lossless, "{format}: {:?}", rt.warnings);
        assert_eq!(rt.doc, image_placement, "{format}");
    }
    // Two adjacent images followed by caption text must stay in ONE paragraph
    // rather than splitting the first image out as a block node.
    for (label, src, expect_path) in [
        (
            "top-level multi-img caption",
            "<img src=\"/uploads/1.png\"><img src=\"/uploads/2.png\"> caption",
            false,
        ),
        (
            "list-item multi-img caption",
            "<ul><li><img src=\"/uploads/1.png\"><img src=\"/uploads/2.png\"> caption</li></ul>",
            true,
        ),
    ] {
        let conv = from_html(src);
        assert!(conv.lossless, "{label}: {:?}", conv.warnings);
        let para = if expect_path {
            &conv.doc.as_json()["content"][0]["content"][0]["content"]
        } else {
            &conv.doc.as_json()["content"]
        };
        assert_eq!(para.as_array().map(Vec::len), Some(1), "{label}: {para}");
        assert_eq!(para[0]["type"], "paragraph", "{label}: {para}");
        assert_eq!(para[0]["content"][0]["type"], "image", "{label}: {para}");
        assert_eq!(para[0]["content"][1]["type"], "image", "{label}: {para}");
        assert_eq!(para[0]["content"][2]["text"], " caption", "{label}: {para}");
    }
    let lossy = from_html(
        "<p style=\"color:red\" class=\"custom\" data-foreign=\"1\"><a href=\"javasc&#x72;ipt:x\">Safe text</a></p><iframe></iframe><form></form>",
    );
    assert!(!lossy.lossless);
    for marker in ["style", "custom", "data-foreign", "URL", "iframe", "form"] {
        assert!(
            lossy.warnings.iter().any(|w| w.message().contains(marker)),
            "missing {marker} in {:?}",
            lossy.warnings
        );
    }
    assert_eq!(render_html(&lossy.doc)?, "<p>Safe text</p>");

    // Escaped wikilinks stay literal text and lossless across Markdown and HTML
    // conversion, including inside HTML-fallback containers. Escaped includes
    // (`\{{@…}}`) are expanded by live BookStack/PageIncludeParser, so
    // conversion keeps them literal (no transclusion after publish) AND reports
    // conversion loss.
    let escaped_md = concat!(
        "\\[[Guide]] and \\[[[Triple]] and [[Closed\\]] and [[Real]] and \\\\[[AfterSlash]]\n\n",
        "> \\[[Quoted]]\n\n",
        "- \\[[Listed]]\n\n",
        "**\\[[Bolded]]**"
    );
    let escaped_doc = from_markdown(escaped_md);
    assert!(escaped_doc.lossless, "{:?}", escaped_doc.warnings);
    let rendered_md = render_markdown(&escaped_doc.doc)?;
    let parsed_targets: Vec<String> = oxshelf_core::knowledge_graph::parse_wikilinks(&rendered_md)
        .into_iter()
        .map(|link| link.raw_target().to_owned())
        .collect();
    assert_eq!(parsed_targets, vec!["Real", "AfterSlash"], "{rendered_md}");

    let empty_cache = std::collections::HashMap::new();
    let section_cache =
        std::collections::HashMap::from([(123, Some("<p id=\"section\">SECRET INCLUDE</p>".into()))]);

    let escaped_inc_md = from_markdown("\\{{@123#section}} and [[Real]]");
    assert!(
        !escaped_inc_md.lossless
            && escaped_inc_md
                .warnings
                .iter()
                .any(|w| w.message().contains("Unsupported include tag")),
        "{:?}",
        escaped_inc_md.warnings
    );
    assert!(
        !escaped_inc_md
            .doc
            .as_json()
            .to_string()
            .contains("\"includeTag\""),
        "{}",
        escaped_inc_md.doc.as_json()
    );
    let escaped_rendered_html = render_html(&escaped_inc_md.doc)?;
    let (expanded_md_empty, needed_md_empty) = oxshelf_core::references::PageIncludeParser::render_fragment(
        &escaped_rendered_html,
        1,
        &empty_cache,
        65536,
    )?;
    assert!(needed_md_empty.is_empty(), "{needed_md_empty:?}");
    assert!(
        render_plain_text(&from_html(&expanded_md_empty).doc).contains("{{@123#section}}"),
        "{expanded_md_empty}"
    );
    let (expanded_md, needed_md) = oxshelf_core::references::PageIncludeParser::render_fragment(
        &escaped_rendered_html,
        1,
        &section_cache,
        65536,
    )?;
    assert!(
        needed_md.is_empty() && !expanded_md.contains("SECRET INCLUDE"),
        "{expanded_md}"
    );
    let unescaped_include = from_markdown("{{@123#section}}");
    assert!(unescaped_include.lossless, "{:?}", unescaped_include.warnings);
    let unescaped_html = render_html(&unescaped_include.doc)?;
    let (_, needed_active) = oxshelf_core::references::PageIncludeParser::render_fragment(
        &unescaped_html,
        1,
        &empty_cache,
        65536,
    )?;
    assert_eq!(needed_active, vec![123]);

    let escaped_html = from_html("<p>\\[[Guide]] and \\[[[Triple]] and [[Closed\\]] and [[Real]]</p>");
    assert!(escaped_html.lossless, "{:?}", escaped_html.warnings);
    let html_targets: Vec<String> =
        oxshelf_core::knowledge_graph::parse_wikilinks(&render_markdown(&escaped_html.doc)?)
            .into_iter()
            .map(|link| link.raw_target().to_owned())
            .collect();
    assert_eq!(html_targets, vec!["Real"]);

    // Live PageIncludeParser expands `<p>\{{@123#section}}</p>`, so converting
    // it to non-expanding literal text must report conversion loss.
    let legacy_escaped_inc_html = "<p>\\{{@123#section}} and [[Real]]</p>";
    let (live_before, needed_before) = oxshelf_core::references::PageIncludeParser::render_fragment(
        legacy_escaped_inc_html,
        1,
        &section_cache,
        65536,
    )?;
    assert!(
        needed_before.is_empty() && live_before.contains("SECRET INCLUDE"),
        "{live_before}"
    );
    let escaped_inc_html = from_html(legacy_escaped_inc_html);
    assert!(
        !escaped_inc_html.lossless
            && escaped_inc_html
                .warnings
                .iter()
                .any(|w| w.message().contains("Unsupported include tag")),
        "{:?}",
        escaped_inc_html.warnings
    );
    assert!(
        !escaped_inc_html
            .doc
            .as_json()
            .to_string()
            .contains("\"includeTag\""),
        "{}",
        escaped_inc_html.doc.as_json()
    );
    let escaped_html_out = render_html(&escaped_inc_html.doc)?;
    let (expanded_html_empty, needed_html_empty) =
        oxshelf_core::references::PageIncludeParser::render_fragment(
            &escaped_html_out,
            1,
            &empty_cache,
            65536,
        )?;
    assert!(needed_html_empty.is_empty(), "{needed_html_empty:?}");
    assert!(
        render_plain_text(&from_html(&expanded_html_empty).doc).contains("\\{{@123#section}}"),
        "{expanded_html_empty}"
    );
    let (expanded_html, needed_html) = oxshelf_core::references::PageIncludeParser::render_fragment(
        &escaped_html_out,
        1,
        &section_cache,
        65536,
    )?;
    assert!(
        needed_html.is_empty() && !expanded_html.contains("SECRET INCLUDE"),
        "{expanded_html}"
    );

    // Three or more adjacent unmarked text nodes forming `{{@…}}` must never
    // activate transclusion, nor may literal `{{@…}}` inside inline code,
    // code blocks, details summaries, mentions, drawings, or Mermaid blocks.
    let split_and_literal = validate(&root(vec![
        json!({
            "type": "paragraph",
            "content": [
                {"type": "text", "text": "{"},
                {"type": "text", "text": "{"},
                {"type": "text", "text": "@101}}"},
                {"type": "text", "text": " "},
                {"type": "text", "text": "{{@102}}", "marks": [{"type": "code"}]},
                {"type": "text", "text": " "},
                {"type": "mention", "attrs": {"userId": 7, "label": "{{@103}}"}}
            ]
        }),
        json!({
            "type": "codeBlock",
            "content": [
                {"type": "text", "text": "{"},
                {"type": "text", "text": "{"},
                {"type": "text", "text": "@104}}"}
            ]
        }),
        json!({
            "type": "details",
            "attrs": {"open": true, "summary": "See {{@105}}"},
            "content": [p("Inside")]
        }),
        json!({
            "type": "drawing",
            "attrs": {"kind": "drawio", "alt": "Alt {{@106}}"}
        }),
        json!({
            "type": "mermaid",
            "attrs": {"code": "flowchart TD\nA[{{@107}}]"}
        }),
    ]))?;
    let literal_html = render_html(&split_and_literal)?;
    let (literal_expanded, literal_needed) =
        oxshelf_core::references::PageIncludeParser::render_fragment(&literal_html, 1, &empty_cache, 65536)?;
    assert!(literal_needed.is_empty(), "{literal_needed:?} in {literal_html}");
    let literal_roundtrip = from_html(&literal_expanded);
    assert!(literal_roundtrip.lossless, "{:?}", literal_roundtrip.warnings);
    assert!(
        !literal_roundtrip
            .doc
            .as_json()
            .to_string()
            .contains("\"includeTag\""),
        "{}",
        literal_roundtrip.doc.as_json()
    );
    let rt = literal_roundtrip.doc.as_json();
    let para = &rt["content"][0]["content"];
    let para_text: String = para
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["type"] == "text" && n.get("marks").is_none())
        .filter_map(|n| n["text"].as_str())
        .collect();
    let code_text: String = para
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["type"] == "text" && n["marks"][0]["type"] == "code")
        .filter_map(|n| n["text"].as_str())
        .collect();
    let mention_label = para
        .as_array()
        .into_iter()
        .flatten()
        .find(|n| n["type"] == "mention")
        .and_then(|n| n["attrs"]["label"].as_str())
        .unwrap_or_default();
    let code_block_text: String = rt["content"][1]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["text"].as_str())
        .collect();
    assert_eq!(para_text, "{{@101}}  ");
    assert_eq!(code_text, "{{@102}}");
    assert_eq!(mention_label, "{{@103}}");
    assert_eq!(code_block_text, "{{@104}}");
    assert_eq!(rt["content"][2]["attrs"]["summary"], "See {{@105}}");
    assert_eq!(rt["content"][3]["attrs"]["alt"], "Alt {{@106}}");
    assert_eq!(rt["content"][4]["attrs"]["code"], "flowchart TD\nA[{{@107}}]");

    // Wikilink target and label fields must reject include openers and
    // backslashes so a wikilink cannot trigger PageIncludeParser or be altered
    // by Markdown/HTML escape processing on re-import.
    for bad in [
        json!({"type": "wikilink", "attrs": {"target": "Page {{@123}}"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide", "label": "See {{@123}}"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide\\"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide", "label": "Read\\"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide\\", "label": "Read"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide\\\\", "label": "Read\\\\"}}),
    ] {
        assert!(validate(&root(vec![json!({"type": "paragraph", "content": [bad]})])).is_err());
    }

    // A literal backslash in an unmarked text node immediately before a
    // wikilink or includeTag must preserve both the literal backslash and the
    // following symbolic node across HTML and Markdown roundtrips (including
    // HTML-fallback containers such as blockquotes).
    let slash_before_symbols = validate(&root(vec![
        json!({
            "type": "paragraph",
            "content": [
                {"type": "text", "text": "\\"},
                {"type": "wikilink", "attrs": {"target": "Handbook/Guide#Start", "label": "Open guide"}},
                {"type": "text", "text": " \\"},
                {"type": "includeTag", "attrs": {"target": "{{@123#section}}"}}
            ]
        }),
        json!({
            "type": "blockquote",
            "content": [{
                "type": "paragraph",
                "content": [
                    {"type": "text", "text": "\\"},
                    {"type": "wikilink", "attrs": {"target": "Handbook/Guide#Start", "label": "Open guide"}},
                    {"type": "text", "text": " \\"},
                    {"type": "includeTag", "attrs": {"target": "{{@123#section}}"}}
                ]
            }]
        }),
    ]))?;
    let slash_html = render_html(&slash_before_symbols)?;
    let slash_md = render_markdown(&slash_before_symbols)?;
    for (format, reimported) in [
        ("html", from_html(&slash_html)),
        ("markdown", from_markdown(&slash_md)),
    ] {
        assert!(reimported.lossless, "{format}: {:?}", reimported.warnings);
        let doc_json = reimported.doc.as_json();
        for (label, nodes) in [
            ("paragraph", &doc_json["content"][0]["content"]),
            ("blockquote", &doc_json["content"][1]["content"][0]["content"]),
        ] {
            let arr = nodes.as_array().ok_or("expected inline array")?;
            assert_eq!(arr[0]["type"], "text", "{format}/{label}: {nodes}");
            assert_eq!(arr[0]["text"], "\\", "{format}/{label}: {nodes}");
            assert_eq!(arr[1]["type"], "wikilink", "{format}/{label}: {nodes}");
            assert_eq!(
                arr[1]["attrs"]["target"], "Handbook/Guide#Start",
                "{format}/{label}: {nodes}"
            );
            assert_eq!(
                arr[1]["attrs"]["label"], "Open guide",
                "{format}/{label}: {nodes}"
            );
            let between: String = arr[2..arr.len() - 1]
                .iter()
                .map(|n| {
                    assert_eq!(n["type"], "text", "{format}/{label}: {nodes}");
                    n["text"].as_str().unwrap_or_default()
                })
                .collect();
            assert_eq!(between, " \\", "{format}/{label}: {nodes}");
            let last = arr.last().ok_or("expected trailing includeTag")?;
            assert_eq!(last["type"], "includeTag", "{format}/{label}: {nodes}");
            assert_eq!(
                last["attrs"]["target"], "{{@123#section}}",
                "{format}/{label}: {nodes}"
            );
        }
    }

    // Native-Markdown paragraph path (no leading-whitespace text node):
    // wikilinks with HTML entity spellings or emphasis delimiters must
    // preserve exact target and label on both HTML and Markdown re-import.
    let native_slash_wiki = validate(&root(vec![json!({
        "type": "paragraph",
        "content": [
            {"type": "text", "text": "\\"},
            {"type": "wikilink", "attrs": {"target": "Handbook/Guide#Start", "label": "Open guide"}}
        ]
    })]))?;
    let native_slash_md = render_markdown(&native_slash_wiki)?;
    assert!(!native_slash_md.starts_with("<p>"), "{native_slash_md}");
    let native_slash_rt = from_markdown(&native_slash_md);
    assert!(native_slash_rt.lossless, "{:?}", native_slash_rt.warnings);
    assert_eq!(
        native_slash_rt.doc.as_json()["content"][0]["content"][0]["text"],
        "\\"
    );
    assert_eq!(
        native_slash_rt.doc.as_json()["content"][0]["content"][1]["attrs"]["target"],
        "Handbook/Guide#Start"
    );
    assert_eq!(
        native_slash_rt.doc.as_json()["content"][0]["content"][1]["attrs"]["label"],
        "Open guide"
    );

    // Valid includeTag targets with Markdown-active punctuation (underscores,
    // colons, dots) must fall back to HTML in Markdown so CommonMark emphasis
    // never splits or destroys the include on re-import.
    let md_include_doc = validate(&root(vec![
        json!({
            "type": "paragraph",
            "content": [{"type": "includeTag", "attrs": {"target": "{{@42#a-__part__}}"}}]
        }),
        json!({
            "type": "heading",
            "attrs": {"level": 2},
            "content": [{"type": "includeTag", "attrs": {"target": "{{@42#sec_a:1.2}}"}}]
        }),
    ]))?;
    let md_include_rendered = render_markdown(&md_include_doc)?;
    let md_include_rt = from_markdown(&md_include_rendered);
    assert!(md_include_rt.lossless, "{:?}", md_include_rt.warnings);
    assert_eq!(
        md_include_rt.doc.as_json()["content"][0]["content"][0]["type"],
        "includeTag"
    );
    assert_eq!(
        md_include_rt.doc.as_json()["content"][0]["content"][0]["attrs"]["target"],
        "{{@42#a-__part__}}"
    );
    assert_eq!(
        md_include_rt.doc.as_json()["content"][1]["content"][0]["type"],
        "includeTag"
    );
    assert_eq!(
        md_include_rt.doc.as_json()["content"][1]["content"][0]["attrs"]["target"],
        "{{@42#sec_a:1.2}}"
    );

    // Entity-bearing wikilinks (`&`) and untrimmed CR/LF/control characters are
    // rejected by doc validation so HTML entity encoding or newlines can never
    // break or diverge between rendered HTML, Markdown, and graph indexing.
    for bad in [
        json!({"type": "wikilink", "attrs": {"target": "R&D"}}),
        json!({"type": "wikilink", "attrs": {"target": "R&amp;D"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide", "label": "A & B"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide\n"}}),
        json!({"type": "wikilink", "attrs": {"target": "\nGuide"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide\r"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide", "label": "Read\n"}}),
        json!({"type": "wikilink", "attrs": {"target": "Guide", "label": "Read\t"}}),
    ] {
        assert!(validate(&root(vec![json!({"type": "paragraph", "content": [bad]})])).is_err());
    }

    // Valid wikilinks with Markdown-active characters (math `$x$`, emphasis
    // `*Read*`, quotes, dashes) — including after blank lines (`\n\n`) in
    // unmarked text, inline code, image/link attributes, code blocks, Mermaid
    // blocks, or consecutive hard breaks — must preserve exact target, label,
    // and graph extraction in BOTH HTML and Markdown projections.
    let special_wiki = validate(&root(vec![
        json!({
            "type": "paragraph",
            "content": [
                {"type": "wikilink", "attrs": {"target": "Cost $x$ -- v1.2", "label": "*Read* \"now\" 'ok'"}}
            ]
        }),
        json!({
            "type": "paragraph",
            "content": [
                {"type": "text", "text": "Intro\n\n"},
                {"type": "wikilink", "attrs": {"target": "Cost $x$"}}
            ]
        }),
        json!({
            "type": "paragraph",
            "content": [
                {"type": "text", "text": "Intro\n\n", "marks": [{"type": "code"}]},
                {"type": "wikilink", "attrs": {"target": "Cost $x$"}}
            ]
        }),
        json!({
            "type": "paragraph",
            "content": [
                {"type": "image", "attrs": {"src": "/img/a.png", "alt": "Intro\n\n", "title": "Sub\n\nEnd"}},
                {"type": "wikilink", "attrs": {"target": "Cost $x$"}}
            ]
        }),
        json!({
            "type": "paragraph",
            "content": [
                {"type": "text", "text": "ref", "marks": [{"type": "link", "attrs": {"href": "/docs", "title": "A\n\nB"}}]},
                {"type": "wikilink", "attrs": {"target": "Cost $x$"}}
            ]
        }),
        json!({
            "type": "blockquote",
            "content": [
                {"type": "codeBlock", "content": [{"type": "text", "text": "a\n\nb"}]},
                {"type": "mermaid", "attrs": {"code": "flowchart TD\n\nA-->B"}},
                {"type": "paragraph", "content": [{"type": "wikilink", "attrs": {"target": "Cost $x$"}}]}
            ]
        }),
        json!({
            "type": "heading",
            "attrs": {"level": 2},
            "content": [
                {"type": "text", "text": "Line 1"},
                {"type": "hardBreak"},
                {"type": "text", "text": "Line 2"}
            ]
        }),
        json!({
            "type": "paragraph",
            "content": [
                {"type": "hardBreak"},
                {"type": "hardBreak"},
                {"type": "wikilink", "attrs": {"target": "Guide"}}
            ]
        }),
    ]))?;
    let special_html = render_html(&special_wiki)?;
    let special_md = render_markdown(&special_wiki)?;
    for (format, links) in [
        (
            "html",
            oxshelf_core::knowledge_graph::wikilink_spans(&special_html, false),
        ),
        (
            "markdown",
            oxshelf_core::knowledge_graph::wikilink_spans(&special_md, true),
        ),
    ] {
        assert_eq!(links.len(), 7, "{format}: {links:?} in {special_md}");
        assert_eq!(links[0].1.raw_target(), "Cost $x$ -- v1.2", "{format}");
        assert_eq!(links[0].1.alias(), Some("*Read* \"now\" 'ok'"), "{format}");
        for (idx, (_, link)) in links.iter().enumerate().take(6).skip(1) {
            assert_eq!(link.raw_target(), "Cost $x$", "{format} idx={idx}");
        }
        assert_eq!(links[6].1.raw_target(), "Guide", "{format}");
    }
    for (format, reimported) in [
        ("html", from_html(&special_html)),
        ("markdown", from_markdown(&special_md)),
    ] {
        assert!(reimported.lossless, "{format}: {:?}", reimported.warnings);
        let root_nodes = &reimported.doc.as_json()["content"];
        let link = &root_nodes[0]["content"][0];
        assert_eq!(link["type"], "wikilink", "{format}: {link}");
        assert_eq!(link["attrs"]["target"], "Cost $x$ -- v1.2", "{format}: {link}");
        assert_eq!(link["attrs"]["label"], "*Read* \"now\" 'ok'", "{format}: {link}");
        let p2 = &root_nodes[1]["content"];
        assert_eq!(p2[0]["text"], "Intro\n\n", "{format}: {p2}");
        assert_eq!(p2[1]["type"], "wikilink", "{format}: {p2}");
        assert_eq!(p2[1]["attrs"]["target"], "Cost $x$", "{format}: {p2}");
        let p3 = &root_nodes[2]["content"];
        assert_eq!(p3[0]["text"], "Intro\n\n", "{format}: {p3}");
        assert_eq!(p3[0]["marks"][0]["type"], "code", "{format}: {p3}");
        assert_eq!(p3[1]["type"], "wikilink", "{format}: {p3}");
        assert_eq!(p3[1]["attrs"]["target"], "Cost $x$", "{format}: {p3}");
        let p4 = &root_nodes[3]["content"];
        assert_eq!(p4[0]["type"], "image", "{format}: {p4}");
        assert_eq!(
            p4[0]["attrs"]["alt"],
            if format == "markdown" {
                "Intro\n\n"
            } else {
                "Intro"
            },
            "{format}: {p4}"
        );
        assert_eq!(p4[0]["attrs"]["title"], "Sub\n\nEnd", "{format}: {p4}");
        assert_eq!(p4[1]["type"], "wikilink", "{format}: {p4}");
        assert_eq!(p4[1]["attrs"]["target"], "Cost $x$", "{format}: {p4}");
        let p5 = &root_nodes[4]["content"];
        assert_eq!(p5[0]["marks"][0]["attrs"]["title"], "A\n\nB", "{format}: {p5}");
        assert_eq!(p5[1]["type"], "wikilink", "{format}: {p5}");
        assert_eq!(p5[1]["attrs"]["target"], "Cost $x$", "{format}: {p5}");
        let bq = &root_nodes[5]["content"];
        assert_eq!(bq[0]["type"], "codeBlock", "{format}: {bq}");
        assert_eq!(bq[0]["content"][0]["text"], "a\n\nb", "{format}: {bq}");
        assert_eq!(bq[1]["type"], "mermaid", "{format}: {bq}");
        assert_eq!(bq[1]["attrs"]["code"], "flowchart TD\n\nA-->B", "{format}: {bq}");
        assert_eq!(bq[2]["content"][0]["type"], "wikilink", "{format}: {bq}");
        assert_eq!(
            bq[2]["content"][0]["attrs"]["target"], "Cost $x$",
            "{format}: {bq}"
        );
        assert_eq!(root_nodes[6]["type"], "heading", "{format}: {}", root_nodes[6]);
        assert_eq!(root_nodes[6]["content"][1]["type"], "hardBreak", "{format}");
        assert_eq!(root_nodes[6]["content"][2]["text"], "Line 2", "{format}");
        assert_eq!(root_nodes[7]["content"][0]["type"], "hardBreak", "{format}");
        assert_eq!(root_nodes[7]["content"][1]["type"], "hardBreak", "{format}");
        assert_eq!(
            root_nodes[7]["content"][2]["attrs"]["target"], "Guide",
            "{format}"
        );
    }

    // Legacy HTML containing an active graph wikilink or active legacy include
    // (including spaced `{{@ 42}}`, trailing newlines, >516-byte sections, and
    // guarded entities inside active wikilinks) that doc schema v1 cannot
    // preserve must report conversion loss, while code/anchor exclusions and
    // entity-encoded brackets stay clean.
    for lossy_link_html in [
        "<p>[[Ops\\Guide]]</p>",
        "<p><strong>[[Ops\\Guide]]</strong></p>",
        "<p><strong>[[Guide]]</strong></p>",
        "<p>[[R&amp;D]]</p>",
        "<p>[[Guide&lbrace;v2]]</p>",
    ] {
        let conv = from_html(lossy_link_html);
        assert!(!conv.lossless, "expected loss warning for {lossy_link_html}");
        assert!(
            conv.warnings
                .iter()
                .any(|w| w.message().contains("Unsupported wikilink syntax")),
            "{lossy_link_html}: {:?}",
            conv.warnings
        );
    }
    let long_include_html = format!("<p>{{{{@42#{}}}}}</p>", "a".repeat(600));
    let long_bold_include_html = format!("<p><strong>{{{{@42#{}}}}}</strong></p>", "a".repeat(600));
    for (lossy_inc_html, marker) in [
        ("<p><strong>{{@ 42}}</strong></p>", "Formatted include tag"),
        (
            "<p><strong>{{@42#Section One}}</strong></p>",
            "Formatted include tag",
        ),
        (
            "<p><strong>{{@42#Section\n}}</strong></p>",
            "Formatted include tag",
        ),
        ("<p>{{@ 42}}</p>", "Unsupported include tag"),
        ("<p>{{@42#Section\n}}</p>", "Unsupported include tag"),
        (
            "<p>start {{@18446744073709551616#section}} end {{@junk}}</p>",
            "Unsupported include tag",
        ),
        (
            "<p><strong>{{@18446744073709551616#section}}</strong></p>",
            "Formatted include tag",
        ),
        (long_include_html.as_str(), "Unsupported include tag"),
        (long_bold_include_html.as_str(), "Unsupported include tag"),
    ] {
        let conv = from_html(lossy_inc_html);
        assert!(!conv.lossless, "expected loss warning for {lossy_inc_html}");
        assert!(
            conv.warnings.iter().any(|w| w.message().contains(marker)),
            "{lossy_inc_html}: {:?}",
            conv.warnings
        );
    }
    let padded_515 = format!("{{{{@{}42}}}}", "0".repeat(508));
    assert_eq!(padded_515.len(), 515);
    let padded_conv = from_html(&format!("<p>Keep me</p><p>{padded_515}</p>"));
    assert!(!padded_conv.lossless, "{:?}", padded_conv.warnings);
    assert!(
        padded_conv
            .warnings
            .iter()
            .any(|w| w.message().contains("Unsupported include tag")),
        "{:?}",
        padded_conv.warnings
    );
    assert_eq!(
        padded_conv.doc.as_json()["content"].as_array().map(Vec::len),
        Some(2),
        "{}",
        padded_conv.doc.as_json()
    );
    assert_eq!(
        padded_conv.doc.as_json()["content"][0]["content"][0]["text"],
        "Keep me"
    );
    assert_eq!(
        padded_conv.doc.as_json()["content"][1]["content"][0]["text"],
        padded_515
    );
    assert!(!padded_conv.doc.as_json().to_string().contains("\"includeTag\""));
    for excluded_html in [
        "<p><code>[[Ops\\Guide]]</code></p>",
        "<p><a href=\"/docs\">[[Ops\\Guide]]</a></p>",
        "<p><strong>\\[[Ops\\Guide]]</strong></p>",
    ] {
        let conv = from_html(excluded_html);
        assert!(conv.lossless, "{excluded_html}: {:?}", conv.warnings);
    }

    // Entity-encoded HTML brackets/braces (including >32 leading zeros and
    // entities following raw-text elements containing `<!--`) are not active
    // raw-byte graph links or includes; conversion must keep them literal.
    for encoded_html in [
        "<p>&#91;&#91;Guide]]</p>",
        "<p>&#000000000000000000000000000000000000000091;&#000000000000000000000000000000000000000091;Guide]]</p>",
        "<p>&lbrack;[Guide]]</p>",
        "<p>&lbrack;&lbrack;Guide]]</p>",
        "<p>&lsqb;&lsqb;Guide]]</p>",
        "<p>&#x5b;&#x5b;Guide]]</p>",
        "<p>[[Guide&#93;]</p>",
        "<p><strong>&#91;&#91;Guide]]</strong></p>",
    ] {
        let conv = from_html(encoded_html);
        assert!(conv.lossless, "{encoded_html}: {:?}", conv.warnings);
        assert!(
            !conv.doc.as_json().to_string().contains("\"wikilink\""),
            "{encoded_html}: {}",
            conv.doc.as_json()
        );
        assert!(oxshelf_core::knowledge_graph::wikilink_spans(&render_html(&conv.doc)?, false).is_empty());
        assert!(oxshelf_core::knowledge_graph::wikilink_spans(&render_markdown(&conv.doc)?, true).is_empty());
    }
    for tricky_guarded_html in [
        "<textarea><!--</textarea><p>&#91;&#91;Guide]]</p>",
        "<p data-x=a\">&#91;&#91;Guide]]</p>",
        "<p \"foo\">&#91;&#91;Guide]]</p>",
        "<svg><title>x</svg><p>&#91;&#91;Guide]]</p>",
        "<svg><title><p>&#91;&#91;Guide]]</p>",
        "<svg><desc>x</desc><title/><p>&#91;&#91;Guide]]</p>",
        "<svg><desc>x</desc><title/></svg><p>&#91;&#91;Guide]]</p>",
        "<p>&#91&#91Guide]]</p>",
        "<p>&#91[Guide]]</p>",
        "<p><&lbrack;[Guide]]</p>",
        "<p>&amp;&lbrack;[Guide]]</p>",
        "<p>&&lbrack;[Guide]]</p>",
        "<p>&#x&lbrack;[Guide]]</p>",
        "<p>\u{FDD0}&#91;[Guide]]</p>",
        "<table>&#91;&#91;Guide]]</table>",
        "<table> &#91;&#91;Guide]]</table>",
        "<table><tr><td><code>foo</td><td>&#91;&#91;Guide]]</td></tr></table>",
        "<!\"><p>&#91;&#91;Guide]]</p>",
    ] {
        let conv = from_html(tricky_guarded_html);
        assert!(
            !conv.doc.as_json().to_string().contains("\"wikilink\""),
            "{tricky_guarded_html}: {}",
            conv.doc.as_json()
        );
        assert!(
            oxshelf_core::knowledge_graph::wikilink_spans(&render_html(&conv.doc)?, false).is_empty(),
            "{tricky_guarded_html}"
        );
        assert!(
            oxshelf_core::knowledge_graph::wikilink_spans(&render_markdown(&conv.doc)?, true).is_empty(),
            "{tricky_guarded_html}"
        );
    }
    let guarded_code_block = from_html("<pre><code>&#91;&#91;Guide]]</code></pre>");
    assert!(guarded_code_block.lossless, "{:?}", guarded_code_block.warnings);
    assert_eq!(
        guarded_code_block.doc.as_json()["content"][0]["content"][0]["text"],
        "[[Guide]]"
    );
    // Entity-decoded includes (`{{@42}&#125;` and `&#123;&#123;@123}}`) are
    // expanded by live PageIncludeParser on the legacy DOM; conversion must
    // keep them literal (non-expanding) AND report conversion loss.
    for (label, html_src, expected_id) in [
        ("closing brace entity", "<p>{{@42}&#125;</p>", 42u64),
        ("opening brace entities", "<p>&#123;&#123;@123}}</p>", 123u64),
    ] {
        let (_, needed_legacy) =
            oxshelf_core::references::PageIncludeParser::render_fragment(html_src, 1, &empty_cache, 65536)?;
        assert_eq!(needed_legacy, vec![expected_id], "{label}");
        let encoded_inc = from_html(html_src);
        assert!(
            !encoded_inc.lossless
                && encoded_inc
                    .warnings
                    .iter()
                    .any(|w| w.message().contains("Unsupported include tag")),
            "{label}: {:?}",
            encoded_inc.warnings
        );
        assert!(
            !encoded_inc.doc.as_json().to_string().contains("\"includeTag\""),
            "{label}"
        );
        let (_, enc_inc_needed) = oxshelf_core::references::PageIncludeParser::render_fragment(
            &render_html(&encoded_inc.doc)?,
            1,
            &empty_cache,
            65536,
        )?;
        assert!(enc_inc_needed.is_empty(), "{label}");
    }
    for md_src in ["{{@42}&#125;", "<p>{{@42}&#125;</p>"] {
        let conv = from_markdown(md_src);
        assert!(
            !conv.lossless
                && conv
                    .warnings
                    .iter()
                    .any(|w| w.message().contains("Unsupported include tag")),
            "{md_src}: {:?}",
            conv.warnings
        );
        assert!(!conv.doc.as_json().to_string().contains("\"includeTag\""));
    }

    // Wikilink oracle must verify past the 256-link graph cap so a 257th
    // entity-mutated link (`[[Manual&sol;Guide]]` -> `Manual/Guide`) cannot
    // silently alter its target without warning, while 257 ordinary valid
    // links remain lossless.
    let prefix_256 = "[[Page]] ".repeat(256);
    for (label, conv) in [
        (
            "html 257th mutated",
            from_html(&format!("<p>{prefix_256}[[Manual&sol;Guide]]</p>")),
        ),
        (
            "markdown 257th mutated",
            from_markdown(&format!("{prefix_256}[[Manual&sol;Guide]]")),
        ),
    ] {
        assert!(
            !conv.lossless
                && conv
                    .warnings
                    .iter()
                    .any(|w| w.message().contains("Unsupported wikilink syntax")),
            "{label}: {:?}",
            conv.warnings
        );
    }
    for (label, conv) in [
        (
            "html 257 valid",
            from_html(&format!("<p>{prefix_256}[[Page]]</p>")),
        ),
        (
            "markdown 257 valid",
            from_markdown(&format!("{prefix_256}[[Page]]")),
        ),
    ] {
        assert!(conv.lossless, "{label}: {:?}", conv.warnings);
    }
    let entity_then_real = from_html("<p>&#91;[[Guide]]</p>");
    assert!(entity_then_real.lossless, "{:?}", entity_then_real.warnings);
    assert_eq!(
        entity_then_real.doc.as_json()["content"][0]["content"][0]["text"],
        "["
    );
    assert_eq!(
        entity_then_real.doc.as_json()["content"][0]["content"][1]["type"],
        "wikilink"
    );
    assert_eq!(
        entity_then_real.doc.as_json()["content"][0]["content"][1]["attrs"]["target"],
        "Guide"
    );
    for attr_entity_html in [
        "<p title=\"&lbrack;\">[[Guide]]</p>",
        "<p title=\"&#91\">[[Guide]]</p>",
        "<p>\u{FDD0}[[Guide]]</p>",
    ] {
        let conv = from_html(attr_entity_html);
        assert!(
            conv.doc.as_json().to_string().contains("\"wikilink\""),
            "{attr_entity_html}: {}",
            conv.doc.as_json()
        );
    }
    let literal_marker = from_html("<p>a\u{FDD0}b</p>");
    assert_eq!(
        literal_marker.doc.as_json()["content"][0]["content"][0]["text"],
        "a\u{FDD0}b"
    );

    // Supported inline formatting such as `<strike>` inside list items and task
    // items must stay in a single paragraph without splitting the item.
    for (label, list_html) in [
        ("bullet", "<ul><li>before <strike>old</strike> after</li></ul>"),
        (
            "task",
            "<ul class=\"task-list\"><li><input type=\"checkbox\" checked> before <strike>old</strike> after</li></ul>",
        ),
    ] {
        let conv = from_html(list_html);
        assert!(conv.lossless, "{label}: {:?}", conv.warnings);
        let item_blocks = conv.doc.as_json()["content"][0]["content"][0]["content"]
            .as_array()
            .expect("list item blocks");
        assert_eq!(item_blocks.len(), 1, "{label}: {}", conv.doc.as_json());
        assert_eq!(item_blocks[0]["type"], "paragraph", "{label}");
        let runs = item_blocks[0]["content"].as_array().expect("paragraph inline");
        assert_eq!(runs.len(), 3, "{label}: {runs:?}");
        assert_eq!(runs[0]["text"].as_str().map(str::trim_start), Some("before "));
        assert_eq!(runs[1]["text"], "old");
        assert_eq!(runs[1]["marks"][0]["type"], "strike");
        assert_eq!(runs[2]["text"], " after");
    }

    // Empty lists, empty tables/rows, and tables with invalid span geometry
    // must be skipped or normalized locally with a conversion warning without
    // wiping unrelated sibling paragraphs.
    for (label, html, expected_warning, expected_blocks) in [
        ("empty ul", "<p>Keep me</p><ul></ul>", "Empty HTML list", 1usize),
        ("empty ol", "<p>Keep me</p><ol></ol>", "Empty HTML list", 1),
        (
            "empty task list",
            "<p>Keep me</p><ul class=\"task-list\"></ul>",
            "Empty HTML list",
            1,
        ),
        (
            "empty table",
            "<p>Keep me</p><table></table>",
            "Empty HTML table",
            1,
        ),
        (
            "table with only empty row",
            "<p>Keep me</p><table><tr></tr></table>",
            "Empty HTML table",
            1,
        ),
        (
            "table with empty row and valid row",
            "<p>Keep me</p><table><tr></tr><tr><td>Cell</td></tr></table>",
            "Empty HTML table row",
            2,
        ),
        (
            "clamped rowspan",
            "<p>Keep me</p><table><tr><td rowspan=\"3\">Cell</td></tr></table>",
            "table geometry",
            2,
        ),
        (
            "overlapping spans",
            "<p>Keep me</p><table><tr><td>A</td><td rowspan=\"2\">B</td></tr><tr><td colspan=\"2\">C</td></tr></table>",
            "table geometry",
            1,
        ),
        (
            "too many columns",
            "<p>Keep me</p><table><tr><td colspan=\"64\">A</td><td>B</td></tr></table>",
            "table geometry",
            1,
        ),
        (
            "single cell colspan above 64",
            "<p>Keep me</p><table><tr><td colspan=\"65\">A</td></tr></table>",
            "table geometry",
            1,
        ),
        (
            "signed single cell colspan above 64",
            "<p>Keep me</p><table><tr><td colspan=\"+65\">A</td></tr></table>",
            "table geometry",
            1,
        ),
    ] {
        let conv = from_html(html);
        assert!(!conv.lossless, "{label}: {:?}", conv.warnings);
        assert!(
            conv.warnings
                .iter()
                .any(|w| w.message().contains(expected_warning)),
            "{label}: {:?}",
            conv.warnings
        );
        let blocks = conv.doc.as_json()["content"].as_array().expect("doc content");
        assert_eq!(blocks.len(), expected_blocks, "{label}: {}", conv.doc.as_json());
        assert_eq!(blocks[0]["content"][0]["text"], "Keep me", "{label}");
    }
    let empty_row_span = from_html(
        "<p>Keep me</p><table><tbody><tr><td>A</td><td rowspan=\"2\">B</td></tr><tr></tr><tr><td colspan=\"2\">C</td></tr></tbody></table>",
    );
    assert!(!empty_row_span.lossless, "{:?}", empty_row_span.warnings);
    assert_eq!(
        empty_row_span.doc.as_json()["content"].as_array().map(Vec::len),
        Some(2),
        "{}",
        empty_row_span.doc.as_json()
    );
    let empty_row_plain = render_plain_text(&empty_row_span.doc);
    for expected in ["Keep me", "A", "B", "C"] {
        assert!(empty_row_plain.contains(expected), "{empty_row_plain}");
    }
    let clamped_65 = from_html(
        "<p>Keep me</p><table><tr><td rowspan=\"65\">A</td><td>B</td></tr><tr><td>C</td></tr></table>",
    );
    assert!(!clamped_65.lossless, "{:?}", clamped_65.warnings);
    assert!(
        clamped_65
            .warnings
            .iter()
            .any(|w| w.message().contains("table geometry")),
        "{:?}",
        clamped_65.warnings
    );
    assert_eq!(
        clamped_65.doc.as_json()["content"][1]["content"][0]["content"][0]["attrs"]["rowspan"],
        2,
        "{}",
        clamped_65.doc.as_json()
    );
    let clamped_65_plain = render_plain_text(&clamped_65.doc);
    for expected in ["Keep me", "A", "B", "C"] {
        assert!(clamped_65_plain.contains(expected), "{clamped_65_plain}");
    }
    let plus_colspan = from_html("<table><tr><td colspan=\"+2\">Wide</td></tr></table>");
    assert!(plus_colspan.lossless, "{:?}", plus_colspan.warnings);
    assert_eq!(
        plus_colspan.doc.as_json()["content"][0]["content"][0]["content"][0]["attrs"]["colspan"],
        2,
        "{}",
        plus_colspan.doc.as_json()
    );

    // A literal `[` immediately before a Wikilink must preserve the graph
    // reference in BOTH HTML and Markdown projections and roundtrip cleanly.
    let bracket_before_wiki = validate(&root(vec![
        json!({
            "type": "paragraph",
            "content": [
                {"type": "text", "text": "["},
                {"type": "wikilink", "attrs": {"target": "Guide"}}
            ]
        }),
        json!({
            "type": "blockquote",
            "content": [{
                "type": "paragraph",
                "content": [
                    {"type": "text", "text": "["},
                    {"type": "wikilink", "attrs": {"target": "Guide"}}
                ]
            }]
        }),
    ]))?;
    let bracket_html = render_html(&bracket_before_wiki)?;
    let bracket_md = render_markdown(&bracket_before_wiki)?;
    let html_graph_targets: Vec<String> = oxshelf_core::knowledge_graph::wikilink_spans(&bracket_html, false)
        .into_iter()
        .map(|(_, link)| link.raw_target().to_owned())
        .collect();
    let md_graph_targets: Vec<String> = oxshelf_core::knowledge_graph::wikilink_spans(&bracket_md, true)
        .into_iter()
        .map(|(_, link)| link.raw_target().to_owned())
        .collect();
    assert_eq!(html_graph_targets, vec!["Guide", "Guide"], "{bracket_html}");
    assert_eq!(md_graph_targets, vec!["Guide", "Guide"], "{bracket_md}");
    for (format, reimported) in [
        ("html", from_html(&bracket_html)),
        ("markdown", from_markdown(&bracket_md)),
    ] {
        assert!(reimported.lossless, "{format}: {:?}", reimported.warnings);
        for (label, nodes) in [
            ("paragraph", &reimported.doc.as_json()["content"][0]["content"]),
            (
                "blockquote",
                &reimported.doc.as_json()["content"][1]["content"][0]["content"],
            ),
        ] {
            assert_eq!(nodes[0]["text"], "[", "{format}/{label}: {nodes}");
            assert_eq!(nodes[1]["type"], "wikilink", "{format}/{label}: {nodes}");
            assert_eq!(nodes[1]["attrs"]["target"], "Guide", "{format}/{label}: {nodes}");
        }
    }

    // Derived Markdown and HTML re-import of a paragraph containing BOTH
    // literal `[[Guide]]` and literal `{{@123}}` must never promote either
    // literal sequence into an active wikilink or include.
    let combined_literal = validate(&root(vec![p("[[Guide]] and {{@123}}")]))?;
    let combined_md = render_markdown(&combined_literal)?;
    assert!(oxshelf_core::knowledge_graph::parse_wikilinks(&combined_md).is_empty());
    let reimported_md = from_markdown(&combined_md);
    assert!(reimported_md.lossless, "{:?}", reimported_md.warnings);
    let reimported_md_json = reimported_md.doc.as_json().to_string();
    assert!(
        !reimported_md_json.contains("\"wikilink\"") && !reimported_md_json.contains("\"includeTag\""),
        "{reimported_md_json}"
    );
    assert_eq!(render_plain_text(&reimported_md.doc), "[[Guide]] and {{@123}}");
    let combined_html = render_html(&combined_literal)?;
    let (combined_expanded, combined_needed) =
        oxshelf_core::references::PageIncludeParser::render_fragment(&combined_html, 1, &empty_cache, 65536)?;
    assert!(combined_needed.is_empty(), "{combined_needed:?}");
    let reimported_html = from_html(&combined_expanded);
    assert!(reimported_html.lossless, "{:?}", reimported_html.warnings);
    let reimported_html_json = reimported_html.doc.as_json().to_string();
    assert!(
        !reimported_html_json.contains("\"wikilink\"") && !reimported_html_json.contains("\"includeTag\""),
        "{reimported_html_json}"
    );
    assert_eq!(render_plain_text(&reimported_html.doc), "[[Guide]] and {{@123}}");

    // Escaped include sitting right on the 128 KiB text-node chunk boundary
    // must keep its escape state instead of creating an active IncludeTag.
    let boundary_html = format!("<p>{}\\{{{{@123#section}}}}</p>", "a".repeat(131_071));
    let boundary_conv = from_html(&boundary_html);
    assert!(
        boundary_conv
            .warnings
            .iter()
            .any(|w| w.message().contains("128 KiB")),
        "{:?}",
        boundary_conv.warnings
    );
    assert!(!boundary_conv.doc.as_json().to_string().contains("\"includeTag\""));
    let boundary_rendered = render_html(&boundary_conv.doc)?;
    let (_, boundary_needed) = oxshelf_core::references::PageIncludeParser::render_fragment(
        &boundary_rendered,
        1,
        &empty_cache,
        262_144,
    )?;
    assert!(boundary_needed.is_empty(), "{boundary_needed:?}");

    // Adversarial inputs with thousands of colliding internal escape tags must
    // still select a fresh escape tag in linear time without forging escapes.
    let mut colliding = String::new();
    for k in 1..=2000 {
        colliding.push_str(&format!("ox-md-esc-{k}z "));
    }
    colliding.push_str("\\[[Guide]]");
    let colliding_doc = from_markdown(&colliding);
    assert!(colliding_doc.lossless, "{:?}", colliding_doc.warnings);
    assert!(oxshelf_core::knowledge_graph::parse_wikilinks(&render_markdown(&colliding_doc.doc)?).is_empty());

    // A valid document whose HTML-fallback Markdown expands past 4 MiB must
    // return an error instead of silently persisting an empty Markdown string.
    let chunk = "\\".repeat(100_000);
    let bold_paras: Vec<serde_json::Value> = (0..10)
        .map(|_| {
            json!({
                "type": "paragraph",
                "content": [{"type": "text", "text": chunk, "marks": [{"type": "bold"}]}]
            })
        })
        .collect();
    let big_doc = validate(&root(bold_paras))?;
    assert!(render_html(&big_doc).is_ok());
    assert!(matches!(
        render_markdown(&big_doc),
        Err(DomainError::Invalid(msg)) if msg.contains("Markdown")
    ));

    // Mixed bullet and task lists must report a conversion warning instead of
    // silently adding checkboxes to ordinary bullets.
    let mixed_md = from_markdown("- [x] Done\n- Plain bullet");
    assert!(!mixed_md.lossless);
    assert!(
        mixed_md
            .warnings
            .iter()
            .any(|w| w.message().contains("Mixed bullet and task")),
        "{:?}",
        mixed_md.warnings
    );
    let mixed_html =
        from_html("<ul><li><input type=\"checkbox\" checked> Done</li><li>Plain bullet</li></ul>");
    assert!(!mixed_html.lossless);
    assert!(
        mixed_html
            .warnings
            .iter()
            .any(|w| w.message().contains("Mixed bullet and task")),
        "{:?}",
        mixed_html.warnings
    );
    assert!(from_markdown("- [x] Done\n- [ ] Todo").lossless);
    assert!(from_markdown("- One\n- Two").lossless);
    Ok(())
}

#[test]
fn unsafe_markup_is_escaped_in_renderer_and_source_hash_is_framed() -> Result {
    let doc = validate(&root(vec![
        json!({"type":"mermaid","attrs":{"code":"flowchart TD\n<script>bad</script>"}}),
        p("<img onerror=bad>"),
    ]))?;
    let html = render_html(&doc)?;
    assert!(
        html.contains("class=\"ox-mermaid\"") && html.contains("&lt;script&gt;"),
        "{html}"
    );
    assert!(!html.contains("<script") && !html.contains("<img"), "{html}");
    let link = from_html("<p><a href=\"https://example.test/\" target=\"_blank\">Website</a></p>");
    let html = render_html(&link.doc)?;
    assert!(
        html.contains("target=\"_blank\"") && html.contains("noopener") && html.contains("noreferrer"),
        "{html}"
    );
    assert_ne!(source_hash("ab", "c"), source_hash("a", "bc"));
    assert_eq!(source_hash("a", "bc").len(), 64);
    Ok(())
}

struct Fixture {
    pool: DbPool,
    prefix: TablePrefix,
    repo: Repository,
    admin: UserContext,
}

impl Fixture {
    async fn new(pool: DbPool) -> Result<Self> {
        let prefix = TablePrefix::new("document_authority_matrix1_")?;
        assert_eq!(prefix.as_str().len(), 27);
        schema::migrate_db(&pool, &prefix).await?;
        let repo = Repository::new(pool.clone(), prefix.clone())
            .with_domain_hook(ReferenceUpdater::default())
            .with_domain_hook(SearchIndex);
        let admin = repo.user_context(1).await?;
        Ok(Self {
            pool,
            prefix,
            repo,
            admin,
        })
    }

    fn table(&self, name: &str) -> String {
        self.prefix.quoted_table(self.pool.kind(), name)
    }

    async fn run(&self, sql: String) -> Result {
        self.pool
            .acquire()
            .await?
            .execute(Sql::new(AssertSqlSafe(sql)))
            .await?;
        Ok(())
    }

    async fn scalar(&self, sql: String) -> Result<i64> {
        let row = self
            .pool
            .acquire()
            .await?
            .fetch_optional(Sql::new(AssertSqlSafe(sql)))
            .await?
            .ok_or("missing count")?;
        Ok(row.integer(0)?)
    }

    async fn count(&self, table: &str) -> Result<i64> {
        self.scalar(format!("SELECT COUNT(*) FROM {}", self.table(table)))
            .await
    }

    async fn book(&self) -> Result<u64> {
        Ok(self
            .repo
            .create_book(
                &self.admin,
                &ContainerInput {
                    name: "Document notes",
                    ..Default::default()
                },
            )
            .await?
            .entity
            .key
            .id)
    }

    async fn page(&self, book: u64) -> Result<u64> {
        Ok(self
            .repo
            .create_page(
                &self.admin,
                book,
                None,
                &PageInput {
                    name: Some("Page source"),
                    html: Some("<p id=\"bkmrk-before\">Legacy original</p>"),
                    ..Default::default()
                },
            )
            .await?
            .entity
            .key
            .id)
    }

    async fn wave2_schema(&self) -> Result {
        for table in [
            "oxshelf_revision_docs",
            "oxshelf_draft_generations",
            "oxshelf_page_embeddings",
            "oxshelf_webhook_secrets",
            "oxshelf_webhook_deliveries",
            "oxshelf_mirror_entries",
            "oxshelf_mirrors",
            "oxshelf_watch_digest_events",
        ] {
            self.run(format!("DROP TABLE {}", self.table(table))).await?;
        }
        for column in ["doc", "doc_schema_version", "doc_source_hash", "draft_generation"] {
            self.run(format!(
                "ALTER TABLE {} DROP COLUMN {column}",
                self.table("oxshelf_page_extensions")
            ))
            .await?;
        }
        self.run(format!(
            "DELETE FROM {} WHERE migration IN ('{BATCH}','2026_12_11_000001_create_page_embeddings_table','2026_12_11_000002_add_signed_webhooks_and_digests','2026_12_19_000001_create_markdown_mirror_tables')",
            self.table("oxshelf_migrations")
        ))
        .await?;
        Ok(())
    }
}

async fn workflow(f: &Fixture) -> Result {
    let repo = &f.repo;
    let actor = &f.admin;
    let other = repo
        .create_user(
            actor,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "another-editor@example.test",
                password: None,
                role_ids: &[1],
            },
        )
        .await?;
    let other = repo.user_context(other.id).await?;
    let book = f.book().await?;
    let id = f.page(book).await?;
    let before = repo
        .visible_page(&other, id)
        .await?
        .ok_or("missing published page")?;
    let state = repo.load_page_doc_for_edit(actor, id).await?;
    let original = repo.list_revisions(actor, id).await?[0].id;
    assert!(state.lossless && !state.has_draft);
    assert_eq!(state.draft_generation, 0);
    let own = root(vec![p("private notes {{@123#section}}")]);
    let other_doc = root(vec![p("other editor")]);
    let saved = repo
        .save_page_doc_draft(actor, id, &autosave(own.clone(), state.revision_count, 0)?)
        .await?;
    assert_eq!(saved.draft_generation, 1);
    let saved_other = repo
        .save_page_doc_draft(&other, id, &autosave(other_doc.clone(), state.revision_count, 0)?)
        .await?;
    assert_eq!(saved_other.draft_generation, 2);
    let reader = repo
        .visible_page(&other, id)
        .await?
        .ok_or("draft hid published page")?;
    assert_eq!(
        (reader.html, reader.markdown, reader.revision_count),
        (before.html.clone(), before.markdown, before.revision_count)
    );
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {} WHERE doc IS NOT NULL",
            f.table("oxshelf_page_extensions")
        ))
        .await?,
        0
    );
    assert_eq!(repo.load_page_doc_for_edit(actor, id).await?.doc.as_json(), &own);
    assert_eq!(
        repo.load_page_doc_for_edit(&other, id).await?.doc.as_json(),
        &other_doc
    );
    assert!(matches!(
        repo.save_page_doc_draft(
            actor,
            id,
            &autosave(root(vec![p("late")]), state.revision_count, 0)?
        )
        .await,
        Err(DomainError::DraftGenerationConflict {
            expected: 0,
            actual: 1
        })
    ));
    assert_eq!(
        repo.save_page_doc_draft(actor, id, &autosave(own.clone(), state.revision_count, 1)?)
            .await?
            .draft_generation,
        3
    );
    for generation in [0, 1] {
        let stale_tab = PageDocPublishInput::new(own.clone(), state.revision_count, generation);
        assert!(matches!(
            repo.publish_page_doc(actor, id, &stale_tab).await,
            Err(DomainError::DraftGenerationConflict { expected, actual: 3 }) if expected == generation
        ));
    }
    assert!(repo.discard_page_doc_draft(actor, id, 3).await?);
    let after_discard = repo.load_page_doc_for_edit(actor, id).await?;
    assert!(!after_discard.has_draft);
    assert_eq!(after_discard.draft_generation, 4);
    assert!(!repo.discard_page_doc_draft(actor, id, 4).await?);
    for stale_gen in [0, 3] {
        assert!(matches!(
            repo.discard_page_doc_draft(actor, id, stale_gen).await,
            Err(DomainError::DraftGenerationConflict { expected, actual: 4 }) if expected == stale_gen
        ));
    }
    assert_eq!(
        repo.visible_page(&other, id)
            .await?
            .ok_or("missing reader page")?
            .html,
        before.html
    );
    assert!(repo.load_page_doc_for_edit(&other, id).await?.has_draft);
    assert_eq!(f.count("oxshelf_revision_docs").await?, 1);

    let scene = |version| {
        root(vec![
            json!({"type":"paragraph","content":[
                {"type":"text","text":"Published "},
                {"type":"includeTag","attrs":{"target":"{{@123#section}}"}},
                {"type":"text","text":" "},
                {"type":"wikilink","attrs":{"target":"Missing","label":"Title"}}
            ]}),
            json!({"type":"drawing","attrs":{"kind":"drawio","scene":{"version":version},"src":"/uploads/example.png"}}),
        ])
    };
    let published = repo
        .publish_page_doc(
            actor,
            id,
            &PageDocPublishInput::new(scene(1), before.revision_count, after_discard.draft_generation),
        )
        .await?
        .page;
    assert!(published.html.contains("{{@123#section}}") && published.text.contains("{{@123#section}}"));
    assert_eq!(f.count("oxshelf_wikilinks").await?, 1);
    let old_doc_revision = repo.list_revisions(actor, id).await?[0].id;
    let updated = repo
        .publish_page_doc(
            actor,
            id,
            &PageDocPublishInput::new(scene(2), published.revision_count, after_discard.draft_generation),
        )
        .await?
        .page;
    assert_eq!(updated.html, published.html);
    assert_eq!(updated.markdown, published.markdown);
    assert_eq!(updated.revision_count, published.revision_count + 1);
    assert_eq!(
        repo.load_page_doc_for_edit(actor, id).await?.doc.as_json(),
        &scene(2)
    );
    assert_eq!(f.count("oxshelf_revision_docs").await?, 3);

    let external = repo
        .api_update_page(
            actor,
            id,
            &PageInput {
                html: Some("<p>REST content</p>"),
                ..Default::default()
            },
            None,
            None,
        )
        .await?;
    assert_eq!(external.revision_count, updated.revision_count + 1);
    assert!(matches!(
        repo.publish_page_doc(
            actor,
            id,
            &PageDocPublishInput::new(scene(3), updated.revision_count, 0)
        )
        .await,
        Err(DomainError::RevisionConflict { .. })
    ));
    assert_eq!(
        repo.load_page_doc_for_edit(actor, id).await?.doc.as_json(),
        &root(vec![p("REST content")])
    );
    assert_eq!(f.scalar(format!("SELECT COUNT(*) FROM {} WHERE doc IS NOT NULL OR doc_schema_version IS NOT NULL OR doc_source_hash IS NOT NULL",f.table("oxshelf_page_extensions"))).await?,0);

    let restored = repo.restore_revision(actor, id, old_doc_revision).await?;
    assert_eq!(restored.html, published.html);
    assert_eq!(
        repo.load_page_doc_for_edit(actor, id).await?.doc.as_json(),
        &scene(1)
    );
    assert_eq!(f.count("oxshelf_revision_docs").await?, 4);
    repo.delete_revision(actor, id, old_doc_revision).await?;
    assert_eq!(f.count("oxshelf_revision_docs").await?, 3);
    repo.restore_revision(actor, id, original).await?;
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {} WHERE doc IS NOT NULL",
            f.table("oxshelf_page_extensions")
        ))
        .await?,
        0
    );
    let trash = TrashCan::new(repo);
    let deletion = trash.soft_destroy_page(actor, id).await?;
    trash.destroy_from_deletion(actor, deletion).await?;
    assert_eq!(f.count("oxshelf_revision_docs").await?, 0);
    assert_eq!(f.count("oxshelf_page_extensions").await?, 0);

    let draft = repo.create_draft_page(actor, book, None).await?;
    let id = draft.entity.key.id;
    assert!(matches!(
        repo.load_page_doc_for_edit(&other, id).await,
        Err(DomainError::NotFound)
    ));
    let saved = repo
        .save_page_doc_draft(actor, id, &autosave(own.clone(), draft.revision_count, 0)?)
        .await?;
    assert_eq!(saved.draft_generation, 1);
    assert!(repo.visible_page(&other, id).await?.is_none());
    assert!(
        repo.discard_page_doc_draft(actor, id, saved.draft_generation)
            .await?
    );
    let reopened = repo.load_page_doc_for_edit(actor, id).await?;
    assert!(!reopened.has_draft);
    assert!(reopened.draft_generation > saved.draft_generation);
    for generation in [0, saved.draft_generation] {
        assert!(matches!(
            repo.save_page_doc_draft(
                actor,
                id,
                &autosave(own.clone(), saved.revision_count, generation)?
            )
            .await,
            Err(DomainError::DraftGenerationConflict { .. })
        ));
        assert!(matches!(
            repo.publish_page_doc(
                actor,
                id,
                &PageDocPublishInput::new(own.clone(), saved.revision_count, generation)
            )
            .await,
            Err(DomainError::DraftGenerationConflict { .. })
        ));
    }
    let saved = repo
        .save_page_doc_draft(
            actor,
            id,
            &autosave(own.clone(), reopened.revision_count, reopened.draft_generation)?,
        )
        .await?;
    assert!(saved.draft_generation > reopened.draft_generation);
    let input = PageDocPublishInput::new(own, saved.revision_count, saved.draft_generation);
    let page = repo.publish_page_doc(actor, id, &input).await?.page;
    assert!(!page.draft);
    assert_eq!(page.entity.slug, "new-page");
    assert_eq!(page.revision_count, 1);
    assert!(repo.visible_page(&other, id).await?.is_some());
    source_authority(f, book).await
}

struct RejectPublish;

impl oxshelf_core::hooks::DomainHook for RejectPublish {
    fn on_entity_event<'a>(
        &'a self,
        _: &'a mut oxshelf_core::db::DbConn,
        _: &'a TablePrefix,
        _: oxshelf_core::hooks::EntityEvent<'a>,
    ) -> oxshelf_core::hooks::HookFuture<'a> {
        Box::pin(async { Err(DomainError::Invalid("fixture hook rejected publish")) })
    }
}

async fn source_authority(f: &Fixture, book: u64) -> Result {
    let repo = &f.repo;
    let actor = &f.admin;
    let page = repo
        .create_page(
            actor,
            book,
            None,
            &PageInput {
                name: Some("Rich original"),
                html: Some("<p style=\"color:red\">Preserve me</p>"),
                ..Default::default()
            },
        )
        .await?;
    let id = page.entity.key.id;
    let state = repo.load_page_doc_for_edit(actor, id).await?;
    assert!(!state.lossless && !state.conversion_warnings.is_empty());
    let warnings = state.conversion_warnings.clone();
    let unchanged = repo
        .publish_page_doc(
            actor,
            id,
            &PageDocPublishInput::new(state.doc.as_json().clone(), state.revision_count, 0),
        )
        .await?
        .page;
    assert_eq!(
        (unchanged.revision_count, &unchanged.html),
        (page.revision_count, &page.html)
    );
    assert!(unchanged.html.contains("style="));

    let target = repo
        .create_page(
            actor,
            book,
            None,
            &PageInput {
                name: Some("Target"),
                ..Default::default()
            },
        )
        .await?;
    let scene = json!({
        "elements": [{"id": "scene-node-1", "type": "rectangle", "text": "Keep me across rename"}]
    });
    let link = json!({
        "type": "doc",
        "content": [
            {
                "type": "paragraph",
                "content": [{
                    "type": "text",
                    "text": "Read target",
                    "marks": [{"type": "link", "attrs": {"href": "/books/document-notes/page/target"}}]
                }]
            },
            {
                "type": "drawing",
                "attrs": {
                    "kind": "excalidraw",
                    "src": "/uploads/images/drawings/diagram.png",
                    "alt": "Diagram",
                    "scene": scene
                }
            }
        ]
    });
    let draft = repo
        .save_page_doc_draft(actor, id, &autosave(link.clone(), unchanged.revision_count, 0)?)
        .await?;
    let input = PageDocPublishInput::new(link.clone(), unchanged.revision_count, draft.draft_generation);
    let broken = repo.clone().with_domain_hook(RejectPublish);
    assert!(matches!(
        broken.publish_page_doc(actor, id, &input).await,
        Err(DomainError::Invalid("fixture hook rejected publish"))
    ));
    let state = repo.load_page_doc_for_edit(actor, id).await?;
    assert_eq!(
        (state.revision_count, state.draft_generation, state.doc.as_json()),
        (unchanged.revision_count, draft.draft_generation, &link)
    );
    assert!(state.has_draft && !state.lossless);
    assert_eq!(state.conversion_warnings, warnings);

    let published = repo.publish_page_doc(actor, id, &input).await?.page;
    let state = repo.load_page_doc_for_edit(actor, id).await?;
    assert!(!state.has_draft && state.lossless && state.conversion_warnings.is_empty());
    repo.update_page(
        actor,
        target.entity.key.id,
        &PageInput {
            name: Some("Renamed target"),
            ..Default::default()
        },
    )
    .await?;
    let changed = repo.visible_page(actor, id).await?.ok_or("lost link source")?;
    assert_eq!(changed.revision_count, published.revision_count + 1);
    assert!(changed.html.contains("/page/renamed-target"), "{}", changed.html);
    let table = f.table("oxshelf_page_extensions");
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {table} WHERE page_id={id} AND doc IS NOT NULL"
        ))
        .await?,
        1
    );
    let after_rename = repo.load_page_doc_for_edit(actor, id).await?;
    assert!(after_rename.block_source && after_rename.lossless);
    assert_eq!(
        after_rename.doc.as_json()["content"][0]["content"][0]["marks"][0]["attrs"]["href"],
        "/books/document-notes/page/renamed-target"
    );
    assert_eq!(
        after_rename.doc.as_json()["content"][1]["attrs"]["scene"],
        scene,
        "automatic internal-link rewrite must preserve canonical drawing scene verbatim"
    );

    // Move the target to another book and verify canonical doc + scene survive move too.
    let other_book = repo
        .create_book(
            actor,
            &ContainerInput {
                name: "Moved Target Book",
                ..Default::default()
            },
        )
        .await?;
    repo.move_page(actor, target.entity.key.id, other_book.entity.key.id, None)
        .await?;
    let after_move = repo.load_page_doc_for_edit(actor, id).await?;
    assert!(after_move.block_source && after_move.lossless);
    assert_eq!(
        after_move.doc.as_json()["content"][0]["content"][0]["marks"][0]["attrs"]["href"],
        "/books/moved-target-book/page/renamed-target"
    );
    assert_eq!(
        after_move.doc.as_json()["content"][1]["attrs"]["scene"],
        scene,
        "target move link rewrite must preserve canonical drawing scene verbatim"
    );
    let changed = repo.visible_page(actor, id).await?.ok_or("lost link source")?;

    // Direct external changes, even ones that bypass the repository's hooks,
    // are detected by the stored source hash during an editor read.
    repo.publish_page_doc(
        actor,
        id,
        &PageDocPublishInput::new(
            root(vec![p("Canonical")]),
            changed.revision_count,
            state.draft_generation,
        ),
    )
    .await?;
    let table = f.table("entity_page_data");
    f.run(format!(
        "UPDATE {table} SET html='<p>Out of band</p>',markdown='' WHERE page_id={id}"
    ))
    .await?;
    assert_eq!(
        repo.load_page_doc_for_edit(actor, id).await?.doc.as_json(),
        &root(vec![p("Out of band")])
    );
    Ok(())
}

async fn editor_visibility(f: &Fixture) -> Result {
    let repo = &f.repo;
    let role = repo
        .create_role(
            &f.admin,
            &RoleInput {
                name: "Block test editor",
                permissions: &[
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                ],
                ..Default::default()
            },
        )
        .await?;
    let editor = repo
        .create_user(
            &f.admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "block-editor@example.test",
                password: None,
                role_ids: &[role.id],
            },
        )
        .await?;
    let editor = repo.user_context(editor.id).await?;
    let book = f.book().await?;
    let chapter = repo
        .create_chapter(
            &f.admin,
            book,
            &ContainerInput {
                name: "Chapter",
                ..Default::default()
            },
        )
        .await?;
    let permissions = PermissionsUpdater::new(repo);
    let grant = EntityPermissionRule {
        role_id: role.id,
        view: true,
        update: true,
        create: false,
        delete: false,
    };
    for container in [EntityKey::new(book, EntityType::Book), chapter.entity.key] {
        let in_chapter = container.kind == EntityType::Chapter;
        let page = repo
            .create_page(
                &f.admin,
                book,
                in_chapter.then_some(container.id),
                &PageInput {
                    name: Some("Explicit grant"),
                    ..Default::default()
                },
            )
            .await?;
        let id = page.entity.key.id;
        permissions
            .update_entity_permissions(&f.admin, page.entity.key, &[grant], None)
            .await?;
        let state = repo.load_page_doc_for_edit(&editor, id).await?;
        permissions
            .update_entity_permissions(
                &f.admin,
                container,
                &[EntityPermissionRule { view: false, ..grant }],
                None,
            )
            .await?;

        let doc = root(vec![p("Must not be written")]);
        assert!(matches!(
            repo.load_page_doc_for_edit(&editor, id).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            repo.save_page_doc_draft(&editor, id, &autosave(doc.clone(), state.revision_count, 0)?)
                .await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            repo.publish_page_doc(
                &editor,
                id,
                &PageDocPublishInput::new(doc, state.revision_count, 0)
            )
            .await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            repo.discard_page_doc_draft(&editor, id, 0).await,
            Err(DomainError::NotFound)
        ));
        assert!(!repo.load_page_doc_for_edit(&f.admin, id).await?.has_draft);

        permissions
            .update_entity_permissions(&f.admin, container, &[grant], None)
            .await?;
    }
    Ok(())
}

async fn stale_and_replaced_drafts(f: &Fixture) -> Result {
    let repo = &f.repo;
    let actor = &f.admin;
    let id = f.page(f.book().await?).await?;
    let opened = repo.load_page_doc_for_edit(actor, id).await?;
    let replacement = root(vec![p("Published elsewhere")]);
    let page = repo
        .publish_page_doc(
            actor,
            id,
            &PageDocPublishInput::new(replacement.clone(), opened.revision_count, 0),
        )
        .await?
        .page;
    assert_eq!(page.revision_count, opened.revision_count + 1);
    assert!(matches!(repo.save_page_doc_draft(actor, id,
        &autosave(root(vec![p("Late first save")]), opened.revision_count, 0)?).await,
        Err(DomainError::RevisionConflict { expected, actual, .. })
            if expected == opened.revision_count && actual == page.revision_count));
    assert!(!repo.load_page_doc_for_edit(actor, id).await?.has_draft);

    let first_doc = root(vec![p("First tab")]);
    let first = repo
        .save_page_doc_draft(actor, id, &autosave(first_doc.clone(), page.revision_count, 0)?)
        .await?;
    assert_eq!(first.draft_generation, 1);
    assert!(
        repo.discard_page_doc_draft(actor, id, first.draft_generation)
            .await?
    );
    // A delayed tab that observed no draft (`generation = 0`) must NOT recreate
    // the discarded draft, publish over it, or silently discard again.
    assert!(matches!(
        repo.save_page_doc_draft(actor, id, &autosave(first_doc.clone(), page.revision_count, 0)?)
            .await,
        Err(DomainError::DraftGenerationConflict {
            expected: 0,
            actual: 2
        })
    ));
    assert!(matches!(
        repo.publish_page_doc(
            actor,
            id,
            &PageDocPublishInput::new(first_doc.clone(), page.revision_count, 0),
        )
        .await,
        Err(DomainError::DraftGenerationConflict {
            expected: 0,
            actual: 2
        })
    ));
    assert!(matches!(
        repo.discard_page_doc_draft(actor, id, 0).await,
        Err(DomainError::DraftGenerationConflict {
            expected: 0,
            actual: 2
        })
    ));
    let after_discard = repo.load_page_doc_for_edit(actor, id).await?;
    assert!(!after_discard.has_draft);
    assert_eq!(after_discard.draft_generation, 2);
    assert!(
        !repo
            .discard_page_doc_draft(actor, id, after_discard.draft_generation)
            .await?
    );

    let second_doc = root(vec![p("Replacement draft")]);
    let second = repo
        .save_page_doc_draft(
            actor,
            id,
            &autosave(
                second_doc.clone(),
                page.revision_count,
                after_discard.draft_generation,
            )?,
        )
        .await?;
    assert_eq!(second.draft_generation, first.draft_generation + 2);

    let delayed_save = repo
        .save_page_doc_draft(
            actor,
            id,
            &autosave(first_doc.clone(), page.revision_count, first.draft_generation)?,
        )
        .await;
    let delayed_publish = repo
        .publish_page_doc(
            actor,
            id,
            &PageDocPublishInput::new(first_doc.clone(), page.revision_count, first.draft_generation),
        )
        .await;
    let delayed_discard = repo
        .discard_page_doc_draft(actor, id, first.draft_generation)
        .await;
    assert!(matches!(
        delayed_save,
        Err(DomainError::DraftGenerationConflict {
            expected: 1,
            actual: 3
        })
    ));
    assert!(matches!(
        delayed_publish,
        Err(DomainError::DraftGenerationConflict {
            expected: 1,
            actual: 3
        })
    ));
    assert!(matches!(
        delayed_discard,
        Err(DomainError::DraftGenerationConflict {
            expected: 1,
            actual: 3
        })
    ));
    assert_eq!(
        repo.load_page_doc_for_edit(actor, id).await?.doc.as_json(),
        &second_doc
    );

    // Stale block draft recovery when another actor publishes a newer revision.
    let other_book_id = repo
        .page(id)
        .await?
        .ok_or("missing page")?
        .entity
        .book_id
        .ok_or("missing book")?;
    let coworker_user = repo
        .create_user(
            actor,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "stale-draft-coworker@example.test",
                password: None,
                role_ids: &[1],
            },
        )
        .await?;
    let coworker = repo.user_context(coworker_user.id).await?;
    // Another editor's private generation remains isolated at 0 after actor's save/discard cycle.
    assert_eq!(
        repo.load_page_doc_for_edit(&coworker, id).await?.draft_generation,
        0
    );
    let mut named_draft = autosave(second_doc.clone(), page.revision_count, second.draft_generation)?;
    named_draft.name = Some("Private Block Title".into());
    let third = repo.save_page_doc_draft(actor, id, &named_draft).await?;
    let coworker_doc = root(vec![p("Coworker published version")]);
    let newer = repo
        .publish_page_doc(
            &coworker,
            id,
            &PageDocPublishInput::new(coworker_doc.clone(), page.revision_count, 0),
        )
        .await?
        .page;
    assert_eq!(newer.revision_count, page.revision_count + 1);
    let reopened = repo.load_page_doc_for_edit(actor, id).await?;
    assert_eq!(reopened.doc.as_json(), &coworker_doc);
    assert_eq!(reopened.revision_count, newer.revision_count);
    assert!(reopened.has_draft);
    let stale_block = reopened
        .stale_draft
        .as_ref()
        .ok_or("expected stale block draft recovery state")?;
    assert_eq!(stale_block.title, "Private Block Title");
    assert_eq!(stale_block.doc.as_json(), &second_doc);
    assert_eq!(stale_block.base_revision_count, Some(page.revision_count));
    assert_eq!(stale_block.draft_generation, third.draft_generation);
    for revision in [page.revision_count, newer.revision_count] {
        for generation in [0, stale_block.draft_generation] {
            assert!(matches!(
                repo.save_page_doc_draft(
                    actor,
                    id,
                    &autosave(first_doc.clone(), revision, generation)?
                )
                .await,
                Err(DomainError::StaleDraftConflict {
                    base_revision: Some(base),
                    current_revision,
                    draft_generation,
                }) if base == page.revision_count
                    && current_revision == newer.revision_count
                    && draft_generation == third.draft_generation
            ));
            assert!(matches!(
                repo.publish_page_doc(
                    actor,
                    id,
                    &PageDocPublishInput::new(first_doc.clone(), revision, generation)
                )
                .await,
                Err(DomainError::StaleDraftConflict {
                    current_revision,
                    draft_generation,
                    ..
                }) if current_revision == newer.revision_count
                    && draft_generation == third.draft_generation
            ));
        }
    }
    assert!(
        repo.discard_page_doc_draft(actor, id, stale_block.draft_generation)
            .await?
    );
    let cleared = repo.load_page_doc_for_edit(actor, id).await?;
    assert!(
        !cleared.has_draft
            && cleared.stale_draft.is_none()
            && cleared.draft_generation == stale_block.draft_generation + 1
    );

    // Stale legacy draft recovery (both OxShelf-tracked and pre-Wave-3 sidecarless).
    for drop_sidecar in [false, true] {
        let legacy_page = f.page(other_book_id).await?;
        let base_rev = repo
            .page(legacy_page)
            .await?
            .ok_or("missing page")?
            .revision_count;
        let SavedDraft::Update(legacy_rev) = repo
            .save_draft(
                actor,
                legacy_page,
                &PageInput {
                    name: Some("Stale Legacy Title"),
                    html: Some("<p>Stale legacy draft body</p>"),
                    ..Default::default()
                },
            )
            .await?
        else {
            return Err("expected legacy update draft".into());
        };
        if drop_sidecar {
            let docs = f.table("oxshelf_revision_docs");
            f.run(format!("DELETE FROM {docs} WHERE revision_id={}", legacy_rev.id))
                .await?;
        }
        let _first_intervening = repo
            .update_page(
                &coworker,
                legacy_page,
                &PageInput {
                    html: Some("<p>First intervening coworker edit</p>"),
                    ..Default::default()
                },
            )
            .await?;
        let published_by_other = repo
            .update_page(
                &coworker,
                legacy_page,
                &PageInput {
                    html: Some("<p>Intervening coworker edit</p>"),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(published_by_other.revision_count, base_rev + 2);
        // A delayed legacy autosave from the stale tab must not stamp the
        // existing stale draft with N+2 or invent a base revision when the
        // original sidecar was absent.
        for delayed_body in [
            "<p>Delayed stale legacy body 1</p>",
            "<p>Delayed stale legacy body</p>",
        ] {
            repo.save_draft(
                actor,
                legacy_page,
                &PageInput {
                    name: Some("Stale Legacy Title"),
                    html: Some(delayed_body),
                    ..Default::default()
                },
            )
            .await?;
        }
        let state = repo.load_page_doc_for_edit(actor, legacy_page).await?;
        assert_eq!(state.doc.as_json(), &root(vec![p("Intervening coworker edit")]));
        let stale_legacy = state
            .stale_draft
            .as_ref()
            .ok_or("expected stale legacy draft recovery state")?;
        assert_eq!(stale_legacy.title, "Stale Legacy Title");
        let expected_base = (!drop_sidecar).then_some(base_rev);
        assert_eq!(stale_legacy.base_revision_count, expected_base);
        assert_eq!(
            stale_legacy.doc.as_json(),
            &root(vec![p("Delayed stale legacy body")])
        );
        for rev in [base_rev, state.revision_count] {
            assert!(matches!(
                repo.publish_page_doc(
                    actor,
                    legacy_page,
                    &PageDocPublishInput::new(
                        stale_legacy.doc.as_json().clone(),
                        rev,
                        stale_legacy.draft_generation,
                    )
                )
                .await,
                Err(DomainError::StaleDraftConflict { base_revision, .. })
                    if base_revision == expected_base
            ));
        }
        assert!(
            repo.discard_page_doc_draft(actor, legacy_page, stale_legacy.draft_generation)
                .await?
        );
        let clean = repo.load_page_doc_for_edit(actor, legacy_page).await?;
        assert!(clean.stale_draft.is_none() && !clean.has_draft);
    }

    // A pre-Wave-3 sidecarless draft row reused *after* a newer published
    // version (lower revision ID, strictly later timestamp) must stay current—
    // even if an ownership or metadata change later bumps entities.updated_at
    // without publishing a revision.
    let reused_page = f.page(other_book_id).await?;
    let SavedDraft::Update(reused_rev) = repo
        .save_draft(
            actor,
            reused_page,
            &PageInput {
                name: Some("Reused Current Title"),
                html: Some("<p>Reused current draft body</p>"),
                ..Default::default()
            },
        )
        .await?
    else {
        return Err("expected legacy update draft".into());
    };
    repo.update_page(
        &coworker,
        reused_page,
        &PageInput {
            html: Some("<p>Earlier coworker version</p>"),
            ..Default::default()
        },
    )
    .await?;
    let docs = f.table("oxshelf_revision_docs");
    let revs = f.table("page_revisions");
    let entities = f.table("entities");
    f.run(format!("DELETE FROM {docs} WHERE revision_id={}", reused_rev.id))
        .await?;
    f.run(format!(
        "UPDATE {revs} SET updated_at='2026-01-01 00:00:00' WHERE page_id={reused_page} AND type='version'"
    ))
    .await?;
    f.run(format!(
        "UPDATE {revs} SET updated_at='2026-01-01 00:05:00' WHERE id={}",
        reused_rev.id
    ))
    .await?;
    // Simulate an ownership update that advances entities.updated_at past the
    // draft without creating a new published version snapshot.
    f.run(format!(
        "UPDATE {entities} SET updated_at='2026-01-01 00:10:00' WHERE id={reused_page} AND type='page'"
    ))
    .await?;
    let reused_state = repo.load_page_doc_for_edit(actor, reused_page).await?;
    assert!(reused_state.has_draft && reused_state.stale_draft.is_none());
    assert_eq!(reused_state.title, "Reused Current Title");
    assert_eq!(
        reused_state.doc.as_json(),
        &root(vec![p("Reused current draft body")])
    );
    let saved_after_owner_change = repo
        .save_page_doc_draft(
            actor,
            reused_page,
            &autosave(
                reused_state.doc.as_json().clone(),
                reused_state.revision_count,
                reused_state.draft_generation,
            )?,
        )
        .await?;
    assert!(saved_after_owner_change.draft_generation > reused_state.draft_generation);
    Ok(())
}

async fn legacy_draft_upgrade(f: &Fixture) -> Result {
    let repo = &f.repo;
    let actor = &f.admin;
    let book = f.book().await?;
    for (editor, legacy) in [
        (
            "wysiwyg2024",
            PageInput {
                html: Some("<p style=\"color:red\">Private legacy</p>"),
                ..Default::default()
            },
        ),
        (
            "wysiwyg",
            PageInput {
                html: Some("<p>Private legacy</p>"),
                ..Default::default()
            },
        ),
        (
            "markdown",
            PageInput {
                markdown: Some("Private legacy"),
                ..Default::default()
            },
        ),
    ] {
        let id = f.page(book).await?;
        let opened = repo.load_page_doc_for_edit(actor, id).await?;
        let SavedDraft::Update(revision) = repo
            .save_draft(
                actor,
                id,
                &PageInput {
                    name: Some("Private Legacy Title"),
                    editor: Some(editor),
                    html: legacy.html,
                    markdown: legacy.markdown,
                    ..Default::default()
                },
            )
            .await?
        else {
            return Err("expected a legacy update draft".into());
        };

        let expected = root(vec![p("Private legacy")]);
        let legacy_state = repo.load_page_doc_for_edit(actor, id).await?;
        assert!(legacy_state.has_draft);
        assert!(legacy_state.stale_draft.is_none());
        assert_eq!(legacy_state.title, "Private Legacy Title");
        assert!(legacy_state.draft_generation > u64::from(revision.id));
        assert_eq!(legacy_state.doc.as_json(), &expected);
        if editor == "wysiwyg2024" {
            assert!(!legacy_state.lossless && !legacy_state.conversion_warnings.is_empty());
        }

        // A second legacy autosave updates the same revision row in place and
        // must still advance the shared draft generation to invalidate open block tabs.
        let SavedDraft::Update(second_rev) = repo
            .save_draft(
                actor,
                id,
                &PageInput {
                    name: Some("Private Legacy Title v2"),
                    editor: Some(editor),
                    html: legacy.html,
                    markdown: legacy.markdown,
                    ..Default::default()
                },
            )
            .await?
        else {
            return Err("expected second legacy update draft".into());
        };
        assert_eq!(second_rev.id, revision.id);
        let legacy_v2 = repo.load_page_doc_for_edit(actor, id).await?;
        assert_eq!(legacy_v2.title, "Private Legacy Title v2");
        assert!(legacy_v2.draft_generation > legacy_state.draft_generation);

        let block = root(vec![p("Upgraded private draft")]);
        for stale_gen in [0, legacy_state.draft_generation] {
            let stale = autosave(block.clone(), opened.revision_count, stale_gen)?;
            assert!(matches!(repo.save_page_doc_draft(actor, id, &stale).await,
                Err(DomainError::DraftGenerationConflict { expected, actual })
                    if expected == stale_gen && actual == legacy_v2.draft_generation));
            let stale = PageDocPublishInput::new(block.clone(), opened.revision_count, stale_gen);
            assert!(matches!(repo.publish_page_doc(actor, id, &stale).await,
                Err(DomainError::DraftGenerationConflict { expected, actual })
                    if expected == stale_gen && actual == legacy_v2.draft_generation));
        }
        assert_eq!(
            repo.load_page_doc_for_edit(actor, id).await?.doc.as_json(),
            &expected
        );
        let saved = repo
            .save_page_doc_draft(
                actor,
                id,
                &autosave(
                    block.clone(),
                    legacy_v2.revision_count,
                    legacy_v2.draft_generation,
                )?,
            )
            .await?;
        assert_eq!(saved.draft_generation, legacy_v2.draft_generation + 1);
        let reopened = repo.load_page_doc_for_edit(actor, id).await?;
        assert_eq!(reopened.doc.as_json(), &block);
        assert_eq!(reopened.title, "Private Legacy Title v2");
        if editor == "wysiwyg2024" {
            assert!(!reopened.lossless && !reopened.conversion_warnings.is_empty());
            // A second block autosave must continue preserving both private title and warnings.
            let block2 = root(vec![p("Second block edit")]);
            let saved2 = repo
                .save_page_doc_draft(
                    actor,
                    id,
                    &autosave(block2.clone(), reopened.revision_count, reopened.draft_generation)?,
                )
                .await?;
            let reopened2 = repo.load_page_doc_for_edit(actor, id).await?;
            assert_eq!(reopened2.doc.as_json(), &block2);
            assert_eq!(reopened2.title, "Private Legacy Title v2");
            assert!(!reopened2.lossless && !reopened2.conversion_warnings.is_empty());
            // An unversioned legacy save or discard must refuse to overwrite/delete an
            // active v2-managed draft.
            assert!(matches!(
                repo.save_draft(
                    actor,
                    id,
                    &PageInput {
                        name: Some("Unversioned Overwrite"),
                        ..Default::default()
                    },
                )
                .await,
                Err(DomainError::DraftGenerationConflict { expected: 0, actual })
                    if actual == saved2.draft_generation
            ));
            assert!(matches!(
                repo.destroy_user_draft(actor, id).await,
                Err(DomainError::DraftGenerationConflict { expected: 0, actual })
                    if actual == saved2.draft_generation
            ));
            // A generation-checked title-only legacy save on a published page with an
            // active block draft must preserve the private block doc and its conversion
            // warnings while updating the title and advancing the generation.
            repo.save_draft_checked(
                actor,
                id,
                &PageInput {
                    name: Some("Private Legacy Title v3"),
                    ..Default::default()
                },
                Some(saved2.draft_generation),
            )
            .await?;
            let reopened3 = repo.load_page_doc_for_edit(actor, id).await?;
            assert!(reopened3.draft_generation > saved2.draft_generation);
            assert_eq!(reopened3.title, "Private Legacy Title v3");
            assert_eq!(reopened3.doc.as_json(), &block2);
            assert!(!reopened3.lossless && !reopened3.conversion_warnings.is_empty());
            // A subsequent generation-checked body-only legacy save (name omitted) must
            // preserve the existing private draft title rather than reverting to the
            // published page title.
            repo.save_draft_checked(
                actor,
                id,
                &PageInput {
                    html: Some("<p style=\"color:red\">Body-only legacy update</p>"),
                    ..Default::default()
                },
                Some(reopened3.draft_generation),
            )
            .await?;
            let reopened4 = repo.load_page_doc_for_edit(actor, id).await?;
            assert!(reopened4.draft_generation > reopened3.draft_generation);
            assert_eq!(reopened4.title, "Private Legacy Title v3");
            assert_eq!(reopened4.doc.as_json(), &root(vec![p("Body-only legacy update")]));
            assert!(!reopened4.lossless && !reopened4.conversion_warnings.is_empty());
            let mut publish_input =
                PageDocPublishInput::new(block2, reopened4.revision_count, reopened4.draft_generation);
            publish_input.name = Some(reopened4.title.clone());
            let published = repo.publish_page_doc(actor, id, &publish_input).await?.page;
            assert_eq!(published.entity.name, "Private Legacy Title v3");
            let after_publish = repo.load_page_doc_for_edit(actor, id).await?;
            assert!(after_publish.lossless && after_publish.conversion_warnings.is_empty());
        }
    }

    // Publishing an unrelated edit to a Markdown page with escaped wikilinks
    // and includes must not activate graph links or transclusion.
    let guide = repo
        .create_page(
            actor,
            book,
            None,
            &PageInput {
                name: Some("Guide"),
                markdown: Some("Target secret include body"),
                ..Default::default()
            },
        )
        .await?;
    let guide_id = guide.entity.key.id;
    let escaped_wiki_page = repo
        .create_page(
            actor,
            book,
            None,
            &PageInput {
                name: Some("Escaped Markdown Wikilink"),
                markdown: Some("\\[[Guide]]\n\nOriginal paragraph"),
                ..Default::default()
            },
        )
        .await?;
    assert!(
        repo.visible_wikilinks(actor, escaped_wiki_page.entity.key.id)
            .await?
            .is_empty()
    );
    let loaded_wiki = repo
        .load_page_doc_for_edit(actor, escaped_wiki_page.entity.key.id)
        .await?;
    assert!(loaded_wiki.lossless, "{:?}", loaded_wiki.conversion_warnings);

    let escaped_md = format!("\\[[Guide]] and \\{{{{@{guide_id}}}}}\n\nOriginal paragraph");
    let escaped_page = repo
        .create_page(
            actor,
            book,
            None,
            &PageInput {
                name: Some("Escaped Markdown"),
                markdown: Some(&escaped_md),
                ..Default::default()
            },
        )
        .await?;
    let escaped_id = escaped_page.entity.key.id;
    assert!(repo.visible_wikilinks(actor, escaped_id).await?.is_empty());
    let rendered_legacy = oxshelf_core::references::PageIncludeParser::new(repo, actor)
        .render(&escaped_page)
        .await?;
    assert!(
        rendered_legacy.contains("Target secret include body"),
        "{rendered_legacy}"
    );
    let loaded_escaped = repo.load_page_doc_for_edit(actor, escaped_id).await?;
    assert!(
        !loaded_escaped.lossless
            && loaded_escaped
                .conversion_warnings
                .iter()
                .any(|w| w.message().contains("Unsupported include tag")),
        "{:?}",
        loaded_escaped.conversion_warnings
    );
    let mut edited_doc = loaded_escaped.doc.as_json().clone();
    edited_doc["content"][1]["content"][0]["text"] = json!("Updated paragraph");
    let published_escaped = repo
        .publish_page_doc(
            actor,
            escaped_id,
            &PageDocPublishInput::new(
                edited_doc,
                loaded_escaped.revision_count,
                loaded_escaped.draft_generation,
            ),
        )
        .await?
        .page;
    assert!(repo.visible_wikilinks(actor, escaped_id).await?.is_empty());
    let rendered_with_includes = oxshelf_core::references::PageIncludeParser::new(repo, actor)
        .render(&published_escaped)
        .await?;
    assert!(
        !rendered_with_includes.contains("Target secret include body"),
        "{rendered_with_includes}"
    );

    // Legacy autosave on an unpublished draft page must also advance the shared
    // generation, preserve conversion warnings across block autosaves until
    // publish, and keep title-only legacy saves visible on reopen.
    let initial = repo.create_draft_page(actor, book, None).await?;
    let draft_id = initial.entity.key.id;
    let opened_draft = repo.load_page_doc_for_edit(actor, draft_id).await?;
    repo.save_draft(
        actor,
        draft_id,
        &PageInput {
            html: Some("<p style=\"color:red\">Legacy unpublished edit</p>"),
            ..Default::default()
        },
    )
    .await?;
    let after_legacy = repo.load_page_doc_for_edit(actor, draft_id).await?;
    assert!(after_legacy.draft_generation > opened_draft.draft_generation);
    assert!(!after_legacy.lossless && !after_legacy.conversion_warnings.is_empty());
    assert!(matches!(
        repo.save_page_doc_draft(
            actor,
            draft_id,
            &autosave(
                root(vec![p("Stale block tab")]),
                opened_draft.revision_count,
                opened_draft.draft_generation,
            )?
        )
        .await,
        Err(DomainError::DraftGenerationConflict { expected, actual })
            if expected == opened_draft.draft_generation && actual == after_legacy.draft_generation
    ));
    assert!(matches!(
        repo.publish_page_doc(
            actor,
            draft_id,
            &PageDocPublishInput::new(
                root(vec![p("Stale block tab")]),
                opened_draft.revision_count,
                opened_draft.draft_generation,
            )
        )
        .await,
        Err(DomainError::DraftGenerationConflict { expected, actual })
            if expected == opened_draft.draft_generation && actual == after_legacy.draft_generation
    ));

    // First block autosave on an unpublished legacy page must preserve its
    // conversion warnings until explicit publish.
    let block_unpublished = root(vec![p("Block autosave on unpublished legacy")]);
    let saved_unpublished = repo
        .save_page_doc_draft(
            actor,
            draft_id,
            &autosave(
                block_unpublished.clone(),
                after_legacy.revision_count,
                after_legacy.draft_generation,
            )?,
        )
        .await?;
    let reopened_unpublished = repo.load_page_doc_for_edit(actor, draft_id).await?;
    assert_eq!(reopened_unpublished.doc.as_json(), &block_unpublished);
    assert!(!reopened_unpublished.lossless && !reopened_unpublished.conversion_warnings.is_empty());

    // Unversioned legacy save must refuse to overwrite an unpublished v2 block draft.
    assert!(matches!(
        repo.save_draft(
            actor,
            draft_id,
            &PageInput {
                name: Some("Unversioned Unpublished Overwrite"),
                ..Default::default()
            },
        )
        .await,
        Err(DomainError::DraftGenerationConflict { expected: 0, actual })
            if actual == saved_unpublished.draft_generation
    ));
    // Generation-checked title-only legacy save on an unpublished page with a block
    // autosave must advance the generation and surface the new title on reopen.
    repo.save_draft_checked(
        actor,
        draft_id,
        &PageInput {
            name: Some("Renamed Unpublished Draft"),
            ..Default::default()
        },
        Some(saved_unpublished.draft_generation),
    )
    .await?;
    let after_title_only = repo.load_page_doc_for_edit(actor, draft_id).await?;
    assert!(after_title_only.draft_generation > saved_unpublished.draft_generation);
    assert_eq!(after_title_only.title, "Renamed Unpublished Draft");
    assert_eq!(after_title_only.doc.as_json(), &block_unpublished);
    assert!(!after_title_only.lossless && !after_title_only.conversion_warnings.is_empty());

    // Discarding the block autosave reverts to the untouched unpublished legacy
    // source with its original conversion warnings intact.
    assert!(
        repo.discard_page_doc_draft(actor, draft_id, after_title_only.draft_generation)
            .await?
    );
    let after_discard = repo.load_page_doc_for_edit(actor, draft_id).await?;
    assert!(!after_discard.has_draft);
    assert_eq!(after_discard.title, "Renamed Unpublished Draft");
    assert_eq!(
        after_discard.doc.as_json(),
        &root(vec![p("Legacy unpublished edit")])
    );
    assert!(!after_discard.lossless && !after_discard.conversion_warnings.is_empty());

    // Publishing converts the unpublished page and clears conversion warnings.
    let published_draft = repo
        .publish_page_doc(
            actor,
            draft_id,
            &PageDocPublishInput::new(
                block_unpublished.clone(),
                after_discard.revision_count,
                after_discard.draft_generation,
            ),
        )
        .await?
        .page;
    assert!(!published_draft.draft);
    assert_eq!(published_draft.entity.name, "Renamed Unpublished Draft");
    let after_publish_draft = repo.load_page_doc_for_edit(actor, draft_id).await?;
    assert!(after_publish_draft.lossless && after_publish_draft.conversion_warnings.is_empty());
    Ok(())
}

async fn admin_invalidation(f: &Fixture) -> Result {
    let id = f.page(f.book().await?).await?;
    let opened = f.repo.load_page_doc_for_edit(&f.admin, id).await?;
    let doc = root(vec![p("Canonical")]);
    let saved = f
        .repo
        .save_page_doc_draft(&f.admin, id, &autosave(doc.clone(), opened.revision_count, 0)?)
        .await?;
    let published = f
        .repo
        .publish_page_doc(
            &f.admin,
            id,
            &PageDocPublishInput::new(doc, saved.revision_count, saved.draft_generation),
        )
        .await?
        .page;
    let extensions = f.table("oxshelf_page_extensions");
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {extensions} WHERE page_id={id}
        AND doc IS NOT NULL AND doc_schema_version IS NOT NULL AND doc_source_hash IS NOT NULL"
        ))
        .await?,
        1
    );
    f.pool
        .update_page_as_admin(
            &f.prefix,
            f.admin.id(),
            i64::try_from(id)?,
            published.revision_count,
            &PageContent {
                html: "<p>Storage slice edit</p>",
                markdown: "",
                text: "Storage slice edit",
            },
        )
        .await?;
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {extensions} WHERE page_id={id}
        AND doc IS NULL AND doc_schema_version IS NULL AND doc_source_hash IS NULL
        AND draft_generation={}",
            saved.draft_generation + 1
        ))
        .await?,
        1
    );
    Ok(())
}

async fn install(f: &Fixture) -> Result {
    f.wave2_schema().await?;
    // A restart after a partially applied MySQL-family DDL batch must succeed.
    f.run(format!(
        "ALTER TABLE {} ADD COLUMN doc TEXT NULL",
        f.table("oxshelf_page_extensions")
    ))
    .await?;
    for _ in 0..2 {
        assert_eq!(
            schema::migrate_db(&f.pool, &f.prefix).await?,
            schema::Baseline::Existing
        );
    }
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {} WHERE migration='{BATCH}'",
            f.table("oxshelf_migrations")
        ))
        .await?,
        1
    );
    let extensions = f.table("oxshelf_page_extensions");
    assert_eq!(f.scalar(format!("SELECT COUNT(*) FROM {extensions} WHERE doc IS NULL AND doc_schema_version IS NULL AND doc_source_hash IS NULL")).await?,0);
    assert_eq!(f.count("oxshelf_revision_docs").await?, 0);
    Ok(())
}

async fn transfer(f: &Fixture, source: &Namespace, kind: DbKind, legacy: bool) -> Result {
    let id = f.page(f.book().await?).await?;
    let current = f.repo.load_page_doc_for_edit(&f.admin, id).await?;
    let draft = root(vec![p("Private projection")]);
    if legacy {
        f.wave2_schema().await?;
    } else {
        let doc = root(vec![p("Canonical [[Missing]] {{@77#notes}}")]);
        f.repo
            .publish_page_doc(
                &f.admin,
                id,
                &PageDocPublishInput::new(doc, current.revision_count, 0),
            )
            .await?;
        f.repo
            .save_page_doc_draft(
                &f.admin,
                id,
                &autosave(draft.clone(), current.revision_count + 1, 0)?,
            )
            .await?;
    }
    let target = Namespace::create(kind).await?;
    let result = AssertUnwindSafe(async {
        let from = Some((source.url.as_str(), &f.prefix));
        let to = (target.url.as_str(), &f.prefix);
        let parser = CrossLinkParser::default();
        cutover(
            from,
            to,
            Mode::Copy {
                confirm_offline_source: true,
                verify: true,
            },
            &parser,
        )
        .await?;
        cutover(from, to, Mode::VerifyOnly, &parser).await?;
        let pool = DbPool::connect(target.kind, target.url.as_str(), 2).await?;
        let repo = Repository::new(pool.clone(), f.prefix.clone());
        let actor = repo.user_context(1).await?;
        let state = repo.load_page_doc_for_edit(&actor, id).await?;
        assert_eq!(
            state.doc.as_json(),
            if legacy { current.doc.as_json() } else { &draft }
        );
        assert_eq!(state.draft_generation, if legacy { 0 } else { 1 });
        if legacy {
            // Verify that the additive column is required even if there are no docs.
            let table = f.prefix.quoted_table(kind, "oxshelf_page_extensions");
            pool.acquire()
                .await?
                .execute(Sql::new(AssertSqlSafe(format!(
                    "ALTER TABLE {table} DROP COLUMN draft_generation"
                ))))
                .await?;
            let error = cutover(from, to, Mode::VerifyOnly, &parser)
                .await
                .err()
                .ok_or("missing catalog verification")?;
            assert!(
                error
                    .to_string()
                    .contains("oxshelf_page_extensions.draft_generation"),
                "{error}"
            );
        }
        close(&pool).await;
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })
    .catch_unwind()
    .await;
    let cleaned = target.clean().await;
    result.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleaned
}

async fn media_and_discussion_reauthorization(f: &Fixture) -> Result {
    use oxshelf_core::{
        attachments::{AttachmentDownload, AttachmentService, AttachmentUpload},
        collaboration::{CommentChange, CommentRepo},
        config::OxShelfConfig,
        media::{ImageService, MediaStorage, PageImageKind},
    };
    use std::io::{Seek, Write};

    fn upload() -> Result<AttachmentUpload> {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"private attachment")?;
        file.rewind()?;
        Ok(AttachmentUpload {
            name: "fixture.txt".into(),
            file: tokio::fs::File::from_std(file),
            len: 18,
        })
    }

    fn files(path: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut output = Vec::new();
        for entry in std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .filter_map(std::result::Result::ok)
        {
            let path = entry.path();
            if path.is_dir() {
                output.extend(files(&path));
            } else {
                output.push(path);
            }
        }
        output.sort();
        output
    }

    let book = f.book().await?;
    let first = f.page(book).await?;
    let second = f.page(book).await?;
    let full = [
        Permission::BookViewAll,
        Permission::PageViewAll,
        Permission::PageCreateAll,
        Permission::PageUpdateAll,
        Permission::PageDeleteAll,
        Permission::CommentCreateAll,
        Permission::CommentUpdateAll,
        Permission::CommentDeleteAll,
        Permission::AttachmentCreateAll,
        Permission::AttachmentUpdateAll,
        Permission::AttachmentDeleteAll,
        Permission::ImageCreateAll,
        Permission::ImageUpdateAll,
        Permission::ImageDeleteAll,
    ];
    let role_input = RoleInput {
        name: "Revision editor",
        permissions: &full,
        ..Default::default()
    };
    let role = f.repo.create_role(&f.admin, &role_input).await?;
    let user = f
        .repo
        .create_user(
            &f.admin,
            &UserInput {
                name: "Fixture Editor",
                email: "editor@example.test",
                password: Some("fixture-only password"),
                role_ids: &[role.id],
            },
        )
        .await?;
    let stale = f.repo.user_context(user.id).await?;
    let dir = tempfile::tempdir()?;
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("STORAGE_TYPE", "local_secure")])?;
    let disks = MediaStorage::new(&config, dir.path())?;
    let attachments = AttachmentService::new(&f.repo, &disks).for_page_manager();
    let comments = CommentRepo::new(&f.repo);
    let images = ImageService::new(&f.repo, &disks).for_page_manager();

    let comment = comments
        .create(&stale, first, "<p>Original comment</p>", None, "")
        .await?;
    let attached = attachments.upload(&stale, first, upload()?).await?;
    let draft = f.repo.create_draft_page(&stale, book, None).await?;
    let png = laravel_rust_image::Image::create(32, 32)?.to_png()?.into_bytes();
    let image = images
        .create(&stale, PageImageKind::Gallery, first, "original.png", png)
        .await?;
    let before_files = files(dir.path());
    assert!(!before_files.is_empty());

    // Establish a real move after selection, then deny PageUpdate on the destination
    // while leaving both its visibility and the attachment delete grant intact.
    assert_eq!(
        attachments.get_for_page(&stale, first, attached.id).await?.id,
        attached.id
    );
    attachments
        .api_update(&f.admin, attached.id, Some(second), None, None, None)
        .await?;
    PermissionsUpdater::new(&f.repo)
        .update_entity_permissions(
            &f.admin,
            EntityKey::new(second, EntityType::Page),
            &[EntityPermissionRule {
                role_id: role.id,
                view: true,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;
    assert!(matches!(
        attachments.delete_for_page(&stale, first, attached.id).await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        attachments
            .update_for_page(&stale, first, attached.id, "moved", None)
            .await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        attachments.delete_for_page(&stale, second, attached.id).await,
        Err(DomainError::Forbidden)
    ));
    let AttachmentDownload::File { mut object, .. } = attachments.download(&stale, attached.id).await? else {
        return Err("moved file missing".into());
    };
    let bytes = object.prefix(18).await?;
    assert_eq!(bytes, b"private attachment");
    attachments
        .api_update(&f.admin, attached.id, Some(first), None, None, None)
        .await?;

    let read = [
        Permission::BookViewAll,
        Permission::PageViewAll,
        Permission::PageCreateAll,
        Permission::PageUpdateAll,
    ];
    f.repo
        .update_role(
            &f.admin,
            role.id,
            &RoleInput {
                permissions: &read,
                ..role_input
            },
        )
        .await?;
    for result in [
        comments
            .create(&stale, first, "<p>Rejected</p>", None, "")
            .await
            .map(|_| ()),
        comments
            .change(&stale, comment.id, CommentChange::Edit("Rejected"))
            .await
            .map(|_| ()),
        comments
            .change_for_page(&stale, first, comment.id, CommentChange::Archive(true))
            .await,
        comments
            .change(&stale, comment.id, CommentChange::Delete)
            .await
            .map(|_| ()),
        attachments.upload(&stale, first, upload()?).await.map(|_| ()),
        attachments
            .link(&stale, first, "Rejected", "https://example.test/")
            .await
            .map(|_| ()),
        attachments
            .api_create(&stale, first, "Rejected", None, Some(upload()?))
            .await
            .map(|_| ()),
        attachments
            .update_for_page(&stale, first, attached.id, "Rejected", None)
            .await
            .map(|_| ()),
        attachments
            .replace(&stale, attached.id, upload()?)
            .await
            .map(|_| ()),
        attachments
            .api_update(&stale, attached.id, None, Some("Rejected"), None, Some(upload()?))
            .await
            .map(|_| ()),
        attachments.sort(&stale, first, &[attached.id]).await,
        attachments.delete(&stale, attached.id).await,
        attachments.api_delete(&stale, attached.id).await,
        TrashCan::new(&f.repo)
            .discard_unpublished(&stale, draft.entity.key.id, 0)
            .await
            .map(|_| ()),
        images.rename(&stale, image.id, "Rejected").await.map(|_| ()),
        images.delete(&stale, image.id).await,
    ] {
        assert!(matches!(&result, Err(DomainError::Forbidden)), "{result:?}");
    }
    assert_eq!(files(dir.path()), before_files);
    assert_eq!(f.count("attachments").await?, 1);
    assert_eq!(f.count("comments").await?, 1);
    assert_eq!(f.count("images").await?, 1);
    assert_eq!(f.count("deletions").await?, 0);
    let unchanged = comments.get_for_page(&stale, first, comment.id).await?;
    assert_eq!(unchanged.safe_html, comment.safe_html);
    assert!(!unchanged.archived);
    assert_eq!(
        attachments.get_for_page(&stale, first, attached.id).await?.name,
        "fixture.txt"
    );
    assert_eq!(images.details(&stale, image.id).await?.name, image.name);
    Ok(())
}

#[derive(Clone, Copy)]
enum Case {
    RevokedMutations,
    Workflow,
    Visibility,
    DraftConflicts,
    LegacyDraft,
    AdminInvalidation,
    Upgrade,
    Cutover { target: DbKind, legacy: bool },
}

async fn run(kind: DbKind, case: Case) -> Result {
    let source = Namespace::create(kind).await?;
    let pool = DbPool::connect(kind, source.url.as_str(), 4).await?;
    let result = AssertUnwindSafe(async {
        let fixture = Fixture::new(pool.clone()).await?;
        match case {
            Case::RevokedMutations => media_and_discussion_reauthorization(&fixture).await,
            Case::Workflow => workflow(&fixture).await,
            Case::Visibility => editor_visibility(&fixture).await,
            Case::DraftConflicts => stale_and_replaced_drafts(&fixture).await,
            Case::LegacyDraft => legacy_draft_upgrade(&fixture).await,
            Case::AdminInvalidation => admin_invalidation(&fixture).await,
            Case::Upgrade => install(&fixture).await,
            Case::Cutover { target, legacy } => transfer(&fixture, &source, target, legacy).await,
        }
    })
    .catch_unwind()
    .await;
    close(&pool).await;
    let cleaned = source.clean().await;
    result.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleaned
}

macro_rules! matrix {
    ($(#[$attr:meta])* $module:ident, $kind:ident => $target:ident) => {
        mod $module {
            use super::*;

            $(#[$attr])*
            #[tokio::test]
            async fn reload_mutation_permissions_and_scope_moved_attachments() -> Result {
                run(DbKind::$kind,Case::RevokedMutations).await
            }

            $(#[$attr])*
            #[tokio::test]
            async fn draft_publish_restore_and_delete() -> Result {
                run(DbKind::$kind,Case::Workflow).await
            }

            $(#[$attr])*
            #[tokio::test]
            async fn full_container_visibility() -> Result {
                run(DbKind::$kind,Case::Visibility).await
            }

            $(#[$attr])*
            #[tokio::test]
            async fn stale_revision_and_replaced_draft_are_conflicts() -> Result {
                run(DbKind::$kind,Case::DraftConflicts).await
            }

            $(#[$attr])*
            #[tokio::test]
            async fn legacy_autosave_is_preserved_and_upgraded() -> Result {
                run(DbKind::$kind,Case::LegacyDraft).await
            }

            $(#[$attr])*
            #[tokio::test]
            async fn admin_storage_write_invalidates_canonical_doc() -> Result {
                run(DbKind::$kind,Case::AdminInvalidation).await
            }

            $(#[$attr])*
            #[tokio::test]
            async fn additive_upgrade_and_restart() -> Result {
                run(DbKind::$kind,Case::Upgrade).await
            }

            $(#[$attr])*
            #[tokio::test]
            async fn wave2_cutover_and_verify_empty() -> Result {
                run(DbKind::$kind,Case::Cutover { target: DbKind::$target, legacy:true }).await
            }

            $(#[$attr])*
            #[tokio::test]
            async fn document_cutover() -> Result {
                run(DbKind::$kind,Case::Cutover { target: DbKind::$target, legacy:false }).await
            }
        }
    };
}

matrix!(sqlite, Sqlite => Sqlite);
matrix!(#[ignore = "requires TEST_MYSQL_URL"] mysql, MySql => Sqlite);
matrix!(#[ignore = "requires TEST_MARIADB_URL"] mariadb, MariaDb => Sqlite);
matrix!(#[ignore = "requires TEST_POSTGRES_URL"] postgres, Postgres => Sqlite);

#[tokio::test]
#[ignore = "requires TEST_MYSQL_URL"]
async fn sqlite_to_mysql_docs() -> Result {
    run(
        DbKind::Sqlite,
        Case::Cutover {
            target: DbKind::MySql,
            legacy: false,
        },
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_MARIADB_URL"]
async fn sqlite_to_mariadb_docs() -> Result {
    run(
        DbKind::Sqlite,
        Case::Cutover {
            target: DbKind::MariaDb,
            legacy: false,
        },
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_POSTGRES_URL"]
async fn sqlite_to_postgres_docs() -> Result {
    run(
        DbKind::Sqlite,
        Case::Cutover {
            target: DbKind::Postgres,
            legacy: false,
        },
    )
    .await
}
