//! Exercises the folder mirror against isolated database namespaces.

#[path = "common/multi_engine.rs"]
mod multi_engine;

use futures_util::FutureExt;
use oxshelf_core::{
    DomainError,
    attachments::AttachmentService,
    collaboration::{CommentRepo, Favourites, TagRepo, WatchLevel, Watches},
    config::OxShelfConfig,
    db::{DbKind, DbPool, Sql},
    entities::{ContainerInput, ContentOptions, CopyInput},
    exports::{ImportRepo, ImportUploadError},
    media::{ImageService, MediaStorage, PageImageKind},
    mirror::{
        apply::{Error as MirrorError, Options, detach, run},
        plan::Warning,
    },
    models::{EntityKey, EntityType},
    permissions::{EntityPermissionRule, PermissionsUpdater},
    references::{PageIncludeParser, ReferenceStore, ReferenceUpdater},
    repository::Repository,
    revisions::PageInput,
    schema,
    sorting::{BookSorter, SortItem},
    trash::TrashCan,
};
use std::{
    fs,
    io::{Cursor, Write},
    panic::{AssertUnwindSafe, resume_unwind},
    path::Path,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

async fn exercise(kind: DbKind) -> Result {
    let ns = multi_engine::Namespace::create_with_prefix(kind).await?;
    let pool = DbPool::connect(ns.kind, ns.url.as_str(), 2).await?;
    let result = AssertUnwindSafe(async {
        let prefix = ns.prefix("mirror_apply_")?;
        schema::migrate_db(&pool, &prefix).await?;
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
        let repo = Repository::new(pool.clone(), prefix.clone())
            .with_auth_options(&config)
            .with_domain_hook(ReferenceUpdater::from_config(&config));
        let actor = repo.user_context(1).await?;
        let book = repo
            .create_book(
                &actor,
                &ContainerInput {
                    name: "Field guide",
                    ..Default::default()
                },
            )
            .await?;
        let other_book = repo.create_book(&actor, &ContainerInput { name: "Outside", ..Default::default() }).await?;
        let destination = repo.create_page(&actor, other_book.entity.key.id, None, &PageInput {
            name: Some("Destination"), ..Default::default()
        }).await?;
        let folder = tempfile::tempdir()?;
        assert_empty_folder_claim(&repo, &actor, &book.entity, folder.path()).await?;
        std::fs::write(
            folder.path().join("guide.md"),
            "# Guide\n\n[Second](second.md#details)\n\n[Outside](https://wiki.example.test/books/outside/page/destination)",
        )?;
        std::fs::write(
            folder.path().join("second.md"),
            "# Second\n\n## Details\n\nHello.",
        )?;
        // An unknown tag the author never closes inside a list item.
        const INVENTORY_ITEMS: usize = 900;
        let inventory = format!(
            concat!(
                "# Workshop inventory\n\n{}\n",
                "| Part | Quantity |\n| --- | --- |\n| Spool | 3 |\n\n",
                "| Tray | Label |\n| --- | --- |\n| 1 | Thread |\n"
            ),
            "- Compare sample <job> with tray <n> and record <id>\n".repeat(INVENTORY_ITEMS)
        );
        fs::write(folder.path().join("inventory.md"), inventory)?;
        let options = Options::default();
        let slug = &book.entity.slug;
        let dry = run(
            &repo,
            &actor,
            slug,
            folder.path(),
            &options.clone().with_dry_run(true),
        )
        .await?;
        assert_eq!(dry.pages.created, 3);
        assert!(repo.resolve_link(&actor, 1).await?.is_none());
        let first = run(&repo, &actor, slug, folder.path(), &options).await?;
        assert_eq!(first.pages.created, 3);
        let pages = repo.list_visible_entities(&actor, EntityType::Page).await?;
        let guide = pages
            .iter()
            .find(|row| row.name == "Guide")
            .ok_or("guide missing")?;
        let second = pages
            .iter()
            .find(|row| row.name == "Second")
            .ok_or("second missing")?;
        let inventory = pages
            .iter()
            .find(|row| row.name == "Workshop inventory")
            .ok_or("inventory missing")?;
        let inventory = repo.page(inventory.key.id).await?.ok_or("inventory missing")?;
        assert_eq!(inventory.html.matches("<li>").count(), INVENTORY_ITEMS);
        assert_eq!(inventory.html.matches("<table>").count(), 2);
        assert!(inventory.html.contains("<td>Spool</td>"));

        let old = repo.page(guide.key.id).await?.ok_or("guide missing")?;
        assert!(old.html.contains(&format!("/link/{}#details", second.key.id)));
        assert_eq!(old.revision_count, 1);
        assert_eq!(
            ReferenceStore::new(&repo).incoming_count(&actor, destination.entity.key).await?,
            1
        );
        repo.update_page(&actor, destination.entity.key.id, &PageInput {
            name: Some("Renamed destination"), ..Default::default()
        }).await?;
        let after_rename = repo.page(guide.key.id).await?.ok_or("guide missing")?;
        assert_eq!(after_rename.html, old.html);
        assert_eq!(after_rename.revision_count, old.revision_count);
        let repeat = if kind == DbKind::Sqlite {
            let writer = pool.begin_write().await?;
            let report = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                run(&repo, &actor, slug, folder.path(), &options),
            )
            .await??;
            writer.rollback().await?;
            report
        } else {
            run(&repo, &actor, slug, folder.path(), &options).await?
        };
        assert_eq!(repeat.pages.unchanged, 3);
        let same = repo.page(guide.key.id).await?.ok_or("guide missing")?;
        assert_eq!(same.entity.updated_at, old.entity.updated_at);
        assert_eq!(same.revision_count, old.revision_count);
        let edit = PageInput {
            name: Some("Changed"),
            ..Default::default()
        };
        assert!(matches!(
            repo.update_page(&actor, guide.key.id, &edit).await,
            Err(DomainError::MirroredReadOnly { .. })
        ));
        assert!(matches!(
            repo.create_page(&actor, book.entity.key.id, None, &edit).await,
            Err(DomainError::MirroredReadOnly { .. })
        ));
        detach(&repo, &actor, slug).await?;
        repo.update_page(&actor, guide.key.id, &edit).await?;
        let key = EntityKey::new(guide.key.id, EntityType::Page);
        assert_eq!(repo.entity(key).await?.ok_or("guide missing")?.name, "Changed");
        fixture_round_trip(&repo, &actor, &pool, &prefix).await
    })
    .catch_unwind()
    .await;
    multi_engine::close(&pool).await;
    let cleanup = ns.clean().await;
    result.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleanup
}

async fn assert_empty_folder_claim(
    repo: &Repository,
    actor: &oxshelf_core::auth::UserContext,
    book: &oxshelf_core::models::Entity,
    folder: &Path,
) -> Result {
    let dry = Options::default().with_dry_run(true);
    run(repo, actor, &book.slug, folder, &dry).await?;
    assert!(repo.visible_mirror_source(actor, book.key).await?.is_none());

    let report = run(repo, actor, &book.slug, folder, &Options::default()).await?;
    assert_eq!(report.pages.created, 0);
    assert_eq!(report.chapters.created, 0);
    assert_eq!(
        repo.visible_mirror_source(actor, book.key).await?,
        Some((".".into(), None))
    );

    assert!(matches!(
        repo.create_page(
            actor,
            book.key.id,
            None,
            &PageInput {
                name: Some("New page"),
                ..Default::default()
            }
        )
        .await,
        Err(DomainError::MirroredReadOnly { .. })
    ));
    assert!(matches!(
        repo.create_chapter(
            actor,
            book.key.id,
            &ContainerInput {
                name: "New chapter",
                ..Default::default()
            }
        )
        .await,
        Err(DomainError::MirroredReadOnly { .. })
    ));
    let different = Options::default().with_id_key("other-id");
    assert!(matches!(
        run(repo, actor, &book.slug, folder, &different).await,
        Err(MirrorError::Usage("--id-key does not match the book's mirror"))
    ));
    Ok(())
}

#[tokio::test]
async fn sqlite() -> Result {
    exercise(DbKind::Sqlite).await
}

