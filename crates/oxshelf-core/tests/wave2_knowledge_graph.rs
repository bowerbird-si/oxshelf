//! Knowledge Graph acceptance suite against all four live engines.

#[path = "common/multi_engine.rs"]
mod multi_engine;

use futures_util::FutureExt;
use multi_engine::{Namespace, close};
use oxshelf_core::{
    DomainError,
    attachments::AttachmentService,
    auth::UserContext,
    collaboration::CommentRepo,
    config::OxShelfConfig,
    db::{
        DbKind, DbPool, Sql,
        cutover::{Mode, cutover},
    },
    entities::ContainerInput,
    exports::{ExportFormat, ExportFormatter},
    knowledge_graph::{MAX_SUBPAGE_DEPTH, WorkflowStatus, parse_wikilinks, validate_frontmatter},
    media::MediaStorage,
    models::{Entity, EntityKey, EntityType},
    permissions::{EntityPermissionRule, JointPermissionBuilder, Permission, PermissionsUpdater},
    references::{CrossLinkParser, ReferenceStore, ReferenceUpdater},
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::{SearchIndex, SearchOptions, SearchRunner, SearchScope},
    trash::TrashCan,
    users::UserInput,
};
use serde_json::json;
use sqlx::AssertSqlSafe;
use std::panic::{AssertUnwindSafe, resume_unwind};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const GRAPH_BATCH: &str = "2026_12_10_000001_create_knowledge_graph_tables";
const AUDIT_BATCH: &str = "2026_12_10_000002_add_page_extension_status_audit";
const GRAPH_TABLES: [&str; 3] = [
    "oxshelf_wikilinks",
    "oxshelf_page_ancestors",
    "oxshelf_page_extensions",
];
const DENY_PUBLIC: EntityPermissionRule = EntityPermissionRule {
    role_id: 4,
    view: false,
    create: false,
    update: false,
    delete: false,
};
const ALLOW_PUBLIC: EntityPermissionRule = EntityPermissionRule {
    view: true,
    ..DENY_PUBLIC
};

struct Fixture {
    pool: DbPool,
    prefix: TablePrefix,
    repo: Repository,
    admin: UserContext,
}

impl Fixture {
    async fn new(pool: DbPool) -> Result<Self> {
        let prefix = TablePrefix::new("knowledge_graph_matrix_123_")?;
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

    async fn run(&self, sql: String) -> Result<u64> {
        Ok(self
            .pool
            .acquire()
            .await?
            .execute(Sql::new(AssertSqlSafe(sql)))
            .await?)
    }

    async fn scalar(&self, sql: String) -> Result<i64> {
        Ok(self
            .pool
            .acquire()
            .await?
            .fetch_optional(Sql::new(AssertSqlSafe(sql)))
            .await?
            .ok_or(sqlx::Error::RowNotFound)?
            .integer(0)?)
    }

    async fn count(&self, table: &str) -> Result<i64> {
        self.scalar(format!("SELECT COUNT(*) FROM {}", self.table(table)))
            .await
    }

    async fn book(&self, name: &str) -> Result<Entity> {
        Ok(self
            .repo
            .create_book(
                &self.admin,
                &ContainerInput {
                    name,
                    ..Default::default()
                },
            )
            .await?
            .entity)
    }

    async fn chapter(&self, book: &Entity, name: &str) -> Result<Entity> {
        Ok(self
            .repo
            .create_chapter(
                &self.admin,
                book.key.id,
                &ContainerInput {
                    name,
                    ..Default::default()
                },
            )
            .await?
            .entity)
    }

    async fn page(&self, book: &Entity, chapter: Option<&Entity>, name: &str, body: &str) -> Result<Entity> {
        Ok(self
            .repo
            .create_page(
                &self.admin,
                book.key.id,
                chapter.map(|c| c.key.id),
                &input(name, body),
            )
            .await?
            .entity)
    }

    async fn rule(&self, key: EntityKey, rule: EntityPermissionRule) -> Result {
        PermissionsUpdater::new(&self.repo)
            .update_entity_permissions(&self.admin, key, &[rule], None)
            .await?;
        Ok(())
    }

    async fn editor(&self, email: &str) -> Result<(UserContext, u32)> {
        let role = self
            .repo
            .create_role(
                &self.admin,
                &RoleInput {
                    name: "Graph Test Editor",
                    permissions: &[
                        Permission::BookViewAll,
                        Permission::PageViewAll,
                        Permission::PageCreateAll,
                        Permission::PageUpdateAll,
                        Permission::PageDeleteAll,
                        Permission::CommentCreateAll,
                        Permission::AttachmentCreateAll,
                    ],
                    ..Default::default()
                },
            )
            .await?;
        let user = self
            .repo
            .create_user(
                &self.admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email,
                    password: Some("fixture-only password"),
                    role_ids: &[role.id],
                },
            )
            .await?;
        Ok((self.repo.user_context(user.id).await?, role.id))
    }

    async fn link_state(&self, from: u64, raw: &str) -> Result<(String, Option<u64>)> {
        let table = self.table("oxshelf_wikilinks");
        let row = self
            .pool
            .acquire()
            .await?
            .fetch_optional(
                Sql::new(AssertSqlSafe(format!(
                    "SELECT state,resolved_entity_id FROM {table} WHERE from_page_id=? AND raw_target=?"
                )))
                .bind(i64::try_from(from)?)
                .bind(raw),
            )
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        Ok((row.text(0)?.to_owned(), row.try_get(1)?))
    }
}

fn input<'a>(name: &'a str, html: &'a str) -> PageInput<'a> {
    PageInput {
        name: Some(name),
        html: Some(html),
        ..Default::default()
    }
}

#[derive(Clone, Copy)]
enum Case {
    Hierarchy,
    Visibility,
    Links,
    Metadata,
    Cutover(DbKind),
    WriteAuthorization,
}

async fn run(kind: DbKind, case: Case) -> Result {
    let ns = Namespace::create(kind).await?;
    let pool = DbPool::connect(kind, ns.url.as_str(), 6).await?;
    let checked = AssertUnwindSafe(async {
        let f = Fixture::new(pool.clone()).await?;
        match case {
            Case::Hierarchy => hierarchy(&f).await,
            Case::Visibility => visibility(&f).await,
            Case::Links => links(&f).await,
            Case::Metadata => metadata(&f).await,
            Case::Cutover(target) => cutover_graph(&f, &ns, target).await,
            Case::WriteAuthorization => write_authorization(&f).await,
        }
    })
    .catch_unwind()
    .await;
    close(&pool).await;
    let cleanup = ns.clean().await;
    checked.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleanup
}

