//! Regressions for the Astra 6.3 full-codebase audit (storage, cutover, exports,
//! canonical document authority, drafts, webhooks, and embedding job coalescing).

#[path = "common/multi_engine.rs"]
mod multi_engine;

use multi_engine::{Namespace, close};
use oxshelf_core::{
    DomainError,
    attachments::{AttachmentService, AttachmentUpload},
    collaboration::{Tag, TagRepo, WatchLevel, Watches},
    config::OxShelfConfig,
    db::{
        DbKind, DbPool, Sql,
        cutover::{Mode, cutover},
        query, query_scalar,
    },
    doc::{PageDocDraftInput, PageDocPublishInput},
    entities::{ContainerInput, CopyInput, FieldUpdate},
    exports::{ExportFormat, ExportFormatter, ImportRepo},
    jobs::{JobQueue, JobWorker},
    knowledge_graph::wikilink_spans,
    media::MediaStorage,
    models::{EntityKey, EntityType},
    notifications::{DigestCadence, NotificationManager},
    permissions::Permission,
    references::{CrossLinkParser, ReferenceStore, ReferenceUpdater},
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::{
        DuplicateDetector, DuplicateOptions, EmbedFuture, EmbeddingError, EmbeddingIndex, EmbeddingIndexHook,
        EmbeddingProvider, SearchIndex, SearchOptions, SearchRunner, SearchScope, chunk_page_html,
    },
    settings::SettingsRepo,
    ssr::SsrUrlValidator,
    trash::TrashCan,
    users::UserInput,
    webhooks::{WebhookInput, WebhookRepo},
};
use oxshelf_mail::{
    ArrayTransport, EmailMessage, LogTransport, MailConfig, MailError, MailTransport, SendFuture,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use std::io::{Read, Seek, Write};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

async fn sqlite_fixture(prefix: &str) -> Result<(Namespace, DbPool, TablePrefix, Repository)> {
    let ns = Namespace::create(DbKind::Sqlite).await?;
    let pool = DbPool::connect(ns.kind, ns.url.as_str(), 4).await?;
    let prefix = TablePrefix::new(prefix)?;
    schema::migrate_db(&pool, &prefix).await?;
    let repo = Repository::new(pool.clone(), prefix.clone())
        .with_domain_hook(SearchIndex)
        .with_domain_hook(ReferenceUpdater::default());
    Ok((ns, pool, prefix, repo))
}

fn excalidraw_doc(text: &str, href: Option<&str>, scene_id: &str) -> Value {
    let paragraph = if let Some(url) = href {
        json!({
            "type": "paragraph",
            "content": [{
                "type": "text",
                "text": text,
                "marks": [{"type": "link", "attrs": {"href": url}}]
            }]
        })
    } else {
        json!({
            "type": "paragraph",
            "content": [{"type": "text", "text": text}]
        })
    };
    json!({
        "type": "doc",
        "content": [
            paragraph,
            {
                "type": "drawing",
                "attrs": {
                    "kind": "excalidraw",
                    "src": "/uploads/images/drawings/scene.png",
                    "alt": "Architecture",
                    "scene": {
                        "elements": [{"id": scene_id, "type": "rectangle", "label": "nonnumeric-scene"}],
                        "seed": 9007199254740993u64
                    }
                }
            }
        ]
    })
}

/// A1-2, A1-3, and A1-10: Cutover preserves sequence/auto-increment high-water marks after
/// trailing deletion, refuses normal migration while the cutover marker is present, and
/// rejects unknown or duplicate ledger rows.
#[tokio::test]
async fn cutover_sequences_marker_guard_and_exact_ledger_validation() -> Result {
    let (src_ns, src_pool, src_prefix, src_repo) = sqlite_fixture("a1src_").await?;
    let (dst_ns, dst_pool, dst_prefix, _) = sqlite_fixture("a1dst_").await?;
    let admin = src_repo.user_context(1).await?;

    let book = src_repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Seq Book",
                ..Default::default()
            },
        )
        .await?;
    let keep = src_repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Keep"),
                html: Some("<p>Keep</p>"),
                ..Default::default()
            },
        )
        .await?;
    let tail = src_repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Tail To Delete"),
                html: Some("<p>Tail</p>"),
                ..Default::default()
            },
        )
        .await?;
    let tail_id = tail.entity.key.id;
    let deletion_id = TrashCan::new(&src_repo)
        .soft_destroy(&admin, tail.entity.key)
        .await?;
    TrashCan::new(&src_repo)
        .destroy_from_deletion(&admin, deletion_id)
        .await?;

    // Cutover from source into a fresh destination namespace.
    let fresh_ns = Namespace::create(DbKind::Sqlite).await?;
    let fresh_prefix = TablePrefix::new("a1fresh_")?;
    cutover(
        Some((src_ns.url.as_str(), &src_prefix)),
        (fresh_ns.url.as_str(), &fresh_prefix),
        Mode::Copy {
            confirm_offline_source: true,
            verify: true,
        },
        &CrossLinkParser::default(),
    )
    .await?;

    let fresh_pool = DbPool::connect(fresh_ns.kind, fresh_ns.url.as_str(), 4).await?;
    let fresh_repo = Repository::new(fresh_pool.clone(), fresh_prefix.clone());
    let fresh_admin = fresh_repo.user_context(1).await?;
    let after_cutover = fresh_repo
        .create_page(
            &fresh_admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Allocated After Cutover"),
                html: Some("<p>Fresh</p>"),
                ..Default::default()
            },
        )
        .await?;
    assert!(
        after_cutover.entity.key.id > tail_id,
        "new page ID {} must exceed deleted tail ID {} (keep={})",
        after_cutover.entity.key.id,
        tail_id,
        keep.entity.key.id
    );

    // A1-3: Normal migrate_db must refuse a database carrying the cutover-in-progress marker.
    let marker = dst_prefix.quoted_table(dst_pool.kind(), "oxshelf_cutover_in_progress_v1");
    dst_pool
        .acquire()
        .await?
        .execute(Sql::new(AssertSqlSafe(format!(
            "CREATE TABLE {marker} (id INTEGER PRIMARY KEY)"
        ))))
        .await?;
    assert!(
        schema::migrate_db(&dst_pool, &dst_prefix).await.is_err(),
        "normal migrate_db must fail when cutover marker table exists"
    );

    // A1-10: Unknown ledger rows must fail migration recognition.
    dst_pool
        .acquire()
        .await?
        .execute(Sql::new(AssertSqlSafe(format!("DROP TABLE {marker}"))))
        .await?;
    let ledger = dst_prefix.quoted_table(dst_pool.kind(), "oxshelf_migrations");
    dst_pool
        .acquire()
        .await?
        .execute(Sql::new(AssertSqlSafe(format!(
            "INSERT INTO {ledger} (migration) VALUES ('2099_01_01_000000_unknown_row')"
        ))))
        .await?;
    assert!(
        schema::migrate_db(&dst_pool, &dst_prefix).await.is_err(),
        "migrate_db must reject unknown migration rows"
    );

    close(&fresh_pool).await;
    close(&dst_pool).await;
    close(&src_pool).await;
    fresh_ns.clean().await?;
    dst_ns.clean().await?;
    src_ns.clean().await?;
    Ok(())
}

/// A1-4 and A1-8: Permanent deletion enqueues post-commit AttachmentCleanup jobs, cleans up
/// unreferenced files in JobWorker, and handles extreme RECYCLE_BIN_LIFETIME without panicking.
#[tokio::test]
async fn trash_enqueues_attachment_cleanup_and_handles_extreme_lifetime() -> Result {
    let (ns, pool, _prefix, repo) = sqlite_fixture("a1trash_").await?;
    let admin = repo.user_context(1).await?;
    let dir = tempfile::tempdir()?;
    let config = OxShelfConfig::from_pairs([
        ("APP_ENV", "local"),
        ("APP_URL", "http://localhost:8080"),
        ("STORAGE_TYPE", "local_secure"),
    ])?;
    let storage = MediaStorage::new(&config, dir.path())?;

    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Trash Book",
                ..Default::default()
            },
        )
        .await?;
    let page = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Attachment Page"),
                html: Some("<p>Body</p>"),
                ..Default::default()
            },
        )
        .await?;

    let mut tmp = tempfile::tempfile()?;
    tmp.write_all(b"attachment payload bytes")?;
    tmp.rewind()?;
    let attached = AttachmentService::new(&repo, &storage)
        .upload(
            &admin,
            page.entity.key.id,
            AttachmentUpload {
                name: "notes.txt".into(),
                file: tmp.into(),
                len: 24,
            },
        )
        .await?;
    let attachments_table = _prefix.quoted_table(pool.kind(), "attachments");
    let rel_path: String = query_scalar(AssertSqlSafe(format!(
        "SELECT path FROM {attachments_table} WHERE id=?"
    )))
    .bind(attached.id)
    .fetch_one(&pool)
    .await?;
    let disk_file = dir.path().join("storage").join(rel_path.trim_start_matches('/'));
    assert!(
        disk_file.exists(),
        "expected stored attachment at {}",
        disk_file.display()
    );

    // Permanent delete removes DB row and enqueues Job::AttachmentCleanup; file stays until worker runs.
    let trash = TrashCan::new(&repo);
    let deletion_id = trash.soft_destroy(&admin, page.entity.key).await?;
    trash.destroy_from_deletion(&admin, deletion_id).await?;
    assert!(
        disk_file.exists(),
        "attachment file should be cleaned asynchronously by JobWorker after commit"
    );

    // Running JobWorker deletes the now-unreferenced file cleanly.
    let validator = SsrUrlValidator::new("", false);
    let worker = JobWorker::new(&repo, &validator, &LogTransport).with_import_storage(&storage);
    assert!(worker.run_next().await?);
    assert!(
        !disk_file.exists(),
        "AttachmentCleanup job must remove unreferenced file"
    );

    // A1-8: Extreme RECYCLE_BIN_LIFETIME values must never panic or delete fresh trash entries.
    let other_page = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Fresh Trash"),
                html: Some("<p>Keep</p>"),
                ..Default::default()
            },
        )
        .await?;
    trash.soft_destroy(&admin, other_page.entity.key).await?;
    for days in [i32::MAX, 365_000_000, -1, i32::MIN] {
        trash.auto_clear_old(days).await?;
    }
    assert_eq!(trash.list_deletions(&admin).await?.len(), 1);

    close(&pool).await;
    ns.clean().await?;
    Ok(())
}

