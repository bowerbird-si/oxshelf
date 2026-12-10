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
        oxshelf_core::db::query(AssertSqlSafe(format!("INSERT INTO {tags} (entity_id,entity_type,name,value,`order`) VALUES (?,'page','category','rareword',0)")))
            .bind(body.id).execute(tx.conn()).await?;
        tx.notify_tags_saved(body).await?;
        tx.rollback().await?;
        assert_eq!(matches(&guest, "rareword").await?.total, 0);
        let mut tx = repo.begin_domain_transaction().await?;
        oxshelf_core::db::query(AssertSqlSafe(format!("INSERT INTO {tags} (entity_id,entity_type,name,value,`order`) VALUES (?,'page','category','rareword',0)")))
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
            "[target](/books/old-name/page/target#example) [target again](/link/{}) [chapter][ch] [book](/books/old\\-name) [external](https://external.test/books/old-name/page/target)\n\n[ch]: /books/old-name/chapter/chapter-a",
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
        assert!(changed.markdown.contains("[book](/books/new-name)"));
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

#[tokio::test]
async fn batched_rebuilds_replace_edges_and_prune_orphans_past_first_batch() -> Result {
    live(|f| async move {
        use oxshelf_core::models::{EntityKey, EntityType};
        let admin = f.repo.user_context(1).await?;
        let entities = f.table("entities");
        let mut batch = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
            "INSERT INTO {entities} (id,type,name,slug) "
        ));
        batch.push_values(10_000..10_260u64, |mut row, id| {
            row.push_bind(id).push_bind("book").push_bind("BatchMarker").push_bind(format!("batch-{id}"));
        });
        batch.build().execute(&f.pool).await?;
        let book = f.repo.create_book(&admin, &container("Late book")).await?.entity.key;
        let target = f.repo.create_page(&admin, book.id, None, &page("Late target", "")).await?.entity.key;
        let source = f.repo.create_page(&admin, book.id, None, &page("Late source", &format!("<a href='/link/{}'>LatestMarker</a>", target.id))).await?.entity.key;
        let terms = f.table("search_terms");
        let edges = f.table("references");
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {terms} (term,entity_type,entity_id,score) VALUES ('stale','page',?,1),('orphan','page',10000,1)"
        ))).bind(source.id).execute(&f.pool).await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {edges} (from_id,from_type,to_id,to_type) VALUES (?,'page',?,'page'),(10000,'page',?,'page'),(?,'page',10000,'page')"
        ))).bind(source.id).bind(target.id).bind(target.id).bind(source.id).execute(&f.pool).await?;
        SearchIndex::backfill(&f.repo).await?;
        let store = ReferenceStore::new(&f.repo);
        store.regenerate(&admin, &CrossLinkParser::default()).await?;
        let late = f.repo.search_terms(source).await?;
        assert!(late.iter().any(|term| term.term == "latestmarker"));
        assert!(!late.iter().any(|term| term.term == "stale"));
        assert!(f.repo.search_terms(EntityKey::new(10_000, EntityType::Page)).await?.is_empty());
        assert_eq!(store.incoming_count(&admin, target).await?, 1);
        let edge_count: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {edges}")))
            .fetch_one(&f.pool).await?;
        assert_eq!(edge_count, 1);
        Ok(())
    }).await
}

