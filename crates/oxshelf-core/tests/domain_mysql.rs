//! End-to-end core wiki and account workflows on strict MySQL or MariaDB.

mod common;

use common::{Result, live};
use oxshelf_core::{
    DomainError,
    auth::AccountToken,
    entities::{BookContent, ContainerInput, ContentOptions, FieldUpdate, SlugHistory},
    models::{EntityKey, EntityType},
    permissions::{
        EntityPermissionRule, JointPermissionBuilder, Permission, PermissionApplicator, PermissionsUpdater,
    },
    revisions::{PageInput, SavedDraft},
    roles::RoleInput,
    settings::SettingsRepo,
    trash::TrashCan,
    users::UserInput,
};
use serde_json::json;
use sqlx::AssertSqlSafe;

fn container(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        description_html: "<p>Example &amp; text</p>",
        ..Default::default()
    }
}

#[tokio::test]
async fn entities_history_links_and_permissions() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let shelf = repo.create_shelf(&admin, &container("Reference")).await?;
        let shelf = shelf.entity.key.id;
        let book = repo.create_book(&admin, &container("First book")).await?;
        let first = book.entity.key.id;
        let second = repo.create_book(&admin, &container("Second book")).await?.entity.key.id;
        assert_eq!(book.data.description, "Example & text");
        repo.attach_shelf_book(&admin, shelf, first).await?;
        repo.attach_shelf_book(&admin, shelf, second).await?;
        repo.sync_shelf_books(&admin, shelf, &[second, first, second]).await?;
        let ids: Vec<_> = repo.shelf_books(&guest, shelf).await?.iter().map(|b| b.entity.key.id).collect();
        assert_eq!(ids, [second, first]);

        let chapter = repo.create_chapter(&admin, first, &container("Section")).await?;
        let child = repo.create_draft_page(&admin, first, Some(chapter.entity.key.id)).await?;
        let id = child.entity.key.id;
        assert!(repo.resolve_link(&guest, id).await?.is_none());
        assert!(repo.resolve_link(&admin, id).await?.ok_or("own draft link missing")?.page.draft);
        let page = repo.publish_draft(&admin, id, &PageInput { name: Some("Two part"), html: Some("<p>Test</p>"), ..Default::default() }).await?;
        let duplicate = repo.create_draft_page(&admin, first, None).await?;
        let duplicate = repo.publish_draft(&admin, duplicate.entity.key.id, &PageInput { name: Some("Two part"), ..Default::default() }).await?;
        assert!(duplicate.entity.slug.starts_with("two-part-"));
        assert_eq!(duplicate.entity.slug.len(), "two-part-".len() + 3);
        let contents = repo.book_contents(&guest, first, false).await?;
        assert!(matches!(contents.items.as_slice(), [BookContent::Chapter(ch), BookContent::Page(_)] if ch.pages.len() == 1));

        repo.update_container(&admin, book.entity.key, &container("Renamed book")).await?;
        assert_eq!(repo.resolve_link(&guest, id).await?.ok_or("permalink missing")?.book_slug, "renamed-book");
        let history = SlugHistory::new(repo);
        assert_eq!(history.lookup_entity_id_using_slugs(&guest, EntityType::Page, "two-part", Some("first-book")).await?, Some(id));
        assert_eq!(history.lookup_entity_id_using_slugs(&guest, EntityType::Book, "first-book", None).await?, Some(first));
        let renamed = repo.update_page(&admin, id, &PageInput { name: Some("New title"), ..Default::default() }).await?;
        assert_eq!(renamed.entity.slug, "new-title");
        assert_eq!(history.lookup_entity_id_using_slugs(&guest, EntityType::Page, "two-part", Some("renamed-book")).await?, Some(id));

        repo.move_entity(&admin, chapter.entity.key, second, None).await?;
        assert_eq!(repo.resolve_link(&guest, id).await?.ok_or("moved permalink missing")?.book_slug, "second-book");
        assert_eq!(history.lookup_entity_id_using_slugs(&guest, EntityType::Page, "new-title", Some("renamed-book")).await?, Some(id));
        repo.move_entity(&admin, page.entity.key, first, None).await?;
        assert_eq!(repo.resolve_link(&guest, id).await?.ok_or("reparented permalink missing")?.page.entity.chapter_id, None);
        let permissions = PermissionsUpdater::new(repo);
        let deny = EntityPermissionRule { role_id: 4, ..Default::default() };
        permissions.update_entity_permissions(&admin, page.entity.key, &[deny], None).await?;
        assert_eq!(history.lookup_entity_id_using_slugs(&guest, EntityType::Page, "two-part", Some("first-book")).await?, None);
        assert!(repo.resolve_link(&guest, id).await?.is_none());
        assert!(repo.resolve_link(&admin, id).await?.is_some());
        permissions.update_entity_permissions(&admin, EntityKey::new(shelf, EntityType::Shelf), &[deny], None).await?;
        assert_eq!(permissions.copy_shelf_permissions_to_books(&admin, shelf).await?, 2);
        assert!(repo.visible_book(&guest, second).await?.is_none());
        JointPermissionBuilder::new(repo).rebuild_for_all().await?;
        JointPermissionBuilder::new(repo).rebuild_for_entity(book.entity.key).await?;
        JointPermissionBuilder::new(repo).rebuild_for_role(4).await?;
        assert!(repo.visible_book(&guest, second).await?.is_none());
        Ok(())
    }).await
}

