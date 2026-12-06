//! Live indexing, query semantics, transclusion and reference lifecycle tests.

mod common;

use common::{Result, live};
use oxshelf_core::{
    entities::{ContainerInput, ContentOptions},
    permissions::{EntityPermissionRule, PermissionsUpdater},
    references::{CrossLinkParser, PageIncludeParser, ReferenceStore, ReferenceUpdater},
    revisions::PageInput,
    search::{SearchIndex, SearchOptions, SearchRunner, SearchScope},
    trash::TrashCan,
};
use sqlx::AssertSqlSafe;

fn container(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        ..Default::default()
    }
}

fn page<'a>(name: &'a str, html: &'a str) -> PageInput<'a> {
    PageInput {
        name: Some(name),
        html: Some(html),
        ..Default::default()
    }
}

const DENY_PUBLIC: EntityPermissionRule = EntityPermissionRule {
    role_id: 4,
    view: false,
    create: false,
    update: false,
    delete: false,
};

#[tokio::test]
async fn search_index_lifecycle_ranking_permissions_and_backfill() -> Result {
    live(|f| async move {
        let admin = f.repo.user_context(1).await?;
        let guest = f.repo.public_user().await?;
        let book = f.repo.create_book(&admin, &container("Field notes")).await?.entity.key;
        let old_page = f.repo.create_page(&admin, book.id, None, &page("Legacy", "<p>beforehook</p>")).await?.entity.key;
        assert!(f.repo.search_terms(old_page).await?.is_empty());
        let repo = f.repo.clone().with_domain_hook(SearchIndex);
        SearchIndex::backfill(&repo).await?;
        assert!(repo.search_terms(old_page).await?.iter().any(|term| term.term == "beforehook"));

        let body = repo.create_page(&admin, book.id, None, &page("Body only", "<p>café-v2.5 body body &lt;unsafe&gt;</p>")).await?.entity.key;
        let title = repo.create_page(&admin, book.id, None, &page("Café-v2.5", "<h1>Café</h1><h6>Café</h6>")).await?.entity.key;
        let other = repo.create_page(&admin, book.id, None, &page("Unlisted", "<p>Café-v2.5 secret</p>")).await?.entity.key;
        let draft = repo.create_draft_page_with_input(&admin, book.id, None, &page("Draft", "<p>Café-v2.5 neverpublished</p>")).await?.entity.key;
        PermissionsUpdater::new(&repo).update_entity_permissions(&admin, other, &[DENY_PUBLIC], None).await?;
        let matches = |viewer, query| {
            let runner = SearchRunner::new(&repo, viewer);
            async move { runner.run(&SearchOptions::parse(query, true), SearchScope::All, 1, 18).await }
        };
        let hits = matches(&guest, "café-v2.5").await?;
        assert_eq!(hits.total, 2);
        assert_eq!(hits.results.iter().map(|r| r.entity.key).collect::<Vec<_>>(), [title, body]);
        assert!(hits.results[1].excerpt.contains("&lt;unsafe&gt;"));
        assert_eq!(matches(&admin, "café-v2.5").await?.total, 3);
        assert!(repo.search_terms(draft).await?.is_empty());
        assert_eq!(repo.search_terms(title).await?.iter().find(|t| t.term == "café").map(|t| t.score), Some(52));

        let mut tx = repo.begin_domain_transaction().await?;
        let tags = f.table("tags");
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {tags} (entity_id,entity_type,name,value,`order`) VALUES (?,'page','category','rareword',0)")))
            .bind(body.id).execute(tx.conn()).await?;
        tx.notify_tags_saved(body).await?;
        tx.rollback().await?;
        assert_eq!(matches(&guest, "rareword").await?.total, 0);
        let mut tx = repo.begin_domain_transaction().await?;
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {tags} (entity_id,entity_type,name,value,`order`) VALUES (?,'page','category','rareword',0)")))
            .bind(body.id).execute(tx.conn()).await?;
        tx.notify_tags_saved(body).await?;
        tx.commit().await?;
        assert_eq!(matches(&guest, "rareword").await?.results[0].entity.key, body);

        repo.update_page(&admin, body.id, &page("New body", "<p>replacement</p>")).await?;
        assert_eq!(matches(&guest, "café-v2.5").await?.total, 1);
        let trash = TrashCan::new(&repo);
        let deletion = trash.soft_destroy_page(&admin, body.id).await?;
        assert!(repo.search_terms(body).await?.is_empty());
        trash.restore_from_deletion(&admin, deletion).await?;
        assert_eq!(matches(&guest, "replacement").await?.total, 1);
        let deletion = trash.soft_destroy_page(&admin, body.id).await?;
        trash.destroy_from_deletion(&admin, deletion).await?;
        assert!(repo.search_terms(body).await?.is_empty());
        repo.publish_draft(&admin, draft.id, &page("Now published", "<p>nowpublished</p>")).await?;
        assert_eq!(matches(&guest, "nowpublished").await?.results[0].entity.key, draft);
        Ok(())
    }).await
}