/// A1-5, A1-6, A1-7, A1-9: Portable ZIP rewrites active Markdown {{@id}} includes (leaving
/// code spans/fences literal), produces deterministic bytes across repeated exports,
/// preserves extensionless and long-extension attachment names, and CrossLinkParser::from_app_url
/// accepts plain local http URLs independently of MCP config.
#[tokio::test]
async fn portable_zip_markdown_includes_determinism_extensions_and_app_url_parser() -> Result {
    // A1-7: CrossLinkParser::from_app_url works independent of production/MCP checks.
    assert!(CrossLinkParser::from_app_url("http://localhost:8080/wiki").is_ok());
    assert!(CrossLinkParser::from_app_url("https://docs.example.test/kb").is_ok());
    assert!(CrossLinkParser::from_app_url("ftp://example.test").is_err());
    assert!(CrossLinkParser::from_app_url("https://user:pass@example.test").is_err());

    let (ns, pool, _prefix, repo) = sqlite_fixture("a1zip_").await?;
    let admin = repo.user_context(1).await?;
    let dir = tempfile::tempdir()?;
    let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("APP_URL", "http://localhost:8080")])?;
    let storage = MediaStorage::new(&config, dir.path())?;

    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Portable Book",
                ..Default::default()
            },
        )
        .await?;
    let target = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Included Target"),
                markdown: Some("# Target Heading\n\nIncluded paragraph."),
                editor: Some("markdown"),
                ..Default::default()
            },
        )
        .await?;
    let tid = target.entity.key.id;
    let referrer_md = format!(
        "Active include: {{{{@{tid}}}}}\nSection include: {{{{@{tid}#target-heading}}}}\nDollar active: $x{{{{@{tid}}}}}y$\n\n> Active quote: {{{{@{tid}}}}}\n\n> ```md\n> {{{{@{tid}}}}}\n> ```\n\nInline code: `{{{{@{tid}}}}}`\n\nMultiline code: `first line\n{{{{@{tid}}}}}\nlast line`\n\n```md\n{{{{@{tid}}}}}\n```"
    );
    let referrer = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Referrer Page"),
                markdown: Some(&referrer_md),
                editor: Some("markdown"),
                ..Default::default()
            },
        )
        .await?;

    // A1-9: Attach both an extensionless file and a 20-char extension file (>16-char previous limit).
    let att_svc = AttachmentService::new(&repo, &storage);
    for (fname, data) in [
        ("Makefile", b"all:\n\t@echo ok\n".as_slice()),
        (
            "bundle.abcdefghijklmnopqrst",
            b"{\"name\":\"OxShelf\"}".as_slice(),
        ),
    ] {
        let mut f = tempfile::tempfile()?;
        f.write_all(data)?;
        f.rewind()?;
        att_svc
            .upload(
                &admin,
                referrer.entity.key.id,
                AttachmentUpload {
                    name: fname.into(),
                    file: f.into(),
                    len: data.len() as u64,
                },
            )
            .await?;
    }

    // A1-6: Two consecutive ZIP exports of unchanged content must be byte-for-byte identical.
    let formatter = ExportFormatter::new(&repo, &admin, &storage, &config);
    let doc1 = formatter.load(book.entity.key, ExportFormat::Zip).await?;
    let mut zip1 = formatter.zip(&doc1).await?;
    let mut bytes1 = Vec::new();
    zip1.file.read_to_end(&mut bytes1)?;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let doc2 = formatter.load(book.entity.key, ExportFormat::Zip).await?;
    let mut zip2 = formatter.zip(&doc2).await?;
    let mut bytes2 = Vec::new();
    zip2.file.read_to_end(&mut bytes2)?;
    assert_eq!(
        bytes1, bytes2,
        "ZIP export must be deterministic across identical snapshots"
    );

    // Import into a clean second database (allocating fresh page IDs!) and verify A1-5 & A1-9.
    let (dst_ns, dst_pool, _dst_prefix, dst_repo) = sqlite_fixture("a1zipdst_").await?;
    let dst_admin = dst_repo.user_context(1).await?;
    let dst_dir = tempfile::tempdir()?;
    let dst_storage = MediaStorage::new(&config, dst_dir.path())?;
    for i in 0..5 {
        dst_repo
            .create_book(
                &dst_admin,
                &ContainerInput {
                    name: &format!("Offset Book {i}"),
                    ..Default::default()
                },
            )
            .await?;
    }
    let imports = ImportRepo::new(&dst_repo, &dst_storage, 50 * 1024 * 1024);
    let stored = imports.store(&dst_admin, bytes1).await?;
    let imported = imports.run(&dst_admin, stored.id, None, &config).await?;
    let imported_book_id = imported.attributes["id"]
        .as_u64()
        .ok_or("missing imported book id")?;

    let tree = dst_repo
        .visible_book_tree_meta(&dst_admin, imported_book_id)
        .await?;
    let mut new_target_id = None;
    let mut new_referrer_id = None;
    for row in tree {
        if row.entity.key.kind == EntityType::Page {
            if row.entity.name == "Included Target" {
                new_target_id = Some(row.entity.key.id);
            } else if row.entity.name == "Referrer Page" {
                new_referrer_id = Some(row.entity.key.id);
            }
        }
    }
    let new_tid = new_target_id.ok_or("missing imported target page")?;
    let new_rid = new_referrer_id.ok_or("missing imported referrer page")?;
    assert_ne!(
        new_tid, tid,
        "destination page ID must differ from source page ID"
    );

    let imported_referrer = dst_repo
        .visible_page(&dst_admin, new_rid)
        .await?
        .ok_or("missing imported referrer")?;
    assert!(
        imported_referrer
            .markdown
            .contains(&format!("Active include: {{{{@{new_tid}}}}}")),
        "active Markdown include must remap to new ID {new_tid}: {}",
        imported_referrer.markdown
    );
    assert!(
        imported_referrer
            .markdown
            .contains(&format!("Section include: {{{{@{new_tid}#target-heading}}}}")),
        "section Markdown include must remap to new ID {new_tid}: {}",
        imported_referrer.markdown
    );
    assert!(
        imported_referrer
            .markdown
            .contains(&format!("Dollar active: $x{{{{@{new_tid}}}}}y$")),
        "dollar-delimited active include must remap to new ID {new_tid} (math extension disabled): {}",
        imported_referrer.markdown
    );
    assert!(
        imported_referrer
            .markdown
            .contains(&format!("> Active quote: {{{{@{new_tid}}}}}")),
        "blockquoted active include must remap to new ID {new_tid}: {}",
        imported_referrer.markdown
    );
    assert!(
        imported_referrer
            .markdown
            .contains(&format!("> ```md\n> {{{{@{tid}}}}}\n> ```")),
        "blockquoted fenced code include must stay literal: {}",
        imported_referrer.markdown
    );
    assert!(
        imported_referrer
            .markdown
            .contains(&format!("Inline code: `{{{{@{tid}}}}}`")),
        "inline code include must stay literal: {}",
        imported_referrer.markdown
    );
    assert!(
        imported_referrer.markdown.contains(&format!(
            "Multiline code: `first line\n{{{{@{tid}}}}}\nlast line`"
        )),
        "multiline code span include must stay literal: {}",
        imported_referrer.markdown
    );
    assert!(
        imported_referrer
            .markdown
            .contains(&format!("```md\n{{{{@{tid}}}}}\n```")),
        "fenced code include must stay literal: {}",
        imported_referrer.markdown
    );

    // Check extensionless and 20-char extension attachments imported cleanly with exact stored extensions.
    let (imported_atts, _) = AttachmentService::new(&dst_repo, &dst_storage)
        .list_page(&dst_admin, new_rid, 25, 0)
        .await?;
    assert_eq!(imported_atts.len(), 2);
    let att_summary: Vec<(&str, &str)> = imported_atts
        .iter()
        .map(|a| (a.name.as_str(), a.extension.as_str()))
        .collect();
    assert!(
        imported_atts
            .iter()
            .any(|a| a.name == "Makefile" && a.extension.is_empty()),
        "extensionless attachment must store empty extension: {att_summary:?}"
    );
    assert!(
        imported_atts
            .iter()
            .any(|a| a.name == "bundle.abcdefghijklmnopqrst" && a.extension == "abcdefghijklmnopqrst"),
        "20-char extension attachment must survive ZIP roundtrip with exact stored extension: {att_summary:?}"
    );

    close(&dst_pool).await;
    close(&pool).await;
    dst_ns.clean().await?;
    ns.clean().await?;
    Ok(())
}