#[tokio::test]
async fn templates_drafts_revisions_restore_and_prune() -> Result {
    live(|f| async move {
        let repo = f.repo.clone().with_content_options(ContentOptions {
            revision_limit: Some(3),
            ..Default::default()
        });
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let book = repo.create_book(&admin, &container("Book")).await?;
        let book_id = book.entity.key.id;
        let template = repo.create_draft_page(&admin, book_id, None).await?;
        let template_id = template.entity.key.id;
        let v1 = PageInput {
            name: Some("Template"),
            html: Some("<p onclick='x()'>Template content</p><script>doNotSave()</script>"),
            template: Some(true),
            ..Default::default()
        };
        let template = repo.publish_draft(&admin, template_id, &v1).await?;
        assert_eq!(template.revision_count, 1);
        assert_eq!(template.text, "Template content");
        assert!(!template.html.contains("onclick"));
        assert!(!template.html.contains("doNotSave"));
        repo.update_container(
            &admin,
            book.entity.key,
            &ContainerInput {
                default_template_id: FieldUpdate::Set(Some(template_id)),
                ..container("Book")
            },
        )
        .await?;

        let draft = repo.create_draft_page(&admin, book_id, None).await?;
        let id = draft.entity.key.id;
        assert_eq!(draft.text, "Template content");
        assert_eq!(draft.revision_count, 0);
        assert!(repo.visible_page(&guest, id).await?.is_none());
        let title = PageInput {
            name: Some("Draft autosave"),
            ..Default::default()
        };
        assert!(matches!(
            repo.save_draft(&admin, id, &title).await?,
            SavedDraft::Page(_)
        ));
        assert!(repo.visible_page(&admin, id).await?.ok_or("no draft")?.draft);
        let published = repo.publish_draft(&admin, id, &title).await?;
        assert!(!published.draft);
        assert_eq!(published.entity.slug, "draft-autosave");
        let first = repo
            .list_revisions(&admin, id)
            .await?
            .into_iter()
            .next()
            .ok_or("missing initial revision")?;
        assert_eq!(first.revision_number, 1);
        assert!(matches!(
            repo.delete_revision(&admin, id, first.id).await,
            Err(DomainError::Invalid(_))
        ));

        let edit = PageInput {
            html: Some("<p>Edited</p>"),
            ..Default::default()
        };
        let SavedDraft::Update(saved) = repo.save_draft(&admin, id, &edit).await? else {
            return Err("expected update draft".into());
        };
        let SavedDraft::Update(again) = repo.save_draft(&admin, id, &edit).await? else {
            return Err("expected update draft".into());
        };
        assert_eq!(saved.id, again.id);
        repo.destroy_user_draft(&admin, id).await?;
        let SavedDraft::Update(recreated) = repo.save_draft(&admin, id, &edit).await? else {
            return Err("expected update draft".into());
        };
        assert_ne!(saved.id, recreated.id);
        let updated = repo.update_page(&admin, id, &edit).await?;
        assert_eq!(updated.revision_count, 2);
        assert_eq!(updated.text, "Edited");
        let revisions = f.table("page_revisions");
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {revisions} WHERE page_id=? AND type=?"
        )))
        .bind(id)
        .bind("update_draft")
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(count, 0);
        assert_eq!(
            repo.update_page(&admin, id, &PageInput::default())
                .await?
                .revision_count,
            3
        );
        assert_eq!(repo.list_revisions(&admin, id).await?.len(), 2);

        let restored = repo.restore_revision(&admin, id, first.id).await?;
        assert_eq!(restored.revision_count, 4);
        assert_eq!(restored.text, "Template content");
        let markdown = repo
            .update_page(
                &admin,
                id,
                &PageInput {
                    markdown: Some("## Section\n\nPage text."),
                    summary: Some("Markdown edit"),
                    ..Default::default()
                },
            )
            .await?;
        assert!(markdown.html.contains("<h2>Section</h2>"));
        assert!(markdown.text.contains("Page text."));
        let versions = repo.list_revisions(&admin, id).await?;
        assert_eq!(
            versions.iter().map(|r| r.revision_number).collect::<Vec<_>>(),
            [5, 4, 2]
        );
        assert!(repo.get_revision(&admin, id, first.id).await?.is_none());
        repo.delete_revision(&admin, id, versions[2].id).await?;
        assert_eq!(repo.list_revisions(&admin, id).await?.len(), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn account_roles_tokens_and_settings() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        assert!(admin.is_admin());
        assert!(repo.public_user().await?.is_guest());
        assert!(
            repo.authenticate("guest@example.test", "password")
                .await?
                .is_none()
        );
        assert!(
            repo.authenticate("missing@example.test", "password")
                .await?
                .is_none()
        );
        assert!(
            repo.authenticate("admin@example.test", "password")
                .await?
                .is_none()
        );
        assert!(repo.delete_user(&admin, 1, None).await.is_err());
        assert!(repo.delete_user(&admin, 2, None).await.is_err());
        assert!(repo.delete_role(&admin, 1).await.is_err());
        assert!(repo.delete_role(&admin, 4).await.is_err());

        let settings = SettingsRepo::new(repo);
        assert_eq!(settings.get("app-name").await?, "BookStack");
        settings.set("app-name", &json!("My wiki")).await?;
        settings.set("app-public", &json!(true)).await?;
        settings.set("registration-enabled", &json!(true)).await?;
        settings.set("registration-confirmation", &json!(true)).await?;
        settings.set("registration-role", &json!(3)).await?;
        assert_eq!(settings.get_integer("registration-role", 0, 0, 50).await?, 3);
        assert_eq!(settings.get("app-public").await?, true);
        settings.set_user(1, "dark-mode-enabled", "false").await?;
        assert_eq!(settings.get_user(1, "dark-mode-enabled").await?, false);
        assert_eq!(settings.list(Some(1)).await?.len(), 1);
        settings.remove_user(1, "dark-mode-enabled").await?;
        settings.remove("app-name").await?;
        assert_eq!(settings.get("app-name").await?, "BookStack");

        let registered = repo
            .register("New member", "member@example.test", "original-password")
            .await?;
        let confirmation = registered.confirmation_token.ok_or("expected confirmation")?;
        assert!(
            repo.authenticate("member@example.test", "original-password")
                .await?
                .is_none()
        );
        assert_eq!(
            repo.verify_account_token(AccountToken::EmailConfirmation, &confirmation)
                .await?,
            Some(registered.user.id)
        );
        assert!(repo.confirm_email(&confirmation).await?);
        assert!(!repo.confirm_email(&confirmation).await?);
        let member = repo
            .authenticate("member@example.test", "original-password")
            .await?
            .ok_or("auth failed")?;
        assert_eq!(member.role_ids(), [3]);
        assert!(member.has(Permission::PageViewAll));
        let (_, reset) = repo
            .create_password_reset("member@example.test")
            .await?
            .ok_or("missing reset")?;
        assert!(repo.verify_password_reset("member@example.test", &reset).await?);
        let resets = f.table("password_resets");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {resets} SET created_at=DATE_SUB(NOW(), INTERVAL ? MINUTE) WHERE email=?"
        )))
        .bind(61u32)
        .bind("member@example.test")
        .execute(&f.pool)
        .await?;
        assert!(!repo.verify_password_reset("member@example.test", &reset).await?);
        let (_, reset) = repo
            .create_password_reset("member@example.test")
            .await?
            .ok_or("missing replacement reset")?;
        assert!(
            repo.consume_password_reset("member@example.test", &reset, "replacement-password")
                .await?
        );
        assert!(
            !repo
                .consume_password_reset("member@example.test", &reset, "wrong-replacement")
                .await?
        );
        assert!(
            repo.authenticate("member@example.test", "replacement-password")
                .await?
                .is_some()
        );

        let role = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Custom reader",
                    permissions: &[Permission::PageViewOwn],
                    ..Default::default()
                },
            )
            .await?;
        let input = UserInput {
            name: "New member",
            email: "invite@example.test",
            password: None,
            role_ids: &[role.id],
        };
        let invited = repo.create_user(&admin, &input).await?;
        assert_ne!(invited.slug, member.user().slug);
        let invite = repo.create_invite(&admin, invited.id).await?;
        assert_eq!(
            repo.verify_account_token(AccountToken::Invite, &invite).await?,
            Some(invited.id)
        );
        assert!(repo.consume_invite(&invite, "invite-password").await?);
        assert!(
            repo.verify_account_token(AccountToken::Invite, &invite)
                .await?
                .is_none()
        );
        assert!(repo.authenticate(input.email, "invite-password").await?.is_some());

        repo.update_role(
            &admin,
            role.id,
            &RoleInput {
                name: "Updated reader",
                permissions: &[Permission::PageViewAll],
                ..Default::default()
            },
        )
        .await?;
        assert!(repo.user_context(invited.id).await?.has(Permission::PageViewAll));
        repo.update_user(
            &admin,
            invited.id,
            &oxshelf_core::users::UpdateUserInput {
                name: "Changed member",
                email: input.email,
                password: None,
                roles: None,
            },
        )
        .await?;
        assert!(repo.list_roles(&admin).await?.iter().any(|r| r.id == role.id));
        assert!(
            repo.list_users(&admin)
                .await?
                .iter()
                .any(|u| u.name == "Changed member")
        );
        repo.delete_role(&admin, role.id).await?;
        assert!(repo.user_context(invited.id).await?.role_ids().is_empty());
        repo.delete_user(&admin, invited.id, Some(member.id())).await?;
        assert!(repo.user(invited.id).await?.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn recycle_bin_homepage_guard_cascade_and_cleanup() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let trash = TrashCan::new(repo);
        let shelf = repo.create_shelf(&admin, &container("Shelf")).await?;
        let book = repo.create_book(&admin, &container("Book")).await?;
        let book = book.entity.key;
        let shelf = shelf.entity.key.id;
        repo.attach_shelf_book(&admin, shelf, book.id).await?;
        let chapter = repo
            .create_chapter(&admin, book.id, &container("Chapter"))
            .await?;
        let chapter = chapter.entity.key.id;
        let draft = repo.create_draft_page(&admin, book.id, Some(chapter)).await?;
        let page = repo
            .publish_draft(
                &admin,
                draft.entity.key.id,
                &PageInput {
                    name: Some("Home"),
                    ..Default::default()
                },
            )
            .await?;
        let key = page.entity.key;
        let settings = SettingsRepo::new(repo);
        settings
            .set("app-homepage", &json!(format!("{}:home", key.id)))
            .await?;
        settings.set("app-homepage-type", &json!("page")).await?;
        assert!(matches!(
            trash.soft_destroy_page(&admin, key.id).await,
            Err(DomainError::Invalid(_))
        ));
        assert!(matches!(
            trash.soft_destroy_chapter(&admin, chapter).await,
            Err(DomainError::Invalid(_))
        ));
        assert!(matches!(
            trash.soft_destroy_book(&admin, book.id).await,
            Err(DomainError::Invalid(_))
        ));
        settings.set("app-homepage-type", &json!("default")).await?;
        let page_delete = trash.soft_destroy_page(&admin, key.id).await?;
        assert_eq!(settings.get("app-homepage").await?, false);
        let book_delete = trash.soft_destroy_book(&admin, book.id).await?;
        assert!(matches!(
            trash.restore_from_deletion(&admin, page_delete).await,
            Err(DomainError::Invalid(_))
        ));
        assert_eq!(
            trash.trashed_counts(&admin).await?.get(&EntityType::Page),
            Some(&1)
        );
        assert!(repo.resolve_link(&admin, key.id).await?.is_none());
        assert_eq!(trash.restore_from_deletion(&admin, book_delete).await?, 3);
        assert!(repo.resolve_link(&admin, key.id).await?.is_some());
        assert!(trash.list_deletions(&admin).await?.is_empty());
        assert!(
            PermissionApplicator::new(repo, &admin)
                .check_ownable_user_access(&page.entity, Permission::View)
                .await?
        );
        let book_delete = trash.soft_destroy_book(&admin, book.id).await?;
        assert_eq!(trash.destroy_from_deletion(&admin, book_delete).await?, 3);
        assert!(repo.joint_permission(1, key).await?.is_none());
        assert!(repo.shelf_books(&admin, shelf).await?.is_empty());
        assert!(repo.visible_entity(&admin, book).await?.is_none());
        let revs = f.table("page_revisions");
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {revs} WHERE page_id=?"
        )))
        .bind(key.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(count, 0);
        trash.soft_destroy_shelf(&admin, shelf).await?;
        assert_eq!(trash.empty_recycle_bin(&admin).await?, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn same_id_cross_type_permanent_delete_keeps_other_entity_and_audit() -> Result {
    for removed in [EntityType::Page, EntityType::Book] {
        live(move |f| async move {
            let repo = &f.repo;
            let admin = repo.user_context(1).await?;
            let parent = repo.create_book(&admin, &container("Parent")).await?.entity;
            let entities = f.table("entities");
            let container_data = f.table("entity_container_data");
            let page_data = f.table("entity_page_data");
            let permissions = f.table("entity_permissions");
            let activities = f.table("activities");
            let tags = f.table("tags");
            let history = f.table("slug_history");
            let references = f.table("references");
            let survivor = if removed == EntityType::Page { EntityType::Book } else { EntityType::Page };
            let mut audit_ids = Vec::new();

            for (kind, book_id) in [(EntityType::Book, None), (EntityType::Page, Some(parent.key.id))] {
                let name = kind.as_str();
                sqlx::query(AssertSqlSafe(format!(
                    "INSERT INTO {entities} (id,type,name,slug,book_id,owned_by) VALUES (77,?,?,?,?,1)"
                ))).bind(name).bind(name).bind(name).bind(book_id).execute(&f.pool).await?;
                sqlx::query(AssertSqlSafe(format!(
                    "INSERT INTO {permissions} (entity_id,entity_type,role_id,view) VALUES (77,?,4,1)"
                ))).bind(name).execute(&f.pool).await?;
                sqlx::query(AssertSqlSafe(format!(
                    "INSERT INTO {tags} (entity_id,entity_type,name,value,`order`) VALUES (77,?,?,?,0)"
                ))).bind(name).bind("fixture").bind(name).execute(&f.pool).await?;
                sqlx::query(AssertSqlSafe(format!(
                    "INSERT INTO {history} (sluggable_type,sluggable_id,slug) VALUES (?,77,?)"
                ))).bind(name).bind(name).execute(&f.pool).await?;
                sqlx::query(AssertSqlSafe(format!(
                    "INSERT INTO {references} (from_id,from_type,to_id,to_type) VALUES (77,?,900,'chapter'),(900,'chapter',77,?)"
                ))).bind(name).bind(name).execute(&f.pool).await?;
                audit_ids.push(u32::try_from(sqlx::query(AssertSqlSafe(format!(
                    "INSERT INTO {activities} (type,detail,user_id,ip,loggable_id,loggable_type,created_at)
                     VALUES ('fixture_activity','original',1,'127.0.0.1',77,?,'2020-05-01 10:11:12')"
                ))).bind(name).execute(&f.pool).await?.last_insert_id())?);
            }
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {container_data} (entity_id,entity_type,description,description_html)
                 VALUES (77,'book','book detail','<p>book detail</p>')"
            ))).execute(&f.pool).await?;
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {page_data} (page_id,draft,template,revision_count,editor,html,text,markdown)
                 VALUES (77,0,0,0,'wysiwyg','<p>page body</p>','page body','')"
            ))).execute(&f.pool).await?;
            JointPermissionBuilder::new(repo).rebuild_for_all().await?;
            let survivor_key = EntityKey::new(77, survivor);
            let before_joint = repo.joint_permission(4, survivor_key).await?.ok_or("missing joint permission")?;
            let trash = TrashCan::new(repo);
            let delete = trash.soft_destroy(&admin, EntityKey::new(77, removed)).await?;
            assert_eq!(trash.destroy_from_deletion(&admin, delete).await?, 1);
            let survivor_name = survivor.as_str();
            assert!(repo.entity(survivor_key).await?.is_some());
            match survivor {
                EntityType::Book => assert_eq!(repo.book(77).await?.ok_or("missing book")?.data.description, "book detail"),
                EntityType::Page => assert_eq!(repo.page(77).await?.ok_or("missing page")?.text, "page body"),
                _ => return Err("unexpected fixture entity type".into()),
            }
            assert!(repo.entity(EntityKey::new(77, removed)).await?.is_none());
            let joint = repo.joint_permission(4, survivor_key).await?.ok_or("lost joint permission")?;
            assert_eq!(joint.status, before_joint.status);
            assert_eq!(joint.owner_id, before_joint.owner_id);
            assert!(repo.joint_permission(4, EntityKey::new(77, removed)).await?.is_none());

            for (table, id, kind, expected) in [
                (permissions, "entity_id", "entity_type", 1),
                (tags, "entity_id", "entity_type", 1),
                (history, "sluggable_id", "sluggable_type", 1),
                (references.clone(), "from_id", "from_type", 1),
                (references, "to_id", "to_type", 1),
            ] {
                let counts: Vec<(String, i64)> = sqlx::query_as(AssertSqlSafe(format!(
                    "SELECT {kind},COUNT(*) FROM {table} WHERE {id}=77 GROUP BY {kind}"
                ))).fetch_all(&f.pool).await?;
                assert_eq!(counts, [(survivor_name.into(), expected)]);
            }

            for (index, kind) in [EntityType::Book, EntityType::Page].into_iter().enumerate() {
                let activity = repo.activity(audit_ids[index]).await?.ok_or("lost audit activity")?;
                assert_eq!(activity.user_id, 1);
                assert_eq!(activity.event, "fixture_activity");
                assert_eq!(activity.ip, "127.0.0.1");
                assert_eq!(activity.created_at, time::OffsetDateTime::from_unix_timestamp(1_588_327_872).ok());
                if kind == removed {
                    assert_eq!(activity.detail, kind.as_str());
                    assert_eq!(activity.loggable_id, None);
                    assert_eq!(activity.loggable_type, None);
                } else {
                    assert_eq!(activity.detail, "original");
                    assert_eq!(activity.loggable_id, Some(77));
                    assert_eq!(activity.loggable_type.as_deref(), Some(survivor_name));
                }
            }
            Ok(())
        }).await?;
    }
    Ok(())
}
