//! Collaboration and sorting against the pinned schema with strict SQL mode.

mod common;

use common::{Fixture, Result, live};
use oxshelf_core::db::DbConn;
use oxshelf_core::{
    DomainError,
    auth::UserContext,
    collaboration::{
        CommentChange, CommentRepo, Favourites, Preference, Tag, TagRepo, WatchLevel, Watches,
        save_preference,
    },
    entities::ContainerInput,
    hooks::{DomainHook, EntityEvent, HookFuture},
    models::EntityKey,
    permissions::{EntityPermissionRule, PermissionsUpdater},
    repository::Repository,
    revisions::PageInput,
    schema::TablePrefix,
    settings::SettingsRepo,
    sorting::{BookSorter, SortItem, SortRuleOperation, SortRules},
    users::UserInput,
};
use sqlx::AssertSqlSafe;

fn container(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        ..Default::default()
    }
}

async fn user(repo: &Repository, admin: &UserContext, name: &str, role: u32) -> Result<UserContext> {
    let email = format!("{}@example.test", name.to_lowercase().replace(' ', "-"));
    let user = repo
        .create_user(
            admin,
            &UserInput {
                name,
                email: &email,
                password: Some("fixture-only-password"),
                role_ids: &[role],
            },
        )
        .await?;
    Ok(repo.user_context(user.id).await?)
}

async fn rule(
    repo: &Repository,
    admin: &UserContext,
    key: EntityKey,
    role: u32,
    view: bool,
    update: bool,
    delete: bool,
) -> Result {
    PermissionsUpdater::new(repo)
        .update_entity_permissions(
            admin,
            key,
            &[EntityPermissionRule {
                role_id: role,
                view,
                create: update,
                update,
                delete,
            }],
            None,
        )
        .await?;
    Ok(())
}

async fn page(
    repo: &Repository,
    admin: &UserContext,
    book: u64,
    chapter: Option<u64>,
    name: &str,
) -> Result<EntityKey> {
    Ok(repo
        .create_page(
            admin,
            book,
            chapter,
            &PageInput {
                name: Some(name),
                html: Some("<p>Test body</p>"),
                ..Default::default()
            },
        )
        .await?
        .entity
        .key)
}

struct ObserveChanges;

impl DomainHook for ObserveChanges {
    fn on_entity_event<'a>(
        &'a self,
        db: &'a mut DbConn,
        prefix: &'a TablePrefix,
        event: EntityEvent<'a>,
    ) -> HookFuture<'a> {
        Box::pin(async move {
            let (kind, key) = match event {
                EntityEvent::TagsSaved(key) => ("tags", key),
                EntityEvent::Updated(row) => ("updated", row.key),
                _ => return Ok(()),
            };
            let table = prefix.as_str();
            let value: u64 = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
                "SELECT CAST(COUNT(*) AS UNSIGNED) FROM `{table}tags` WHERE entity_id=? AND entity_type=?",
            )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .fetch_one(&mut *db)
            .await?;
            oxshelf_core::db::query(AssertSqlSafe(format!(
                "INSERT INTO `{table}settings` (setting_key,value) VALUES (?,?) ON DUPLICATE KEY UPDATE value=VALUES(value)"
            )))
            .bind(format!("{kind}:{}", key.id)).bind(value.to_string()).execute(&mut *db).await?;
            if kind == "updated" {
                oxshelf_core::db::query(AssertSqlSafe(format!(
                    "INSERT INTO `{table}settings` (setting_key,value) VALUES (?,'1')
                     ON DUPLICATE KEY UPDATE value=CAST(value AS UNSIGNED)+1"
                )))
                .bind(format!("updated-count:{}", key.id))
                .execute(db)
                .await?;
            }
            Ok(())
        })
    }
}

async fn grant_notifications(f: &Fixture, role: u32) -> Result {
    let table = f.table("permission_role");
    sqlx::query(AssertSqlSafe(format!(
        "INSERT INTO {table} (permission_id,role_id) VALUES (78,?)"
    )))
    .bind(role)
    .execute(&f.pool)
    .await?;
    Ok(())
}