async fn hierarchy(f: &Fixture) -> Result {
    let repo = &f.repo;
    let admin = &f.admin;
    let book = f.book("Starting book").await?;
    let destination = f.book("Destination book").await?;
    let chapter = f.chapter(&destination, "Destination chapter").await?;
    let destination_parent = f
        .page(&destination, Some(&chapter), "Destination parent", "")
        .await?;
    let conflict = f.page(&destination, Some(&chapter), "Source root", "").await?;
    let root = f.page(&book, None, "Source root", "").await?.key;
    let mut previous = root;
    let mut first_child = root;
    for depth in 1..=MAX_SUBPAGE_DEPTH {
        let child = f.page(&book, None, &format!("Level {depth:02}"), "").await?.key;
        if depth == 1 {
            first_child = child;
        }
        repo.set_page_parent(admin, child.id, Some(previous.id)).await?;
        previous = child;
    }
    let too_deep = f.page(&book, None, "Too deep", "").await?.key;
    assert!(matches!(
        repo.set_page_parent(admin, too_deep.id, Some(previous.id)).await,
        Err(DomainError::Invalid(_))
    ));
    assert!(matches!(
        repo.set_page_parent(admin, root.id, Some(previous.id)).await,
        Err(DomainError::Invalid(_))
    ));
    assert!(matches!(
        repo.set_page_parent(admin, root.id, Some(root.id)).await,
        Err(DomainError::Invalid(_))
    ));
    assert!(matches!(
        repo.set_page_parent(admin, root.id, Some(999_999)).await,
        Err(DomainError::Invalid(_))
    ));
    let draft = repo
        .create_draft_page_with_input(admin, book.key.id, None, &input("Unpublished", ""))
        .await?;
    assert!(matches!(
        repo.set_page_parent(admin, root.id, Some(draft.entity.key.id))
            .await,
        Err(DomainError::Invalid(_))
    ));
    assert_eq!(
        repo.page_ancestors(admin, previous.id)
            .await?
            .unwrap_or_default()
            .len(),
        16
    );
    assert_eq!(
        repo.sub_pages(admin, root.id, true)
            .await?
            .unwrap_or_default()
            .len(),
        16
    );
    assert!(matches!(
        repo.move_page_under(admin, root.id, destination_parent.key.id)
            .await,
        Err(DomainError::Invalid(_))
    ));
    assert_eq!(
        repo.entity(root).await?.and_then(|e| e.book_id),
        Some(book.key.id)
    );
    assert_eq!(
        repo.entity(previous).await?.and_then(|e| e.book_id),
        Some(book.key.id)
    );

    let held = repo.begin_domain_transaction().await?;
    let mut mover = tokio::spawn({
        let repo = repo.clone();
        let admin = admin.clone();
        let (book, chapter) = (destination.key.id, chapter.key.id);
        async move { repo.move_page(&admin, root.id, book, Some(chapter)).await }
    });
    let mut acl = tokio::spawn({
        let repo = repo.clone();
        let admin = admin.clone();
        async move {
            PermissionsUpdater::new(&repo)
                .update_entity_permissions(&admin, root, &[DENY_PUBLIC], None)
                .await
        }
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(80), &mut mover)
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(80), &mut acl)
            .await
            .is_err()
    );
    held.commit().await?;
    let moved = mover.await??;
    acl.await??;
    assert_ne!(moved.slug, conflict.slug);
    let last = repo.entity(previous).await?.ok_or("descendant not found")?;
    assert_eq!(
        (last.book_id, last.chapter_id),
        (Some(destination.key.id), Some(chapter.key.id))
    );
    assert_eq!(
        repo.page_ancestors(admin, previous.id)
            .await?
            .unwrap_or_default()
            .len(),
        16
    );
    assert!(
        repo.hover_preview(&repo.public_user().await?, previous.id)
            .await?
            .is_none()
    );

    let dir = tempfile::tempdir()?;
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    let storage = MediaStorage::new(&config, dir.path())?;
    let exporter = ExportFormatter::new(repo, admin, &storage, &config);
    for key in [destination.key, chapter.key] {
        let doc = exporter.load(key, ExportFormat::Plaintext).await?;
        let text = exporter.text(&doc).await?;
        assert_eq!(text.matches("Level 16").count(), 1);
    }

    let trash = TrashCan::new(repo);
    let child_deletion = trash.soft_destroy_page(admin, first_child.id).await?;
    let deletion = trash.soft_destroy_page(admin, root.id).await?;
    let deletions = trash.list_deletions(admin).await?;
    let root_record = deletions
        .iter()
        .find(|row| row.id == deletion)
        .ok_or("missing root deletion record")?;
    let root_summary = trash.deletion_summary(admin, root_record).await?;
    assert_eq!(root_summary.pages.len(), 16);
    assert_eq!(root_summary.pages[0].key, first_child);
    assert_eq!(root_summary.pages[15].key, previous);
    // Restoring the root skips the independently trashed child subtree, so its
    // restore preview must omit those 16 pages while destroy still lists them.
    let root_restore_summary = trash.restore_summary(admin, root_record).await?;
    assert!(root_restore_summary.pages.is_empty());
    let child_record = deletions
        .iter()
        .find(|row| row.id == child_deletion)
        .ok_or("missing child deletion record")?;
    let child_summary = trash.deletion_summary(admin, child_record).await?;
    assert_eq!(child_summary.parent.as_ref().map(|entity| entity.key), Some(root));
    assert_eq!(
        child_summary.parent_deletion.as_ref().map(|row| row.id),
        Some(deletion)
    );
    assert!(matches!(
        trash.restore_from_deletion(admin, child_deletion).await,
        Err(DomainError::Invalid(_))
    ));
    assert_eq!(trash.restore_from_deletion(admin, deletion).await?, 1);
    assert!(repo.hover_preview(admin, previous.id).await?.is_none());
    assert_eq!(trash.restore_from_deletion(admin, child_deletion).await?, 16);
    assert!(repo.hover_preview(admin, previous.id).await?.is_some());
    let deletion = trash.soft_destroy_page(admin, root.id).await?;
    let record = trash
        .list_deletions(admin)
        .await?
        .into_iter()
        .find(|row| row.id == deletion)
        .ok_or("missing second root deletion record")?;
    let summary = trash.deletion_summary(admin, &record).await?;
    assert_eq!(summary.pages.len(), 16);
    let restore_summary = trash.restore_summary(admin, &record).await?;
    assert_eq!(restore_summary.pages.len(), 16);
    assert_eq!(trash.destroy_from_deletion(admin, deletion).await?, 17);
    assert_eq!(f.count("oxshelf_page_ancestors").await?, 0);
    assert_eq!(f.count("oxshelf_page_extensions").await?, 0);
    Ok(())
}