/// A2-1/A3-1, A2-3, A2-4, A2-5, A2-6, A2-11, A3-9, A3-15:
/// Canonical URL migration, REST/MCP/restore private draft preservation, HTML-backed private
/// draft preservation across wysiwyg & wysiwyg2024, stale draft sources, default template
/// canonical scenes, webhook event clamping, and embedding job coalescing.
#[tokio::test]
async fn canonical_docs_drafts_templates_webhooks_and_embedding_coalescing() -> Result {
    let (ns, pool, prefix, base_repo) = sqlite_fixture("a2core_").await?;
    let emb_enabled = Arc::new(AtomicBool::new(true));
    let repo = base_repo.with_domain_hook(EmbeddingIndexHook::shared(Arc::clone(&emb_enabled)));
    let admin = repo.user_context(1).await?;

    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Audit Book",
                ..Default::default()
            },
        )
        .await?;

    // A2-1 / A3-1: Canonical URL migration across published page, historical revision, and private draft.
    let page = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("URL Migration Page"),
                html: Some("<p>seed</p>"),
                ..Default::default()
            },
        )
        .await?;
    let pid = page.entity.key.id;
    let opened = repo.load_page_doc_for_edit(&admin, pid).await?;
    let doc_v1 = excalidraw_doc("Visit old v1", Some("https://old.example/docs/v1"), "scene-v1");
    let mut pub1 = PageDocPublishInput::new(doc_v1, opened.revision_count, opened.draft_generation);
    // A3-15: publishing with tags must coalesce duplicate EmbedPage jobs into one.
    pub1.tags = Some(vec![Tag {
        name: "topic".into(),
        value: "migration".into(),
    }]);
    let p1 = repo.publish_page_doc(&admin, pid, &pub1).await?;

    let jobs_table = prefix.quoted_table(pool.kind(), "jobs");
    let rev_jobs: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {jobs_table} WHERE payload LIKE '%\"page_id\":{pid},\"expected_revision\":{},%'",
        p1.page.revision_count
    )))
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        rev_jobs, 1,
        "publish_page_doc with tags must emit exactly 1 EmbedPage job"
    );

    // Publish v2 so v1 is a historical revision, then save a private block draft with old URL + scene.
    let doc_v2 = excalidraw_doc("Visit old v2", Some("https://old.example/docs/v2"), "scene-v2");
    let p2 = repo
        .publish_page_doc(
            &admin,
            pid,
            &PageDocPublishInput::new(doc_v2, p1.page.revision_count, p1.draft_generation),
        )
        .await?;
    let doc_draft = excalidraw_doc(
        "Visit old draft",
        Some("https://old.example/docs/draft"),
        "scene-draft",
    );
    repo.save_page_doc_draft(
        &admin,
        pid,
        &PageDocDraftInput::new(
            doc_draft,
            i32::try_from(p2.page.revision_count)?,
            p2.draft_generation,
        ),
    )
    .await?;

    // Run canonical URL rewrite inside a transaction.
    {
        let mut tx = repo.begin_domain_transaction().await?;
        let (pages_rewritten, revs_rewritten) = repo
            .rewrite_canonical_docs_urls_on(tx.conn(), "https://old.example", "https://new.example")
            .await?;
        tx.commit().await?;
        assert_eq!(pages_rewritten, 1);
        assert!(
            revs_rewritten >= 3,
            "expected v1, v2, and private draft rewritten"
        );
    }

    // Verify private draft kept its scene AND rewrote its URL.
    let after_url = repo.load_page_doc_for_edit(&admin, pid).await?;
    assert!(after_url.has_draft && after_url.block_source && after_url.lossless);
    assert_eq!(
        after_url.doc.as_json()["content"][0]["content"][0]["marks"][0]["attrs"]["href"],
        "https://new.example/docs/draft"
    );
    assert_eq!(
        after_url.doc.as_json()["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "scene-draft"
    );
    // Discard draft and verify published v2 kept its scene AND rewrote its URL.
    assert!(
        repo.discard_page_doc_draft(&admin, pid, after_url.draft_generation)
            .await?
    );
    let published_v2 = repo.load_page_doc_for_edit(&admin, pid).await?;
    assert!(published_v2.block_source && published_v2.lossless);
    assert_eq!(
        published_v2.doc.as_json()["content"][0]["content"][0]["marks"][0]["attrs"]["href"],
        "https://new.example/docs/v2"
    );
    assert_eq!(
        published_v2.doc.as_json()["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "scene-v2"
    );

    // Restore historical v1 revision and verify its canonical scene + rewritten URL survive restore!
    let revs = repo.list_revisions(&admin, pid).await?;
    let v1_rev = revs
        .iter()
        .find(|r| r.html.contains("https://new.example/docs/v1"))
        .ok_or("missing rewritten v1 revision")?;
    repo.restore_revision(&admin, pid, v1_rev.id).await?;
    let restored = repo.load_page_doc_for_edit(&admin, pid).await?;
    assert!(restored.block_source && restored.lossless);
    assert_eq!(
        restored.doc.as_json()["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "scene-v1"
    );

    // A2-3 & A2-5: Same-account REST/MCP (api_update_page) and restore_revision must preserve
    // an existing private block+scene draft as a recoverable stale draft!
    let draft_before_api = excalidraw_doc("Unpublished private scene", None, "private-keep-scene");
    let saved_priv = repo
        .save_page_doc_draft(
            &admin,
            pid,
            &PageDocDraftInput::new(
                draft_before_api,
                i32::try_from(restored.revision_count)?,
                restored.draft_generation,
            ),
        )
        .await?;
    repo.api_update_page(
        &admin,
        pid,
        &PageInput {
            html: Some("<p>External API publish</p>"),
            ..Default::default()
        },
        None,
        None,
    )
    .await?;
    let stale_after_api = repo.load_page_doc_for_edit(&admin, pid).await?;
    let stale = stale_after_api
        .stale_draft
        .as_ref()
        .ok_or("same-account API update must preserve private draft as stale")?;
    assert_eq!(
        stale.doc.as_json()["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "private-keep-scene"
    );
    assert_eq!(stale.draft_generation, saved_priv.draft_generation);
    assert_eq!(
        repo.load_stale_draft_sources(&admin, pid).await?,
        Some((None, None))
    );

    // P1-3: Atomic generation-checked rebase preserves the stale Blocks draft in place without deleting it.
    let rev_table = prefix.quoted_table(pool.kind(), "page_revisions");
    let before_rebase_rev_id: u32 = query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM {rev_table} WHERE page_id=? AND type='update_draft' LIMIT 1"
    )))
    .bind(pid)
    .fetch_one(&pool)
    .await?;
    assert!(matches!(
        repo.rebase_stale_page_doc_draft(
            &admin,
            pid,
            stale_after_api.revision_count.saturating_sub(1),
            stale.draft_generation,
        )
        .await,
        Err(DomainError::RevisionConflict { .. })
    ));
    assert!(matches!(
        repo.rebase_stale_page_doc_draft(
            &admin,
            pid,
            stale_after_api.revision_count,
            stale.draft_generation.saturating_sub(1),
        )
        .await,
        Err(DomainError::DraftGenerationConflict { .. })
    ));
    let rebased_gen = repo
        .rebase_stale_page_doc_draft(
            &admin,
            pid,
            stale_after_api.revision_count,
            stale.draft_generation,
        )
        .await?;
    assert!(rebased_gen > stale.draft_generation);
    let after_rebase_rev_id: u32 = query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM {rev_table} WHERE page_id=? AND type='update_draft' LIMIT 1"
    )))
    .bind(pid)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        after_rebase_rev_id, before_rebase_rev_id,
        "atomic stale-draft rebase must update the draft in place without deleting its revision row"
    );
    let rebased_state = repo.load_page_doc_for_edit(&admin, pid).await?;
    assert!(rebased_state.has_draft && rebased_state.stale_draft.is_none());
    assert_eq!(
        rebased_state.doc.as_json()["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "private-keep-scene"
    );

    // Also verify restore_revision preserves the private draft (including a Markdown draft!),
    // and that rebasing a stale Markdown draft preserves raw_markdown verbatim.
    repo.discard_page_doc_draft(&admin, pid, rebased_gen).await?;
    let md_page = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Restore Draft Preserve"),
                markdown: Some("# Rev 1"),
                editor: Some("markdown"),
                ..Default::default()
            },
        )
        .await?;
    let mp_id = md_page.entity.key.id;
    let first_rev = repo.list_revisions(&admin, mp_id).await?[0].id;
    repo.update_page(
        &admin,
        mp_id,
        &PageInput {
            markdown: Some("# Rev 2"),
            ..Default::default()
        },
    )
    .await?;
    let mp_open = repo.load_page_doc_for_edit(&admin, mp_id).await?;
    repo.save_markdown_doc_draft(
        &admin,
        mp_id,
        &PageInput {
            markdown: Some("# Private Markdown Work"),
            expected_revision_count: Some(mp_open.revision_count),
            ..Default::default()
        },
        mp_open.draft_generation,
        false,
    )
    .await?;
    repo.restore_revision(&admin, mp_id, first_rev).await?;
    let mp_after_restore = repo.load_page_doc_for_edit(&admin, mp_id).await?;
    assert!(
        mp_after_restore.stale_draft.is_some(),
        "restore_revision must preserve acting author's private Markdown draft as stale"
    );
    assert_eq!(
        repo.load_stale_draft_sources(&admin, mp_id).await?,
        Some((Some("# Private Markdown Work".into()), None))
    );
    let mp_rebased_gen = repo
        .rebase_stale_page_doc_draft(
            &admin,
            mp_id,
            mp_after_restore.revision_count,
            mp_after_restore.draft_generation,
        )
        .await?;
    let mp_rebased = repo.load_page_doc_for_edit(&admin, mp_id).await?;
    assert!(mp_rebased.has_draft && mp_rebased.stale_draft.is_none());
    assert_eq!(mp_rebased.raw_markdown, "# Private Markdown Work");
    assert_eq!(mp_rebased.draft_generation, mp_rebased_gen);

    // P1-4: Existing v0.2.2 Markdown drafts (doc=NULL, doc_schema_version=NULL, draft_generation>0)
    // and checked legacy replacements must enforce generation checks against unversioned writes/deletes.
    let rev_docs_table = prefix.quoted_table(pool.kind(), "oxshelf_revision_docs");
    query(AssertSqlSafe(format!(
        "UPDATE {rev_docs_table} SET doc=NULL, doc_schema_version=NULL
         WHERE revision_id IN (SELECT id FROM {rev_table} WHERE page_id=? AND type='update_draft')"
    )))
    .bind(mp_id)
    .execute(&pool)
    .await?;
    assert!(matches!(
        repo.save_draft(
            &admin,
            mp_id,
            &PageInput {
                markdown: Some("# Unversioned Overwrite"),
                ..Default::default()
            },
        )
        .await,
        Err(DomainError::DraftGenerationConflict { .. })
    ));
    assert!(matches!(
        repo.destroy_user_draft(&admin, mp_id).await,
        Err(DomainError::DraftGenerationConflict { .. })
    ));
    repo.save_draft_checked(
        &admin,
        mp_id,
        &PageInput {
            markdown: Some("# Checked Replacement"),
            ..Default::default()
        },
        Some(mp_rebased_gen),
    )
    .await?;
    assert!(matches!(
        repo.save_draft(
            &admin,
            mp_id,
            &PageInput {
                markdown: Some("# Unversioned After Checked"),
                ..Default::default()
            },
        )
        .await,
        Err(DomainError::DraftGenerationConflict { .. })
    ));
    assert!(matches!(
        repo.destroy_user_draft(&admin, mp_id).await,
        Err(DomainError::DraftGenerationConflict { .. })
    ));

    // P1-4 (unpublished Markdown draft): Checked replacement of a warning-free unpublished
    // Markdown draft must keep its managed revision rather than clearing it for unversioned overwrites.
    let unpub_md_id = repo
        .create_draft_page(&admin, book.entity.key.id, None)
        .await?
        .entity
        .key
        .id;
    let unpub_open = repo.load_page_doc_for_edit(&admin, unpub_md_id).await?;
    let unpub_gen = repo
        .save_markdown_doc_draft(
            &admin,
            unpub_md_id,
            &PageInput {
                name: Some("Unpub MD Managed"),
                markdown: Some("# Initial Unpublished MD"),
                editor: Some("markdown"),
                expected_revision_count: Some(unpub_open.revision_count),
                ..Default::default()
            },
            unpub_open.draft_generation,
            false,
        )
        .await?;
    repo.save_draft_checked(
        &admin,
        unpub_md_id,
        &PageInput {
            name: Some("Unpub MD Managed"),
            markdown: Some("# Checked Unpublished MD"),
            editor: Some("markdown"),
            ..Default::default()
        },
        Some(unpub_gen),
    )
    .await?;
    assert!(matches!(
        repo.save_draft(
            &admin,
            unpub_md_id,
            &PageInput {
                markdown: Some("# Unversioned Unpublished Overwrite"),
                ..Default::default()
            },
        )
        .await,
        Err(DomainError::DraftGenerationConflict { .. })
    ));
    assert!(matches!(
        repo.destroy_user_draft(&admin, unpub_md_id).await,
        Err(DomainError::DraftGenerationConflict { .. })
    ));

    // P1-3 (raw HTML): Rebasing a stale raw-HTML private draft preserves html_source and raw_html verbatim.
    let html_rebase_page = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Stale Raw HTML Rebase"),
                editor: Some("wysiwyg"),
                html: Some("<p>Base HTML</p>"),
                ..Default::default()
            },
        )
        .await?;
    let hrid = html_rebase_page.entity.key.id;
    let unique_stale_html = "<p>Stale <sub>raw</sub> HTML preserved</p>";
    repo.save_draft(
        &admin,
        hrid,
        &PageInput {
            html: Some(unique_stale_html),
            ..Default::default()
        },
    )
    .await?;
    repo.api_update_page(
        &admin,
        hrid,
        &PageInput {
            html: Some("<p>Competing published HTML</p>"),
            ..Default::default()
        },
        None,
        None,
    )
    .await?;
    let hr_stale = repo.load_page_doc_for_edit(&admin, hrid).await?;
    assert!(hr_stale.stale_draft.is_some());
    assert_eq!(
        repo.load_stale_draft_sources(&admin, hrid).await?,
        Some((None, Some(unique_stale_html.into())))
    );
    repo.rebase_stale_page_doc_draft(&admin, hrid, hr_stale.revision_count, hr_stale.draft_generation)
        .await?;
    let hr_rebased = repo.load_page_doc_for_edit(&admin, hrid).await?;
    assert!(hr_rebased.has_draft && hr_rebased.stale_draft.is_none());
    assert!(hr_rebased.html_source);
    assert_eq!(hr_rebased.raw_html.as_deref(), Some(unique_stale_html));

    // A2-4 & A2-6: HTML-backed private drafts on both wysiwyg and wysiwyg2024 report
    // html_source=true and survive save_doc_draft_title verbatim; unversioned legacy calls fail.
    for legacy_editor in ["wysiwyg", "wysiwyg2024"] {
        let lp = repo
            .create_page(
                &admin,
                book.entity.key.id,
                None,
                &PageInput {
                    name: Some(&format!("Legacy {legacy_editor}")),
                    editor: Some(legacy_editor),
                    html: Some("<p>Published base</p>"),
                    ..Default::default()
                },
            )
            .await?;
        let lid = lp.entity.key.id;
        let unique_html = "<p>Keep <sub>subscript</sub> verbatim</p>";
        repo.save_draft(
            &admin,
            lid,
            &PageInput {
                html: Some(unique_html),
                ..Default::default()
            },
        )
        .await?;
        let state = repo.load_page_doc_for_edit(&admin, lid).await?;
        assert!(
            state.html_source,
            "{legacy_editor} HTML-backed private draft must set html_source=true"
        );
        assert_eq!(state.raw_html.as_deref(), Some(unique_html));
        let next_gen = repo
            .save_doc_draft_title(
                &admin,
                lid,
                &format!("Renamed {legacy_editor}"),
                state.revision_count,
                state.draft_generation,
            )
            .await?;
        assert!(next_gen > state.draft_generation);
        let reloaded = repo.load_page_doc_for_edit(&admin, lid).await?;
        assert_eq!(reloaded.title, format!("Renamed {legacy_editor}"));
        assert_eq!(reloaded.raw_html.as_deref(), Some(unique_html));
        assert!(matches!(
            repo.save_draft(
                &admin,
                lid,
                &PageInput {
                    html: Some("<p>Stale</p>"),
                    ..Default::default()
                }
            )
            .await,
            Err(DomainError::DraftGenerationConflict { .. })
        ));
        assert!(matches!(
            repo.destroy_user_draft(&admin, lid).await,
            Err(DomainError::DraftGenerationConflict { .. })
        ));
        repo.destroy_user_draft_checked(&admin, lid, Some(next_gen))
            .await?;
    }

    // A2-11: Book default template and chapter override preserve canonical drawing scenes.
    let book_tpl = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Book Drawing Template"),
                html: Some("<p>seed</p>"),
                template: Some(true),
                ..Default::default()
            },
        )
        .await?;
    let bt_open = repo
        .load_page_doc_for_edit(&admin, book_tpl.entity.key.id)
        .await?;
    let mut bt_pub = PageDocPublishInput::new(
        excalidraw_doc("Book template body", None, "book-tpl-scene"),
        bt_open.revision_count,
        bt_open.draft_generation,
    );
    bt_pub.template = Some(true);
    repo.publish_page_doc(&admin, book_tpl.entity.key.id, &bt_pub)
        .await?;
    repo.update_container(
        &admin,
        book.entity.key,
        &ContainerInput {
            name: "Audit Book",
            default_template_id: FieldUpdate::Set(Some(book_tpl.entity.key.id)),
            ..Default::default()
        },
    )
    .await?;

    let draft_from_book_tpl = repo.create_draft_page(&admin, book.entity.key.id, None).await?;
    let loaded_book_tpl = repo
        .load_page_doc_for_edit(&admin, draft_from_book_tpl.entity.key.id)
        .await?;
    assert!(loaded_book_tpl.block_source && loaded_book_tpl.lossless);
    assert_eq!(
        loaded_book_tpl.doc.as_json()["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "book-tpl-scene"
    );

    // Chapter override with a different canonical drawing scene.
    let chapter_tpl = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Chapter Drawing Template"),
                html: Some("<p>seed</p>"),
                template: Some(true),
                ..Default::default()
            },
        )
        .await?;
    let ct_open = repo
        .load_page_doc_for_edit(&admin, chapter_tpl.entity.key.id)
        .await?;
    let mut ct_pub = PageDocPublishInput::new(
        excalidraw_doc("Chapter template body", None, "chapter-tpl-scene"),
        ct_open.revision_count,
        ct_open.draft_generation,
    );
    ct_pub.template = Some(true);
    repo.publish_page_doc(&admin, chapter_tpl.entity.key.id, &ct_pub)
        .await?;
    let chapter = repo
        .create_chapter(
            &admin,
            book.entity.key.id,
            &ContainerInput {
                name: "Override Chapter",
                default_template_id: FieldUpdate::Set(Some(chapter_tpl.entity.key.id)),
                ..Default::default()
            },
        )
        .await?;
    let draft_from_chapter = repo
        .create_draft_page(&admin, book.entity.key.id, Some(chapter.entity.key.id))
        .await?;
    let loaded_ch_tpl = repo
        .load_page_doc_for_edit(&admin, draft_from_chapter.entity.key.id)
        .await?;
    assert_eq!(
        loaded_ch_tpl.doc.as_json()["content"][1]["attrs"]["scene"]["elements"][0]["id"],
        "chapter-tpl-scene"
    );

    // A3-9: Webhook event lengths 100, 101, and 120 clamp safely to <= 100 chars on enqueue.
    let hook_id = WebhookRepo::new(&repo)
        .save(
            &admin,
            None,
            WebhookInput {
                name: "Audit Hook",
                endpoint: "https://example.test/hook",
                events: &["all"],
                active: true,
                timeout: 10,
            },
        )
        .await?;
    let queue = JobQueue::new(&repo);
    for len in [100usize, 101, 120] {
        let ev = "e".repeat(len);
        let jid = queue
            .enqueue_webhook(hook_id, json!({"event": ev, "text": "test"}))
            .await?;
        let payload: String = query_scalar(AssertSqlSafe(format!(
            "SELECT payload FROM {jobs_table} WHERE id=?"
        )))
        .bind(jid)
        .fetch_one(&pool)
        .await?;
        let parsed: Value = serde_json::from_str(&payload)?;
        let stored_event = parsed["event"].as_str().unwrap_or_default();
        assert_eq!(stored_event.chars().count(), 100);
    }

    close(&pool).await;
    ns.clean().await?;
    Ok(())
}