#[tokio::test]
async fn reference_rewrite_skips_page_that_would_exceed_sanitizer_limit() -> Result {
    use oxshelf_core::entities::SlugHistory;

    const LIMIT: usize = 2 * 1024 * 1024;
    let ns = multi_engine::Namespace::create(DbKind::Sqlite).await?;
    let pool = DbPool::connect(ns.kind, ns.url.as_str(), 2).await?;
    let prefix = ns.prefix("reference_limit_")?;
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool, prefix).with_domain_hook(ReferenceUpdater::default());
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Notes",
                ..Default::default()
            },
        )
        .await?;
    let target = repo
        .create_page(
            &actor,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("A"),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(target.entity.slug, "a");
    let href = format!("/books/{}/page/a", book.entity.slug);
    let link = format!(r#"<p><a href="{href}">A</a></p>"#);
    // Keep a closing tag near the legacy reader's midpoint.
    let first = "x".repeat(LIMIT / 2 - link.len() - 64);
    let last = "y".repeat(LIMIT - 4 - link.len() - first.len() - 14);
    let html = format!("{link}<p>{first}</p><p>{last}</p>");
    let source = repo
        .create_page(
            &actor,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Source"),
                editor: Some("wysiwyg"),
                html: Some(&html),
                ..Default::default()
            },
        )
        .await?;
    assert!(source.html == html);
    assert_eq!(source.html.len(), LIMIT - 4);
    assert_eq!(source.revision_count, 1);

    let small = repo
        .create_page(
            &actor,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Small Referrer"),
                editor: Some("wysiwyg"),
                html: Some(&link),
                ..Default::default()
            },
        )
        .await?;

    let renamed = repo
        .update_page(
            &actor,
            target.entity.key.id,
            &PageInput {
                name: Some("A much longer title for the target page"),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(renamed.entity.slug, "a-much-longer-title-for-the-target-page");
    let new_href = format!("/books/{}/page/{}", book.entity.slug, renamed.entity.slug);

    // The near-limit referrer stays untouched and readable on every surface,
    // while slug history keeps its existing link resolving to the renamed page.
    let stored = repo.page(source.entity.key.id).await?.ok_or("missing source")?;
    assert!(stored.html == source.html);
    assert_eq!(stored.html.len(), LIMIT - 4);
    assert_eq!(stored.revision_count, 1);
    let parser = PageIncludeParser::new(&repo, &actor);
    assert!(ContentOptions::default().prepare(&stored.html)?.1 == stored.html);
    assert!(parser.render(&stored).await? == stored.html);
    assert!(parser.render_api(&stored).await? == stored.html);
    assert_eq!(
        SlugHistory::new(&repo)
            .lookup_entity_id_using_slugs(&actor, EntityType::Page, "a", Some(&book.entity.slug))
            .await?,
        Some(target.entity.key.id)
    );

    // Ordinary referrers within the sanitizer limits still have their links rewritten.
    let small_after = repo.page(small.entity.key.id).await?.ok_or("missing small")?;
    assert_eq!(small_after.html, link.replace(&href, &new_href));
    assert_eq!(small_after.revision_count, 2);

    // Copying a book whose remapped internal links would push a copied page past
    // the sanitizer limit must fail cleanly instead of keeping links to originals.
    let copy_link = format!(r#"<p><a href="{new_href}">Target</a></p>"#);
    let copy_first = "x".repeat(LIMIT / 2 - copy_link.len() - 64);
    let copy_last = "y".repeat(LIMIT - 4 - copy_link.len() - copy_first.len() - 14);
    let copy_html = format!("{copy_link}<p>{copy_first}</p><p>{copy_last}</p>");
    let _copy_source = repo
        .create_page(
            &actor,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Copy Source"),
                editor: Some("wysiwyg"),
                html: Some(&copy_html),
                ..Default::default()
            },
        )
        .await?;
    let books_before = repo.list_visible_entities(&actor, EntityType::Book).await?.len();
    let copy_err = repo
        .copy_entity(
            &actor,
            book.entity.key,
            &CopyInput {
                name: "Notes copied with a much longer destination book slug",
                book_id: None,
                chapter_id: None,
            },
            &ReferenceUpdater::default(),
        )
        .await
        .expect_err("copy must fail when link remapping exceeds sanitizer limits");
    assert!(
        matches!(
            copy_err,
            DomainError::Html(laravel_rust_purifier::PurifierError::ResourceLimit)
        ),
        "{copy_err:?}"
    );
    assert_eq!(
        repo.list_visible_entities(&actor, EntityType::Book).await?.len(),
        books_before,
        "failed copy must roll back cleanly"
    );
    Ok(())
}

#[tokio::test]
async fn canonical_doc_referrer_near_limit_is_skipped_on_rename() -> Result {
    use oxshelf_core::{
        doc::{PageDocPublishInput, from_html, render_html},
        entities::SlugHistory,
    };

    const LIMIT: usize = 2 * 1024 * 1024;
    let ns = multi_engine::Namespace::create(DbKind::Sqlite).await?;
    let pool = DbPool::connect(ns.kind, ns.url.as_str(), 2).await?;
    let prefix = ns.prefix("canon_ref_lim_")?;
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool, prefix).with_domain_hook(ReferenceUpdater::default());
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Docs",
                ..Default::default()
            },
        )
        .await?;
    let target = repo
        .create_page(
            &actor,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("A"),
                ..Default::default()
            },
        )
        .await?;
    let href = format!("/books/{}/page/a", book.entity.slug);
    let link = format!(r#"<p><a href="{href}">A</a></p>"#);
    // Keep each text node under the 128 KiB block-doc limit and JSON size under
    // 2 MiB (using `&amp;` which is 1 byte in JSON and 5 bytes in HTML) while
    // landing 4 bytes shy of the 2 MiB purifier limit after rendering.
    let chunk = format!("<p>{}</p>", "&amp;".repeat(20_000));
    let mut raw_html = String::with_capacity(LIMIT);
    raw_html.push_str(&link);
    while raw_html.len() + chunk.len() + 16 < LIMIT - 4 {
        raw_html.push_str(&chunk);
    }
    let rem = (LIMIT - 4) - raw_html.len() - "<p></p>".len();
    raw_html.push_str("<p>");
    raw_html.push_str(&"y".repeat(rem));
    raw_html.push_str("</p>");
    let converted = from_html(&raw_html);
    assert!(converted.lossless, "{:?}", converted.warnings);
    assert_eq!(render_html(&converted.doc)?.len(), LIMIT - 4);

    let draft = repo
        .create_page(
            &actor,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Canonical Referrer"),
                editor: Some("wysiwyg"),
                html: Some("<p>Seed</p>"),
                ..Default::default()
            },
        )
        .await?;
    let published = repo
        .publish_page_doc(
            &actor,
            draft.entity.key.id,
            &PageDocPublishInput::new(converted.doc.as_json().clone(), draft.revision_count, 0),
        )
        .await?;
    assert_eq!(published.page.html.len(), LIMIT - 4);

    let renamed = repo
        .update_page(
            &actor,
            target.entity.key.id,
            &PageInput {
                name: Some("A much longer canonical target title"),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(renamed.entity.slug, "a-much-longer-canonical-target-title");
    let after = repo.page(draft.entity.key.id).await?.ok_or("missing referrer")?;
    assert_eq!(after.revision_count, published.page.revision_count);
    assert!(after.html == published.page.html);
    assert_eq!(
        SlugHistory::new(&repo)
            .lookup_entity_id_using_slugs(&actor, EntityType::Page, "a", Some(&book.entity.slug))
            .await?,
        Some(target.entity.key.id)
    );
    Ok(())
}

#[tokio::test]
async fn legacy_transport_canonical_revisions_restore_and_migrate_urls() -> Result {
    use oxshelf_core::{
        db::{query, query_scalar},
        doc::{PageDocPublishInput, from_html},
    };
    use sqlx::AssertSqlSafe;

    let ns = multi_engine::Namespace::create(DbKind::Sqlite).await?;
    let pool = DbPool::connect(ns.kind, ns.url.as_str(), 2).await?;
    let prefix = ns.prefix("legacy_rev_")?;
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool.clone(), prefix.clone());
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Guide",
                ..Default::default()
            },
        )
        .await?;
    let page = repo
        .create_page(
            &actor,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Checklist"),
                editor: Some("wysiwyg"),
                html: Some("<p>Init</p>"),
                ..Default::default()
            },
        )
        .await?;
    let doc_html = concat!(
        "<ul class=\"task-list\"><li class=\"task-list-item\">",
        "<input type=\"checkbox\" disabled=\"disabled\">Task",
        "</li></ul>",
        "<p>Line 1<br>Line 2 <a href=\"https://old.example.test/page\">Link</a></p>"
    );
    let converted = from_html(doc_html);
    assert!(converted.lossless, "{:?}", converted.warnings);
    let first_pub = repo
        .publish_page_doc(
            &actor,
            page.entity.key.id,
            &PageDocPublishInput::new(converted.doc.as_json().clone(), page.revision_count, 0),
        )
        .await?;
    assert!(first_pub.page.html.contains("<br />"), "{}", first_pub.page.html);
    // Publish a second revision so the first revision can be restored.
    let second_doc = from_html("<p>Later revision</p>").doc;
    let _second_pub = repo
        .publish_page_doc(
            &actor,
            page.entity.key.id,
            &PageDocPublishInput::new(second_doc.as_json().clone(), first_pub.page.revision_count, 0),
        )
        .await?;

    // Rewrite the stored first revision's HTML to pre-0.4.1 bare-void transport spelling (<br>).
    let rev_table = prefix.quoted_table(DbKind::Sqlite, "page_revisions");
    let rev_docs_table = prefix.quoted_table(DbKind::Sqlite, "oxshelf_revision_docs");
    let first_rev_id: u32 = query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM {rev_table} WHERE page_id=? AND revision_number=?"
    )))
    .bind(page.entity.key.id)
    .bind(first_pub.page.revision_count)
    .fetch_one(&pool)
    .await?;
    let legacy_html = first_pub.page.html.replace("<br />", "<br>");
    assert_ne!(legacy_html, first_pub.page.html);
    query(AssertSqlSafe(format!("UPDATE {rev_table} SET html=? WHERE id=?")))
        .bind(&legacy_html)
        .bind(first_rev_id)
        .execute(&pool)
        .await?;

    // URL migration must still recognize and losslessly rewrite the pre-0.4.1 canonical revision.
    let mut tx = repo.begin_domain_transaction().await?;
    let (_, revisions_updated) = repo
        .rewrite_canonical_docs_urls_on(tx.conn(), "https://old.example.test", "https://new.example.test")
        .await?;
    tx.commit().await?;
    assert_eq!(revisions_updated, 1);

    // Put legacy bare-void spelling back on the migrated revision and restore it:
    // the canonical sidecar doc must survive restore cleanly.
    let migrated_html: String =
        query_scalar(AssertSqlSafe(format!("SELECT html FROM {rev_table} WHERE id=?")))
            .bind(first_rev_id)
            .fetch_one(&pool)
            .await?;
    assert!(migrated_html.contains("https://new.example.test/page"));
    query(AssertSqlSafe(format!("UPDATE {rev_table} SET html=? WHERE id=?")))
        .bind(migrated_html.replace("<br />", "<br>"))
        .bind(first_rev_id)
        .execute(&pool)
        .await?;

    let restored = repo
        .restore_revision(&actor, page.entity.key.id, first_rev_id)
        .await?;
    assert!(restored.html.contains("https://new.example.test/page"));
    let restored_rev_doc: Option<String> = query_scalar(AssertSqlSafe(format!(
        "SELECT doc FROM {rev_docs_table} WHERE revision_id=(SELECT MAX(id) FROM {rev_table} WHERE page_id=?)"
    )))
    .bind(page.entity.key.id)
    .fetch_one(&pool)
    .await?;
    assert!(
        restored_rev_doc.is_some(),
        "restoring a pre-0.4.1 canonical transport revision must keep its canonical doc"
    );

    // Tampering with stored revision HTML (e.g. injecting raw markup) must NOT match.
    query(AssertSqlSafe(format!("UPDATE {rev_table} SET html=? WHERE id=?")))
        .bind(format!("{migrated_html}<script>x()</script>"))
        .bind(first_rev_id)
        .execute(&pool)
        .await?;
    let tampered_restore = repo
        .restore_revision(&actor, page.entity.key.id, first_rev_id)
        .await?;
    let tampered_rev_doc: Option<String> = query_scalar(AssertSqlSafe(format!(
        "SELECT doc FROM {rev_docs_table} WHERE revision_id=(SELECT MAX(id) FROM {rev_table} WHERE page_id=?)"
    )))
    .bind(tampered_restore.entity.key.id)
    .fetch_optional(&pool)
    .await?
    .flatten();
    assert!(
        tampered_rev_doc.is_none(),
        "tampered revision HTML must not falsely match canonical doc"
    );

    // Pre-0.4.1 revisions that triggered transport serialization only via literal
    // marker text (such as `drawio-diagram` in prose) must also keep their canonical doc.
    let text_marker_page = repo
        .create_page(
            &actor,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Marker Text"),
                editor: Some("wysiwyg"),
                html: Some("<p>Init</p>"),
                ..Default::default()
            },
        )
        .await?;
    let text_marker_doc = from_html("<p>drawio-diagram<br>Notes</p>").doc;
    let tm_pub = repo
        .publish_page_doc(
            &actor,
            text_marker_page.entity.key.id,
            &PageDocPublishInput::new(
                text_marker_doc.as_json().clone(),
                text_marker_page.revision_count,
                0,
            ),
        )
        .await?;
    assert!(tm_pub.page.html.contains("<br />"), "{}", tm_pub.page.html);
    let _tm_pub2 = repo
        .publish_page_doc(
            &actor,
            text_marker_page.entity.key.id,
            &PageDocPublishInput::new(
                from_html("<p>Later</p>").doc.as_json().clone(),
                tm_pub.page.revision_count,
                0,
            ),
        )
        .await?;
    let tm_rev_id: u32 = query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM {rev_table} WHERE page_id=? AND revision_number=?"
    )))
    .bind(text_marker_page.entity.key.id)
    .bind(tm_pub.page.revision_count)
    .fetch_one(&pool)
    .await?;
    query(AssertSqlSafe(format!("UPDATE {rev_table} SET html=? WHERE id=?")))
        .bind(tm_pub.page.html.replace("<br />", "<br>"))
        .bind(tm_rev_id)
        .execute(&pool)
        .await?;
    let _tm_restored = repo
        .restore_revision(&actor, text_marker_page.entity.key.id, tm_rev_id)
        .await?;
    let tm_restored_doc: Option<String> = query_scalar(AssertSqlSafe(format!(
        "SELECT doc FROM {rev_docs_table} WHERE revision_id=(SELECT MAX(id) FROM {rev_table} WHERE page_id=?)"
    )))
    .bind(text_marker_page.entity.key.id)
    .fetch_optional(&pool)
    .await?
    .flatten();
    assert!(
        tm_restored_doc.is_some(),
        "pre-0.4.1 text-marker revision must keep its canonical doc on restore"
    );
    Ok(())
}