async fn write_authorization(f: &Fixture) -> Result {
    let repo = &f.repo;
    let (editor, role) = f.editor("editor@example.test").await?;
    let book = f.book("Write authorization").await?;
    let parent = f.page(&book, None, "Parent", "").await?.key;
    let child = f.page(&book, None, "Child", "Original").await?.key;
    let grandchild = f.page(&book, None, "Grandchild", "").await?.key;
    let allow = EntityPermissionRule {
        role_id: role,
        view: true,
        update: true,
        delete: true,
        create: false,
    };
    let restricted = EntityPermissionRule {
        update: false,
        ..allow
    };
    f.rule(parent, restricted).await?;
    let content = input("Draft", "Draft body");
    for draft in [true, false] {
        assert!(matches!(
            repo.create_sub_page(&editor, (book.key.id, None), parent.id, &content, draft)
                .await,
            Err(DomainError::Forbidden)
        ));
    }
    let flat = repo
        .create_draft_page_with_input(&editor, book.key.id, None, &content)
        .await?;
    assert!(matches!(
        repo.publish_draft_under(&editor, flat.entity.key.id, &content, Some(parent.id))
            .await,
        Err(DomainError::Forbidden)
    ));
    assert!(matches!(
        repo.set_page_parent(&editor, child.id, Some(parent.id)).await,
        Err(DomainError::Forbidden)
    ));

    repo.set_page_parent(&f.admin, child.id, Some(parent.id)).await?;
    repo.set_page_parent(&f.admin, grandchild.id, Some(child.id))
        .await?;
    f.rule(child, allow).await?;
    f.rule(parent, EntityPermissionRule { view: false, ..allow })
        .await?;
    assert!(matches!(
        repo.update_page(&editor, child.id, &content).await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        repo.save_draft(&editor, child.id, &content).await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        repo.set_page_parent(&editor, child.id, None).await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        repo.set_page_status(&editor, child.id, Some(WorkflowStatus::Verified))
            .await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        repo.set_page_frontmatter(&editor, child.id, Some(&json!({"state": "no"})))
            .await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        repo.move_page(&editor, child.id, book.key.id, None).await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        TrashCan::new(repo).soft_destroy_page(&editor, child.id).await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        repo.copy_entity(
            &editor,
            child,
            &oxshelf_core::entities::CopyInput {
                name: "Copied child",
                book_id: Some(book.key.id),
                chapter_id: None,
            },
            &ReferenceUpdater::default()
        )
        .await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        CommentRepo::new(repo)
            .api_create(&editor, child.id, "<p>Hidden comment</p>", None, "")
            .await,
        Err(DomainError::NotFound)
    ));
    let comments = CommentRepo::new(repo);
    let comment = comments
        .api_create(&f.admin, child.id, "<p>Example discussion</p>", None, "")
        .await?;
    for id in [child.id, 999_999] {
        assert!(matches!(
            comments.list(&editor, id).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            comments.list_page(&editor, id, 10, 0).await,
            Err(DomainError::NotFound)
        ));
    }
    for id in [comment.id, 999_999] {
        assert!(matches!(
            comments.api_read(&editor, id, true).await,
            Err(DomainError::NotFound)
        ));
    }
    let dir = tempfile::tempdir()?;
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    let storage = MediaStorage::new(&config, dir.path())?;
    assert!(matches!(
        AttachmentService::new(repo, &storage)
            .link(
                &editor,
                child.id,
                "Hidden attachment",
                "https://example.test/attachment"
            )
            .await,
        Err(DomainError::NotFound)
    ));
    assert_eq!(repo.page(child.id).await?.ok_or("lost child")?.text, "Original");

    f.rule(parent, allow).await?;
    let other_parent = f.page(&book, None, "Other parent", "").await?.key;
    f.rule(grandchild, restricted).await?;
    for target in [Some(other_parent.id), None] {
        assert!(matches!(
            repo.set_page_parent(&editor, child.id, target).await,
            Err(DomainError::Forbidden)
        ));
    }
    f.rule(grandchild, allow).await?;
    assert_eq!(
        repo.page_extension(child.id)
            .await?
            .ok_or("lost extension")?
            .parent_page_id,
        Some(parent.id)
    );
    assert_eq!(
        repo.page_ancestors(&f.admin, grandchild.id)
            .await?
            .ok_or("lost ancestors")?
            .iter()
            .map(|e| e.key)
            .collect::<Vec<_>>(),
        [parent, child]
    );
    repo.move_page(&f.admin, child.id, book.key.id, None).await?;
    assert_eq!(
        repo.page_extension(child.id)
            .await?
            .ok_or("lost extension")?
            .parent_page_id,
        None
    );
    assert!(
        repo.page_ancestors(&f.admin, child.id)
            .await?
            .ok_or("hidden child")?
            .is_empty()
    );
    assert_eq!(
        repo.page_ancestors(&f.admin, grandchild.id)
            .await?
            .ok_or("hidden grandchild")?
            .iter()
            .map(|e| e.key)
            .collect::<Vec<_>>(),
        [child]
    );
    assert_eq!(f.count("oxshelf_page_ancestors").await?, 1);

    let chapter = f.chapter(&book, "Same chapter").await?;
    let chapter_parent = f.page(&book, Some(&chapter), "Chapter parent", "").await?.key;
    let chapter_child = f.page(&book, Some(&chapter), "Chapter child", "").await?.key;
    repo.set_page_parent(&f.admin, chapter_child.id, Some(chapter_parent.id))
        .await?;
    let moved = repo
        .move_page(&f.admin, chapter_child.id, book.key.id, Some(chapter.key.id))
        .await?;
    assert_eq!(moved.chapter_id, Some(chapter.key.id));
    assert_eq!(
        repo.page_extension(chapter_child.id)
            .await?
            .ok_or("lost extension")?
            .parent_page_id,
        None
    );
    assert_eq!(f.count("oxshelf_page_ancestors").await?, 1);

    f.rule(parent, allow).await?;
    let draft = repo
        .create_sub_page(&editor, (book.key.id, None), parent.id, &content, true)
        .await?;
    repo.set_page_parent(&f.admin, other_parent.id, Some(child.id))
        .await?;
    let admin_branch = f.page(&book, None, "Member draft branch", "").await?.key;
    repo.set_page_parent(&f.admin, admin_branch.id, Some(other_parent.id))
        .await?;
    repo.create_sub_page(&f.admin, (book.key.id, None), admin_branch.id, &content, true)
        .await?;
    for target in [Some(child.id), None] {
        assert!(matches!(
            repo.set_page_parent(&editor, admin_branch.id, target).await,
            Err(DomainError::NotFound | DomainError::Forbidden)
        ));
    }
    assert_eq!(
        repo.page_extension(admin_branch.id)
            .await?
            .ok_or("lost extension")?
            .parent_page_id,
        Some(other_parent.id)
    );
    // Even an administrator cannot bypass another user's private draft.
    assert!(
        TrashCan::new(repo)
            .soft_destroy_page(&f.admin, parent.id)
            .await
            .is_err()
    );
    assert!(repo.visible_page(&editor, draft.entity.key.id).await?.is_some());
    TrashCan::new(repo).soft_destroy_page(&editor, parent.id).await?;
    assert!(repo.visible_page(&editor, draft.entity.key.id).await?.is_none());
    assert!(repo.visible_page(&editor, parent.id).await?.is_none());

    // Book-to-shelf conversion must not confuse a chapter ID with an unrelated
    // hidden nested page sharing the same numeric ID (valid in BookStack schemas).
    let convert_book = f.book("Convertible Handbook").await?;
    let secret_book = f.book("Unrelated Secret Book").await?;
    let secret_parent = f.page(&secret_book, None, "Secret Root", "").await?.key;
    let colliding_page = f.page(&secret_book, None, "Hidden Nested Page", "").await?.key;
    let entities = f.table("entities");
    let containers = f.table("entity_container_data");
    f.run(format!(
        "INSERT INTO {entities} (id,type,name,slug,book_id,priority,created_by,updated_by,owned_by) \
         VALUES ({},'chapter','Overlap Chapter','overlap-chapter',{},0,1,1,1)",
        colliding_page.id, convert_book.key.id
    ))
    .await?;
    f.run(format!(
        "INSERT INTO {containers} (entity_id,entity_type,description,description_html) \
         VALUES ({},'chapter','','')",
        colliding_page.id
    ))
    .await?;
    JointPermissionBuilder::new(repo).rebuild_for_all().await?;
    repo.set_page_parent(&f.admin, colliding_page.id, Some(secret_parent.id))
        .await?;
    let converter_role = repo
        .create_role(
            &f.admin,
            &RoleInput {
                name: "Book converter",
                permissions: &[
                    Permission::BookshelfCreateAll,
                    Permission::BookCreateAll,
                    Permission::BookViewAll,
                    Permission::BookUpdateAll,
                    Permission::BookDeleteAll,
                    Permission::ChapterViewAll,
                    Permission::ChapterUpdateAll,
                    Permission::ChapterDeleteAll,
                    Permission::PageViewAll,
                    Permission::PageUpdateAll,
                    Permission::PageDeleteAll,
                ],
                ..Default::default()
            },
        )
        .await?
        .id;
    let converter_user = repo
        .create_user(
            &f.admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "book-converter@example.test",
                password: Some("fixture-only password"),
                role_ids: &[converter_role],
            },
        )
        .await?;
    f.rule(
        secret_parent,
        EntityPermissionRule {
            role_id: converter_role,
            ..Default::default()
        },
    )
    .await?;
    let converter = repo.user_context(converter_user.id).await?;
    let storage_dir = tempfile::tempdir()?;
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    let storage = MediaStorage::new(&config, storage_dir.path())?;
    let shelf = repo
        .convert_book_to_shelf(&converter, convert_book.key.id, &storage)
        .await?;
    assert_eq!(shelf.key.kind, EntityType::Shelf);
    Ok(())
}