#[tokio::test]
async fn filters_and_exact_matches_bind_literals_and_apply_negation() -> Result {
    live(|f| async move {
        let repo = f.repo.clone().with_domain_hook(SearchIndex);
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin, &container("Manual")).await?.entity.key;
        let first = repo.create_page(&admin, book.id, None, &PageInput {
            template: Some(true), ..page("One 50%_ safe", "<p>Initial &quot;quote&quot; good body</p>")
        }).await?.entity.key;
        let second = repo.create_page(&admin, book.id, None, &page("Two 50XX", "<p>Other body</p>")).await?.entity.key;
        let tags = f.table("tags");
        for (key, size, state) in [(first, "12", "ready-state"), (second, "3", "old-state")] {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {tags} (entity_id,entity_type,name,value,`order`) VALUES (?,'page','size',?,0),(?,'page','state',?,1)"
            ))).bind(key.id).bind(size).bind(key.id).bind(state).execute(&f.pool).await?;
        }
        let views = f.table("views");
        sqlx::query(AssertSqlSafe(format!("INSERT INTO {views} (user_id,viewable_id,viewable_type,views) VALUES (1,?,'page',2)")))
            .bind(first.id).execute(&f.pool).await?;
        let comments = f.table("comments");
        for (id, when) in [(first.id, "2024-01-01"), (second.id, "2024-02-01"), (second.id, "2024-02-01")] {
            sqlx::query(AssertSqlSafe(format!("INSERT INTO {comments} (commentable_id,commentable_type,created_at,content_ref,archived) VALUES (?,'page',?,'',0)")))
                .bind(id).bind(when).execute(&f.pool).await?;
        }
        let runner = SearchRunner::new(&repo, &admin);
        for (query, expected) in [
            (r#""50%_" -"other" {in_body:quote}"#, vec![first]),
            (r#""initial \"quote\"""#, vec![first]),
            ("[size>=12] [size>3] [size<=12] [size!=3] [size=12]", vec![first]),
            ("[size<12] -[state=ready-state]", vec![second]),
            ("[statelike ready%]", vec![first]),
            ("{in_title:50%_} {created_by:me} {updated_by:me} {owned_by:me} {created_after:2020-01-01}", vec![first]),
            ("{in_name:One} {is_template} {viewed_by_me} -{not_viewed_by_me}", vec![first]),
            ("-{is_template} -{viewed_by_me} {not_viewed_by_me} {updated_before:2099-12-01}", vec![second]),
            ("{created_before:2020-01-01}", vec![]),
            ("{sort_by:last_commented}", vec![second, first]),
            ("-{sort_by:last_commented}", vec![first, second]),
            ("{in_name:x' OR 1=1 --} [state=x' OR 1=1 --]", vec![]),
        ] {
            let options = SearchOptions::parse(query, true);
            let result = runner.run(&options, SearchScope::Book(book.id), 1, 18).await?;
            assert_eq!(result.results.iter().map(|r| r.entity.key).collect::<Vec<_>>(), expected, "{query}");
        }
        let query = SearchOptions::parse("{type:page} {sort_by:last_commented}", true);
        let page = runner.run(&query, SearchScope::Book(book.id), 2, 1).await?;
        assert_eq!(page.total, 2);
        assert_eq!(page.results[0].entity.key, first);
        Ok(())
    }).await
}

