//! Published editor conversion and cross-feature tests against BookStack's schema.

mod common;

use common::{Result, live};
use laravel_rust_image::Image;
use oxshelf_core::{
    DomainError,
    collaboration::{Tag, TagRepo},
    config::OxShelfConfig,
    editors::Editor,
    entities::ContainerInput,
    markdown::{html_to_markdown, markdown_to_html},
    media::{ImageService, MediaStorage, PageImageKind},
    permissions::{EntityPermissionRule, PermissionsUpdater},
    references::{PageIncludeParser, ReferenceStore, ReferenceUpdater},
    revisions::{PageInput, revision_diff},
    search::{SearchIndex, SearchOptions, SearchRunner, SearchScope},
    sorting::{BookSorter, SortItem},
};
use sqlx::AssertSqlSafe;

fn container(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        ..Default::default()
    }
}

#[test]
fn markdown_extensions_and_purification() -> Result {
    let source = "~~obsolete~~\n\n- [x] first\n- later [ ] literal\n  - [ ] nested\n\n- ordinary first paragraph\n\n  [ ] second paragraph\n\n| X | Y |\n| - | - |\n| 1 | 2 |\n\n<p class=\"callout info\" onclick=\"unsafe()\">Notice</p>\n\n<a href=\"javascript:bad()\">unsafe URL</a>\n\n<input type=\"text\" value=\"discard me\">";
    let html = markdown_to_html(source)?;
    assert!(html.contains("<s>obsolete</s>"), "{html}");
    assert_eq!(html.matches("class=\"task-list-item\"").count(), 2, "{html}");
    assert!(!html.contains("<li class=\"task-list-item\">later"), "{html}");
    assert_eq!(html.matches("disabled=\"disabled\"").count(), 2, "{html}");
    assert!(html.contains("checked=\"checked\""), "{html}");
    assert!(html.contains("<table>") && html.contains("<td>2</td>"), "{html}");
    assert!(html.contains("class=\"callout info\""), "{html}");
    assert!(
        !html.contains("onclick") && !html.contains("javascript:") && !html.contains("discard me"),
        "{html}"
    );
    Ok(())
}