#[tokio::test]
async fn html_export_preserves_pre_leading_blank_lines() -> Result {
    use oxshelf_core::exports::ExportFormatter;

    let ns = multi_engine::Namespace::create(DbKind::Sqlite).await?;
    let pool = DbPool::connect(ns.kind, ns.url.as_str(), 2).await?;
    let prefix = ns.prefix("export_pre_")?;
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool, prefix);
    let actor = repo.user_context(1).await?;
    let temp = tempfile::tempdir()?;
    let config = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.example.test")])?;
    let storage = MediaStorage::new(&config, temp.path())?;
    let formatter = ExportFormatter::new(&repo, &actor, &storage, &config);
    let exported = formatter
        .contain_html("<html><body><pre>\n\nNotes</pre></body></html>")
        .await;
    assert!(
        exported.contains("<pre>\n\nNotes</pre>"),
        "HTML export dropped leading <pre> blank line: {exported}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_POSTGRES_URL"]
async fn postgres() -> Result {
    exercise(DbKind::Postgres).await
}

#[tokio::test]
#[ignore = "requires TEST_MARIADB_URL"]
async fn mariadb() -> Result {
    exercise(DbKind::MariaDb).await
}

#[tokio::test]
#[ignore = "requires TEST_MYSQL_URL"]
async fn mysql() -> Result {
    exercise(DbKind::MySql).await
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let destination = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir(&destination)?;
            copy_tree(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

async fn fixture_round_trip(
    repo: &Repository,
    actor: &oxshelf_core::auth::UserContext,
    pool: &DbPool,
    prefix: &schema::TablePrefix,
) -> Result {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mirror/basic");
    let temp = tempfile::tempdir()?;
    let folder = temp.path();
    copy_tree(&source, folder)?;
    let book = repo
        .create_book(
            actor,
            &ContainerInput {
                name: "Manual",
                ..Default::default()
            },
        )
        .await?;
    let slug = &book.entity.slug;
    let options = Options::default();
    let snapshot = || async {
        let mut db = pool.acquire().await?;
        let mut counts = Vec::new();
        for name in [
            "entities",
            "entity_page_data",
            "entity_container_data",
            "oxshelf_page_extensions",
            "oxshelf_page_ancestors",
            "page_revisions",
            "activities",
            "tags",
            "deletions",
            "oxshelf_mirrors",
            "oxshelf_mirror_entries",
        ] {
            let table = prefix.quoted_table(pool.kind(), name);
            let row = db
                .fetch_optional(Sql::new(sqlx::AssertSqlSafe(format!(
                    "SELECT COUNT(*) FROM {table}"
                ))))
                .await?
                .ok_or(sqlx::Error::RowNotFound)?;
            let count: i64 = row.try_get(0)?;
            counts.push(count);
        }
        let entities = prefix.quoted_table(pool.kind(), "entities");
        let mirrors = prefix.quoted_table(pool.kind(), "oxshelf_mirror_entries");
        let mut timestamps: Vec<Option<time::OffsetDateTime>> = Vec::new();
        for query in [
            format!("SELECT updated_at FROM {entities} ORDER BY type,id"),
            format!("SELECT updated_at FROM {mirrors} ORDER BY mirror_id,identity_hash"),
        ] {
            for row in db.fetch_all(Sql::new(sqlx::AssertSqlSafe(query))).await? {
                timestamps.push(row.try_get(0)?);
            }
        }
        Ok::<_, sqlx::Error>((counts, timestamps))
    };
    let empty = snapshot().await?;
    let dry = run(repo, actor, slug, folder, &options.clone().with_dry_run(true)).await?;
    assert_eq!(dry.chapters.created, 2);
    assert_eq!(snapshot().await?, empty);
    fs::write(folder.join("broken.md"), "---\nid: []\n---\n# Broken")?;
    assert!(run(repo, actor, slug, folder, &options).await.is_err());
    assert_eq!(snapshot().await?, empty);
    fs::remove_file(folder.join("broken.md"))?;
    let first = run(repo, actor, slug, folder, &options).await?;
    assert_eq!(first.chapters.created, 2);
    assert_eq!(first.pages.created, 14);
    let getter = |kind, name: &'static str| async move {
        repo.list_visible_entities(actor, kind)
            .await?
            .into_iter()
            .find(|row| row.book_id == Some(book.entity.key.id) && row.name == name)
            .ok_or(DomainError::NotFound)
    };
    let chapter = getter(EntityType::Chapter, "Getting Started").await?;
    let folder_page = getter(EntityType::Page, "setup").await?;
    let setup = getter(EntityType::Page, "Two Steps").await?;
    assert_eq!(folder_page.chapter_id, Some(chapter.key.id));
    assert_eq!(
        repo.page_extension(setup.key.id)
            .await?
            .and_then(|row| row.parent_page_id),
        Some(folder_page.key.id)
    );

    let book_id = book.entity.key.id;
    let chapter_id = chapter.key.id;
    let page = setup.key.id;
    let edit = PageInput {
        name: Some("Other heading"),
        ..Default::default()
    };
    let input = ContainerInput {
        name: "Other name",
        ..Default::default()
    };
    let ordinary = repo.create_book(actor, &input).await?;
    let ordinary_page = repo
        .create_page(actor, ordinary.entity.key.id, None, &edit)
        .await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let references = ReferenceUpdater::from_config(&config);
    let storage_root = tempfile::tempdir()?;
    let storage = MediaStorage::new(&config, storage_root.path())?;
    let revision = repo.list_revisions(actor, page).await?[0].id;
    let trash = TrashCan::new(repo);
    macro_rules! read_only {
        ($request:expr) => {
            let error = $request.await.err();
            assert!(
                matches!(error, Some(DomainError::MirroredReadOnly { .. })),
                "{} produced {error:?}",
                stringify!($request)
            );
        };
    }
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("data.json", zip::write::SimpleFileOptions::default())?;
    zip.write_all(br#"{"page":{"name":"Imported page","html":"<p>Notes</p>"}}"#)?;
    let imports = ImportRepo::new(repo, &storage, 10_000);
    let pending = imports.store(actor, zip.finish()?.into_inner()).await?;
    for parent in [book.entity.key, chapter.key] {
        let error = imports.run(actor, pending.id, Some(parent), &config).await.err();
        assert!(
            matches!(
                error,
                Some(ImportUploadError::Domain(DomainError::MirroredReadOnly { .. }))
            ),
            "ZIP import into {parent:?} produced {error:?}"
        );
    }

    let guest = repo.public_user().await?;
    assert!(matches!(
        repo.update_page(&guest, page, &edit).await,
        Err(DomainError::Forbidden | DomainError::NotFound)
    ));
    read_only!(repo.update_page(actor, page, &edit));
    read_only!(repo.save_draft(actor, page, &edit));
    read_only!(repo.publish_draft(actor, page, &edit));
    read_only!(repo.destroy_user_draft(actor, page));
    read_only!(repo.set_page_parent(actor, page, None));
    read_only!(repo.set_page_status(actor, page, None));
    read_only!(repo.set_page_frontmatter(actor, page, None));
    read_only!(repo.restore_revision(actor, page, revision));
    read_only!(repo.delete_revision(actor, page, revision));
    read_only!(TagRepo::new(repo).replace(actor, setup.key, &[]));
    read_only!(AttachmentService::new(repo, &storage).link(
        actor,
        page,
        "Guide",
        "https://example.test/guide"
    ));
    let attachments = AttachmentService::new(repo, &storage);
    let ordinary_id = ordinary_page.entity.key.id;
    let attachment = attachments
        .link(actor, ordinary_id, "Guide", "https://example.test/guide")
        .await?;
    read_only!(attachments.api_update(actor, attachment.id, Some(page), None, None, None));

    let image_bytes = fs::read(folder.join("assets/diagram.png"))?;
    let images = ImageService::new(repo, &storage);
    read_only!(images.create(
        actor,
        PageImageKind::Gallery,
        page,
        "diagram.png",
        image_bytes.clone()
    ));
    let image = images
        .create(
            actor,
            PageImageKind::Gallery,
            ordinary_id,
            "diagram.png",
            image_bytes,
        )
        .await?;
    read_only!(images.update_for_page(actor, page, image.id, "Changed image"));
    read_only!(images.delete_for_page(actor, page, image.id));

    // Model media carried over from a legacy system. The ordinary entry points
    // must protect the owner even when called without a page-manager context.
    let mut db = pool.acquire().await?;
    for (name, id) in [("attachments", attachment.id), ("images", image.id)] {
        let table = prefix.quoted_table(pool.kind(), name);
        db.execute(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET uploaded_to=? WHERE id=?"
            )))
            .bind(i64::try_from(page)?)
            .bind(i64::from(id)),
        )
        .await?;
    }
    drop(db);
    read_only!(attachments.update(actor, attachment.id, "Changed attachment", None));
    read_only!(attachments.api_update(actor, attachment.id, Some(ordinary_id), None, None, None));
    read_only!(attachments.delete(actor, attachment.id));
    read_only!(images.rename(actor, image.id, "Changed image"));
    read_only!(images.delete(actor, image.id));
    read_only!(repo.move_page(actor, page, ordinary.entity.key.id, None));
    read_only!(repo.move_page(actor, ordinary_page.entity.key.id, book_id, Some(chapter_id)));
    read_only!(repo.copy_entity(
        actor,
        ordinary_page.entity.key,
        &CopyInput {
            name: "Copy",
            book_id: Some(book_id),
            chapter_id: None
        },
        &references
    ));
    read_only!(repo.create_draft_page(actor, book_id, Some(chapter_id)));
    read_only!(repo.create_chapter(actor, book_id, &input));
    read_only!(repo.update_container(actor, chapter.key, &input));
    read_only!(repo.move_entity(actor, chapter.key, ordinary.entity.key.id, None));
    read_only!(trash.soft_destroy_chapter(actor, chapter_id));
    read_only!(BookSorter::new(repo).update(actor, book_id, &[], Some(1)));
    read_only!(BookSorter::new(repo).update(
        actor,
        book_id,
        &[SortItem {
            key: chapter.key,
            book: book_id,
            chapter: None,
            position: 99
        }],
        None
    ));
    CommentRepo::new(repo)
        .create(actor, page, "<p>A note.</p>", None, "")
        .await?;
    Favourites::new(repo).set(actor, setup.key, true).await?;
    Watches::new(repo)
        .set(actor, setup.key, WatchLevel::Updates)
        .await?;
    repo.update_container(
        actor,
        book.entity.key,
        &ContainerInput {
            name: &book.entity.name,
            description_html: "<p>Read the guide.</p>",
            ..Default::default()
        },
    )
    .await?;
    let deletion = trash.soft_destroy_book(actor, book_id).await?;
    assert!(run(repo, actor, slug, folder, &options).await.is_err());
    trash.restore_from_deletion(actor, deletion).await?;
    let restricted = EntityPermissionRule {
        role_id: 0,
        view: false,
        create: false,
        update: false,
        delete: false,
    };
    for key in [chapter.key, setup.key] {
        PermissionsUpdater::new(repo)
            .update_entity_permissions(actor, key, std::slice::from_ref(&restricted), None)
            .await?;
    }
    let unchanged = snapshot().await?;
    let report = run(repo, actor, slug, folder, &options).await?;
    assert_eq!(report.chapters.unchanged, 2);
    assert_eq!(report.pages.unchanged, first.pages.created);
    assert_eq!(snapshot().await?, unchanged);

    let setup_path = folder.join("guide/setup/2-setup.md");
    let original = fs::read_to_string(&setup_path)?;
    fs::write(&setup_path, original.replace("Start here.", "Start over here."))?;
    assert_eq!(run(repo, actor, slug, folder, &options).await?.pages.updated, 1);
    let renamed = folder.join("guide/setup/early.md");
    fs::rename(&setup_path, &renamed)?;
    run(repo, actor, slug, folder, &options).await?;
    assert_eq!(getter(EntityType::Page, "Two Steps").await?.key, setup.key);
    let before_id = fs::read_to_string(&renamed)?;
    fs::write(&renamed, before_id.replacen("---", "---\nid: two-steps", 1))?;
    run(repo, actor, slug, folder, &options).await?;
    let moved = folder.join("guide/setup/late.md");
    fs::rename(&renamed, &moved)?;
    run(repo, actor, slug, folder, &options).await?;
    fs::write(&moved, &before_id)?;
    run(repo, actor, slug, folder, &options).await?;
    let readme = folder.join("guide/setup/README.md");
    fs::write(&readme, "# Setup notes\n\nRead the steps.")?;
    run(repo, actor, slug, folder, &options).await?;
    assert_eq!(
        getter(EntityType::Page, "Setup notes").await?.key,
        folder_page.key
    );
    fs::remove_file(readme)?;
    run(repo, actor, slug, folder, &options).await?;
    assert_eq!(getter(EntityType::Page, "setup").await?.key, folder_page.key);
    fs::rename(folder.join("guide"), folder.join("start"))?;
    run(repo, actor, slug, folder, &options).await?;
    assert_eq!(
        getter(EntityType::Chapter, "Getting Started").await?.key,
        chapter.key
    );
    assert_eq!(getter(EntityType::Page, "Two Steps").await?.key, setup.key);
    let mut db = pool.acquire().await?;
    let table = prefix.quoted_table(pool.kind(), "entity_permissions");
    for key in [chapter.key, setup.key] {
        let row = db
            .fetch_optional(
                Sql::new(sqlx::AssertSqlSafe(format!(
                    "SELECT COUNT(*) FROM {table} WHERE entity_id=? AND entity_type=? AND role_id=0"
                )))
                .bind(i64::try_from(key.id)?)
                .bind(key.kind.as_str()),
            )
            .await?
            .ok_or("permission count missing")?;
        assert_eq!(row.try_get::<i64, _>(0)?, 1);
    }
    drop(db);
    fs::remove_dir_all(folder.join("start"))?;
    let before_removal = snapshot().await?;
    let error = run(repo, actor, slug, folder, &options)
        .await
        .err()
        .ok_or("restricted removal unexpectedly succeeded")?;
    assert!(error.to_string().contains("start/setup/late.md"));
    assert_eq!(snapshot().await?, before_removal);
    let removed = run(
        repo,
        actor,
        slug,
        folder,
        &options.with_allow_restricted_removal(true),
    )
    .await?;
    assert_eq!(removed.chapters.removed, 1);
    assert!(removed.pages.removed > 1);
    assert!(repo.entity(setup.key).await?.is_none());
    assert!(repo.entity(chapter.key).await?.is_none());
    assert!(matches!(
        TrashCan::new(repo)
            .soft_destroy_page(actor, getter(EntityType::Page, "Field Manual").await?.key.id)
            .await,
        Err(DomainError::MirroredReadOnly { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn chapter_source_rename_requires_update_permission() -> Result {
    use oxshelf_core::{permissions::Permission, roles::RoleInput, users::UserInput};

    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool, prefix);
    let admin = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Field guide",
                ..Default::default()
            },
        )
        .await?;
    let role = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Page editor",
                permissions: &[
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                    Permission::PageUpdateAll,
                ],
                ..Default::default()
            },
        )
        .await?;
    let user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Page editor",
                email: "editor@example.test",
                password: None,
                role_ids: &[role.id],
            },
        )
        .await?;
    let editor = repo.user_context(user.id).await?;
    let folder = tempfile::tempdir()?;
    fs::create_dir(folder.path().join("old"))?;
    fs::write(folder.path().join("old/README.md"), "# Setup")?;
    let slug = &book.entity.slug;
    let options = Options::default();
    run(&repo, &admin, slug, folder.path(), &options).await?;
    let chapters = repo.list_visible_entities(&editor, EntityType::Chapter).await?;
    let chapter = chapters.first().ok_or("chapter missing")?;
    let pages = repo.list_visible_entities(&editor, EntityType::Page).await?;
    let page = pages.first().ok_or("page missing")?;
    let before_chapter = repo.visible_mirror_source(&editor, chapter.key).await?;
    let before_page = repo.visible_mirror_source(&editor, page.key).await?;

    fs::rename(folder.path().join("old"), folder.path().join("new"))?;
    let denied = run(&repo, &editor, slug, folder.path(), &options).await;
    assert!(
        matches!(denied, Err(MirrorError::Domain(DomainError::Forbidden))),
        "expected a forbidden chapter update, got {denied:?}"
    );
    assert_eq!(
        repo.visible_mirror_source(&editor, chapter.key).await?,
        before_chapter
    );
    assert_eq!(repo.visible_mirror_source(&editor, page.key).await?, before_page);

    let applied = run(&repo, &admin, slug, folder.path(), &options).await?;
    assert_eq!(applied.chapters.updated, 1);
    assert_eq!(
        repo.visible_mirror_source(&admin, chapter.key).await?,
        Some(("new".into(), None))
    );
    Ok(())
}