struct FlexibleProvider {
    model: String,
    dims: usize,
    configured_dims: Option<usize>,
    fail: AtomicBool,
    calls: AtomicUsize,
}

impl FlexibleProvider {
    fn new(model: &str, dims: usize, configured_dims: Option<usize>) -> Self {
        Self {
            model: model.into(),
            dims,
            configured_dims,
            fail: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
        }
    }

    fn vector_for(&self, text: &str) -> Vec<f32> {
        let lower = text.to_ascii_lowercase();
        let mut v = vec![0.0f32; self.dims];
        if lower.contains("cluster_alpha") || lower.contains("tag_alpha") || lower.contains("target-renamed")
        {
            v[0] = 1.0;
        } else if lower.contains("cluster_beta")
            || lower.contains("tag_beta")
            || lower.contains("target-moved")
        {
            v[1 % self.dims] = 1.0;
        } else if lower.contains("copy_sentinel") {
            v[2 % self.dims] = 1.0;
        } else if lower.contains("zz_zero_lexical_overlap_probe") || lower.contains("snapshot_toggle_vec") {
            v[3 % self.dims] = 1.0;
        } else {
            // Distinct deterministic direction per page so non-duplicates never cluster.
            let mut h: u64 = 1469598103934665603;
            for b in lower.as_bytes() {
                h ^= u64::from(*b);
                h = h.wrapping_mul(1099511628211);
            }
            for (i, slot) in v.iter_mut().enumerate() {
                let bits = h.rotate_left((i * 13) as u32) & 0xffff;
                *slot = (bits as f32 / 65535.0) - 0.5;
            }
            let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if norm > 0.0 {
                for x in &mut v {
                    *x /= norm;
                }
            } else {
                v[self.dims - 1] = 1.0;
            }
        }
        v
    }
}