#[tokio::test]
async fn regeneration_keeps_trashed_targets_for_restore_and_later_rename() -> Result {
    live(|f| async move {
        let repo = f.repo.clone().with_domain_hook(ReferenceUpdater::default());
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin, &container("My Book")).await?.entity.key;
        let target = repo
            .create_page(&admin, book.id, None, &page("My Page", ""))
            .await?;
        let old_href = "/books/My-Book/page/My-Page#part";
        let link = format!("<a href='{old_href}'>Example</a>");
        let source = repo
            .create_page(
                &admin,
                book.id,
                None,
                &page(
                    "Source",
                    &format!("{link}<a href='/books/My-Book/references?sort=1#top'>Book links</a>"),
                ),
            )
            .await?
            .entity
            .key;
        let store = ReferenceStore::new(&repo);
        assert_eq!(store.incoming_count(&admin, target.entity.key).await?, 1);
        assert_eq!(store.incoming_count(&admin, book).await?, 1);
        let trash = TrashCan::new(&repo);
        let deletion = trash.soft_destroy_page(&admin, target.entity.key.id).await?;
        // BookStack v26.09.3 allows slug reuse during trash and restores
        // without changing the slug. Keep an existing backlink's identity
        // through that ambiguity instead of retargeting it at regeneration.
        let replacement = repo
            .create_page(&admin, book.id, None, &page("My Page", ""))
            .await?;
        assert_eq!(replacement.entity.slug, target.entity.slug);
        let new_source = repo
            .create_page(&admin, book.id, None, &page("New source", &link))
            .await?
            .entity
            .key;
        let permalink = format!("/link/{}", target.entity.key.id);
        let mixed_body = format!("<a href='{permalink}'>Original by permalink</a>{link}");
        let mixed_source = repo
            .create_page(&admin, book.id, None, &page("Mixed source", &mixed_body))
            .await?
            .entity
            .key;
        store.regenerate(&admin, &CrossLinkParser::default()).await?;
        assert!(store.incoming(&admin, target.entity.key).await.is_err());
        let mut repl_in: Vec<_> = store
            .incoming(&admin, replacement.entity.key)
            .await?
            .iter()
            .map(|(row, _)| row.key)
            .collect();
        repl_in.sort_by_key(|k| k.id);
        let mut expected_repl = vec![new_source, mixed_source];
        expected_repl.sort_by_key(|k| k.id);
        assert_eq!(repl_in, expected_repl);
        trash.restore_from_deletion(&admin, deletion).await?;
        let restored = repo
            .page(target.entity.key.id)
            .await?
            .ok_or("lost restored target")?;
        assert_eq!(restored.entity.slug, replacement.entity.slug);
        let repl_permalink = format!("/link/{}", replacement.entity.key.id);
        let reverse_body = format!("<a href='{repl_permalink}'>Replacement by permalink</a>{link}");
        let reverse_source = repo
            .create_page(&admin, book.id, None, &page("Reverse source", &reverse_body))
            .await?
            .entity
            .key;
        store.regenerate(&admin, &CrossLinkParser::default()).await?;
        let mut target_in: Vec<_> = store
            .incoming(&admin, target.entity.key)
            .await?
            .iter()
            .map(|(row, _)| row.key)
            .collect();
        target_in.sort_by_key(|k| k.id);
        let mut expected_target = vec![source, mixed_source, reverse_source];
        expected_target.sort_by_key(|k| k.id);
        assert_eq!(target_in, expected_target);
        let mut repl_after: Vec<_> = store
            .incoming(&admin, replacement.entity.key)
            .await?
            .iter()
            .map(|(row, _)| row.key)
            .collect();
        repl_after.sort_by_key(|k| k.id);
        let mut expected_repl_after = vec![new_source, mixed_source, reverse_source];
        expected_repl_after.sort_by_key(|k| k.id);
        assert_eq!(repl_after, expected_repl_after);
        repo.update_page(&admin, target.entity.key.id, &page("Renamed page", ""))
            .await?;
        assert!(
            repo.page(new_source.id)
                .await?
                .ok_or("lost new source")?
                .html
                .contains(old_href)
        );
        let mixed_html = repo.page(mixed_source.id).await?.ok_or("lost mixed source")?.html;
        assert!(mixed_html.contains(&permalink), "{mixed_html}");
        assert!(
            mixed_html.contains(old_href),
            "mixed source slug link to live replacement must not be rewritten: {mixed_html}"
        );
        assert!(
            !mixed_html.contains("renamed-page"),
            "mixed source must not retarget replacement link: {mixed_html}"
        );
        let reverse_html = repo
            .page(reverse_source.id)
            .await?
            .ok_or("lost reverse source")?
            .html;
        assert!(reverse_html.contains(&repl_permalink), "{reverse_html}");
        assert!(
            reverse_html.contains("/books/my-book/page/renamed-page#part"),
            "reverse source slug link to original must be rewritten despite rival permalink: {reverse_html}"
        );
        repo.update_container(&admin, book, &container("Renamed book"))
            .await?;
        let html = repo.page(source.id).await?.ok_or("lost source")?.html;
        assert!(
            html.contains("/books/renamed-book/page/renamed-page#part"),
            "{html}"
        );
        assert!(
            html.contains("/books/renamed-book/references?sort=1#top"),
            "{html}"
        );
        assert!(
            repo.page(new_source.id)
                .await?
                .ok_or("lost new source")?
                .html
                .contains("/books/renamed-book/page/my-page#part")
        );
        let mixed_after_book = repo.page(mixed_source.id).await?.ok_or("lost mixed source")?.html;
        assert!(mixed_after_book.contains(&permalink), "{mixed_after_book}");
        assert!(
            mixed_after_book.contains("/books/renamed-book/page/my-page#part"),
            "{mixed_after_book}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn dates_filter_results_instead_of_broadening_them() -> Result {
    live(|f| async move {
        let admin = f.repo.user_context(1).await?;
        let book = f.repo.create_book(&admin, &container("Dates")).await?.entity.key;
        let old = f.repo.create_page(&admin, book.id, None, &page("Old", "")).await?.entity.key;
        let new = f.repo.create_page(&admin, book.id, None, &page("New", "")).await?.entity.key;
        let entities = f.table("entities");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {entities} SET created_at='2025-01-01 09:00:00',updated_at=UTC_TIMESTAMP()-INTERVAL 3 DAY WHERE id=?"
        ))).bind(old.id).execute(&f.pool).await?;
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {entities} SET created_at='2025-01-02 12:00:00',updated_at=UTC_TIMESTAMP() WHERE id=?"
        ))).bind(new.id).execute(&f.pool).await?;
        let runner = SearchRunner::new(&f.repo, &admin);
        for (filter, expected) in [
            ("{updated_after:yesterday}", Some(new)),
            ("{updated_before:yesterday}", Some(old)),
            ("{created_after:2025-01-02}", Some(new)),
            ("{created_after:2025-01-02 12:00:00}", Some(new)),
            ("{created_before:2025-01-02T12:00:00}", Some(old)),
            ("{created_after:2025-01-02T17:30:00+05:30}", Some(new)),
            ("{created_before:2025-01-02 08:30:00 -0330}", Some(old)),
            ("{created_before:2025-01-02T12:00:00Z}", Some(old)),
            ("{created_before:2025-01-02T12:00:00+2460}", None),
            ("-{created_after:2025-02-29T12:00:00+04:30}", None),
            ("{created_after:invalid}", None),
            ("-{updated_before:invalid}", None),
        ] {
            let hits = runner.run(&SearchOptions::parse(filter, true), SearchScope::Book(book.id), 1, 25).await?;
            assert_eq!(hits.results.into_iter().map(|hit| hit.entity.key).collect::<Vec<_>>(), expected.into_iter().collect::<Vec<_>>(), "{filter}");
        }
        let form = SearchOptions::from_pairs([("search", ""), ("filters[created_after]", "0")], true);
        let hits = runner.run(&form, SearchScope::Book(book.id), 1, 25).await?;
        assert_eq!(hits.total, 0);
        let form = SearchOptions::from_pairs(
            [("search", ""), ("filters[created_after]", "2025-01-02 09:00:00-03:00")], true
        );
        let hits = runner.run(&form, SearchScope::Book(book.id), 1, 25).await?;
        assert_eq!(hits.results.into_iter().map(|hit| hit.entity.key).collect::<Vec<_>>(), [new]);
        Ok(())
    }).await
}