#[tokio::test]
async fn skip_oversized_handles_phase_one_phase_two_final_plan_and_folder_readme() -> Result {
    use oxshelf_core::mirror::{plan::Warning, render::LinkKind};

    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool, prefix).with_auth_options(&config);
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Manual",
                ..Default::default()
            },
        )
        .await?;
    let folder = tempfile::tempdir()?;
    fs::create_dir_all(folder.path().join("long-chapter-for-real-slug/sub"))?;
    fs::write(
        folder.path().join("long-chapter-for-real-slug/README.md"),
        "# A Very Long Chapter Name For Real Slug Allocation\n\nIntro.\n",
    )?;
    fs::write(
        folder.path().join("long-chapter-for-real-slug/sub/child.md"),
        "# Child\n\nSibling page.\n",
    )?;
    // Phase-1 oversized deeper folder README: skipping it must regenerate folder:.../sub.
    fs::write(
        folder.path().join("long-chapter-for-real-slug/sub/README.md"),
        format!("# Deep Readme\n\n<p id=\"r1\">{}</p>\n", "x".repeat(2_097_118)),
    )?;
    // Phase-1 oversized by bytes (> 2 MiB HTML, <= 2 MiB on disk).
    fs::write(
        folder.path().join("phase1-bytes.md"),
        format!("# Phase 1 Bytes\n\n<p id=\"b1\">{}</p>\n", "x".repeat(2_097_116)),
    )?;
    // Phase-1 oversized by nesting depth (> 128 levels, "other" limit).
    fs::write(
        folder.path().join("phase1-depth.md"),
        format!(
            "# Phase 1 Depth\n\n<p id=\"d1\">top</p>{}deep{}\n",
            "<div>".repeat(200),
            "</div>".repeat(200)
        ),
    )?;
    // Phase-2 oversized: fits phase-1 (< 2 MiB), crosses 2 MiB once links to
    // guide.md expand to full wiki URLs.
    let p2_links = r#"<p><a href="guide.md">1</a><a href="guide.md">2</a><a href="guide.md">3</a></p>"#;
    let p2_pad = LIMIT - (p2_links.len() + "<p></p>".len()) - 4;
    fs::write(
        folder.path().join("phase2-links.md"),
        format!("{p2_links}<p>{}</p>", "y".repeat(p2_pad)),
    )?;
    // Apply-time final_plan oversized: chapter without README gets symbolic slug
    // "new-N" in initial plan, then real slug "a-very-long-chapter-slug-directory"
    // inside the write transaction, pushing this page across 2 MiB only in final_plan!
    fs::create_dir_all(folder.path().join("a-very-long-chapter-slug-directory"))?;
    fs::write(
        folder.path().join("a-very-long-chapter-slug-directory/note.md"),
        "# Note\n\nInside chapter.\n",
    )?;
    let chapter_link = r#"<p><a href="a-very-long-chapter-slug-directory/">Chapter</a></p>"#;
    // Symbolic chapter URL: https://wiki.example.test/books/manual/chapter/new-6 (56 B)
    // Real chapter URL:     https://wiki.example.test/books/manual/chapter/a-very-long-chapter-slug-directory (85 B)
    // Original href:        a-very-long-chapter-slug-directory/ (35 B)
    // Expansion in initial: +21 B; expansion in final_plan: +50 B.
    let fp_pad = LIMIT - (chapter_link.len() + "<p></p>".len()) - 30;
    fs::write(
        folder.path().join("final-plan-edge.md"),
        format!("{chapter_link}<p>{}</p>", "z".repeat(fp_pad)),
    )?;
    fs::write(
        folder.path().join("guide.md"),
        concat!(
            "# Guide\n\n",
            "[Bytes](phase1-bytes.md) ",
            "[Depth](phase1-depth.md) ",
            "[SubReadme](long-chapter-for-real-slug/sub/README.md) ",
            "[SubDir](long-chapter-for-real-slug/sub/) ",
            "[PhaseTwo](phase2-links.md) ",
            "[FinalEdge](final-plan-edge.md)\n",
        ),
    )?;

    // Default (skip_oversized = false) must fail closed and save nothing.
    assert!(
        run(
            &repo,
            &actor,
            &book.entity.slug,
            folder.path(),
            &Options::default()
        )
        .await
        .is_err()
    );
    assert!(
        repo.list_visible_entities(&actor, EntityType::Page)
            .await?
            .is_empty()
    );

    let skip_opts = Options::default().with_skip_oversized(true);
    // Dry-run uses symbolic chapter slugs (`new-N`), so `final-plan-edge.md` fits
    // the initial plan and only overflows once real chapter slugs are allocated.
    let dry_report = run(
        &repo,
        &actor,
        &book.entity.slug,
        folder.path(),
        &skip_opts.clone().with_dry_run(true),
    )
    .await?;
    assert!(
        !dry_report
            .warnings
            .iter()
            .any(|w| matches!(w, Warning::Oversized(p) if p.path == "final-plan-edge.md")),
        "final-plan-edge.md must fit the initial symbolic plan so apply exercises the final_plan rollback path"
    );

    let report = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    // Kept pages: guide.md, long-chapter-for-real-slug/README.md, generated folder page "sub",
    // long-chapter-for-real-slug/sub/child.md, a-very-long-chapter-slug-directory/note.md = 5 pages.
    assert_eq!(report.pages.created, 5, "{report}");
    assert_eq!(report.chapters.created, 2, "{report}");

    let oversized_paths: Vec<(&str, &str)> = report
        .warnings
        .iter()
        .filter_map(|w| match w {
            Warning::Oversized(p) => Some((p.path.as_str(), p.limit)),
            _ => None,
        })
        .collect();
    assert_eq!(
        oversized_paths,
        vec![
            ("final-plan-edge.md", "bytes"),
            ("long-chapter-for-real-slug/sub/README.md", "bytes"),
            ("phase1-bytes.md", "bytes"),
            ("phase1-depth.md", "other"),
            ("phase2-links.md", "bytes"),
        ]
    );
    let skipped_links: Vec<&str> = report
        .unresolved
        .iter()
        .filter(|issue| issue.kind == LinkKind::Skipped)
        .map(|issue| issue.link.as_str())
        .collect();
    assert_eq!(
        skipped_links,
        vec![
            "phase1-bytes.md",
            "phase1-depth.md",
            "long-chapter-for-real-slug/sub/README.md",
            "phase2-links.md",
            "final-plan-edge.md",
        ]
    );

    // Check stored guide.md kept link text without href for every skipped page,
    // and still linked to the regenerated sub folder page.
    let pages = repo.list_visible_entities(&actor, EntityType::Page).await?;
    assert_eq!(
        pages.len(),
        5,
        "no orphaned drafts may remain after final_plan rollback"
    );
    let guide_row = pages
        .iter()
        .find(|row| row.name == "Guide")
        .ok_or("missing guide")?;
    let guide_page = repo.page(guide_row.key.id).await?.ok_or("missing guide page")?;
    for label in ["Bytes", "Depth", "SubReadme", "PhaseTwo", "FinalEdge"] {
        assert!(
            guide_page.html.contains(&format!("<a>{label}</a>")),
            "expected stripped href keeping text for {label} in {}",
            guide_page.html
        );
    }
    let sub_folder_page = pages
        .iter()
        .find(|row| row.name == "sub")
        .ok_or("missing regenerated folder page sub")?;
    assert!(
        guide_page
            .html
            .contains(&format!("/link/{}\">SubDir</a>", sub_folder_page.key.id)),
        "{}",
        guide_page.html
    );

    // Second run unchanged must perform zero writes while still reporting skipped pages/links.
    let repeat = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    assert!(!repeat.has_changes());
    assert_eq!(repeat.pages.unchanged, 5);
    assert_eq!(
        repeat
            .warnings
            .iter()
            .filter(|w| matches!(w, Warning::Oversized(_)))
            .count(),
        5
    );
    assert_eq!(
        repeat
            .unresolved
            .iter()
            .filter(|i| i.kind == LinkKind::Skipped)
            .count(),
        5
    );
    Ok(())
}