impl EmbeddingProvider for FlexibleProvider {
    fn model(&self) -> &str {
        &self.model
    }

    fn configured_dimensions(&self) -> Option<usize> {
        self.configured_dims
    }

    fn min_similarity(&self) -> f64 {
        0.25
    }

    fn embed_batch<'a>(&'a self, inputs: &'a [String]) -> EmbedFuture<'a> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err(EmbeddingError::InvalidResponse("simulated outage"));
            }
            Ok(inputs.iter().map(|t| self.vector_for(t)).collect())
        })
    }
}

struct FailingMailTransport;

impl MailTransport for FailingMailTransport {
    fn send(&self, _message: EmailMessage) -> SendFuture<'_> {
        Box::pin(async { Err(MailError::Delivery) })
    }
}

/// A2-15, A2-17, A2-18: HTML entity decoding in wikilink spans (preserving exact byte ranges),
/// inherited/effective watch levels with Ignore override, and draft-only subpage navigation helpers.
#[tokio::test]
async fn wikilink_html_entities_watches_and_nav_draft_subpages() -> Result {
    // A2-15: HTML character references decode per component while preserving source byte spans.
    let html =
        "<p>See [[R&amp;D]] and [[Core &amp; Ops/R&#38;D#Goals &amp; Plans|Read &quot;R&#x26;D&quot;]]</p>";
    let spans = wikilink_spans(html, false);
    assert_eq!(spans.len(), 2);
    assert_eq!(&html[spans[0].0.clone()], "[[R&amp;D]]");
    assert_eq!(spans[0].1.page_name(), "R&D");
    assert_eq!(spans[0].1.book(), None);
    assert_eq!(spans[0].1.heading(), None);
    assert_eq!(spans[0].1.alias(), None);
    assert_eq!(
        &html[spans[1].0.clone()],
        "[[Core &amp; Ops/R&#38;D#Goals &amp; Plans|Read &quot;R&#x26;D&quot;]]"
    );
    assert_eq!(spans[1].1.book(), Some("Core & Ops"));
    assert_eq!(spans[1].1.page_name(), "R&D");
    assert_eq!(spans[1].1.heading(), Some("Goals & Plans"));
    assert_eq!(spans[1].1.alias(), Some("Read \"R&D\""));

    let (ns, pool, _prefix, repo) = sqlite_fixture("a2kg_").await?;
    let admin = repo.user_context(1).await?;

    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Core & Ops",
                ..Default::default()
            },
        )
        .await?;
    let rd = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("R&D"),
                html: Some("<p>Research page</p>"),
                ..Default::default()
            },
        )
        .await?;
    let linker = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Linker"),
                html: Some("<p>Link [[R&amp;D]] and [[Core &amp; Ops/R&#x26;D]]</p>"),
                ..Default::default()
            },
        )
        .await?;
    let backlinks = ReferenceStore::new(&repo).incoming(&admin, rd.entity.key).await?;
    assert_eq!(
        backlinks.len(),
        1,
        "HTML entity wikilink must resolve to R&D page"
    );
    assert_eq!(backlinks[0].0.key, linker.entity.key);

    // A2-17: Inherited watch levels (book -> chapter -> page) and explicit Ignore override.
    let chapter = repo
        .create_chapter(
            &admin,
            book.entity.key.id,
            &ContainerInput {
                name: "Watch Chapter",
                ..Default::default()
            },
        )
        .await?;
    let watched_page = repo
        .create_page(
            &admin,
            book.entity.key.id,
            Some(chapter.entity.key.id),
            &PageInput {
                name: Some("Inherited Watch Page"),
                html: Some("<p>Body</p>"),
                ..Default::default()
            },
        )
        .await?;
    let watches = Watches::new(&repo);
    watches.set(&admin, book.entity.key, WatchLevel::Updates).await?;
    assert_eq!(
        watches.inherited_level(&admin, &watched_page.entity).await?,
        WatchLevel::Updates
    );
    assert_eq!(
        watches.effective_level(&admin, &watched_page.entity).await?,
        WatchLevel::Updates
    );
    watches
        .set(&admin, chapter.entity.key, WatchLevel::Comments)
        .await?;
    assert_eq!(
        watches.inherited_level(&admin, &watched_page.entity).await?,
        WatchLevel::Comments
    );
    assert_eq!(
        watches.effective_level(&admin, &watched_page.entity).await?,
        WatchLevel::Comments
    );
    watches
        .set(&admin, watched_page.entity.key, WatchLevel::Ignore)
        .await?;
    assert_eq!(
        watches.inherited_level(&admin, &watched_page.entity).await?,
        WatchLevel::Comments
    );
    assert_eq!(
        watches.effective_level(&admin, &watched_page.entity).await?,
        WatchLevel::Ignore
    );

    // A2-18: Parent with ONLY a private draft subpage reports expandable for its owner only.
    let other_role = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Viewer",
                description: "Read-only",
                mfa_enforced: false,
                external_auth_id: "",
                permissions: &[
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                ],
            },
        )
        .await?;
    let other_user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Reader",
                email: "reader@example.test",
                password: None,
                role_ids: &[other_role.id],
            },
        )
        .await?;
    let other = repo.user_context(other_user.id).await?;

    let parent_page = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Parent With Draft Only"),
                html: Some("<p>Parent</p>"),
                ..Default::default()
            },
        )
        .await?;
    let draft_child = repo
        .create_sub_page(
            &admin,
            (book.entity.key.id, None),
            parent_page.entity.key.id,
            &PageInput::default(),
            true,
        )
        .await?;
    assert!(
        repo.has_visible_nav_sub_pages(&admin, parent_page.entity.key.id)
            .await?,
        "owner must see parent as having visible nav subpages"
    );
    let owner_ids = repo
        .visible_nav_page_ids(&admin, &[parent_page.entity.key.id, draft_child.entity.key.id])
        .await?;
    assert!(owner_ids.contains(&draft_child.entity.key.id));

    assert!(
        !repo
            .has_visible_nav_sub_pages(&other, parent_page.entity.key.id)
            .await?,
        "other user must NOT see another author's private draft subpage branch"
    );
    let other_ids = repo
        .visible_nav_page_ids(&other, &[draft_child.entity.key.id])
        .await?;
    assert!(other_ids.is_empty());

    close(&pool).await;
    ns.clean().await?;
    Ok(())
}

