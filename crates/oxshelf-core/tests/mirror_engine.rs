//! End-to-end planning from a folder of Markdown files.

#![cfg(unix)]

use oxshelf_core::knowledge_graph::WorkflowStatus;
use oxshelf_core::mirror::{
    hierarchy::{Kind, build},
    plan::{self, Action, Desired, Live},
    render::{BaseUrls, LinkKind},
    scan::scan,
};
use std::path::Path;

#[test]
fn plans_the_fixture_tree_with_symbolic_links() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mirror/basic");
    let index = scan(&root)?;
    let tree = build(&index, "id")?;
    let bases = BaseUrls::new(
        Some("https://files.example.test/docs/"),
        Some("https://images.example.test/docs/"),
    )?;
    let live = Live {
        book: 12,
        entities: vec![],
    };
    let plan = plan::build(
        Desired::new(&index, &tree, &bases),
        &live,
        false,
        |kind, id, _| {
            let path = if kind == Kind::Chapter { "chapters" } else { "link" };
            format!("https://wiki.example.test/mount/{path}/{id}")
        },
    )?;
    assert!(plan.removals.is_empty());
    assert!(plan.entries.iter().all(|entry| entry.action == Action::Create));

    let landing = &plan.entries[tree.targets[""]];
    let guide = &plan.entries[tree.targets["guide"]];
    let chapter = &plan.entries[tree.items[tree.targets["guide"]].chapter.ok_or("guide chapter")?];
    let index_page = &plan.entries[tree.targets["guide/setup"]];
    let deep = &plan.entries[tree.targets["guide/setup/platforms"]];
    let last = &plan.entries[tree.targets["guide/setup/platforms/advanced"]];
    for (path, status) in [
        ("README.md", Some(WorkflowStatus::Verified)),
        ("guide/README.md", Some(WorkflowStatus::Verified)),
        ("guide/setup/platforms/ReadMe.MD", Some(WorkflowStatus::Outdated)),
        (
            "guide/setup/platforms/advanced/README.md",
            Some(WorkflowStatus::Draft),
        ),
        ("guide/setup/2-setup.md", None),
        ("appendix/1-example.md", Some(WorkflowStatus::Verified)),
        ("appendix/2-example.md", Some(WorkflowStatus::InReview)),
        ("appendix/3-example.md", Some(WorkflowStatus::InReview)),
        ("appendix/4-example.md", Some(WorkflowStatus::InReview)),
        ("appendix/5-example.md", Some(WorkflowStatus::InReview)),
        ("appendix/6-example.md", Some(WorkflowStatus::Outdated)),
        ("appendix/7-example.md", Some(WorkflowStatus::Outdated)),
        ("appendix/8-example.md", Some(WorkflowStatus::Draft)),
    ] {
        assert_eq!(plan.entries[tree.targets[path]].fields.status, status, "{path}");
    }
    assert_eq!(landing.fields.name, "Field Manual");
    assert_eq!(chapter.fields.name, "Getting Started");
    assert_eq!(chapter.fields.description, "Start with a short setup.");
    assert_eq!(index_page.fields.name, "setup");
    assert_eq!(deep.fields.name, "Platforms");
    assert_eq!(last.fields.name, "Advanced");
    assert_eq!(index_page.fields.placement.chapter, Some(chapter.entity));
    assert_eq!(deep.fields.placement.parent, Some(index_page.entity));
    assert_eq!(last.fields.placement.parent, Some(deep.entity));
    assert!(index_page.fields.html.contains(&format!("/link/{}", deep.entity)));
    assert!(index_page.fields.html.contains("/docs/guide/setup/notes.txt"));
    assert_eq!(
        landing.fields.front_matter["checked"],
        "2026-03-05T00:00:00+00:00"
    );
    assert_eq!(
        landing.fields.source_url.as_deref(),
        Some("https://files.example.test/docs/README.md")
    );

    let html = &landing.fields.html;
    assert!(html.contains("<span id=\"field-manual\"></span>"), "{html}");
    assert!(
        html.contains(&format!("/mount/link/{}#h-.c3.bcber-uns", guide.entity)),
        "{html}"
    );
    assert!(
        html.contains(&format!(
            "/mount/chapters/{}",
            plan.entries[tree.targets["appendix"]].entity
        )),
        "{html}"
    );
    assert!(
        html.contains("https://images.example.test/docs/assets/diagram.png?v=2#sprite"),
        "{html}"
    );
    assert!(
        html.contains("https://files.example.test/shared/notice.txt"),
        "{html}"
    );
    assert!(
        html.contains("https://files.example.test/docs/assets/Guide%20Notes.txt?raw=1#top"),
        "{html}"
    );
    assert!(!html.contains("<img src=\"guide/"), "{html}");
    assert!(
        guide
            .fields
            .html
            .contains(&format!("/link/{}#field-manual", landing.entity))
    );
    assert_eq!(guide.fields.html.matches("class=\"language-mermaid\"").count(), 7);

    let issues: Vec<_> = plan
        .report
        .unresolved
        .iter()
        .map(|issue| (issue.link.as_str(), issue.kind))
        .collect();
    for issue in [
        ("#absent", LinkKind::Anchor),
        ("guide/README.md#absent", LinkKind::Anchor),
        ("/shared.md", LinkKind::RootRelative),
        ("?sort=1", LinkKind::Invalid),
        ("assets%2Fdiagram.png", LinkKind::Invalid),
        ("assets%5Cdiagram.png", LinkKind::Invalid),
        ("assets/%00.png", LinkKind::Invalid),
        ("missing.md", LinkKind::Missing),
        (".hidden.md", LinkKind::Skipped),
        ("guide/README.md", LinkKind::Unmirrored),
        ("appendix#section", LinkKind::Anchor),
    ] {
        assert!(issues.contains(&issue), "{issues:?}");
    }
    assert_eq!(issues.len(), 11, "{issues:?}");
    assert_eq!(plan.report.warnings.len(), 3);
    let json = serde_json::to_value(&plan.report)?;
    assert_eq!(json["unresolved"].as_array().map(Vec::len), Some(11));
    assert!(plan.report.to_string().contains("Unresolved links: 11"));

    let no_base = plan::build(
        Desired::new(&index, &tree, &BaseUrls::default()),
        &live,
        false,
        |_, id, _| format!("/link/{id}"),
    )?;
    assert!(
        no_base
            .report
            .unresolved
            .iter()
            .any(|issue| issue.kind == LinkKind::Outside)
    );
    assert!(
        no_base
            .report
            .unresolved
            .iter()
            .any(|issue| issue.kind == LinkKind::Unmirrored)
    );
    Ok(())
}