async fn visibility(f: &Fixture) -> Result {
    let repo = &f.repo;
    let guest = repo.public_user().await?;
    let main = f.book("Public notebook").await?;
    let ch = f.chapter(&main, "Hidden chapter name").await?;
    let hidden_book = f.book("Private notebook").await?;
    let root = f
        .page(&main, Some(&ch), "Root page", "<b>Root plain</b>")
        .await?
        .key;
    let middle = f
        .page(
            &main,
            Some(&ch),
            "Secret middle",
            "[[Root page]] and [[Far page]]",
        )
        .await?
        .key;
    let leaf = f
        .page(&main, Some(&ch), "Secret subtree", "[[Root page]]")
        .await?
        .key;
    let far = f.page(&hidden_book, None, "Far page", "").await?.key;
    repo.set_page_parent(&f.admin, middle.id, Some(root.id)).await?;
    repo.set_page_parent(&f.admin, leaf.id, Some(middle.id)).await?;
    let preview = repo
        .hover_preview(&guest, leaf.id)
        .await?
        .ok_or("leaf not visible")?;
    let etag = preview.etag().to_owned();
    assert!(preview.breadcrumbs().iter().any(|e| e.key == middle));
    let graph = repo
        .knowledge_graph(&guest, root, 2, 64, 128)
        .await?
        .ok_or("visible root")?;
    assert!(graph.nodes().iter().any(|e| e.key == far));
    assert_eq!(ReferenceStore::new(repo).incoming_count(&guest, root).await?, 2);

    // Explicit overrides give the leaf access independently of the middle page
    // and the far page independently of the book.
    for key in [root, middle, leaf, far] {
        f.rule(key, ALLOW_PUBLIC).await?;
    }
    f.rule(ch.key, DENY_PUBLIC).await?;
    let preview = repo
        .hover_preview(&guest, leaf.id)
        .await?
        .ok_or("leaf not visible")?;
    assert_ne!(preview.etag(), etag);
    assert!(!preview.breadcrumbs().iter().any(|e| e.key == ch.key));
    f.rule(middle, DENY_PUBLIC).await?;
    assert!(repo.visible_page(&guest, leaf.id).await?.is_none());
    assert!(repo.resolve_link(&guest, leaf.id).await?.is_none());
    assert!(repo.visible_entity(&guest, leaf).await?.is_none());
    let (count, recent) = repo
        .visible_profile_content(&guest, f.admin.id(), EntityType::Page)
        .await?;
    assert_eq!(count, 2);
    assert!(
        recent
            .iter()
            .all(|row| row.entity.key != leaf && row.entity.key != middle)
    );
    assert!(
        repo.visible_profile_activity(&guest, f.admin.id())
            .await?
            .iter()
            .all(|row| row.target.entity.key != leaf && row.target.entity.key != middle)
    );
    for search in [
        SearchRunner::new(repo, &guest),
        SearchRunner::for_api(repo, &guest),
    ] {
        let results = search
            .run(&SearchOptions::parse("subtree", false), SearchScope::All, 1, 10)
            .await?;
        assert_eq!(results.total, 0);
    }
    let graph = repo
        .knowledge_graph(&guest, root, 2, 64, 128)
        .await?
        .ok_or("visible root")?;
    assert_eq!(graph.nodes().iter().map(|e| e.key).collect::<Vec<_>>(), [root]);
    assert!(graph.edges().is_empty());
    assert!(
        repo.sub_pages(&guest, root.id, true)
            .await?
            .unwrap_or_default()
            .is_empty()
    );
    assert!(repo.page_ancestors(&guest, leaf.id).await?.is_none());
    assert!(repo.hover_preview(&guest, leaf.id).await?.is_none());
    assert!(repo.knowledge_graph(&guest, middle, 2, 64, 128).await?.is_none());
    let refs = ReferenceStore::new(repo);
    assert_eq!(refs.incoming_count(&guest, root).await?, 0);
    assert!(refs.incoming(&guest, root).await?.is_empty());
    assert!(matches!(
        refs.incoming_count(&guest, leaf).await,
        Err(DomainError::NotFound)
    ));

    let dir = tempfile::tempdir()?;
    let config = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
    let storage = MediaStorage::new(&config, dir.path())?;
    let export = ExportFormatter::new(repo, &guest, &storage, &config);
    let book_doc = export.load(main.key, ExportFormat::Plaintext).await?;
    let book_text = export.text(&book_doc).await?;
    assert!(book_text.contains("Root page"));
    assert!(!book_text.contains("Secret subtree"));
    assert!(!book_text.contains("Secret middle"));
    assert!(!book_text.contains("Hidden chapter name"));
    assert!(matches!(
        export.load(leaf, ExportFormat::Plaintext).await,
        Err(DomainError::NotFound)
    ));
    assert!(matches!(
        export
            .key_for_slugs(&main.slug, Some((EntityType::Page, "secret-subtree")))
            .await,
        Err(DomainError::NotFound)
    ));

    f.rule(middle, ALLOW_PUBLIC).await?;
    f.rule(hidden_book.key, DENY_PUBLIC).await?;
    let graph = repo
        .knowledge_graph(&guest, root, 2, 64, 128)
        .await?
        .ok_or("visible root")?;
    assert!(!graph.nodes().iter().any(|e| e.key == far));
    assert!(repo.hover_preview(&guest, far.id).await?.is_none());
    assert!(matches!(
        refs.incoming_count(&guest, far).await,
        Err(DomainError::NotFound)
    ));
    let root_preview = repo.hover_preview(&guest, root.id).await?.ok_or("visible root")?;
    assert_eq!(root_preview.excerpt(), "Root plain");
    assert_ne!(root_preview.etag(), "");
    Ok(())
}