#[tokio::test]
async fn production_copy_remaps_links_and_graph_in_one_transaction() -> Result {
    live(|f| async move {
        use oxshelf_core::{
            DomainError,
            config::OxShelfConfig,
            entities::CopyInput,
            hooks::{DomainHook, EntityEvent, HookFuture},
            schema::TablePrefix,
        };
        struct RejectCreate;
        impl DomainHook for RejectCreate {
            fn on_entity_event<'a>(
                &'a self, _: &'a mut oxshelf_core::db::DbConn, _: &'a TablePrefix, _: EntityEvent<'a>,
            ) -> HookFuture<'a> {
                Box::pin(async { Err(DomainError::Invalid("test hook aborts copy")) })
            }
        }
        let config = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.test/wiki")])?;
        let updater = ReferenceUpdater::from_config(&config);
        let repo = f.repo.clone().with_domain_hook(ReferenceUpdater::from_config(&config)).with_domain_hook(SearchIndex);
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let original = repo.create_book(&admin, &container("Original")).await?.entity.key;
        let chapter = repo.create_chapter(&admin, original.id, &container("Grouped")).await?.entity.key;
        let target = repo.create_page(&admin, original.id, Some(chapter.id), &page("Target", "")).await?.entity.key;
        let source = repo.create_page(&admin, original.id, Some(chapter.id), &PageInput {
            name: Some("Source"), markdown: Some(&format!(
                "[sibling](https://wiki.test/wiki/books/Original/page/Target#frag) [jump](/wiki/link/{}/extra/path?q=1#frag) [chapter](/wiki/books/original/chapter/grouped/references)",
                target.id,
            )), ..Default::default()
        }).await?.entity.key;
        repo.create_draft_page_with_input(&admin, original.id, Some(chapter.id), &page("Draft", "excluded")).await?;
        let input = CopyInput { name: "Library copy", book_id: None, chapter_id: None };
        assert!(repo.clone().with_domain_hook(RejectCreate).copy_entity(&admin, original, &input, &updater).await.is_err());
        assert!(!repo.list_visible_entities(&admin, original.kind).await?.iter().any(|row| row.name == input.name));
        let copy = repo.copy_entity(&admin, original, &input, &updater).await?;
        let runner = SearchRunner::new(&repo, &admin);
        let children = runner.run(&SearchOptions::default(), SearchScope::Book(copy.key.id), 1, 20).await?.results;
        assert_eq!(children.len(), 3);
        let copied = |name| children.iter().find(|row| row.entity.name == name).map(|row| row.entity.key).ok_or("missing copied child");
        let copied_page = repo.page(copied("Source")?.id).await?.ok_or("missing copy")?;
        assert!(copied_page.markdown.contains("/library-copy/page/target#frag"), "{}", copied_page.markdown);
        assert!(copied_page.html.contains(&format!("/wiki/link/{}/extra/path?q=1#frag", copied("Target")?.id)));
        assert!(copied_page.html.contains("/library-copy/chapter/grouped/references"));
        let store = ReferenceStore::new(&repo);
        assert_eq!(store.incoming(&guest, copied("Target")?).await?[0].0.key, copied("Source")?);
        assert_eq!(store.incoming(&guest, target).await?[0].0.key, source);

        let chapter_copy = repo.copy_entity(&admin, chapter, &CopyInput {
            name: "Chapter copy", book_id: Some(original.id), chapter_id: None,
        }, &updater).await?;
        let siblings = runner.run(&SearchOptions::default(), SearchScope::Chapter(chapter_copy.key.id), 1, 10).await?.results;
        assert_eq!(siblings.len(), 2);
        let page_copy = repo.copy_entity(&admin, source, &CopyInput {
            name: "Only source", book_id: Some(original.id), chapter_id: Some(chapter_copy.key.id),
        }, &updater).await?;
        assert_eq!(page_copy.chapter_id, Some(chapter_copy.key.id));
        assert_eq!(store.incoming_count(&guest, target).await?, 2);
        Ok(())
    }).await
}