#[test]
fn renders_a_markdown_table_only_within_the_sanitizer_limit() -> Result<(), Box<dyn std::error::Error>> {
    use oxshelf_core::mirror::{
        render::{LinkReport, RenderError, prepare, rewrite},
        scan::FolderIndex,
    };

    let headers = format!("|{}\n|{}\n", " Item |".repeat(10), " ---: |".repeat(10));
    let row = format!(
        "|{}\n",
        " [Guide](https://example.test/guide) `stock` |".repeat(10)
    );
    let render = |rows| {
        let markdown = format!("{headers}{}", row.repeat(rows));
        let page = prepare("inventory.md", &markdown, None)?;
        rewrite(
            "inventory.md",
            "",
            &page,
            &FolderIndex::default(),
            &BaseUrls::default(),
            |_| None,
            &mut LinkReport::default(),
        )
    };
    let html = render(300)?;
    let doc = dom_query::Document::fragment(html.as_str());
    assert_eq!(doc.select("tbody > tr").length(), 300);
    assert_eq!(doc.select("td > a[href]").length(), 3_000);
    assert_eq!(doc.select("td > code").length(), 3_000);
    assert!(matches!(render(2_200), Err(RenderError::TooLarge { path, .. }) if path == "inventory.md"));
    Ok(())
}