async fn links(f: &Fixture) -> Result {
    let repo = &f.repo;
    let one = f.book("Book One").await?;
    let two = f.book("Book Two").await?;
    let three = f.book("Book Three").await?;
    let local = f.page(&one, None, "Matching", "").await?.key;
    let remote = f.page(&two, None, "Matching", "").await?.key;
    let source = f.page(&one, None, "Source", &format!(
        "<p>[[Matching]] [[Book Two/Matching#Start|Read this]] [[book-two/Matching]] [[Missing]] [[matching]]</p><pre>[[Ignored]]</pre><a href=\"/link/{}\">Duplicate HTML reference</a>", local.id
    )).await?.key;
    let markdown = repo
        .create_page(
            &f.admin,
            one.key.id,
            None,
            &PageInput {
                name: Some("Markdown source"),
                markdown: Some("```text\n[[Ignored]]\n```\n\n[[Book Two/Matching|Read]]"),
                ..Default::default()
            },
        )
        .await?
        .entity
        .key;
    assert!(f.link_state(markdown.id, "Ignored").await.is_err());
    assert_eq!(
        f.link_state(markdown.id, "Book Two/Matching").await?,
        ("resolved".into(), Some(remote.id))
    );
    let excluded = f.page(&one, None, "Code target", "").await?.key;
    let code = repo
        .create_page(
            &f.admin,
            one.key.id,
            None,
            &PageInput {
                name: Some("Code sample"),
                markdown: Some(
                    "Outside `inline code\n[[Code target]]` after.\n\n> ```\n> [[Code target]]\n> ```",
                ),
                ..Default::default()
            },
        )
        .await?
        .entity
        .key;
    assert!(f.link_state(code.id, "Code target").await.is_err());
    assert_eq!(
        ReferenceStore::new(repo)
            .incoming_count(&f.admin, excluded)
            .await?,
        0
    );
    let code_graph = repo
        .knowledge_graph(&f.admin, code, 1, 64, 128)
        .await?
        .ok_or("code sample hidden")?;
    assert!(code_graph.edges().is_empty());
    let other_source = f.page(&three, None, "Other source", "[[Matching]]").await?.key;
    assert_eq!(
        f.link_state(source.id, "Matching").await?,
        ("resolved".into(), Some(local.id))
    );
    assert_eq!(
        f.link_state(source.id, "Book Two/Matching#Start").await?,
        ("resolved".into(), Some(remote.id))
    );
    assert_eq!(
        f.link_state(source.id, "book-two/Matching").await?,
        ("resolved".into(), Some(remote.id))
    );
    assert_eq!(
        f.link_state(source.id, "Missing").await?,
        ("unresolved".into(), None)
    );
    assert_eq!(
        f.link_state(source.id, "matching").await?,
        ("unresolved".into(), None)
    );
    assert!(f.link_state(source.id, "Ignored").await.is_err());
    assert_eq!(
        f.link_state(other_source.id, "Matching").await?,
        ("ambiguous".into(), None)
    );
    let guest = repo.public_user().await?;
    async fn projection(
        repo: &Repository,
        viewer: &UserContext,
        source: EntityKey,
    ) -> Result<(oxshelf_core::knowledge_graph::WikiLinkState, Option<Entity>)> {
        Ok(repo.visible_wikilinks(viewer, source.id).await?["Matching"][0].clone())
    }
    f.rule(local, DENY_PUBLIC).await?;
    f.rule(remote, DENY_PUBLIC).await?;
    assert_eq!(
        projection(repo, &guest, other_source).await?.0,
        oxshelf_core::knowledge_graph::WikiLinkState::Unresolved
    );
    f.rule(remote, ALLOW_PUBLIC).await?;
    for from in [other_source, source] {
        let (state, target) = projection(repo, &guest, from).await?;
        assert_eq!(state, oxshelf_core::knowledge_graph::WikiLinkState::Resolved);
        assert_eq!(target.map(|e| e.key), Some(remote));
    }
    assert_eq!(ReferenceStore::new(repo).incoming_count(&guest, remote).await?, 3);
    let projected_graph = repo
        .knowledge_graph(&guest, other_source, 1, 64, 128)
        .await?
        .ok_or("source hidden")?;
    assert_eq!(projected_graph.edges(), &[(other_source, remote)]);
    f.rule(local, ALLOW_PUBLIC).await?;
    assert_eq!(
        projection(repo, &guest, other_source).await?.0,
        oxshelf_core::knowledge_graph::WikiLinkState::Ambiguous
    );

    f.rule(local, DENY_PUBLIC).await?;
    let trash = TrashCan::new(repo);
    let hidden_deletion = trash.soft_destroy_page(&f.admin, local.id).await?;
    assert_eq!(
        f.link_state(source.id, "Matching").await?,
        ("deleted".into(), Some(local.id))
    );
    assert_eq!(
        projection(repo, &f.admin, source).await?.0,
        oxshelf_core::knowledge_graph::WikiLinkState::Deleted
    );
    assert_eq!(
        projection(repo, &guest, source).await?.1.map(|e| e.key),
        Some(remote)
    );
    assert_eq!(ReferenceStore::new(repo).incoming_count(&guest, remote).await?, 3);
    assert_eq!(
        repo.knowledge_graph(&guest, source, 1, 64, 128)
            .await?
            .ok_or("source hidden")?
            .edges(),
        &[(source, remote)]
    );
    trash.restore_from_deletion(&f.admin, hidden_deletion).await?;

    let refs = ReferenceStore::new(repo);
    assert_eq!(refs.incoming_count(&f.admin, local).await?, 1);
    repo.update_page(&f.admin, local.id, &input("Renamed page", ""))
        .await?;
    assert_eq!(
        f.link_state(other_source.id, "Matching").await?,
        ("resolved".into(), Some(remote.id))
    );
    assert_eq!(
        f.link_state(source.id, "Matching").await?,
        ("resolved".into(), Some(local.id))
    );
    let missing = f.page(&two, None, "Missing", "").await?.key;
    assert_eq!(
        f.link_state(source.id, "Missing").await?,
        ("resolved".into(), Some(missing.id))
    );
    let trash = TrashCan::new(repo);
    let deletion = trash.soft_destroy_page(&f.admin, local.id).await?;
    assert_eq!(
        f.link_state(source.id, "Matching").await?,
        ("deleted".into(), Some(local.id))
    );
    trash.restore_from_deletion(&f.admin, deletion).await?;
    assert_eq!(
        f.link_state(source.id, "Matching").await?,
        ("resolved".into(), Some(local.id))
    );
    refs.regenerate(&f.admin, &CrossLinkParser::default()).await?;
    assert_eq!(
        f.link_state(source.id, "Matching").await?,
        ("resolved".into(), Some(local.id))
    );
    let deletion = trash.soft_destroy_page(&f.admin, local.id).await?;
    trash.destroy_from_deletion(&f.admin, deletion).await?;
    let replacement = f.page(&one, None, "Matching", "").await?.key;
    assert_ne!(replacement, local);
    refs.regenerate(&f.admin, &CrossLinkParser::default()).await?;
    assert_eq!(
        f.link_state(source.id, "Matching").await?,
        ("deleted".into(), None)
    );
    let graph = repo
        .knowledge_graph(&f.admin, source, 1, 2, 1)
        .await?
        .ok_or("source hidden")?;
    assert_eq!((graph.nodes().len(), graph.edges().len()), (2, 1));
    assert!(matches!(
        repo.knowledge_graph(&f.admin, source, 3, 10, 10).await,
        Err(DomainError::Invalid(_))
    ));
    Ok(())
}