/// A3-2, A3-3, A3-5, A3-6, A3-11, A3-14:
/// Direct text chunking, ReferenceUpdater rewrite/copy embedding refresh, native-dim probe on
/// non-forced reindex, transactional vector invalidation on tag-only edits through provider failure,
/// hybrid snapshot search, and streaming portable duplicate detection across >16 pages.
#[tokio::test]
async fn embeddings_rewrite_tags_native_dims_direct_text_and_portable_duplicates() -> Result {
    // A3-14: Direct text nodes before headings and inside containers must not be dropped.
    let chunks = chunk_page_html(
        "Direct Text",
        "Loose intro before heading<h2>Section Two</h2><section>Direct container text<p>Inner paragraph</p></section>",
        &[],
    );
    let combined = chunks
        .iter()
        .map(|c| c.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        combined.contains("Loose intro before heading"),
        "direct text before heading missing: {combined}"
    );
    assert!(
        combined.contains("Direct container text"),
        "direct text inside container missing: {combined}"
    );
    assert!(
        combined.contains("Inner paragraph"),
        "paragraph text missing: {combined}"
    );

    let ns = Namespace::create(DbKind::Sqlite).await?;
    let pool = DbPool::connect(ns.kind, ns.url.as_str(), 4).await?;
    let prefix = TablePrefix::new("a3emb_")?;
    schema::migrate_db(&pool, &prefix).await?;
    let emb_enabled = Arc::new(AtomicBool::new(true));
    let repo = Repository::new(pool.clone(), prefix.clone())
        .with_domain_hook(SearchIndex)
        .with_domain_hook(ReferenceUpdater::default().with_embeddings_enabled(Arc::clone(&emb_enabled)))
        .with_domain_hook(EmbeddingIndexHook::shared(Arc::clone(&emb_enabled)));
    let admin = repo.user_context(1).await?;

    let book1 = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Embed Book One",
                ..Default::default()
            },
        )
        .await?;
    let book2 = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Embed Book Two",
                ..Default::default()
            },
        )
        .await?;

    let target = repo
        .create_page(
            &admin,
            book1.entity.key.id,
            None,
            &PageInput {
                name: Some("Target Original"),
                html: Some("<p>Target body</p>"),
                ..Default::default()
            },
        )
        .await?;
    let target_url = format!("/books/{}/page/{}", book1.entity.slug, target.entity.slug);
    let referrer = repo
        .create_page(
            &admin,
            book1.entity.key.id,
            None,
            &PageInput {
                name: Some("Referrer"),
                html: Some(&format!("<p>See <a href=\"{target_url}\">target</a></p>")),
                ..Default::default()
            },
        )
        .await?;

    let provider4 = Arc::new(FlexibleProvider::new("flex-v1", 4, Some(4)));
    let validator = SsrUrlValidator::new("", false);
    let worker = JobWorker::new(&repo, &validator, &LogTransport).with_embeddings(Some(provider4.as_ref()));
    while worker.run_next().await? {}

    let emb_table = prefix.quoted_table(pool.kind(), "oxshelf_page_embeddings");
    let rev_before: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT content_revision FROM {emb_table} WHERE page_id=? LIMIT 1"
    )))
    .bind(referrer.entity.key.id)
    .fetch_one(&pool)
    .await?;

    // A3-2a: Rename target so ReferenceUpdater rewrites referrer's link -> must queue & refresh embeddings
    // so emb.content_revision stays aligned with page.revision_count (otherwise hybrid search drops referrer!).
    repo.update_page(
        &admin,
        target.entity.key.id,
        &PageInput {
            name: Some("Target Renamed"),
            ..Default::default()
        },
    )
    .await?;
    let mut ran_after_rename = 0usize;
    while worker.run_next().await? {
        ran_after_rename += 1;
    }
    assert!(ran_after_rename >= 2, "rename must refresh target and referrer");
    let referrer_after_rename = repo
        .visible_page(&admin, referrer.entity.key.id)
        .await?
        .ok_or("missing referrer after rename")?;
    let rev_after_rename: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT content_revision FROM {emb_table} WHERE page_id=? LIMIT 1"
    )))
    .bind(referrer.entity.key.id)
    .fetch_one(&pool)
    .await?;
    assert!(
        rev_after_rename > rev_before,
        "referrer embedding content_revision must advance after rename rewrite"
    );
    assert_eq!(
        rev_after_rename,
        i64::from(referrer_after_rename.revision_count),
        "referrer embedding content_revision must match current page revision_count"
    );

    // A3-2b: Move target to book2 -> must refresh referrer again.
    repo.move_page(&admin, target.entity.key.id, book2.entity.key.id, None)
        .await?;
    while worker.run_next().await? {}
    let referrer_after_move = repo
        .visible_page(&admin, referrer.entity.key.id)
        .await?
        .ok_or("missing referrer after move")?;
    let rev_after_move: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT content_revision FROM {emb_table} WHERE page_id=? LIMIT 1"
    )))
    .bind(referrer.entity.key.id)
    .fetch_one(&pool)
    .await?;
    assert!(
        rev_after_move > rev_after_rename,
        "referrer embedding content_revision must advance after move rewrite"
    );
    assert_eq!(
        rev_after_move,
        i64::from(referrer_after_move.revision_count),
        "referrer embedding content_revision must match moved-rewrite revision_count"
    );

    // A3-2c: Create an internal target + referrer pair inside book1 so copying book1 genuinely
    // invokes ReferenceUpdater::rewrite on the copied referrer and advances its embedding revision.
    let copy_target = repo
        .create_page(
            &admin,
            book1.entity.key.id,
            None,
            &PageInput {
                name: Some("Copy Internal Target"),
                html: Some("<p>Internal copy target</p>"),
                ..Default::default()
            },
        )
        .await?;
    let orig_copy_target_url = format!("/books/{}/page/{}", book1.entity.slug, copy_target.entity.slug);
    let _copy_referrer = repo
        .create_page(
            &admin,
            book1.entity.key.id,
            None,
            &PageInput {
                name: Some("Copy Internal Referrer"),
                html: Some(&format!(
                    "<p>copy_sentinel <a href=\"{orig_copy_target_url}\">internal</a></p>"
                )),
                ..Default::default()
            },
        )
        .await?;
    while worker.run_next().await? {}

    let copy_updater = ReferenceUpdater::default().with_embeddings_enabled(Arc::clone(&emb_enabled));
    let copied_book = repo
        .copy_entity(
            &admin,
            book1.entity.key,
            &CopyInput {
                name: "Copied Book One",
                book_id: None,
                chapter_id: None,
            },
            &copy_updater,
        )
        .await?;
    while worker.run_next().await? {}
    let copied_tree = repo.visible_book_tree_meta(&admin, copied_book.key.id).await?;
    let copied_book_slug = repo
        .visible_book(&admin, copied_book.key.id)
        .await?
        .ok_or("missing copied book")?
        .entity
        .slug;
    let mut copied_target_slug = None;
    let mut copied_referrer_id = None;
    for entry in &copied_tree {
        if entry.entity.key.kind == EntityType::Page {
            if entry.entity.name == "Copy Internal Target" {
                copied_target_slug = Some(entry.entity.slug.clone());
            } else if entry.entity.name == "Copy Internal Referrer" {
                copied_referrer_id = Some(entry.entity.key.id);
            }
        }
    }
    let copied_target_slug = copied_target_slug.ok_or("missing copied internal target")?;
    let copied_referrer_id = copied_referrer_id.ok_or("missing copied internal referrer")?;
    let copied_referrer = repo
        .visible_page(&admin, copied_referrer_id)
        .await?
        .ok_or("missing copied referrer page")?;
    let expected_rewritten_url = format!("/books/{copied_book_slug}/page/{copied_target_slug}");
    assert!(
        copied_referrer.html.contains(&expected_rewritten_url)
            && !copied_referrer.html.contains(&orig_copy_target_url),
        "copy_entity must rewrite internal book link from {orig_copy_target_url} to {expected_rewritten_url}: {}",
        copied_referrer.html
    );
    let copied_emb_rev: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT content_revision FROM {emb_table} WHERE page_id=? LIMIT 1"
    )))
    .bind(copied_referrer_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        copied_emb_rev,
        i64::from(copied_referrer.revision_count),
        "copied referrer embedding content_revision must match post-rewrite revision_count"
    );

    // A3-5: Tag-only edit must immediately invalidate obsolete vectors even if provider fails,
    // and re-embed cleanly once the provider recovers.
    let tagged_page = repo
        .create_page(
            &admin,
            book1.entity.key.id,
            None,
            &PageInput {
                name: Some("Tag Sensitivity Page"),
                html: Some("<p>Neutral body</p>"),
                tags: Some(vec![Tag {
                    name: "topic".into(),
                    value: "tag_alpha".into(),
                }]),
                ..Default::default()
            },
        )
        .await?;
    while worker.run_next().await? {}
    let initial_tag_rows: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {emb_table} WHERE page_id=?"
    )))
    .bind(tagged_page.entity.key.id)
    .fetch_one(&pool)
    .await?;
    assert!(initial_tag_rows > 0);

    provider4.fail.store(true, Ordering::SeqCst);
    TagRepo::new(&repo)
        .replace(
            &admin,
            tagged_page.entity.key,
            &[Tag {
                name: "topic".into(),
                value: "tag_beta".into(),
            }],
        )
        .await?;
    let rows_during_outage: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {emb_table} WHERE page_id=?"
    )))
    .bind(tagged_page.entity.key.id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        rows_during_outage, 0,
        "tag-only edit must transactionally purge stale vectors before worker succeeds"
    );

    provider4.fail.store(false, Ordering::SeqCst);
    while worker.run_next().await? {}
    let rows_after_recovery: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {emb_table} WHERE page_id=?"
    )))
    .bind(tagged_page.entity.key.id)
    .fetch_one(&pool)
    .await?;
    assert!(
        rows_after_recovery > 0,
        "page must re-embed after provider recovers"
    );

    // A3-3: Switching from explicit 4 dims to native-dim (None -> 8 dims) with force=false
    // must detect the dimension mismatch via a single probe and re-embed every published page!
    let provider8 = Arc::new(FlexibleProvider::new("flex-v1", 8, None));
    let summary = EmbeddingIndex::reindex_all(&repo, provider8.as_ref(), 10, false, |_| Ok(())).await?;
    assert!(
        summary.pages_embedded >= 4 && summary.pages_skipped == 0,
        "native-dim non-forced reindex must re-embed mismatched 4-dim rows: {summary:?}"
    );
    let distinct_dims: Vec<i64> = query_scalar(AssertSqlSafe(format!(
        "SELECT DISTINCT dimensions FROM {emb_table}"
    )))
    .fetch_all(&pool)
    .await?;
    assert_eq!(distinct_dims, vec![8]);

    // A3-6 + A3-11: Create 20 pages (>16 streaming batch size!) with two cross-batch duplicate
    // pairs, embed all with provider8, verify portable duplicate detection and hybrid search.
    let dup_book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Streaming Duplicates Book",
                ..Default::default()
            },
        )
        .await?;
    let mut dup_ids = Vec::new();
    for i in 0..20usize {
        let body = match i {
            0 | 18 => "<p>cluster_alpha shared architecture document</p>".to_owned(),
            1 | 19 => "<p>cluster_beta shared incident runbook</p>".to_owned(),
            _ => format!("<p>unique_page_content_number_{i}_salt_{}</p>", i * 7919),
        };
        let p = repo
            .create_page(
                &admin,
                dup_book.entity.key.id,
                None,
                &PageInput {
                    name: Some(&format!("Stream Page {i:02}")),
                    html: Some(&body),
                    ..Default::default()
                },
            )
            .await?;
        dup_ids.push(p.entity.key.id);
    }
    let worker8 = JobWorker::new(&repo, &validator, &LogTransport).with_embeddings(Some(provider8.as_ref()));
    while worker8.run_next().await? {}

    let detector = DuplicateDetector::new(&repo, &admin);
    let dup_report = detector
        .find(
            "flex-v1",
            None,
            DuplicateOptions {
                threshold: 0.95,
                limit: 20,
                ..Default::default()
            },
        )
        .await?;
    let has_alpha = dup_report.pairs.iter().any(|p| {
        (p.left.id == dup_ids[0] && p.right.id == dup_ids[18])
            || (p.left.id == dup_ids[18] && p.right.id == dup_ids[0])
    });
    let has_beta = dup_report.pairs.iter().any(|p| {
        (p.left.id == dup_ids[1] && p.right.id == dup_ids[19])
            || (p.left.id == dup_ids[19] && p.right.id == dup_ids[1])
    });
    assert!(
        has_alpha,
        "cross-batch pair (0, 18) must be detected: {:?}",
        dup_report.pairs
    );
    assert!(
        has_beta,
        "cross-batch pair (1, 19) must be detected: {:?}",
        dup_report.pairs
    );

    // A3-6: Purely semantic hybrid search under concurrent atomic page+embedding mutations
    // must never return a torn snapshot (zero lexical overlap; hydrated title matches vector chunk).
    let snap_page = repo
        .create_page(
            &admin,
            dup_book.entity.key.id,
            None,
            &PageInput {
                name: Some("Snapshot Alpha"),
                html: Some("<h2 id=\"bkmrk-alpha\">Alpha Heading</h2><p>snapshot_toggle_vec alpha_snapshot_marker</p>"),
                ..Default::default()
            },
        )
        .await?;
    while worker8.run_next().await? {}
    let snap_id = snap_page.entity.key.id;

    // Confirm lexical-only search returns zero hits for the purely semantic probe query.
    let lexical_only = SearchRunner::new(&repo, &admin)
        .run(
            &SearchOptions::parse("zz_zero_lexical_overlap_probe", true),
            SearchScope::All,
            1,
            10,
        )
        .await?;
    assert!(
        lexical_only.results.is_empty(),
        "lexical-only search must return zero hits for semantic-only query"
    );

    let entities_table = prefix.quoted_table(pool.kind(), "entities");
    let page_data_table = prefix.quoted_table(pool.kind(), "entity_page_data");
    let vec_bytes: Vec<u8> = provider8
        .vector_for("snapshot_toggle_vec")
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    let stop_writer = Arc::new(AtomicBool::new(false));
    let writer_commits = Arc::new(AtomicUsize::new(0));
    let writer_stop = Arc::clone(&stop_writer);
    let writer_count = Arc::clone(&writer_commits);
    let writer_pool = pool.clone();
    let writer_entities = entities_table.clone();
    let writer_page_data = page_data_table.clone();
    let writer_emb = emb_table.clone();
    let writer_task = tokio::spawn(async move {
        let mut toggle = false;
        while !writer_stop.load(Ordering::Relaxed) {
            toggle = !toggle;
            let (title, heading_id, heading_text, excerpt, rev) = if toggle {
                (
                    "Snapshot Beta",
                    "bkmrk-beta",
                    "Beta Heading",
                    "snapshot_toggle_vec beta_snapshot_marker",
                    20i32,
                )
            } else {
                (
                    "Snapshot Alpha",
                    "bkmrk-alpha",
                    "Alpha Heading",
                    "snapshot_toggle_vec alpha_snapshot_marker",
                    21i32,
                )
            };
            if let Ok(mut tx) = writer_pool.begin_write().await {
                let r1 = query(AssertSqlSafe(format!(
                    "UPDATE {writer_entities} SET name=? WHERE id=? AND type='page'"
                )))
                .bind(title)
                .bind(snap_id)
                .execute(&mut *tx)
                .await;
                let r2 = query(AssertSqlSafe(format!(
                    "UPDATE {writer_page_data} SET revision_count=? WHERE page_id=?"
                )))
                .bind(rev)
                .bind(snap_id)
                .execute(&mut *tx)
                .await;
                let r3 = query(AssertSqlSafe(format!(
                    "UPDATE {writer_emb} SET content_revision=?, heading_id=?, heading_text=?, chunk_excerpt=?, vector_f32=?, vector_norm=1.0 WHERE page_id=?"
                )))
                .bind(rev)
                .bind(heading_id)
                .bind(heading_text)
                .bind(excerpt)
                .bind(&vec_bytes)
                .bind(snap_id)
                .execute(&mut *tx)
                .await;
                if r1.is_ok() && r2.is_ok() && r3.is_ok() && tx.commit().await.is_ok() {
                    writer_count.fetch_add(1, Ordering::Relaxed);
                }
            }
            tokio::task::yield_now().await;
        }
    });

    let runner = SearchRunner::new(&repo, &admin).with_embeddings(Some(provider8.as_ref()));
    let probe_opts = SearchOptions::parse("zz_zero_lexical_overlap_probe", true);
    for _ in 0..25 {
        let hybrid = runner.run(&probe_opts, SearchScope::All, 1, 10).await?;
        let hit = hybrid
            .results
            .iter()
            .find(|r| r.entity.key == EntityKey::new(snap_id, EntityType::Page))
            .ok_or("purely semantic hybrid search must return snapshot-toggled page")?;
        assert!(hit.score.is_some(), "hybrid hit must carry RRF score");
        match hit.entity.name.as_str() {
            "Snapshot Alpha" => {
                assert_eq!(hit.matched_heading.as_deref(), Some("Alpha Heading"));
                assert!(
                    hit.excerpt.contains("alpha_snapshot_marker"),
                    "torn snapshot: Alpha title paired with excerpt {:?}",
                    hit.excerpt
                );
            }
            "Snapshot Beta" => {
                assert_eq!(hit.matched_heading.as_deref(), Some("Beta Heading"));
                assert!(
                    hit.excerpt.contains("beta_snapshot_marker"),
                    "torn snapshot: Beta title paired with excerpt {:?}",
                    hit.excerpt
                );
            }
            other => return Err(format!("unexpected snapshot page title: {other}").into()),
        }
    }
    stop_writer.store(true, Ordering::Relaxed);
    let _ = writer_task.await;
    assert!(
        writer_commits.load(Ordering::Relaxed) > 0,
        "concurrent snapshot writer must commit updates during hybrid search loop"
    );

    close(&pool).await;
    ns.clean().await?;
    Ok(())
}