#[test]
fn html_converters_match_the_bookstack_environment() -> Result {
    let code = html_to_markdown(
        "<h2>Heading</h2>\r\n<pre id='keep-out'><code class='language-rust'>a\r\nb</code></pre>",
    )?;
    assert_eq!(code, "## Heading\n\n```rust\na\nb\n```");
    let diagram = html_to_markdown(
        r#"<div drawio-diagram='44&quot;&lt;x&gt;&amp;'><img src='/wiki/uploads/hi.png?a=1&amp;b=2' alt='Diagram &quot;A&quot; &amp; B'></div>"#,
    )?;
    assert_eq!(
        diagram,
        r#"<div drawio-diagram="44&quot;&lt;x&gt;&amp;"><img src="/wiki/uploads/hi.png?a=1&amp;b=2" alt="Diagram &quot;A&quot; &amp; B"/></div>"#
    );
    let html = markdown_to_html(&diagram)?;
    assert!(html.contains("drawio-diagram=\"44&quot;"), "{html}");
    assert!(html.contains("alt=\"Diagram &quot;A&quot; &amp; B\""), "{html}");
    let invalid =
        html_to_markdown(r#"<div drawio-diagram="1"><img src="javasc&#x72;ipt:bad()" alt="Diagram"></div>"#)?;
    assert!(!invalid.contains("javascript:"));
    let other = html_to_markdown(
        r#"<p class='callout &quot;note&quot;'>Be <strong>safe</strong>.</p><ul><li><input type='CHECKBOX' checked='checked'> Done</li><li><input type='checkbox'> Pending</li></ul><details><summary>More &amp; more</summary><p>Body</p></details><iframe src='https://example.test/embed'></iframe><p>After</p>"#,
    )?;
    assert!(
        other.contains("<p class=\"callout &quot;note&quot;\">Be **safe**.</p>"),
        "{other}"
    );
    assert!(other.contains("[x]") && other.contains("[ ]"), "{other}");
    // Raw HTML contexts retain the escaped ampersand.
    assert!(
        other.contains("<summary>More &amp; more</summary>\n\n"),
        "{other}"
    );
    assert_eq!(
        html_to_markdown("<summary>More &amp; more</summary><p>After</p>")?,
        "<summary>More &amp; more</summary>\n\nAfter"
    );
    assert!(
        other.contains("<iframe src=\"https://example.test/embed\"") && other.ends_with("After"),
        "{other}"
    );
    Ok(())
}

#[test]
fn editor_switch_modes_and_drawio_config_fail_closed() -> Result {
    let html = "<h2>Keep me</h2>";
    assert_eq!(Editor::resolve("", "", None), Editor::TinyMce);
    assert_eq!(
        Editor::resolve("unknown", "wysiwyg2024", Some("invalid")),
        Editor::Lexical
    );
    assert_eq!(
        Editor::Markdown
            .content(html.into(), String::new(), Some("markdown-clean"))?
            .1,
        "## Keep me"
    );
    assert_eq!(
        Editor::Markdown.content(html.into(), String::new(), Some("markdown-stable"))?,
        (html.into(), String::new())
    );
    assert!(
        Editor::Lexical
            .content(html.into(), "~~source~~".into(), None)?
            .0
            .contains("<s>source</s>")
    );
    assert!(
        OxShelfConfig::from_pairs([("DISABLE_EXTERNAL_SERVICES", "true")])?
            .drawio()
            .is_none()
    );
    assert_eq!(
        OxShelfConfig::from_pairs([("DISABLE_EXTERNAL_SERVICES", "true"), ("DRAWIO", "true")])?
            .drawio()
            .and_then(url::Url::host_str),
        Some("embed.diagrams.net")
    );
    for input in [
        "javascript:x",
        "data:text/html,x",
        "file:///tmp",
        "//example.test",
        "https:///example.test",
        "https://user@example.test",
        "https://example.test/\n",
    ] {
        assert!(OxShelfConfig::from_pairs([("DRAWIO", input)]).is_err(), "{input}");
    }
    let diff = revision_diff(
        "<p>Some old text.</p>",
        "<p>Some <script>alert(1)</script> text.</p>",
    );
    assert!(
        diff.contains("<del class=\"diffdel\">old </del>") && diff.contains("&lt;script&gt;"),
        "{diff}"
    );
    assert!(!diff.contains("<script>"), "{diff}");
    Ok(())
}

#[tokio::test]
async fn tag_sort_and_media_hooks_agree_with_editor_output() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([
            ("APP_URL", "https://example.test/wiki"),
            ("STORAGE_TYPE", "local_secure_restricted"),
        ])?;
        let repo = f.repo.clone().with_domain_hook(SearchIndex).with_domain_hook(ReferenceUpdater::from_config(&config));
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let source = repo.create_book(&admin, &container("Source")).await?.entity;
        let dest = repo.create_book(&admin, &container("Destination")).await?.entity;
        let page = repo.create_page(&admin, source.key.id, None, &PageInput {name:Some("Diagram"), ..Default::default()}).await?;
        let tags = TagRepo::new(&repo);
        let runner = SearchRunner::new(&repo, &admin);
        let opts = SearchOptions::parse("quasarlabel", true);
        let term_table = f.table("search_terms");
        let index_query = format!("SELECT COUNT(*) FROM {term_table} WHERE entity_id=? AND entity_type='page' AND term='quasarlabel'");
        tags.replace(&admin, page.entity.key, &[Tag {name:"quasarlabel".into(), value:"metadata".into()}]).await?;
        let indexed: i64 = sqlx::query_scalar(AssertSqlSafe(index_query.as_str())).bind(page.entity.key.id).fetch_one(&f.pool).await?;
        assert_eq!(indexed, 1);
        assert_eq!(runner.run(&opts, SearchScope::All, 1, 10).await?.total, 1);
        tags.replace(&admin, page.entity.key, &[]).await?;
        let indexed: i64 = sqlx::query_scalar(AssertSqlSafe(index_query.as_str())).bind(page.entity.key.id).fetch_one(&f.pool).await?;
        assert_eq!(indexed, 0);
        assert_eq!(runner.run(&opts, SearchScope::All, 1, 10).await?.total, 0);

        let dir = tempfile::tempdir()?;
        let disks = MediaStorage::new(&config, dir.path())?;
        let images = ImageService::new(&repo, &disks);
        let png = Image::create(32, 24)?.to_png()?.into_bytes();
        let gallery = images.create(&admin, PageImageKind::Gallery, page.entity.key.id, "diagram-photo.png", png.clone()).await?;
        let drawio = images.create(&admin, PageImageKind::Drawio, page.entity.key.id, "wiring.png", png).await?;
        let content = format!(r#"<p><img src="{}" alt="Restricted"></p><p class="callout">Notice</p><div drawio-diagram="{}"><img src="{}" alt="Diagram"></div>"#, gallery.url, drawio.id, drawio.url);
        let page = repo.update_page(&admin, page.entity.key.id, &PageInput {html:Some(&content), ..Default::default()}).await?;
        let (_, md) = Editor::Markdown.content(page.html.clone(), page.markdown, Some("markdown-clean"))?;
        let (html, _) = Editor::Lexical.content(String::new(), md.clone(), Some("wysiwyg2024"))?;
        for output in [&md, &html] {
            assert!(output.contains("drawio-diagram=") && output.contains(&gallery.url) && output.contains(&drawio.url), "{output}");
        }
        assert_eq!(html.matches("<img ").count(), 2, "{html}");
        let page = repo.update_page(&admin, page.entity.key.id, &PageInput {markdown:Some(&md), ..Default::default()}).await?;
        PermissionsUpdater::new(&repo).update_entity_permissions(&admin, page.entity.key, &[EntityPermissionRule {role_id:4, ..Default::default()}], None).await?;
        let link = "/wiki/books/source/page/diagram";
        let from_html = format!(r#"<p><a href="{link}">HTML</a></p>"#);
        let from_md = format!("[Markdown]({link})\n\n{{{{@{}}}}}", page.entity.key.id);
        let a = repo.create_page(&admin, source.key.id, None, &PageInput {name:Some("HTML link"), html:Some(&from_html), ..Default::default()}).await?;
        let b = repo.create_page(&admin, source.key.id, None, &PageInput {name:Some("Markdown link"), markdown:Some(&from_md), ..Default::default()}).await?;
        assert_eq!(ReferenceStore::new(&repo).incoming_count(&admin, page.entity.key).await?, 2);
        BookSorter::new(&repo).update(&admin, source.key.id, &[SortItem {key:page.entity.key,book:dest.key.id,chapter:None,position:0}], None).await?;
        let a = repo.visible_page(&admin, a.entity.key.id).await?.ok_or("missing HTML link page")?;
        let b = repo.visible_page(&admin, b.entity.key.id).await?.ok_or("missing Markdown link page")?;
        let new_path = "/wiki/books/destination/page/diagram";
        assert!(a.html.contains(new_path), "{}", a.html);
        assert!(b.html.contains(new_path) && b.markdown.contains(new_path), "{} {}", b.html, b.markdown);
        assert_eq!(ReferenceStore::new(&repo).incoming_count(&admin, page.entity.key).await?, 2);
        let included = PageIncludeParser::new(&repo, &admin).render(&b).await?;
        assert!(included.contains(&gallery.url) && included.contains(&drawio.url) && included.contains("drawio-diagram="), "{included}");
        assert_eq!(included.matches("<img ").count(), 2, "{included}");
        let hidden = PageIncludeParser::new(&repo, &guest).render(&b).await?;
        assert!(!hidden.contains(&gallery.url) && !hidden.contains("drawio-diagram="), "{hidden}");
        assert!(images.serve(Some(&admin), &drawio.path).await.is_ok());
        assert!(matches!(images.serve(Some(&guest), &drawio.path).await, Err(DomainError::NotFound | DomainError::Forbidden)));
        Ok(())
    }).await
}