async fn metadata(f: &Fixture) -> Result {
    let repo = &f.repo;
    let book = f.book("Workflow notebook").await?;
    let page = f
        .page(&book, None, "Workflow page", "<b>Original excerpt</b>")
        .await?
        .key;
    let draft = repo
        .create_draft_page_with_input(&f.admin, book.key.id, None, &input("Draft page", ""))
        .await?;
    let before = repo
        .hover_preview(&f.admin, page.id)
        .await?
        .ok_or("page not visible")?;
    let frontmatter =
        json!({"owner":"Jane Van Placeholder","labels":["graph","testing"],"metadata":{"review":true}});
    repo.set_page_frontmatter(&f.admin, page.id, Some(&frontmatter))
        .await?;
    repo.set_page_status(&f.admin, page.id, Some(WorkflowStatus::Draft))
        .await?;
    repo.set_page_status(&f.admin, draft.entity.key.id, Some(WorkflowStatus::Verified))
        .await?;
    let ext = repo
        .page_extensions_batch(&[page.id, draft.entity.key.id, 99_999])
        .await?;
    assert_eq!(ext.len(), 2);
    assert_eq!(ext[&page.id].frontmatter.as_ref(), Some(&frontmatter));
    assert_eq!(ext[&page.id].workflow_status, Some(WorkflowStatus::Draft));
    assert!(!repo.page(page.id).await?.ok_or("page missing")?.draft);
    assert!(
        repo.page(draft.entity.key.id)
            .await?
            .ok_or("draft missing")?
            .draft
    );
    assert_eq!(
        repo.pages_with_status(&f.admin, Some(book.key.id), WorkflowStatus::Draft)
            .await?[0]
            .key,
        page
    );
    assert!(
        repo.pages_with_status(&f.admin, None, WorkflowStatus::Verified)
            .await?
            .is_empty()
    );
    assert_eq!(
        repo.books_with_page_status(&f.admin, WorkflowStatus::Draft)
            .await?[0]
            .key,
        book.key
    );
    let status_write = repo.page_extension(page.id).await?.ok_or("extension not found")?;
    assert!(status_write.status_updated_at.is_some());
    assert_eq!(status_write.status_updated_by, Some(f.admin.id()));
    // A distinguishable audit time catches same-second timestamp overwrites.
    f.run(format!(
        "UPDATE {} SET status_updated_at='2001-02-03 04:05:06' WHERE page_id={}",
        f.table("oxshelf_page_extensions"),
        page.id
    ))
    .await?;
    let initial_audit = repo.page_extension(page.id).await?.ok_or("extension not found")?;
    let (editor, _) = f.editor("metadata-editor@example.test").await?;
    let parent = f.page(&book, None, "Workflow parent", "").await?.key;
    repo.set_page_frontmatter(&editor, page.id, Some(&json!({"updated": true})))
        .await?;
    repo.set_page_parent(&editor, page.id, Some(parent.id)).await?;
    let edited = repo.page_extension(page.id).await?.ok_or("extension not found")?;
    assert_eq!(edited.status_updated_at, initial_audit.status_updated_at);
    assert_eq!(edited.status_updated_by, initial_audit.status_updated_by);
    let after = repo
        .hover_preview(&f.admin, page.id)
        .await?
        .ok_or("page not visible")?;
    assert_ne!(before.etag(), after.etag());
    assert_eq!(after.workflow_status(), Some(WorkflowStatus::Draft));
    repo.update_page(
        &f.admin,
        page.id,
        &input("Workflow page", "<b>Changed excerpt</b>"),
    )
    .await?;
    assert_ne!(
        after.etag(),
        repo.hover_preview(&f.admin, page.id)
            .await?
            .ok_or("page not visible")?
            .etag()
    );
    assert!(matches!(
        repo.set_page_frontmatter(&f.admin, page.id, Some(&json!([1, 2])))
            .await,
        Err(DomainError::Invalid(_))
    ));
    repo.set_page_status(&f.admin, page.id, None).await?;
    repo.set_page_frontmatter(&f.admin, page.id, None).await?;
    assert!(
        repo.page_extension(page.id)
            .await?
            .ok_or("extension not found")?
            .frontmatter
            .is_none()
    );
    Ok(())
}