async fn copy_actor(
    repo: &oxshelf_core::repository::Repository,
    admin: &oxshelf_core::auth::UserContext,
    name: &str,
    grants: &[oxshelf_core::permissions::Permission],
) -> Result<oxshelf_core::auth::UserContext> {
    use oxshelf_core::{roles::RoleInput, users::UserInput};
    let role = repo
        .create_role(
            admin,
            &RoleInput {
                name,
                permissions: grants,
                ..Default::default()
            },
        )
        .await?;
    let user = repo
        .create_user(
            admin,
            &UserInput {
                name,
                email: &format!("{name}@example.test"),
                password: None,
                role_ids: &[role.id],
            },
        )
        .await?;
    Ok(repo.user_context(user.id).await?)
}

#[tokio::test]
async fn copies_skip_descendants_without_creation_permission_on_new_parents() -> Result {
    live(|f| async move {
        use oxshelf_core::{entities::CopyInput, permissions::Permission::*};
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let original = repo.create_book(&admin, &container("Original")).await?.entity.key;
        let chapter = repo
            .create_chapter(&admin, original.id, &container("Chapter"))
            .await?
            .entity
            .key;
        repo.create_page(&admin, original.id, Some(chapter.id), &page("Nested page", ""))
            .await?;
        repo.create_page(&admin, original.id, None, &page("Direct page", ""))
            .await?;
        let chapter_creator = copy_actor(
            repo,
            &admin,
            "chapters",
            &[
                BookViewAll,
                ChapterViewAll,
                PageViewAll,
                BookCreateAll,
                ChapterCreateAll,
            ],
        )
        .await?;
        let page_creator = copy_actor(
            repo,
            &admin,
            "pages",
            &[
                BookViewAll,
                ChapterViewAll,
                PageViewAll,
                BookCreateAll,
                PageCreateAll,
            ],
        )
        .await?;
        let updater = ReferenceUpdater::default();
        let runner = SearchRunner::new(repo, &admin);

        for (actor, name, only_child) in [
            (&chapter_creator, "Chapters only", "Chapter"),
            (&page_creator, "Pages only", "Direct page"),
        ] {
            let input = CopyInput {
                name,
                book_id: None,
                chapter_id: None,
            };
            let copy = repo.copy_entity(actor, original, &input, &updater).await?;
            let children = runner
                .run(&SearchOptions::default(), SearchScope::Book(copy.key.id), 1, 20)
                .await?;
            assert_eq!(
                children
                    .results
                    .iter()
                    .map(|row| row.entity.name.as_str())
                    .collect::<Vec<_>>(),
                [only_child]
            );
        }

        let destination = repo
            .create_book(&admin, &container("Destination"))
            .await?
            .entity
            .key;
        let input = CopyInput {
            name: "Chapter copy",
            book_id: Some(destination.id),
            chapter_id: None,
        };
        let copy = repo
            .copy_entity(&chapter_creator, chapter, &input, &updater)
            .await?;
        assert_eq!(copy.book_id, Some(destination.id));
        let children = runner
            .run(
                &SearchOptions::default(),
                SearchScope::Chapter(copy.key.id),
                1,
                20,
            )
            .await?;
        assert_eq!(children.total, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn copying_a_template_requires_template_management_to_keep_its_flag() -> Result {
    live(|f| async move {
        use oxshelf_core::{entities::CopyInput, permissions::Permission::*};
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let editor = copy_actor(repo, &admin, "editor", &[BookViewAll, PageViewAll, PageCreateAll]).await?;
        let manager = copy_actor(
            repo,
            &admin,
            "manager",
            &[BookViewAll, PageViewAll, PageCreateAll, TemplatesManage],
        )
        .await?;
        let book = repo.create_book(&admin, &container("Book")).await?.entity.key;
        let template = repo
            .create_page(
                &admin,
                book.id,
                None,
                &PageInput {
                    template: Some(true),
                    ..page("Template", "<p>Body</p>")
                },
            )
            .await?;
        assert!(template.template);
        let updater = ReferenceUpdater::default();
        for (actor, name, expected) in [
            (&editor, "Regular copy", false),
            (&manager, "Template copy", true),
        ] {
            let input = CopyInput {
                name,
                book_id: Some(book.id),
                chapter_id: None,
            };
            let copy = repo
                .copy_entity(actor, template.entity.key, &input, &updater)
                .await?;
            let copy = repo.page(copy.key.id).await?.ok_or("lost copy")?;
            assert_eq!(copy.template, expected);
            assert_eq!(copy.html, template.html);
        }
        Ok(())
    })
    .await
}