#[tokio::test]
async fn skip_oversized_removes_earlier_copies_and_keeps_restricted_guard_and_fatal_errors() -> Result {
    use oxshelf_core::mirror::{plan::PlanError, render::LinkKind};

    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool, prefix);
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Manual",
                ..Default::default()
            },
        )
        .await?;
    let folder = tempfile::tempdir()?;
    fs::write(
        folder.path().join("guide.md"),
        "# Guide\n\n[Growing](growing.md) [Restricted](restricted.md)\n",
    )?;
    fs::write(folder.path().join("growing.md"), "# Growing\n\nSmall.\n")?;
    fs::write(folder.path().join("restricted.md"), "# Restricted\n\nSmall.\n")?;

    let first = run(
        &repo,
        &actor,
        &book.entity.slug,
        folder.path(),
        &Options::default(),
    )
    .await?;
    assert_eq!(first.pages.created, 3);
    let pages = repo.list_visible_entities(&actor, EntityType::Page).await?;
    let restricted_row = pages
        .iter()
        .find(|row| row.name == "Restricted")
        .ok_or("missing restricted page")?;
    PermissionsUpdater::new(&repo)
        .update_entity_permissions(
            &actor,
            restricted_row.key,
            &[EntityPermissionRule {
                role_id: 0,
                view: false,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;

    // Both pages now exceed the nesting depth limit.
    let too_deep = format!("{}deep{}", "<div>".repeat(200), "</div>".repeat(200));
    fs::write(folder.path().join("growing.md"), &too_deep)?;
    fs::write(folder.path().join("restricted.md"), &too_deep)?;

    // Without --allow-restricted-removal, skipping restricted.md must refuse removal and save nothing.
    let skip_only = Options::default().with_skip_oversized(true);
    let restricted_err = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_only)
        .await
        .expect_err("restricted oversized page must refuse removal");
    assert!(
        matches!(restricted_err, MirrorError::Plan(PlanError::Restricted(ref rows)) if rows.len() == 1 && rows[0].source_path == "restricted.md"),
        "{restricted_err:?}"
    );
    assert_eq!(
        repo.list_visible_entities(&actor, EntityType::Page).await?.len(),
        3
    );

    // With --allow-restricted-removal + --skip-oversized, both earlier copies are removed cleanly.
    let allow_both = Options::default()
        .with_skip_oversized(true)
        .with_allow_restricted_removal(true);
    let removed = run(&repo, &actor, &book.entity.slug, folder.path(), &allow_both).await?;
    assert_eq!(removed.pages.removed, 2);
    assert_eq!(removed.pages.updated, 1);
    assert_eq!(
        removed
            .unresolved
            .iter()
            .filter(|i| i.kind == LinkKind::Skipped)
            .count(),
        2
    );
    assert_eq!(
        repo.list_visible_entities(&actor, EntityType::Page).await?.len(),
        1
    );

    // Non-oversized errors (bad YAML, unstable HTML) must still fail closed under --skip-oversized.
    fs::write(folder.path().join("bad.md"), "---\nid: []\n---\n# Bad")?;
    let yaml_err = run(&repo, &actor, &book.entity.slug, folder.path(), &allow_both)
        .await
        .expect_err("YAML error must fail even with --skip-oversized");
    let yaml_msg = yaml_err.to_string();
    assert!(yaml_msg.contains("bad.md"), "{yaml_msg}");
    assert!(!yaml_msg.contains("growing.md"), "{yaml_msg}");
    fs::remove_file(folder.path().join("bad.md"))?;

    fs::write(
        folder.path().join("unstable.md"),
        format!("<!-- draft -->{}Read.", "\u{feff}".repeat(5)),
    )?;
    let unstable_err = run(&repo, &actor, &book.entity.slug, folder.path(), &allow_both)
        .await
        .expect_err("unstable HTML must fail even with --skip-oversized");
    assert!(unstable_err.to_string().contains("unstable.md"), "{unstable_err}");
    fs::remove_file(folder.path().join("unstable.md"))?;

    // Duplicate ID between a valid file and a phase-one oversized file must fail
    // closed even under `--skip-oversized` (identities checked before rendering).
    fs::write(
        folder.path().join("valid-dup.md"),
        "---\nid: shared-id\n---\n# Valid\n",
    )?;
    fs::write(
        folder.path().join("oversized-dup.md"),
        format!(
            "---\nid: shared-id\n---\n# Oversized\n\n<p id=\"d1\">x</p>{}deep{}\n",
            "<div>".repeat(200),
            "</div>".repeat(200)
        ),
    )?;
    let dup_err = run(&repo, &actor, &book.entity.slug, folder.path(), &allow_both)
        .await
        .expect_err("duplicate ID with oversized file must still fail");
    let dup_msg = dup_err.to_string();
    assert!(
        dup_msg.contains("duplicate Markdown identity")
            && dup_msg.contains("oversized-dup.md")
            && dup_msg.contains("valid-dup.md"),
        "{dup_msg}"
    );
    Ok(())
}

#[tokio::test]
async fn skip_oversized_preserves_idempotence_when_symbolic_url_would_exceed_limit() -> Result {
    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool, prefix).with_auth_options(&config);
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Manual",
                ..Default::default()
            },
        )
        .await?;
    let folder = tempfile::tempdir()?;
    fs::write(folder.path().join("target.md"), "# Target\n")?;
    // Link to new page `target.md`:
    //   href="target.md"                          -> 9 B
    //   real URL: https://wiki.example.test/link/1     -> 31 B (+22 B)
    //   symbolic: https://wiki.example.test/link/new-2 -> 35 B (+26 B)
    // Pad so real URL lands at LIMIT - 2 (fits!) while symbolic `/link/new-2` would be LIMIT + 2.
    let link = r#"<p><a href="target.md">T</a></p>"#;
    let pad = LIMIT - (link.len() + "<p></p>".len()) - 24;
    fs::write(
        folder.path().join("edge.md"),
        format!("{link}<p>{}</p>", "x".repeat(pad)),
    )?;

    let skip_opts = Options::default().with_skip_oversized(true);
    let first = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    assert_eq!(
        first.pages.created, 2,
        "edge.md must fit with real ID on run 1: {first}"
    );
    assert!(first.warnings.is_empty(), "{first}");

    let second = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    assert!(!second.has_changes(), "second run must be idempotent: {second}");
    assert_eq!(second.pages.unchanged, 2);
    assert_eq!(second.pages.created, 0);
    Ok(())
}

#[tokio::test]
async fn skip_oversized_preserves_idempotence_across_sqlite_id_digit_boundary() -> Result {
    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool.clone(), prefix.clone()).with_auth_options(&config);
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Manual",
                ..Default::default()
            },
        )
        .await?;
    // Advance the SQLite entity allocator so the next allocated ID is exactly 9.
    let mut seq_tx = pool.begin_write().await?;
    loop {
        let next = seq_tx.allocate_sqlite_entity_id(&prefix).await?;
        if next >= 8 {
            assert_eq!(next, 8);
            break;
        }
    }
    seq_tx.commit().await?;

    let folder = tempfile::tempdir()?;
    fs::write(folder.path().join("target.md"), "# Target\n")?;
    // `edge.md` sorts before `target.md`, so Pass 1 allocates `edge.md` = 9 and
    // `target.md` = 10. Pad `edge.md` to fit exact `LIMIT` with `/link/9` (1 digit,
    // including the trailing `\n` from Markdown rendering) and overflow to
    // `LIMIT + 1` with `/link/10` (2 digits).
    let link = r#"<p><a href="target.md">T</a></p>"#;
    let url_1 = "https://wiki.example.test/link/9";
    let overhead = "<p></p>\n".len() + link.len() - "target.md".len() + url_1.len();
    let pad = LIMIT - overhead;
    fs::write(
        folder.path().join("edge.md"),
        format!("{link}<p>{}</p>", "x".repeat(pad)),
    )?;

    let skip_opts = Options::default().with_skip_oversized(true);
    // Dry run uses lower-bound 1-digit `/link/2`, proving `edge.md` fits any 1-digit ID.
    let dry = run(
        &repo,
        &actor,
        &book.entity.slug,
        folder.path(),
        &skip_opts.clone().with_dry_run(true),
    )
    .await?;
    assert_eq!(dry.pages.created, 2, "edge.md must fit 1-digit IDs: {dry}");
    assert!(dry.warnings.is_empty(), "{dry}");

    let first = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    assert_eq!(first.pages.created, 1, "only target.md should commit: {first}");
    assert!(
        first
            .warnings
            .iter()
            .any(|w| matches!(w, Warning::Oversized(page) if page.path == "edge.md")),
        "edge.md should be skipped after real-ID overflow: {first}"
    );

    // An unchanged second run must remain idempotent (target.md must not have rolled
    // back to ID 9 and caused run 2 to create edge.md).
    let second = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    assert!(!second.has_changes(), "second run must be idempotent: {second}");
    assert_eq!(second.pages.created, 0);
    assert_eq!(second.pages.unchanged, 1);
    assert!(
        second
            .warnings
            .iter()
            .any(|w| matches!(w, Warning::Oversized(page) if page.path == "edge.md")),
        "{second}"
    );
    Ok(())
}