#[tokio::test]
async fn conversion_rolls_back_reparenting_on_an_innodb_constraint_error() -> Result {
    live(|f| async move {
        let repo = f
            .repo
            .clone()
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::default());
        let admin = repo.user_context(1).await?;
        let source = repo.create_book(&admin, &container("Source")).await?.entity;
        let chapter = repo
            .create_chapter(&admin, source.key.id, &container("Section"))
            .await?
            .entity;
        let page = repo
            .create_page(
                &admin,
                source.key.id,
                Some(chapter.key.id),
                &PageInput {
                    name: Some("Page"),
                    ..Default::default()
                },
            )
            .await?
            .entity;
        let membership = f.table("bookshelves_books");
        sqlx::query(AssertSqlSafe(format!(
            "ALTER TABLE {membership} ADD CONSTRAINT m2d_reject_conversion CHECK (`order` <> 0)"
        )))
        .execute(&f.pool)
        .await?;
        assert!(matches!(
            repo.convert_book_to_shelf(&admin, source.key.id).await,
            Err(DomainError::Database(_))
        ));
        let actual = repo
            .visible_page(&admin, page.key.id)
            .await?
            .ok_or("missing rolled back page")?
            .entity;
        assert_eq!(actual.book_id, Some(source.key.id));
        assert_eq!(actual.chapter_id, Some(chapter.key.id));
        assert!(repo.visible_entity(&admin, chapter.key).await?.is_some());
        let search = SearchRunner::new(&repo, &admin)
            .run(&SearchOptions::parse("Section", true), SearchScope::All, 1, 10)
            .await?;
        assert_eq!(search.total, 1);
        assert_eq!(
            search
                .results
                .first()
                .ok_or("missing indexed chapter")?
                .entity
                .key,
            chapter.key
        );
        sqlx::query(AssertSqlSafe(format!(
            "ALTER TABLE {membership} DROP CONSTRAINT m2d_reject_conversion"
        )))
        .execute(&f.pool)
        .await?;
        let shelf = repo.convert_book_to_shelf(&admin, source.key.id).await?;
        assert!(repo.visible_entity(&admin, source.key).await?.is_none());
        let books = repo.shelf_books_meta(&admin, shelf.key.id).await?;
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].entity.name, "Section");
        assert_eq!(
            repo.visible_page(&admin, page.key.id)
                .await?
                .ok_or("missing converted page")?
                .entity
                .book_id,
            Some(books[0].entity.key.id)
        );
        Ok(())
    })
    .await
}