async fn cutover_graph(f: &Fixture, ns: &Namespace, target_kind: DbKind) -> Result {
    let entities = f.table("entities");
    let pages = f.table("entity_page_data");
    let containers = f.table("entity_container_data");
    f.run(format!(
        "INSERT INTO {entities} (id,type,name,slug,book_id,chapter_id,owned_by) VALUES
         (90,'bookshelf','Colliding shelf','cs',NULL,NULL,1),(90,'book','Colliding book','cb',NULL,NULL,1),
         (90,'chapter','Colliding chapter','cc',90,NULL,1),(90,'page','Child','child',90,90,1),
         (93,'page','Newer parent','parent',90,90,1)"
    ))
    .await?;
    f.run(format!(
        "INSERT INTO {containers} (entity_id,entity_type,description,description_html)
        VALUES (90,'bookshelf','',''),(90,'book','',''),(90,'chapter','','')"
    ))
    .await?;
    f.run(format!(
        "INSERT INTO {pages} (page_id,draft,template,revision_count,editor,html,text,markdown)
        VALUES (90,FALSE,FALSE,1,'markdown','<p>[[Newer parent]]</p>','','[[Newer parent]]'),
               (93,FALSE,FALSE,1,'wysiwyg','<p>Parent</p>','Parent','')"
    ))
    .await?;
    JointPermissionBuilder::new(&f.repo).rebuild_for_all().await?;
    let parser = CrossLinkParser::default();
    ReferenceStore::new(&f.repo).regenerate(&f.admin, &parser).await?;
    SearchIndex::backfill(&f.repo).await?;
    f.repo.set_page_parent(&f.admin, 90, Some(93)).await?;
    f.repo
        .set_page_status(&f.admin, 90, Some(WorkflowStatus::Verified))
        .await?;
    f.repo
        .set_page_frontmatter(&f.admin, 90, Some(&json!({"n":1.0,"body":"example"})))
        .await?;
    let original = f
        .repo
        .page_extension(90)
        .await?
        .ok_or("missing source extension")?;
    assert!(original.status_updated_at.is_some());
    assert_eq!(original.status_updated_by, Some(f.admin.id()));
    let parent = EntityKey::new(93, EntityType::Page);
    let graph = f
        .repo
        .knowledge_graph(&f.admin, parent, 2, 64, 128)
        .await?
        .ok_or("parent hidden")?;
    assert_eq!(
        graph.nodes().iter().map(|e| e.key).collect::<Vec<_>>(),
        [parent, EntityKey::new(90, EntityType::Page)]
    );

    let target = Namespace::create(target_kind).await?;
    let target_prefix = TablePrefix::new("knowledge_graph_target_123_")?;
    let copied = AssertUnwindSafe(async {
        let report = cutover(
            Some((ns.url.as_str(), &f.prefix)),
            (target.url.as_str(), &target_prefix),
            Mode::Copy {
                confirm_offline_source: true,
                verify: true,
            },
            &parser,
        )
        .await?;
        assert_eq!(report["matched"], true, "{report}");
        for table in GRAPH_TABLES {
            assert_eq!(report["authoritative"][table]["source"]["rows"], 1);
            assert_eq!(report["authoritative"][table]["matched"], true);
        }
        let verified = cutover(
            Some((ns.url.as_str(), &f.prefix)),
            (target.url.as_str(), &target_prefix),
            Mode::VerifyOnly,
            &parser,
        )
        .await?;
        assert_eq!(verified["matched"], true);
        let target_pool = DbPool::connect(target.kind, target.url.as_str(), 2).await?;
        let repo = Repository::new(target_pool.clone(), target_prefix.clone());
        let copied = repo.page_extension(90).await;
        if target.kind == DbKind::Postgres {
            let table = target_prefix.quoted_table(target.kind, "oxshelf_page_ancestors");
            let index = target_prefix.quoted_table(target.kind, "oxshelf_page_ancestors_pkey");
            let mut conn = target_pool.acquire().await?;
            conn.execute(Sql::new(AssertSqlSafe(format!(
                "ALTER TABLE {table} DROP CONSTRAINT {index}"
            ))))
            .await?;
            conn.execute(Sql::new(AssertSqlSafe(format!(
                "CREATE UNIQUE INDEX {index} ON {table} (ancestor_page_id,descendant_page_id)"
            ))))
            .await?;
            drop(conn);
            let error = cutover(
                Some((ns.url.as_str(), &f.prefix)),
                (target.url.as_str(), &target_prefix),
                Mode::VerifyOnly,
                &parser,
            )
            .await
            .err()
            .ok_or("an ordinary unique index is not a primary key")?;
            assert!(
                error.to_string().contains("oxshelf_page_ancestors_pkey"),
                "{error}"
            );
        }
        close(&target_pool).await;
        let copied = copied?.ok_or("missing copied extension")?;
        assert_eq!(copied.parent_page_id, Some(93));
        assert_eq!(copied.workflow_status, Some(WorkflowStatus::Verified));
        assert_eq!(copied.status_updated_at, original.status_updated_at);
        assert_eq!(copied.status_updated_by, original.status_updated_by);
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })
    .catch_unwind()
    .await;
    let cleaned = target.clean().await;
    copied.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleaned?;

    // Emulate an existing v0.1.1 fixture with an intentionally revoked MCP grant.
    let permission_role = f.table("permission_role");
    let roles = f.table("role_permissions");
    f.run(format!("DELETE FROM {permission_role} WHERE permission_id IN (SELECT id FROM {roles} WHERE name='access-mcp')")).await?;
    let bookstack_batches = f.count("migrations").await?;
    for table in GRAPH_TABLES.into_iter().chain([
        "oxshelf_revision_docs",
        "oxshelf_draft_generations",
        "oxshelf_page_embeddings",
        "oxshelf_webhook_secrets",
        "oxshelf_webhook_deliveries",
        "oxshelf_mirror_entries",
        "oxshelf_mirrors",
        "oxshelf_watch_digest_events",
    ]) {
        f.run(format!("DROP TABLE {}", f.table(table))).await?;
    }
    let ledger = f.table("oxshelf_migrations");
    f.run(format!(
        "DELETE FROM {ledger} WHERE migration IN ('{GRAPH_BATCH}','{AUDIT_BATCH}','2026_12_10_000003_add_block_editor_docs','2026_12_11_000001_create_page_embeddings_table','2026_12_11_000002_add_signed_webhooks_and_digests','2026_12_19_000001_create_markdown_mirror_tables')"
    ))
    .await?;
    let legacy_target = Namespace::create(target_kind).await?;
    let legacy_result = AssertUnwindSafe(async {
        let from = Some((ns.url.as_str(), &f.prefix));
        let to = (legacy_target.url.as_str(), &f.prefix);
        let legacy = cutover(
            from,
            to,
            Mode::Copy {
                confirm_offline_source: true,
                verify: true,
            },
            &parser,
        )
        .await?;
        assert_eq!(legacy["matched"], true);
        assert_eq!(legacy["authoritative"]["oxshelf_migrations"]["matched"], true);

        let pool = DbPool::connect(target_kind, legacy_target.url.as_str(), 2).await?;
        let extensions = f.prefix.quoted_table(target_kind, "oxshelf_page_extensions");
        let mut conn = pool.acquire().await?;
        for column in ["status_updated_at", "status_updated_by"] {
            conn.execute(Sql::new(AssertSqlSafe(format!(
                "ALTER TABLE {extensions} DROP COLUMN {column}"
            ))))
            .await?;
        }
        drop(conn);
        close(&pool).await;

        let error = cutover(from, to, Mode::VerifyOnly, &parser)
            .await
            .err()
            .ok_or("an empty target must still have the audit columns")?;
        assert!(
            error
                .to_string()
                .contains("oxshelf_page_extensions.status_updated_at"),
            "{error}"
        );
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })
    .catch_unwind()
    .await;
    let cleaned = legacy_target.clean().await;
    legacy_result.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleaned?;
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {ledger} WHERE migration='{GRAPH_BATCH}'"
        ))
        .await?,
        0
    );
    assert_eq!(
        schema::migrate_db(&f.pool, &f.prefix).await?,
        schema::Baseline::Existing
    );
    assert_eq!(
        schema::migrate_db(&f.pool, &f.prefix).await?,
        schema::Baseline::Existing
    );
    assert_eq!(f.count("migrations").await?, bookstack_batches);
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {ledger} WHERE migration='{GRAPH_BATCH}'"
        ))
        .await?,
        1
    );
    // A real Round 1 schema has the base graph batch but neither audit column.
    let extensions = f.table("oxshelf_page_extensions");
    for column in ["status_updated_at", "status_updated_by"] {
        f.run(format!("ALTER TABLE {extensions} DROP COLUMN {column}"))
            .await?;
    }
    f.run(format!("DELETE FROM {ledger} WHERE migration='{AUDIT_BATCH}'"))
        .await?;
    assert_eq!(
        schema::migrate_db(&f.pool, &f.prefix).await?,
        schema::Baseline::Existing
    );
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {ledger} WHERE migration='{AUDIT_BATCH}'"
        ))
        .await?,
        1
    );
    f.repo
        .set_page_status(&f.admin, 90, Some(WorkflowStatus::Verified))
        .await?;
    let status = f
        .repo
        .page_extension(90)
        .await?
        .ok_or("missing upgraded status")?;
    assert_eq!(status.workflow_status, Some(WorkflowStatus::Verified));
    assert!(status.status_updated_at.is_some());
    assert_eq!(status.status_updated_by, Some(f.admin.id()));

    // Also cover databases that already had both columns in their base batch.
    f.run(format!("DELETE FROM {ledger} WHERE migration='{AUDIT_BATCH}'"))
        .await?;
    schema::migrate_db(&f.pool, &f.prefix).await?;
    assert_eq!(
        f.scalar(format!(
            "SELECT COUNT(*) FROM {ledger} WHERE migration='{AUDIT_BATCH}'"
        ))
        .await?,
        1
    );
    assert_eq!(
        f.repo
            .page_extension(90)
            .await?
            .ok_or("lost upgraded status")?
            .status_updated_at,
        status.status_updated_at
    );
    assert_eq!(f.scalar(format!(
        "SELECT COUNT(*) FROM {permission_role} p JOIN {roles} r ON r.id=p.permission_id WHERE r.name='access-mcp'"
    )).await?, 0);
    Ok(())
}