#[tokio::test]
async fn skip_oversized_terminates_and_stays_idempotent_on_cyclic_chapters_and_chains() -> Result {
    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool.clone(), prefix.clone()).with_auth_options(&config);
    let actor = repo.user_context(1).await?;

    // 1. Cyclic chapters A -> B -> C -> A plus A -> D, padded to fit `/chapter/a`
    //    but overflow real chapter slugs (`alpha-chapter`, `beta-chapter`, `gamma-chapter`).
    let cyclic_book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Cyclic",
                ..Default::default()
            },
        )
        .await?;
    let mut seq_tx = pool.begin_write().await?;
    while seq_tx.allocate_sqlite_entity_id(&prefix).await? < 9 {}
    seq_tx.commit().await?;

    let cyclic_dir = tempfile::tempdir()?;
    fs::create_dir_all(cyclic_dir.path().join("alpha-chapter"))?;
    fs::create_dir_all(cyclic_dir.path().join("beta-chapter"))?;
    fs::create_dir_all(cyclic_dir.path().join("gamma-chapter"))?;
    let short_chap = "https://wiki.example.test/books/cyclic/chapter/a";
    let link_to = |rel: &str| format!(r#"<p><a href="{rel}">Next</a></p>"#);
    // D fits exact LIMIT at `/link/1` (including trailing `\n`), overflows at 2-digit real IDs.
    let d_link = r#"<p><a href="d.md">D</a></p>"#;
    let url_1 = "https://wiki.example.test/link/1";
    let pad_d = LIMIT - ("<p></p>\n".len() + d_link.len() - "d.md".len() + url_1.len());
    fs::write(
        cyclic_dir.path().join("d.md"),
        format!("{d_link}<p>{}</p>", "d".repeat(pad_d)),
    )?;
    // A links to B (`../beta-chapter/`) and D (`../d.md`), overflowing even `/chapter/a` + `/link/1`,
    // while B and C fit `/chapter/a` and overflow real slugs (`beta-chapter`, `gamma-chapter`, `alpha-chapter`).
    let a_links = format!(
        "{}{}",
        link_to("../beta-chapter/"),
        r#"<p><a href="../d.md">D</a></p>"#
    );
    let a_min = "<p></p>\n".len() + a_links.len() - "../beta-chapter/".len() - "../d.md".len()
        + short_chap.len()
        + url_1.len();
    fs::write(
        cyclic_dir.path().join("alpha-chapter/page.md"),
        format!("{a_links}<p>{}</p>", "a".repeat(LIMIT - a_min + 2)),
    )?;
    for (dir, target) in [
        ("beta-chapter/page.md", "../gamma-chapter/"),
        ("gamma-chapter/page.md", "../alpha-chapter/"),
    ] {
        let link = link_to(target);
        let min_len = "<p></p>\n".len() + link.len() - target.len() + short_chap.len();
        fs::write(
            cyclic_dir.path().join(dir),
            format!("{link}<p>{}</p>", "c".repeat(LIMIT - min_len)),
        )?;
    }

    let skip_opts = Options::default().with_skip_oversized(true);
    let dry = run(
        &repo,
        &actor,
        &cyclic_book.entity.slug,
        cyclic_dir.path(),
        &skip_opts.clone().with_dry_run(true),
    )
    .await?;
    assert_eq!(
        dry.pages.created, 3,
        "B, C, and D must fit lower-bound URLs while A overflows: {dry}"
    );
    assert_eq!(dry.warnings.len(), 1, "{dry}");

    let first = run(
        &repo,
        &actor,
        &cyclic_book.entity.slug,
        cyclic_dir.path(),
        &skip_opts,
    )
    .await?;
    assert_eq!(first.pages.created, 0, "all four cyclic pages overflow: {first}");
    assert_eq!(first.warnings.len(), 4, "{first}");
    let second = run(
        &repo,
        &actor,
        &cyclic_book.entity.slug,
        cyclic_dir.path(),
        &skip_opts,
    )
    .await?;
    assert!(!second.has_changes(), "cyclic rerun must be idempotent: {second}");
    assert_eq!(second.warnings.len(), 4, "{second}");

    // 2. Chained links `a.md -> b.md -> c.md -> d.md` with 2-digit IDs:
    //    `a.md` overflows even `/link/1`; `b.md` and `c.md` fit 1-digit IDs only.
    //    Run 1 and Run 2 must pick the exact same survivors (`d.md` only).
    let chain_book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Chain",
                ..Default::default()
            },
        )
        .await?;
    let chain_dir = tempfile::tempdir()?;
    fs::write(chain_dir.path().join("d.md"), "# D\n")?;
    let link_b = r#"<p><a href="b.md">B</a></p>"#;
    let pad_a = LIMIT - ("<p></p>\n".len() + link_b.len() - "b.md".len() + url_1.len()) + 2;
    fs::write(
        chain_dir.path().join("a.md"),
        format!("{link_b}<p>{}</p>", "a".repeat(pad_a)),
    )?;
    for (file, target) in [("b.md", "c.md"), ("c.md", "d.md")] {
        let link = format!(r#"<p><a href="{target}">T</a></p>"#);
        let pad = LIMIT - ("<p></p>\n".len() + link.len() - target.len() + url_1.len());
        fs::write(
            chain_dir.path().join(file),
            format!("{link}<p>{}</p>", "x".repeat(pad)),
        )?;
    }

    let c1 = run(
        &repo,
        &actor,
        &chain_book.entity.slug,
        chain_dir.path(),
        &skip_opts,
    )
    .await?;
    assert_eq!(c1.pages.created, 1, "only d.md should commit on run 1: {c1}");
    assert_eq!(c1.warnings.len(), 3, "{c1}");
    let c2 = run(
        &repo,
        &actor,
        &chain_book.entity.slug,
        chain_dir.path(),
        &skip_opts,
    )
    .await?;
    assert!(!c2.has_changes(), "chained rerun must be idempotent: {c2}");
    assert_eq!(c2.pages.unchanged, 1, "{c2}");
    assert_eq!(c2.warnings.len(), 3, "{c2}");
    Ok(())
}

#[tokio::test]
async fn skip_oversized_keeps_existing_page_when_skipped_new_target_grows_across_runs() -> Result {
    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool.clone(), prefix.clone()).with_auth_options(&config);
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Existing",
                ..Default::default()
            },
        )
        .await?;
    // Advance SQLite allocator so next entity ID is 9.
    let mut seq_tx = pool.begin_write().await?;
    while seq_tx.allocate_sqlite_entity_id(&prefix).await? < 8 {}
    seq_tx.commit().await?;

    let folder = tempfile::tempdir()?;
    // `a_other.md` (ID 9) -> `target.md` (ID 10): overflows on Pass 0.
    // `z.md` (ID 11) -> `a_other.md`: fits `/link/9` on Run 1 Pass 0, commits in Pass 1
    // with `a_other.md` skipped. On Run 2, `a_other.md` gets a 2-digit trial ID (>= 14)
    // which would overflow `z.md` too — preferring `New` exclusions keeps `z.md` intact!
    fs::write(folder.path().join("target.md"), "# Target\n")?;
    let link_target = r#"<p><a href="target.md">T</a></p>"#;
    let url_9 = "https://wiki.example.test/link/9";
    let pad_other = LIMIT - ("<p></p>\n".len() + link_target.len() - "target.md".len() + url_9.len());
    fs::write(
        folder.path().join("a_other.md"),
        format!("{link_target}<p>{}</p>", "o".repeat(pad_other)),
    )?;
    let link_other = r#"<p><a href="a_other.md">O</a></p>"#;
    let pad_z = LIMIT - ("<p></p>\n".len() + link_other.len() - "a_other.md".len() + url_9.len());
    fs::write(
        folder.path().join("z.md"),
        format!("{link_other}<p>{}</p>", "z".repeat(pad_z)),
    )?;

    let skip_opts = Options::default().with_skip_oversized(true);
    let first = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    assert_eq!(first.pages.created, 2, "target.md and z.md must commit: {first}");
    assert_eq!(first.warnings.len(), 1, "{first}");

    let second = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    assert!(
        !second.has_changes(),
        "second run must keep z.md intact: {second}"
    );
    assert_eq!(second.pages.unchanged, 2, "{second}");
    assert_eq!(second.pages.removed, 0, "{second}");
    assert_eq!(second.warnings.len(), 1, "{second}");
    Ok(())
}

#[tokio::test]
async fn skip_oversized_preserves_idempotence_with_colliding_chapter_slugs() -> Result {
    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool, prefix).with_auth_options(&config);
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Guide",
                ..Default::default()
            },
        )
        .await?;

    let folder = tempfile::tempdir()?;
    fs::create_dir_all(folder.path().join("Chap"))?;
    fs::create_dir_all(folder.path().join("chap"))?;
    // `Chap` takes slug `chap`; `chap` collides and gets `chap-XXX`.
    // Both `Chap/a.md` (linking to `../chap/`) and `edge.md` (linking to `Chap/`)
    // fit `/books/guide/chapter/chap` exactly and overflow `/books/guide/chapter/chap-XXX`.
    let short_url = "https://wiki.example.test/books/guide/chapter/chap";
    let a_link = r#"<p><a href="../chap/">C</a></p>"#;
    let a_pad = LIMIT - ("<p></p>\n".len() + a_link.len() - "../chap/".len() + short_url.len());
    fs::write(
        folder.path().join("Chap/a.md"),
        format!("{a_link}<p>{}</p>", "a".repeat(a_pad)),
    )?;
    fs::write(folder.path().join("chap/b.md"), "# B\n")?;
    let edge_link = r#"<p><a href="Chap/">C</a></p>"#;
    let edge_pad = LIMIT - ("<p></p>\n".len() + edge_link.len() - "Chap/".len() + short_url.len());
    fs::write(
        folder.path().join("edge.md"),
        format!("{edge_link}<p>{}</p>", "e".repeat(edge_pad)),
    )?;

    let skip_opts = Options::default().with_skip_oversized(true);
    let first = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    assert_eq!(first.chapters.created, 1, "only chap should commit: {first}");
    assert_eq!(
        first.pages.created, 2,
        "chap/b.md and edge.md should commit while Chap/a.md is skipped: {first}"
    );
    assert_eq!(first.warnings.len(), 1, "{first}");
    assert!(
        matches!(&first.warnings[0], Warning::Oversized(page) if page.path == "Chap/a.md"),
        "{first}"
    );

    // Second unchanged run must be 100% idempotent (must not give `chap` the short slug,
    // let `Chap/a.md` fit, push `Chap` to a suffix, and delete `edge.md`).
    let second = run(&repo, &actor, &book.entity.slug, folder.path(), &skip_opts).await?;
    assert!(!second.has_changes(), "second run must be idempotent: {second}");
    assert_eq!(second.chapters.unchanged, 1, "{second}");
    assert_eq!(second.pages.unchanged, 2, "{second}");
    assert_eq!(second.pages.removed, 0, "{second}");
    assert_eq!(second.warnings.len(), 1, "{second}");
    assert!(
        matches!(&second.warnings[0], Warning::Oversized(page) if page.path == "Chap/a.md"),
        "{second}"
    );
    Ok(())
}