#[tokio::test]
async fn page_includes_are_recursive_branch_local_and_permission_filtered() -> Result {
    live(|f| async move {
        let repo = f.repo.clone().with_content_options(ContentOptions { filtering: false, ..Default::default() });
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let book = repo.create_book(&admin, &container("Include book")).await?.entity.key.id;
        let top = repo.create_page(&admin, book, None, &page("Top", "")).await?.entity.key.id;
        let a = repo.create_page(&admin, book, None, &page("A", "")).await?.entity.key.id;
        let b = repo.create_page(&admin, book, None, &page("B", "")).await?.entity.key.id;
        let c = repo.create_page(&admin, book, None, &page("C", "")).await?.entity.key.id;
        let d = repo.create_page(&admin, book, None, &page("D", "<p>DepthFour</p>")).await?.entity.key.id;
        let hidden = repo.create_page(&admin, book, None, &page("Hidden", "<p>PermissionSecret</p>")).await?.entity.key;
        let draft = repo.create_draft_page_with_input(&admin, book, None, &page("Draft", "<p>DraftSecret</p>")).await?.entity.key;
        PermissionsUpdater::new(&repo).update_entity_permissions(&admin, hidden, &[DENY_PUBLIC], None).await?;
        repo.update_page(&admin, c, &page("C", &format!("<p>ThirdDepth {{{{@{d}}}}}</p>"))).await?;
        repo.update_page(&admin, b, &page("B", &format!("<script>secretScript()</script><p>SecondDepth {{{{@{a}}}}} {{{{@{c}}}}}</p>"))).await?;
        repo.update_page(&admin, a, &page("A", &format!(
            "<h2 id=\"heading\"><strong>Title Part</strong></h2><ul id=\"items\"><li>List Part</li></ul><pre id=\"code\">Pre Part</pre><ol id=\"ordered\"><li>Ordered Part</li></ol><table id=\"table\"><tr><td>Table Part</td></tr></table><p>FirstDepth {{{{@{b}}}}}</p>"
        ))).await?;
        let root = repo.update_page(&admin, top, &page("Top", &format!(
            "<p>Before <em>{{{{@{a}}}}}</em> after {{{{@{a}}}}}</p><p>{{{{@{a}#heading}}}} {{{{@{a}#missing}}}}</p><p>{{{{@{a}#items}}}} {{{{@{a}#code}}}} {{{{@{a}#ordered}}}} {{{{@{a}#table}}}}</p><p>{{{{@{}}}}} {{{{@{}}}}}</p>",
            hidden.id, draft.id
        ))).await?;
        assert!(!root.text.contains("{{@"));
        let html = PageIncludeParser::new(&repo, &guest).render(&root).await?;
        assert_eq!(html.matches("FirstDepth").count(), 2);
        assert_eq!(html.matches("ThirdDepth").count(), 2);
        assert!(html.contains(&format!("{{{{@{d}}}}}")));
        assert!(!html.contains("DepthFour"));
        assert!(!html.contains("PermissionSecret"));
        assert!(!html.contains("DraftSecret"));
        assert!(!html.contains("secretScript"));
        assert!(html.contains("<strong>Title Part</strong>"));
        assert!(html.contains("<ul id="));
        assert!(html.contains("<pre id="));
        assert!(html.contains("<ol id="));
        assert!(html.contains("<table id="));
        assert!(html.contains("id=\"heading-1\""), "{html}");
        let html = PageIncludeParser::new(&repo, &admin).render(&root).await?;
        assert!(html.contains("PermissionSecret"));
        assert!(!html.contains("DraftSecret"));
        Ok(())
    }).await
}