/// A3-7 and A3-17: Watch digest flush drains >500 pending events per recipient in one invocation,
/// deduplicates across the 500-row batch boundary, releases claims cleanly on mail failure without
/// looping, and surfaces 30-day pruning failures separately while preserving sent acknowledgments.
#[tokio::test]
async fn watch_digests_drain_over_500_dedup_retry_and_surface_prune_failure() -> Result {
    let (ns, pool, prefix, repo) = sqlite_fixture("a3dig_").await?;
    let admin = repo.user_context(1).await?;

    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Digest Book",
                ..Default::default()
            },
        )
        .await?;
    let page_a = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Digest Page Alpha"),
                html: Some("<p>Alpha</p>"),
                ..Default::default()
            },
        )
        .await?;
    let page_b = repo
        .create_page(
            &admin,
            book.entity.key.id,
            None,
            &PageInput {
                name: Some("Digest Page Beta"),
                html: Some("<p>Beta</p>"),
                ..Default::default()
            },
        )
        .await?;

    let role = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Digest Reader",
                description: "Watches book",
                mfa_enforced: false,
                external_auth_id: "",
                permissions: &[
                    Permission::BookViewAll,
                    Permission::PageViewAll,
                    Permission::ReceiveNotifications,
                ],
            },
        )
        .await?;
    let user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Digest User",
                email: "digest@example.test",
                password: None,
                role_ids: &[role.id],
            },
        )
        .await?;
    let watcher = repo.user_context(user.id).await?;
    Watches::new(&repo)
        .set(&watcher, book.entity.key, WatchLevel::Updates)
        .await?;
    SettingsRepo::new(&repo)
        .set_user(user.id, "watch-digest-cadence", "daily")
        .await?;

    // Insert 505 pending events for one recipient spanning the 500-row batch boundary:
    // rows 1..=504 are all Page Alpha updates (should dedup into 1 item), row 505 is Page Beta.
    let table = prefix.quoted_table(pool.kind(), "oxshelf_watch_digest_events");
    {
        let mut tx = repo.begin_domain_transaction().await?;
        for i in 0..505usize {
            let pid = if i == 504 {
                page_b.entity.key.id
            } else {
                page_a.entity.key.id
            };
            query(AssertSqlSafe(format!(
                "INSERT INTO {table} (recipient_user_id,initiator_user_id,cadence,kind,page_id) VALUES (?,?,?,?,?)"
            )))
            .bind(user.id)
            .bind(1u32)
            .bind("daily")
            .bind("page_update")
            .bind(pid)
            .execute(tx.conn())
            .await?;
        }
        tx.commit().await?;
    }

    let config = OxShelfConfig::from_pairs([
        ("APP_ENV", "local"),
        ("APP_URL", "http://localhost:8080"),
        ("MAIL_DRIVER", "array"),
        ("MAIL_FROM", "noreply@example.test"),
    ])?;
    let mail_cfg = MailConfig::from_env(|k| config.get(k))?;
    let manager = NotificationManager::new(&repo, &config, &mail_cfg);
    let tr = |_lang: &str, key: &str| key.to_owned();

    // 1) Failing transport: must terminate cleanly, report 1 failure, and release all 505 claims.
    let (fail_summary, fail_prune) = manager
        .flush_digests_with_report(DigestCadence::Daily, &tr, &FailingMailTransport)
        .await?;
    assert_eq!(fail_summary.emails_sent, 0);
    assert_eq!(fail_summary.delivery_failures, 1);
    assert!(fail_prune.is_none());
    let still_unclaimed: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {table} WHERE sent_at IS NULL AND claimed_at IS NULL"
    )))
    .fetch_one(&pool)
    .await?;
    assert_eq!(still_unclaimed, 505);

    // 2) Working transport: drains all 505 in ONE flush, dedups across the 500 boundary into 2 items & 1 email!
    let array_mail = ArrayTransport::default();
    let (ok_summary, ok_prune) = manager
        .flush_digests_with_report(DigestCadence::Daily, &tr, &array_mail)
        .await?;
    assert_eq!(ok_summary.emails_sent, 1);
    assert_eq!(ok_summary.items_sent, 2);
    assert_eq!(ok_summary.delivery_failures, 0);
    assert!(ok_prune.is_none());
    let sent = array_mail.take()?;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].text_body.contains("Digest Page Alpha"));
    assert!(sent[0].text_body.contains("Digest Page Beta"));
    let remaining_unsent: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {table} WHERE sent_at IS NULL"
    )))
    .fetch_one(&pool)
    .await?;
    assert_eq!(remaining_unsent, 0);

    // 3) A3-17: Simulate a 30-day retention pruning failure via SQLite BEFORE DELETE trigger;
    // delivery of a fresh event must still commit sent_at AND surface prune_error separately!
    query(AssertSqlSafe(format!(
        "INSERT INTO {table} (recipient_user_id,initiator_user_id,cadence,kind,page_id,sent_at) VALUES (?,?,?,?,?,'2020-01-01 00:00:00')"
    )))
    .bind(user.id)
    .bind(1u32)
    .bind("daily")
    .bind("page_update")
    .bind(page_a.entity.key.id)
    .execute(&pool)
    .await?;
    query(AssertSqlSafe(format!(
        "INSERT INTO {table} (recipient_user_id,initiator_user_id,cadence,kind,page_id) VALUES (?,?,?,?,?)"
    )))
    .bind(user.id)
    .bind(1u32)
    .bind("daily")
    .bind("page_update")
    .bind(page_b.entity.key.id)
    .execute(&pool)
    .await?;
    let trigger_name = format!("{}block_digest_delete", prefix.as_str());
    query(AssertSqlSafe(format!(
        "CREATE TRIGGER {trigger_name} BEFORE DELETE ON {table} BEGIN SELECT RAISE(ABORT, 'simulated prune failure'); END"
    )))
    .execute(&pool)
    .await?;

    let (prune_summary, prune_err) = manager
        .flush_digests_with_report(DigestCadence::Daily, &tr, &array_mail)
        .await?;
    assert_eq!(prune_summary.emails_sent, 1);
    assert_eq!(prune_summary.delivery_failures, 0);
    assert!(
        prune_err
            .as_deref()
            .is_some_and(|e| e.contains("simulated prune failure")),
        "expected prune failure to be surfaced: {prune_err:?}"
    );
    let unsent_after_prune_err: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {table} WHERE sent_at IS NULL"
    )))
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        unsent_after_prune_err, 0,
        "delivered digest must remain acknowledged even when retention pruning fails"
    );

    close(&pool).await;
    ns.clean().await?;
    Ok(())
}