#[tokio::test]
async fn skip_oversized_preserves_idempotence_when_removed_chapter_frees_colliding_slug() -> Result {
    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool, prefix).with_auth_options(&config);
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Guide",
                ..Default::default()
            },
        )
        .await?;

    let initial = tempfile::tempdir()?;
    fs::create_dir_all(initial.path().join("Chap"))?;
    fs::write(initial.path().join("Chap/old.md"), "# Old\n")?;
    let skip_opts = Options::default().with_skip_oversized(true);
    let first = run(&repo, &actor, &book.entity.slug, initial.path(), &skip_opts).await?;
    assert_eq!(first.chapters.created, 1);
    assert_eq!(first.pages.created, 1);

    // Replace `Chap/old.md` with unrelated `chap/new.md` linking to `../chap/`,
    // padded to fit `/books/guide/chapter/chap` exactly and overflow a suffixed slug.
    let next = tempfile::tempdir()?;
    fs::create_dir_all(next.path().join("chap"))?;
    let short_url = "https://wiki.example.test/books/guide/chapter/chap";
    let link = r#"<p><a href="../chap/">C</a></p>"#;
    let pad = LIMIT - ("<p></p>\n".len() + link.len() - "../chap/".len() + short_url.len());
    fs::write(
        next.path().join("chap/new.md"),
        format!("{link}<p>{}</p>", "n".repeat(pad)),
    )?;

    let replaced = run(&repo, &actor, &book.entity.slug, next.path(), &skip_opts).await?;
    assert_eq!(
        replaced.chapters.created, 1,
        "new chap should reuse freed slug `chap`: {replaced}"
    );
    assert_eq!(replaced.chapters.removed, 1, "{replaced}");
    assert_eq!(
        replaced.pages.created, 1,
        "chap/new.md should commit immediately with slug `chap`: {replaced}"
    );
    assert!(replaced.warnings.is_empty(), "{replaced}");

    let chapters = repo.list_visible_entities(&actor, EntityType::Chapter).await?;
    assert_eq!(chapters.len(), 1);
    assert_eq!(chapters[0].slug, "chap");

    let rerun = run(&repo, &actor, &book.entity.slug, next.path(), &skip_opts).await?;
    assert!(!rerun.has_changes(), "rerun must be idempotent: {rerun}");
    assert!(rerun.warnings.is_empty(), "{rerun}");
    Ok(())
}

#[tokio::test]
async fn skip_oversized_rewrites_external_links_to_preserved_renamed_chapter_slug() -> Result {
    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool, prefix).with_auth_options(&config);
    let actor = repo.user_context(1).await?;
    let mirrored = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Guide",
                ..Default::default()
            },
        )
        .await?;
    let external = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "External",
                ..Default::default()
            },
        )
        .await?;

    // Seed two existing mirrored chapters: `Chap` (already holding slug `chap`)
    // and `origin` (slug `origin`), with an external page linking to
    // `/books/guide/chapter/origin`.
    let initial = tempfile::tempdir()?;
    fs::create_dir_all(initial.path().join("Chap"))?;
    fs::write(initial.path().join("Chap/a.md"), "# A\n")?;
    fs::create_dir_all(initial.path().join("origin"))?;
    fs::write(
        initial.path().join("origin/keep.md"),
        "---\nid: keep-1\n---\n# Keep\n",
    )?;
    let skip_opts = Options::default().with_skip_oversized(true);
    run(&repo, &actor, &mirrored.entity.slug, initial.path(), &skip_opts).await?;

    let repo_with_hooks = repo
        .clone()
        .with_domain_hook(ReferenceUpdater::from_config(&config));
    let ext_page = repo_with_hooks
        .create_page(
            &actor,
            external.entity.key.id,
            None,
            &PageInput {
                name: Some("Referrer"),
                html: Some(
                    r#"<p><a href="https://wiki.example.test/books/guide/chapter/origin">Origin</a></p>"#,
                ),
                ..Default::default()
            },
        )
        .await?;

    // Rename `origin/` -> `chap/` (same page `keep-1` matches existing chapter via majority)
    // while `Chap` still holds slug `chap` on Pass 0 (pushing renamed `chap` to `chap-XXX`)
    // and `Chap/a.md` overflows against `chap-XXX`. On Pass 1, `Chap/a.md` is skipped and
    // `Chap` moves into removals, yet renamed `chap` preserves `chap-XXX` BEFORE rename hooks
    // run, so the external link must point directly to `chap-XXX`.
    let next = tempfile::tempdir()?;
    fs::create_dir_all(next.path().join("Chap"))?;
    fs::create_dir_all(next.path().join("chap"))?;
    fs::write(next.path().join("chap/keep.md"), "---\nid: keep-1\n---\n# Keep\n")?;
    let short_url = "https://wiki.example.test/books/guide/chapter/chap";
    let a_link = r#"<p><a href="../chap/">C</a></p>"#;
    let a_pad = LIMIT - ("<p></p>\n".len() + a_link.len() - "../chap/".len() + short_url.len());
    fs::write(
        next.path().join("Chap/a.md"),
        format!("{a_link}<p>{}</p>", "a".repeat(a_pad)),
    )?;

    let report = run(
        &repo_with_hooks,
        &actor,
        &mirrored.entity.slug,
        next.path(),
        &skip_opts,
    )
    .await?;
    assert_eq!(report.warnings.len(), 1, "{report}");

    let chapters = repo.list_visible_entities(&actor, EntityType::Chapter).await?;
    let chapter = chapters
        .iter()
        .find(|c| c.book_id == Some(mirrored.entity.key.id))
        .ok_or("missing renamed chapter")?;
    assert!(
        chapter.slug.starts_with("chap-") && chapter.slug.len() > "chap".len(),
        "renamed chapter must preserve suffixed slug across retry, got `{}`",
        chapter.slug
    );
    let expected_url = format!(
        "https://wiki.example.test/books/{}/chapter/{}",
        mirrored.entity.slug, chapter.slug
    );
    let refreshed_ext = repo
        .page(ext_page.entity.key.id)
        .await?
        .ok_or("missing external page")?;
    assert!(
        refreshed_ext.html.contains(&expected_url),
        "external link must match final preserved chapter slug `{}`: {}",
        chapter.slug,
        refreshed_ext.html
    );
    Ok(())
}

#[tokio::test]
async fn skip_oversized_preserves_idempotence_on_out_of_order_chapter_renames() -> Result {
    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool, prefix)
        .with_auth_options(&config)
        .with_domain_hook(ReferenceUpdater::from_config(&config));
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Guide",
                ..Default::default()
            },
        )
        .await?;

    // Seed two existing chapters: `Chap` (slug `chap`) and `origin` (slug `origin`),
    // each identified by an explicit page ID so folder rename keeps the chapter ID.
    let initial = tempfile::tempdir()?;
    fs::create_dir_all(initial.path().join("Chap"))?;
    fs::write(initial.path().join("Chap/a.md"), "---\nid: chap-a\n---\n# A\n")?;
    fs::create_dir_all(initial.path().join("origin"))?;
    fs::write(
        initial.path().join("origin/self.md"),
        "---\nid: origin-self\n---\n# Self\n",
    )?;
    let skip_opts = Options::default().with_skip_oversized(true);
    run(&repo, &actor, &book.entity.slug, initial.path(), &skip_opts).await?;

    // Rename `origin` -> `chap` (which sorts BEFORE `z`!) and `Chap` -> `z`.
    // Pad `chap/self.md` (linking to `../chap/`) to fit `/books/guide/chapter/chap`
    // exactly and overflow any suffixed slug. `Chap -> z` must release `chap` before
    // `origin -> chap` allocates its slug so `chap/self.md` fits on Run 1.
    let next = tempfile::tempdir()?;
    fs::create_dir_all(next.path().join("z"))?;
    fs::write(next.path().join("z/a.md"), "---\nid: chap-a\n---\n# A\n")?;
    fs::create_dir_all(next.path().join("chap"))?;
    let short_url = "https://wiki.example.test/books/guide/chapter/chap";
    let front_matter = "---\nid: origin-self\n---\n";
    let link = r#"<p><a href="../chap/">Self</a></p>"#;
    let pad = LIMIT - ("<p></p>\n".len() + link.len() - "../chap/".len() + short_url.len());
    fs::write(
        next.path().join("chap/self.md"),
        format!("{front_matter}{link}<p>{}</p>", "s".repeat(pad)),
    )?;

    let first = run(&repo, &actor, &book.entity.slug, next.path(), &skip_opts).await?;
    assert_eq!(first.chapters.removed, 0, "{first}");
    assert_eq!(first.pages.removed, 0, "{first}");
    assert!(
        first.warnings.is_empty(),
        "chap/self.md must fit short slug on run 1: {first}"
    );

    let chapters = repo.list_visible_entities(&actor, EntityType::Chapter).await?;
    let mut slugs: Vec<_> = chapters
        .iter()
        .map(|c| (c.name.as_str(), c.slug.as_str()))
        .collect();
    slugs.sort();
    assert_eq!(slugs, vec![("chap", "chap"), ("z", "z")]);

    let second = run(&repo, &actor, &book.entity.slug, next.path(), &skip_opts).await?;
    assert!(!second.has_changes(), "second run must be idempotent: {second}");
    assert!(second.warnings.is_empty(), "{second}");
    Ok(())
}

#[tokio::test]
async fn mirror_rebinds_unchanged_html_reference_edges_when_chapter_slug_is_reused() -> Result {
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool.clone(), prefix.clone())
        .with_auth_options(&config)
        .with_domain_hook(ReferenceUpdater::from_config(&config));
    let actor = repo.user_context(1).await?;
    let book = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Guide",
                ..Default::default()
            },
        )
        .await?;

    let initial = tempfile::tempdir()?;
    fs::create_dir_all(initial.path().join("Chap"))?;
    fs::write(initial.path().join("Chap/old.md"), "# Old\n")?;
    fs::write(initial.path().join("guide.md"), "[Chapter](Chap/)\n")?;
    let opts = Options::default();
    run(&repo, &actor, &book.entity.slug, initial.path(), &opts).await?;

    let old_chapter = repo
        .list_visible_entities(&actor, EntityType::Chapter)
        .await?
        .into_iter()
        .next()
        .ok_or("missing old chapter")?;
    let guide_page = repo
        .list_visible_entities(&actor, EntityType::Page)
        .await?
        .into_iter()
        .find(|p| p.name == "guide")
        .ok_or("missing guide page")?;
    let initial_incoming = ReferenceStore::new(&repo)
        .incoming(&actor, old_chapter.key)
        .await?;
    assert_eq!(initial_incoming.len(), 1);
    assert_eq!(initial_incoming[0].0.key, guide_page.key);

    // Replace `Chap/old.md` with `chap/new.md` (reusing slug `chap`) and switch
    // `guide.md` from `Chap/` to `chap/`, which renders byte-identical HTML.
    let next = tempfile::tempdir()?;
    fs::create_dir_all(next.path().join("chap"))?;
    fs::write(next.path().join("chap/new.md"), "# New\n")?;
    fs::write(next.path().join("guide.md"), "[Chapter](chap/)\n")?;
    run(&repo, &actor, &book.entity.slug, next.path(), &opts).await?;

    let new_chapter = repo
        .list_visible_entities(&actor, EntityType::Chapter)
        .await?
        .into_iter()
        .next()
        .ok_or("missing replacement chapter")?;
    assert_ne!(new_chapter.key.id, old_chapter.key.id);
    assert_eq!(new_chapter.slug, "chap");

    let new_incoming = ReferenceStore::new(&repo)
        .incoming(&actor, new_chapter.key)
        .await?;
    assert_eq!(
        new_incoming.len(),
        1,
        "replacement chapter must receive guide.md backlink"
    );
    assert_eq!(new_incoming[0].0.key, guide_page.key);

    let refs_table = prefix.quoted_table(DbKind::Sqlite, "references");
    let mut conn = pool.acquire().await?;
    let stale_edges: i64 = conn
        .fetch_optional(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {refs_table} WHERE to_type='chapter' AND to_id=?"
            )))
            .bind(i64::try_from(old_chapter.key.id)?),
        )
        .await?
        .ok_or("missing reference count row")?
        .integer(0)?;
    assert_eq!(
        stale_edges, 0,
        "trashed chapter must not retain stale guide.md backlink"
    );
    Ok(())
}