fn tag(name: &str, value: &str) -> Tag {
    Tag {
        name: name.into(),
        value: value.into(),
    }
}

#[tokio::test]
async fn tags_replace_atomically_and_suggestions_count_only_visible_rows() -> Result {
    live(|f| async move {
        let repo = f.repo.clone().with_domain_hook(ObserveChanges);
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let a = repo
            .create_book(
                &admin,
                &ContainerInput {
                    tags: Some(vec![
                        tag("  Alpha ", "  Test  "),
                        tag("  ", "discard"),
                        tag("Alpha", "Two"),
                        tag("Another", ""),
                    ]),
                    ..container("Public docs")
                },
            )
            .await?
            .entity
            .key;
        let b = repo
            .create_book(&admin, &container("Hidden docs"))
            .await?
            .entity
            .key;
        rule(&repo, &admin, b, 4, false, false, false).await?;
        let tags = TagRepo::new(&repo);
        tags.replace(
            &admin,
            b,
            &[
                tag("Another", "Top secret"),
                tag("Another", "Top secret"),
                tag("Absent", "Invisible"),
            ],
        )
        .await?;
        assert_eq!(
            repo.setting(&format!("tags:{}", a.id))
                .await?
                .ok_or("no tag hook")?
                .value,
            "3"
        );
        assert_eq!(tags.suggest(&guest, false, "", "").await?, ["Alpha", "Another"]);
        assert_eq!(tags.suggest(&guest, false, "A", "").await?, ["Alpha", "Another"]);
        assert_eq!(tags.suggest(&guest, true, "T", "Alpha").await?, ["Two", "Test"]);
        assert_eq!(tags.for_entity(&guest, a).await?[0], tag("Alpha", "Test"));
        assert!(tags.for_entity(&guest, b).await?.is_empty());
        assert_eq!(tags.list(&guest, "", "", true, true, 0).await?[0].usages, 2);
        tags.replace(&admin, a, &[tag("Replacement", "  value  ")])
            .await?;
        assert_eq!(tags.for_entity(&guest, a).await?, [tag("Replacement", "value")]);
        assert_eq!(
            repo.setting(&format!("tags:{}", a.id))
                .await?
                .ok_or("no hook")?
                .value,
            "1"
        );
        tags.replace(&admin, a, &[]).await?;
        assert!(tags.for_entity(&guest, a).await?.is_empty());
        assert_eq!(
            repo.setting(&format!("tags:{}", a.id))
                .await?
                .ok_or("no hook")?
                .value,
            "0"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn manual_sort_verifies_moves_and_rebuilds_both_books() -> Result {
    live(|f| async move {
        let repo = f.repo.clone().with_domain_hook(ObserveChanges);
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let editor = user(&repo, &admin, "Sorting Editor", 2).await?;
        let a = repo.create_book(&admin, &container("Source")).await?.entity.key;
        let b = repo.create_book(&admin, &container("Target")).await?.entity.key;
        let c = repo
            .create_chapter(&admin, a.id, &container("Chapter to move"))
            .await?
            .entity
            .key;
        let wrong = repo
            .create_chapter(&admin, a.id, &container("Wrong chapter"))
            .await?
            .entity
            .key;
        let descendant = page(&repo, &admin, a.id, Some(c.id), "Child of moving chapter").await?;
        let p = page(&repo, &admin, a.id, None, "Independent moving page").await?;
        let denied = page(&repo, &admin, a.id, None, "Must not move").await?;
        let bad_parent = page(&repo, &admin, a.id, None, "Wrong parent").await?;
        let good = page(&repo, &admin, a.id, None, "Reorder without moving").await?;
        rule(&repo, &admin, denied, 2, true, true, false).await?;
        rule(&repo, &admin, b, 4, false, false, false).await?;
        assert!(repo.visible_entity(&guest, descendant).await?.is_some());
        // Remove one unrelated source row from the cached permissions and verify source rebuild too.
        let joint = f.table("joint_permissions");
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM {joint} WHERE entity_id=? AND entity_type='page' AND role_id=4"
        )))
        .bind(good.id)
        .execute(&f.pool)
        .await?;
        let update = |key, book, chapter, position| SortItem {
            key,
            book,
            chapter,
            position,
        };
        let books = BookSorter::new(&repo)
            .update(
                &editor,
                a.id,
                &[
                    update(p, b.id, Some(c.id), 2),
                    update(c, b.id, None, 1),
                    update(descendant, b.id, Some(c.id), 7),
                    update(denied, b.id, Some(c.id), 3),
                    update(bad_parent, b.id, Some(wrong.id), 5),
                    update(good, a.id, None, 12),
                ],
                None,
            )
            .await?;
        assert_eq!(books, [a.id, b.id]);
        assert!(repo.visible_entity(&guest, good).await?.is_some());
        for key in [descendant, p, c] {
            let after = repo.entity(key).await?.ok_or("lost moved item")?;
            assert_eq!(after.book_id, Some(b.id));
            assert!(repo.visible_entity(&guest, key).await?.is_none());
            assert!(repo.setting(&format!("updated:{}", key.id)).await?.is_some());
        }
        let child = repo.entity(descendant).await?.ok_or("lost moved descendant")?;
        assert_eq!(child.priority, Some(7));
        assert_eq!(
            repo.setting(&format!("updated-count:{}", descendant.id))
                .await?
                .ok_or("missing update event")?
                .value,
            "1"
        );
        let after = repo.entity(p).await?.ok_or("lost mapped page")?;
        assert_eq!((after.chapter_id, after.priority), (Some(c.id), Some(2)));
        for key in [denied, bad_parent] {
            assert_eq!(
                repo.entity(key).await?.ok_or("missing skipped page")?.book_id,
                Some(a.id)
            );
        }
        assert_eq!(
            repo.entity(good).await?.ok_or("missing reordered page")?.priority,
            Some(12)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cross_book_sort_skips_a_chapter_if_any_child_cannot_move() -> Result {
    live(|f| async move {
        let repo = f.repo.clone().with_domain_hook(ObserveChanges);
        let admin = repo.user_context(1).await?;
        let editor = user(&repo, &admin, "Chapter Editor", 2).await?;
        let source = repo.create_book(&admin, &container("Source")).await?.entity.key;
        let target = repo.create_book(&admin, &container("Target")).await?.entity.key;
        let mut blocked = Vec::new();
        for case in ["restricted", "foreign draft", "trashed"] {
            let chapter = repo
                .create_chapter(&admin, source.id, &container(case))
                .await?
                .entity
                .key;
            let good = page(&repo, &admin, source.id, Some(chapter.id), "Allowed sibling").await?;
            let denied = if case == "foreign draft" {
                repo.create_draft_page(&admin, source.id, Some(chapter.id))
                    .await?
                    .entity
                    .key
            } else {
                let key = page(&repo, &admin, source.id, Some(chapter.id), "Denied child").await?;
                rule(&repo, &admin, key, 2, true, true, false).await?;
                if case == "trashed" {
                    oxshelf_core::trash::TrashCan::new(&repo)
                        .soft_destroy(&admin, key)
                        .await?;
                }
                key
            };
            blocked.push((chapter, [chapter, good, denied]));
        }
        let good = page(&repo, &admin, source.id, None, "Independent move").await?;
        let item = |key| SortItem {
            key,
            book: target.id,
            chapter: None,
            position: 17,
        };
        let items: Vec<_> = blocked
            .iter()
            .map(|(chapter, _)| item(*chapter))
            .chain(std::iter::once(item(good)))
            .collect();
        let table = f.table("entities");
        let read = |key: EntityKey| {
            let table = table.clone();
            let pool = f.pool.clone();
            async move {
                sqlx::query_as::<_, oxshelf_core::models::Entity>(AssertSqlSafe(format!(
                    "SELECT * FROM {table} WHERE id=? AND type=?"
                )))
                .bind(key.id)
                .bind(key.kind.as_str())
                .fetch_one(&pool)
                .await
            }
        };
        let mut before = Vec::new();
        for (_, keys) in blocked {
            for key in keys {
                before.push(read(key).await?);
            }
        }
        assert_eq!(
            BookSorter::new(&repo)
                .update(&editor, source.id, &items, None)
                .await?,
            [source.id, target.id]
        );
        for row in before {
            assert_eq!(read(row.key).await?, row);
        }
        assert_eq!(read(good).await?.book_id, Some(target.id));
        assert_eq!(count(&f, "slug_history").await?, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn revision_restore_reruns_the_assigned_book_rule() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let book = repo
            .create_book(&admin, &container("Ordered revisions"))
            .await?
            .entity
            .key;
        let changing = page(repo, &admin, book.id, None, "Alpha").await?;
        let stable = page(repo, &admin, book.id, None, "Middle").await?;
        let rule = SortRules::new(repo)
            .save(&admin, None, "By name", "name_asc")
            .await?;
        BookSorter::new(repo)
            .update(&admin, book.id, &[], Some(rule))
            .await?;
        let old = repo.list_revisions_meta(&admin, changing.id, 1, 0).await?[0].id;
        repo.update_page(
            &admin,
            changing.id,
            &PageInput {
                name: Some("Zulu"),
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(
            repo.entity(changing).await?.ok_or("missing page")?.priority,
            Some(2)
        );
        let observed = repo.clone().with_domain_hook(ObserveChanges);
        let restored = observed.restore_revision(&admin, changing.id, old).await?;
        assert_eq!(restored.entity.name, "Alpha");
        assert_eq!(restored.entity.priority, Some(1));
        assert_eq!(
            repo.entity(stable).await?.ok_or("missing sibling")?.priority,
            Some(2)
        );
        for key in [changing, stable] {
            assert_eq!(
                repo.setting(&format!("updated-count:{}", key.id))
                    .await?
                    .ok_or("missing update event")?
                    .value,
                "1"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn sort_rule_roundtrip_runs_each_stable_pass_and_handles_assignments() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let rules = SortRules::new(repo);
        let full = SortRuleOperation::ALL
            .iter()
            .map(|op| op.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let id = rules.save(&admin, None, "Numeric sections", &full).await?;
        assert_eq!(rules.get(id).await?.sequence, full);
        assert_eq!(rules.get(id).await?.operations(), SortRuleOperation::ALL);
        rules.configure(&admin, Some(id), &[]).await?;
        let book = repo.create_book(&admin, &container("Rule book")).await?;
        assert_eq!(book.data.sort_rule_id, Some(id));
        let p10 = page(repo, &admin, book.entity.key.id, None, "10 Introduction").await?;
        let p2 = page(repo, &admin, book.entity.key.id, None, "2 Introduction").await?;
        let c = repo
            .create_chapter(&admin, book.entity.key.id, &container("5 Chapter"))
            .await?
            .entity
            .key;
        rules
            .save(
                &admin,
                Some(id),
                "Numeric sections",
                "name_numeric_asc,chapters_first",
            )
            .await?;
        for (key, position) in [(c, 1), (p2, 2), (p10, 3)] {
            assert_eq!(
                repo.entity(key).await?.ok_or("missing sort item")?.priority,
                Some(position)
            );
        }
        assert!(!rules.delete(&admin, id, false).await?);
        assert!(rules.delete(&admin, id, true).await?);
        assert_eq!(
            repo.book(book.entity.key.id)
                .await?
                .ok_or("missing book")?
                .data
                .sort_rule_id,
            None
        );
        assert!(repo.setting("sorting-book-default").await?.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn comments_serialize_local_ids_and_record_real_mentions_in_same_transaction() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        grant_notifications(&f, 2).await?;
        grant_notifications(&f, 3).await?;
        let notify = user(repo, &admin, "Eligible Editor", 2).await?;
        let opted_out = user(repo, &admin, "Opt Out", 2).await?;
        let hidden = user(repo, &admin, "Hidden Viewer", 3).await?;
        SettingsRepo::new(repo)
            .set_user(opted_out.id(), "notifications#comment-mentions", "false")
            .await?;
        let book = repo.create_book(&admin, &container("Discuss")).await?.entity.key;
        let page = page(repo, &admin, book.id, None, "Discuss here").await?;
        rule(repo, &admin, page, 3, false, false, false).await?;
        let drafts = repo.create_draft_page(&admin, book.id, None).await?;
        let comments = CommentRepo::new(repo);
        assert!(matches!(
            comments
                .create(&admin, drafts.entity.key.id, "draft comment", None, "")
                .await,
            Err(DomainError::Invalid(_))
        ));
        let mention = |id| format!(r#"<a data-mention-user-id="{id}" href="/user/placeholder">@Person</a>"#);
        let body = format!(
            r#"<script>bad()</script><p><strong>bold</strong> <em>emphasis</em> <code>code</code><img src="https://tracker.example/pixel.png"></p>{}{}{}{}{}"#,
            mention(notify.id()),
            mention(notify.id()),
            mention(opted_out.id()),
            mention(hidden.id()),
            mention(admin.id())
        );
        let root = comments
            .create(&admin, page.id, &body, Some(500), "bkmrk-p:1:0-2")
            .await?;
        assert_eq!((root.local_id, root.parent_id), (1, None));
        assert_eq!(root.content_ref, "bkmrk-p:1:0-2");
        assert!(!root.safe_html.contains("<script"));
        let comments_table = f.table("comments");
        let saved: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT html FROM {comments_table} WHERE id=?"
        ))).bind(root.id).fetch_one(&f.pool).await?;
        assert!(!saved.contains("tracker.example"));
        assert!(!saved.contains("<img"));
        for html in ["<p>", "<strong>bold</strong>", "<em>emphasis</em>", "<code>code</code>", "<a "] {
            assert!(saved.contains(html), "missing allowed HTML: {html}");
        }
        let (one, two, three) = tokio::join!(
            comments.create(&admin, page.id, "One", Some(1), "invalid"),
            comments.create(&admin, page.id, "Two", Some(1), ""),
            comments.create(&admin, page.id, "Three", Some(1), "")
        );
        let one = one?;
        assert_eq!(one.content_ref, "");
        let mut ids = [one.local_id, two?.local_id, three?.local_id];
        ids.sort();
        assert_eq!(ids, [2, 3, 4]);
        assert!(matches!(
            comments
                .change(&admin, one.id, CommentChange::Archive(true))
                .await,
            Err(DomainError::Invalid(_))
        ));
        assert!(matches!(
            comments
                .change(&hidden, root.id, CommentChange::Edit("unauthorized"))
                .await,
            Err(DomainError::NotFound)
        ));
        comments
            .change(&admin, root.id, CommentChange::Edit(&body))
            .await?;
        let thread = comments
            .change(&admin, root.id, CommentChange::Archive(true))
            .await?;
        assert!(thread[0].archived);
        assert_eq!(thread.len(), 4);
        let history = f.table("mention_history");
        let recipients: Vec<(String, u64, u32, u32)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT mentionable_type,mentionable_id,from_user_id,to_user_id FROM {history} ORDER BY id"
        )))
        .fetch_all(&f.pool)
        .await?;
        assert_eq!(
            recipients,
            [notify.id(), opted_out.id(), hidden.id()]
                .map(|recipient| ("comment".into(), u64::from(root.id), admin.id(), recipient))
        );
        Ok(())
    })
    .await
}

async fn count(f: &Fixture, name: &'static str) -> Result<i64> {
    let table = f.table(name);
    Ok(
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(&f.pool)
            .await?,
    )
}

#[tokio::test]
async fn favourites_watches_and_preferences_are_personal() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let viewer = user(repo, &admin, "Private Reader", 3).await?;
        let book = repo.create_book(&admin, &container("Public")).await?.entity.key;
        let hidden = repo.create_book(&admin, &container("Hidden")).await?.entity.key;
        rule(repo, &admin, hidden, 3, false, false, false).await?;
        let fav = Favourites::new(repo);
        assert!(matches!(
            fav.set(&viewer, hidden, true).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            fav.set(&guest, book, true).await,
            Err(DomainError::Forbidden)
        ));
        fav.set(&viewer, book, true).await?;
        fav.set(&viewer, book, true).await?;
        assert_eq!(count(&f, "favourites").await?, 1);
        assert_eq!(fav.list(&viewer, 0).await?[0].entity.key, book);
        assert!(fav.list(&admin, 0).await?.is_empty());
        let watches = Watches::new(repo);
        assert!(matches!(
            watches.set(&viewer, book, WatchLevel::Updates).await,
            Err(DomainError::Forbidden)
        ));
        grant_notifications(&f, 3).await?;
        let viewer = repo.user_context(viewer.id()).await?;

        assert!(matches!(
            watches.set(&guest, book, WatchLevel::Updates).await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            watches.set(&viewer, hidden, WatchLevel::Updates).await,
            Err(DomainError::NotFound)
        ));
        watches.set(&viewer, book, WatchLevel::Comments).await?;
        assert_eq!(watches.level(&viewer, book).await?, WatchLevel::Comments);
        watches.set(&viewer, book, WatchLevel::Default).await?;
        assert_eq!(count(&f, "watches").await?, 0);
        let settings = SettingsRepo::new(repo);
        assert!(
            save_preference(
                repo,
                &viewer,
                Preference::View {
                    kind: "roles",
                    value: "grid"
                }
            )
            .await
            .is_err()
        );
        for _ in 0..2 {
            save_preference(
                repo,
                &viewer,
                Preference::CodeLanguage {
                    language: "rust",
                    active: true,
                },
            )
            .await?;
        }
        assert_eq!(
            settings.get_user(viewer.id(), "code-language-favourites").await?,
            "rust"
        );
        assert_eq!(
            settings.get_user(admin.id(), "code-language-favourites").await?,
            false
        );
        save_preference(repo, &viewer, Preference::ToggleDark).await?;
        assert_eq!(settings.get_user(viewer.id(), "dark-mode-enabled").await?, true);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn favourites_rank_by_only_the_current_members_views() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let member = user(repo, &admin, "Favourite Reader", 3).await?;
        let fav = Favourites::new(repo);
        let mut keys = Vec::new();
        for name in ["First saved", "Second saved", "Third saved", "Most recent"] {
            let key = repo.create_book(&admin, &container(name)).await?.entity.key;
            fav.set(&member, key, true).await?;
            keys.push(key);
        }
        let views = f.table("views");
        for (actor, key, hits) in [
            (member.id(), keys[0], 5),
            (member.id(), keys[0], 4),
            (member.id(), keys[1], 2),
            (member.id(), keys[2], 2),
            (admin.id(), keys[3], 999),
        ] {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {views} (user_id,viewable_id,viewable_type,views) VALUES (?,?,'book',?)"
            )))
            .bind(actor)
            .bind(key.id)
            .bind(hits)
            .execute(&f.pool)
            .await?;
        }
        let rows: Vec<_> = fav
            .list(&member, 0)
            .await?
            .into_iter()
            .map(|r| r.entity.key)
            .collect();
        assert_eq!(rows, [keys[0], keys[2], keys[1], keys[3]]);
        assert_eq!(fav.list(&member, 1).await?[0].entity.key, keys[2]);
        Ok(())
    })
    .await
}