#[tokio::test]
async fn reference_graph_rewrites_book_children_markdown_and_copy_mapping() -> Result {
    live(|f| async move {
        let repo = f.repo.clone().with_domain_hook(ReferenceUpdater::default());
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let old = repo.create_book(&admin, &container("Old Name")).await?.entity.key;
        let source_book = repo.create_book(&admin, &container("Sources")).await?.entity.key;
        let chapter = repo.create_chapter(&admin, old.id, &container("Chapter A")).await?.entity.key;
        let target = repo.create_page(&admin, old.id, Some(chapter.id), &page("Target", "")).await?.entity.key;
        let private = repo.create_page(&admin, source_book.id, None, &page("Hidden source", &format!("<a href=\"/link/{}\">private</a>", target.id))).await?.entity.key;
        PermissionsUpdater::new(&repo).update_entity_permissions(&admin, private, &[DENY_PUBLIC], None).await?;
        let markdown = format!(
            "[target](/books/old-name/page/target#example) [target again](/link/{}) [chapter][ch] [book](/books/old-name) [external](https://external.test/books/old-name/page/target)\n\n[ch]: /books/old-name/chapter/chapter-a",
            target.id
        );
        let source = repo.create_page(&admin, source_book.id, None, &PageInput {
            name: Some("Links"), markdown: Some(&markdown), ..Default::default()
        }).await?;
        let store = ReferenceStore::new(&repo);
        assert_eq!(store.incoming(&guest, target).await?.iter().map(|(row, _)| row.key).collect::<Vec<_>>(), [source.entity.key]);
        assert_eq!(store.incoming(&admin, target).await?.len(), 2);
        assert_eq!(store.incoming(&guest, chapter).await?.len(), 1);
        assert!(store.regenerate(&guest, &CrossLinkParser::default()).await.is_err());
        store.regenerate(&admin, &CrossLinkParser::default()).await?;
        repo.update_container(&admin, old, &container("New Name")).await?;
        let changed = repo.page(source.entity.key.id).await?.ok_or("lost source")?;
        assert_eq!(changed.revision_count, source.revision_count + 1);
        assert!(changed.html.contains("/books/new-name/page/target#example"), "{}", changed.html);
        assert!(changed.markdown.contains("[ch]: /books/new-name/chapter/chapter-a"));
        assert!(changed.markdown.contains("https://external.test/books/old-name/page/target"));
        assert_eq!(store.incoming(&guest, target).await?.len(), 1);
        repo.update_page(&admin, target.id, &page("Changed Target", "")).await?;
        let changed = repo.page(source.entity.key.id).await?.ok_or("lost source")?;
        assert_eq!(changed.revision_count, source.revision_count + 2);
        assert!(changed.markdown.contains("/books/new-name/page/changed-target#example"));

        let copies = repo.create_book(&admin, &container("Copies")).await?.entity.key;
        let target_copy = repo.create_page(&admin, copies.id, None, &page("Target copy", "")).await?.entity.key;
        let source_copy = repo.create_page(&admin, copies.id, None, &PageInput {
            name: Some("Source copy"), markdown: Some(&changed.markdown), ..Default::default()
        }).await?.entity.key;
        let mut tx = repo.begin_domain_transaction().await?;
        ReferenceUpdater::default().remap_copy(&mut tx, &[(source.entity.key, source_copy), (target, target_copy)]).await?;
        tx.commit().await?;
        let copy = repo.page(source_copy.id).await?.ok_or("lost copy")?;
        assert!(copy.markdown.contains(&format!("/link/{}", target_copy.id)));
        assert!(copy.markdown.contains("/books/copies/page/target-copy#example"));
        assert!(copy.markdown.contains("/books/new-name/chapter/chapter-a"));
        assert_eq!(store.incoming(&guest, target_copy).await?.len(), 1);
        assert_eq!(store.incoming(&guest, target).await?.len(), 1);
        Ok(())
    }).await
}