#[tokio::test]
async fn mirror_chapter_slug_swap_rewrites_external_links_simultaneously() -> Result {
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool, prefix)
        .with_auth_options(&config)
        .with_domain_hook(ReferenceUpdater::from_config(&config));
    let actor = repo.user_context(1).await?;
    let mirrored = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Guide",
                ..Default::default()
            },
        )
        .await?;
    let external = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "External",
                ..Default::default()
            },
        )
        .await?;

    let initial = tempfile::tempdir()?;
    fs::create_dir_all(initial.path().join("first"))?;
    fs::write(initial.path().join("first/README.md"), "# A\n")?;
    fs::create_dir_all(initial.path().join("second"))?;
    fs::write(initial.path().join("second/README.md"), "# B\n")?;
    let opts = Options::default();
    run(&repo, &actor, &mirrored.entity.slug, initial.path(), &opts).await?;

    let chapters_before = repo.list_visible_entities(&actor, EntityType::Chapter).await?;
    let first_id = chapters_before
        .iter()
        .find(|c| c.slug == "a")
        .ok_or("missing chapter a")?
        .key
        .id;
    let second_id = chapters_before
        .iter()
        .find(|c| c.slug == "b")
        .ok_or("missing chapter b")?
        .key
        .id;

    // External page links to BOTH chapters `a` (label Alpha) and `b` (label Beta).
    let ext_page = repo
        .create_page(
            &actor,
            external.entity.key.id,
            None,
            &PageInput {
                name: Some("CrossRefs"),
                html: Some(concat!(
                    r#"<p><a href="https://wiki.example.test/books/guide/chapter/a">Alpha</a> "#,
                    r#"<a href="https://wiki.example.test/books/guide/chapter/b">Beta</a></p>"#
                )),
                ..Default::default()
            },
        )
        .await?;

    // Swap chapter titles/slugs `a <-> b` while keeping each chapter's folder identity.
    let swapped = tempfile::tempdir()?;
    fs::create_dir_all(swapped.path().join("first"))?;
    fs::write(swapped.path().join("first/README.md"), "# B\n")?;
    fs::create_dir_all(swapped.path().join("second"))?;
    fs::write(swapped.path().join("second/README.md"), "# A\n")?;
    run(&repo, &actor, &mirrored.entity.slug, swapped.path(), &opts).await?;

    let chapters_after = repo.list_visible_entities(&actor, EntityType::Chapter).await?;
    assert_eq!(
        chapters_after
            .iter()
            .find(|c| c.key.id == first_id)
            .map(|c| c.slug.as_str()),
        Some("b")
    );
    assert_eq!(
        chapters_after
            .iter()
            .find(|c| c.key.id == second_id)
            .map(|c| c.slug.as_str()),
        Some("a")
    );

    let refreshed = repo
        .page(ext_page.entity.key.id)
        .await?
        .ok_or("missing external page")?;
    assert!(
        refreshed
            .html
            .contains(r#"<a href="https://wiki.example.test/books/guide/chapter/b">Alpha</a>"#),
        "Alpha link must point to swapped slug `b`: {}",
        refreshed.html
    );
    assert!(
        refreshed
            .html
            .contains(r#"<a href="https://wiki.example.test/books/guide/chapter/a">Beta</a>"#),
        "Beta link must point to swapped slug `a`: {}",
        refreshed.html
    );

    let rerun = run(&repo, &actor, &mirrored.entity.slug, swapped.path(), &opts).await?;
    assert!(
        !rerun.has_changes(),
        "rerun after swap must be idempotent: {rerun}"
    );
    Ok(())
}

#[tokio::test]
async fn mirror_chapter_slug_swap_handles_truncated_slugs_and_fails_closed_on_oversized_referrer() -> Result {
    const LIMIT: usize = 2 * 1024 * 1024;
    let pool = DbPool::connect(DbKind::Sqlite, "sqlite::memory:", 1).await?;
    let prefix = Default::default();
    schema::migrate_db(&pool, &prefix).await?;
    let config =
        OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "https://wiki.example.test")])?;
    let repo = Repository::new(pool, prefix)
        .with_auth_options(&config)
        .with_domain_hook(ReferenceUpdater::from_config(&config));
    let actor = repo.user_context(1).await?;
    let mirrored = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "Guide",
                ..Default::default()
            },
        )
        .await?;
    let external = repo
        .create_book(
            &actor,
            &ContainerInput {
                name: "External",
                ..Default::default()
            },
        )
        .await?;

    // 1. Swapping `A` with a 65-`@` title (slugify produces 194 chars, truncated to 191
    //    chars on storage) must still rewrite external links to both chapters simultaneously.
    let at_title = "@".repeat(65);
    let initial = tempfile::tempdir()?;
    fs::create_dir_all(initial.path().join("first"))?;
    fs::write(initial.path().join("first/README.md"), "# A\n")?;
    fs::create_dir_all(initial.path().join("second"))?;
    fs::write(initial.path().join("second/README.md"), format!("# {at_title}\n"))?;
    let opts = Options::default();
    run(&repo, &actor, &mirrored.entity.slug, initial.path(), &opts).await?;

    let chapters_before = repo.list_visible_entities(&actor, EntityType::Chapter).await?;
    let long_slug = chapters_before
        .iter()
        .find(|c| c.slug != "a")
        .ok_or("missing long chapter")?
        .slug
        .clone();
    assert_eq!(long_slug.len(), 191);

    let ext_both = repo
        .create_page(
            &actor,
            external.entity.key.id,
            None,
            &PageInput {
                name: Some("TruncatedSwap"),
                html: Some(&format!(
                    r#"<p><a href="https://wiki.example.test/books/guide/chapter/a">Short</a> <a href="https://wiki.example.test/books/guide/chapter/{long_slug}">Long</a></p>"#
                )),
                ..Default::default()
            },
        )
        .await?;

    let swapped = tempfile::tempdir()?;
    fs::create_dir_all(swapped.path().join("first"))?;
    fs::write(swapped.path().join("first/README.md"), format!("# {at_title}\n"))?;
    fs::create_dir_all(swapped.path().join("second"))?;
    fs::write(swapped.path().join("second/README.md"), "# A\n")?;
    run(&repo, &actor, &mirrored.entity.slug, swapped.path(), &opts).await?;

    let refreshed = repo
        .page(ext_both.entity.key.id)
        .await?
        .ok_or("missing external page")?;
    assert!(
        refreshed.html.contains(&format!(
            r#"<a href="https://wiki.example.test/books/guide/chapter/{long_slug}">Short</a>"#
        )),
        "Short link must move to truncated 191-char slug: {}",
        refreshed.html
    );
    assert!(
        refreshed
            .html
            .contains(r#"<a href="https://wiki.example.test/books/guide/chapter/a">Long</a>"#),
        "Long link must move to `a`: {}",
        refreshed.html
    );

    // 2. Add an external page near 2 MiB linking ONLY to `a` (currently `second`),
    //    and attempt to swap `a` back with the 191-char slug (currently `first`).
    //    Because `first` would take live slug `a`, leaving the oversized external page
    //    unrewritten would redirect it to the wrong chapter — so the swap must fail closed.
    let link_a = r#"<p><a href="https://wiki.example.test/books/guide/chapter/a">Target</a></p>"#;
    let pad = LIMIT - (link_a.len() + "<p></p>".len()) - 2;
    let ext_near_limit = repo
        .create_page(
            &actor,
            external.entity.key.id,
            None,
            &PageInput {
                name: Some("NearLimitSwap"),
                html: Some(&format!("{link_a}<p>{}</p>", "x".repeat(pad))),
                ..Default::default()
            },
        )
        .await?;

    let err = run(&repo, &actor, &mirrored.entity.slug, initial.path(), &opts)
        .await
        .expect_err("swap must fail closed when a required external link rewrite exceeds the limit");
    assert!(
        matches!(
            err,
            MirrorError::Domain(DomainError::Html(
                laravel_rust_purifier::PurifierError::ResourceLimit
            ))
        ),
        "expected ResourceLimit abort, got: {err}"
    );
    // Verify the transaction rolled back cleanly: chapter `second` still holds `a`
    // and the external page still points to `a`.
    let chapters_after = repo.list_visible_entities(&actor, EntityType::Chapter).await?;
    assert_eq!(
        chapters_after
            .iter()
            .find(|c| c.slug == "a")
            .map(|c| c.name.as_str()),
        Some("A")
    );
    let unchanged_ext = repo
        .page(ext_near_limit.entity.key.id)
        .await?
        .ok_or("missing near-limit external page")?;
    assert!(unchanged_ext.html.contains(link_a));

    // 3. Under `--skip-oversized`, if a new chapter `a/` exists only because of a
    //    phase-two oversized page `a/huge.md` (linking to new chapter `../long-target/`),
    //    deferring `emit_batch_updated` until after `final_plan` must let `a/huge.md`
    //    be skipped so provisional chapter `a/` disappears and renaming `second` to a
    //    longer title succeeds via slug history without a false `ResourceLimit` abort.
    let skipped_reuser = tempfile::tempdir()?;
    fs::create_dir_all(skipped_reuser.path().join("first"))?;
    fs::write(
        skipped_reuser.path().join("first/README.md"),
        format!("# {at_title}\n"),
    )?;
    fs::create_dir_all(skipped_reuser.path().join("second"))?;
    fs::write(
        skipped_reuser.path().join("second/README.md"),
        "# Renamed Longer Chapter Title\n",
    )?;
    fs::create_dir_all(skipped_reuser.path().join("long-target"))?;
    fs::write(skipped_reuser.path().join("long-target/note.md"), "# Note\n")?;
    fs::create_dir_all(skipped_reuser.path().join("a"))?;
    let huge_link = r#"<p><a href="../long-target/">Target</a></p>"#;
    let short_target = "https://wiki.example.test/books/guide/chapter/a";
    let huge_pad =
        LIMIT - ("<p></p>\n".len() + huge_link.len() - "../long-target/".len() + short_target.len());
    fs::write(
        skipped_reuser.path().join("a/huge.md"),
        format!("{huge_link}<p>{}</p>", "h".repeat(huge_pad)),
    )?;

    let skip_opts = Options::default().with_skip_oversized(true);
    let skipped_report = run(
        &repo,
        &actor,
        &mirrored.entity.slug,
        skipped_reuser.path(),
        &skip_opts,
    )
    .await?;
    assert_eq!(skipped_report.warnings.len(), 1, "{skipped_report}");
    assert!(
        matches!(&skipped_report.warnings[0], Warning::Oversized(page) if page.path == "a/huge.md"),
        "{skipped_report}"
    );
    let rerun_skipped = run(
        &repo,
        &actor,
        &mirrored.entity.slug,
        skipped_reuser.path(),
        &skip_opts,
    )
    .await?;
    assert!(
        !rerun_skipped.has_changes(),
        "rerun after provisional chapter skip must be idempotent: {rerun_skipped}"
    );
    Ok(())
}