/// P1-1 & P2-1: Live PostgreSQL regression verifying boolean `external` binding during
/// permanent page deletion + AttachmentCleanup worker execution, and preservation of an
/// uncalled PostgreSQL sequence restart value (`is_called = false`) during cutover.
#[tokio::test]
#[ignore = "requires live PostgreSQL via TEST_POSTGRES_URL"]
async fn postgres_permanent_deletion_and_uncalled_sequence_cutover() -> Result {
    let url = std::env::var("TEST_POSTGRES_URL")
        .map_err(|_| "TEST_POSTGRES_URL is required for ignored PostgreSQL audit regression")?;
    let pool = DbPool::connect(DbKind::Postgres, &url, 4).await?;
    let unique = format!(
        "pg_a_{:04x}_",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .subsec_nanos()
            & 0xffff
    );
    let prefix = TablePrefix::new(&unique)?;
    schema::migrate_db(&pool, &prefix).await?;

    let test_result: Result = async {
        let dir = tempfile::tempdir()?;
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("APP_URL", "http://localhost:8080"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_TABLE_PREFIX", prefix.as_str()),
            ("STORAGE_TYPE", "local_secure"),
        ])?;
        let storage = MediaStorage::new(&config, dir.path())?;
        let repo = Repository::new(pool.clone(), prefix.clone())
            .with_domain_hook(SearchIndex)
            .with_domain_hook(ReferenceUpdater::default());
        let admin = repo.user_context(1).await?;

        let book = repo
            .create_book(
                &admin,
                &ContainerInput {
                    name: "PG Permanent Delete Book",
                    ..Default::default()
                },
            )
            .await?;

        let trash = TrashCan::new(&repo);

        // 1. Page with NO attachments permanently deletes cleanly on PostgreSQL (previously failed on external=0).
        let empty_page = repo
            .create_page(
                &admin,
                book.entity.key.id,
                None,
                &PageInput {
                    name: Some("PG Empty Page"),
                    html: Some("<p>No attachments</p>"),
                    ..Default::default()
                },
            )
            .await?;
        let empty_del = trash.soft_destroy(&admin, empty_page.entity.key).await?;
        trash.destroy_from_deletion(&admin, empty_del).await?;

        // 2. Page with an uploaded file attachment + external link permanently deletes cleanly on PostgreSQL,
        //    and AttachmentCleanup worker executes cleanly with boolean binding and removes the stored file.
        let att_page = repo
            .create_page(
                &admin,
                book.entity.key.id,
                None,
                &PageInput {
                    name: Some("PG Attached Page"),
                    html: Some("<p>Has attachment</p>"),
                    ..Default::default()
                },
            )
            .await?;
        let att_svc = AttachmentService::new(&repo, &storage);
        let mut f = tempfile::tempfile()?;
        f.write_all(b"postgres attachment payload")?;
        f.rewind()?;
        let uploaded = att_svc
            .upload(
                &admin,
                att_page.entity.key.id,
                AttachmentUpload {
                    name: "pg-note.txt".into(),
                    file: f.into(),
                    len: 27,
                },
            )
            .await?;
        att_svc
            .link(
                &admin,
                att_page.entity.key.id,
                "External Link",
                "https://example.test/doc",
            )
            .await?;
        let attachments_table = prefix.quoted_table(DbKind::Postgres, "attachments");
        let rel_path: String = query_scalar(AssertSqlSafe(format!(
            "SELECT path FROM {attachments_table} WHERE id=?"
        )))
        .bind(uploaded.id)
        .fetch_one(&pool)
        .await?;
        let file_disk_path = dir.path().join("storage").join(rel_path.trim_start_matches('/'));
        assert!(file_disk_path.exists(), "uploaded file must exist before destroy");

        let att_del = trash.soft_destroy(&admin, att_page.entity.key).await?;
        trash.destroy_from_deletion(&admin, att_del).await?;
        let validator = SsrUrlValidator::new("", false);
        let worker = JobWorker::new(&repo, &validator, &LogTransport).with_import_storage(&storage);
        while worker.run_next().await? {}
        assert!(
            !file_disk_path.exists(),
            "AttachmentCleanup job on PostgreSQL must delete orphaned file after destroy"
        );

        // 3. P2-1: Uncalled PostgreSQL sequence restart value (RESTART WITH 1001, is_called=false)
        //    must be preserved across cutover onto SQLite.
        let tags_quoted = prefix.quoted_table(DbKind::Postgres, "tags");
        let seq_name: String = query_scalar(AssertSqlSafe(
            "SELECT pg_get_serial_sequence(?, 'id')::text",
        ))
        .bind(&tags_quoted)
        .fetch_one(&pool)
        .await?;
        query(AssertSqlSafe(format!("ALTER SEQUENCE {seq_name} RESTART WITH 1001")))
            .execute(&pool)
            .await?;
        let last_val: i64 = query_scalar(AssertSqlSafe(format!(
            "SELECT last_value::bigint FROM {seq_name}"
        )))
        .fetch_one(&pool)
        .await?;
        let is_called: bool = query_scalar(AssertSqlSafe(format!(
            "SELECT is_called FROM {seq_name}"
        )))
        .fetch_one(&pool)
        .await?;
        assert_eq!((last_val, is_called), (1001, false));

        let dst_ns = Namespace::create(DbKind::Sqlite).await?;
        let dst_prefix = TablePrefix::new("sq_dst_")?;
        let parser = CrossLinkParser::from_app_url("http://localhost:8080")?;
        cutover(
            Some((&url, &prefix)),
            (dst_ns.url.as_str(), &dst_prefix),
            Mode::Copy {
                confirm_offline_source: true,
                verify: true,
            },
            &parser,
        )
        .await?;
        let dst_pool = DbPool::connect(DbKind::Sqlite, dst_ns.url.as_str(), 4).await?;
        let dst_tags = dst_prefix.quoted_table(DbKind::Sqlite, "tags");
        query(AssertSqlSafe(format!(
            "INSERT INTO {dst_tags} (entity_id,entity_type,name,value,\"order\",created_at,updated_at) VALUES (?,?,?,?,0,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        )))
        .bind(book.entity.key.id)
        .bind("book")
        .bind("seq")
        .bind("restarted")
        .execute(&dst_pool)
        .await?;
        let new_tag_id: i64 = query_scalar(AssertSqlSafe(format!(
            "SELECT MAX(id) FROM {dst_tags}"
        )))
        .fetch_one(&dst_pool)
        .await?;
        assert!(
            new_tag_id >= 1001,
            "uncalled PostgreSQL sequence RESTART WITH 1001 must survive cutover; got {new_tag_id}"
        );
        close(&dst_pool).await;
        dst_ns.clean().await?;
        Ok(())
    }
    .await;

    // Clean up temporary prefixed PostgreSQL tables using an exact literal prefix match
    // (avoiding LIKE `_`/`%` wildcard matching against unrelated tables).
    let drop_names: Vec<String> = query_scalar(AssertSqlSafe(
        "SELECT tablename FROM pg_tables WHERE schemaname = current_schema() AND starts_with(tablename, ?)",
    ))
    .bind(prefix.as_str())
    .fetch_all(&pool)
    .await
    .unwrap_or_default();
    for table in drop_names {
        let escaped = table.replace('"', "\"\"");
        let _ = query(AssertSqlSafe(format!(
            "DROP TABLE IF EXISTS \"{escaped}\" CASCADE"
        )))
        .execute(&pool)
        .await;
    }
    close(&pool).await;
    test_result
}