#[test]
fn parser_and_frontmatter_bounds() {
    let input = r#"
    [[Indented]]
```markdown
[[Fenced]]
```
~~~ code
[[Also fenced]]
~~~~
\[[Escaped]] \\[[Even escape]] `[[Inline]]`
<PRE class="example">
[[Inside pre]] <code>[[Nested]]</code>
</PRE><code title=">">[[Inside code]]</code>
<!-- [[Inside comment]] -->
[[Book/Page#Heading|Open guide]] [[Ordinary]]
"#;
    let links = parse_wikilinks(input);
    assert_eq!(
        links.iter().map(|link| link.page_name()).collect::<Vec<_>>(),
        ["Even escape", "Page", "Ordinary"]
    );
    assert_eq!(
        (links[1].book(), links[1].heading(), links[1].alias()),
        (Some("Book"), Some("Heading"), Some("Open guide"))
    );
    assert!(parse_wikilinks(&format!("[[{}]]", "🎉".repeat(129))).is_empty());
    assert_eq!(parse_wikilinks(&"[[A]] ".repeat(1000)).len(), 256);
    assert!(validate_frontmatter(&json!({"data": "x".repeat(4097)})).is_err());
    assert!(validate_frontmatter(&json!({"data": vec!["x".repeat(4096); 5]})).is_err());
    assert!(validate_frontmatter(&json!({"x".repeat(129): false})).is_err());
    let nested = (0..9).fold(json!(true), |value, _| json!({"more": value}));
    assert!(validate_frontmatter(&nested).is_err());
}

macro_rules! matrix {
    ($(#[$attr:meta])* $module:ident, $kind:ident => $target:ident) => {
        mod $module {
            use super::*;
            $(#[$attr])*
            #[tokio::test]
            async fn hierarchy_and_trash() -> Result {
                run(DbKind::$kind, Case::Hierarchy).await
            }
            $(#[$attr])*
            #[tokio::test]
            async fn hierarchy_write_authorization() -> Result {
                run(DbKind::$kind, Case::WriteAuthorization).await
            }
            $(#[$attr])*
            #[tokio::test]
            async fn graph_visibility() -> Result {
                run(DbKind::$kind, Case::Visibility).await
            }
            $(#[$attr])*
            #[tokio::test]
            async fn wikilink_resolution() -> Result {
                run(DbKind::$kind, Case::Links).await
            }
            $(#[$attr])*
            #[tokio::test]
            async fn workflow_metadata() -> Result {
                run(DbKind::$kind, Case::Metadata).await
            }
            $(#[$attr])*
            #[tokio::test]
            async fn migration_and_cutover() -> Result {
                run(DbKind::$kind, Case::Cutover(DbKind::$target)).await
            }
        }
    };
}

matrix!(#[ignore = "requires TEST_MYSQL_URL"] mysql, MySql => Postgres);
matrix!(#[ignore = "requires TEST_MARIADB_URL"] mariadb, MariaDb => Sqlite);
matrix!(#[ignore = "requires TEST_POSTGRES_URL"] postgres, Postgres => MariaDb);
matrix!(sqlite, Sqlite => Sqlite);

#[tokio::test]
#[ignore = "requires TEST_MYSQL_URL"]
async fn sqlite_to_mysql_cutover() -> Result {
    run(DbKind::Sqlite, Case::Cutover(DbKind::MySql)).await
}
