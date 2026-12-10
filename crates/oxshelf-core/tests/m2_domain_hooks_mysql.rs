//! Lifecycle hooks share the transaction that mutates the entity.

mod common;

use common::{Result, live};
use oxshelf_core::db::DbConn;
use oxshelf_core::{
    DomainError,
    entities::ContainerInput,
    hooks::{DomainHook, EntityEvent, HookFuture},
    schema::TablePrefix,
    trash::TrashCan,
};
use sqlx::AssertSqlSafe;

struct TestIndex;

impl DomainHook for TestIndex {
    fn on_entity_event<'a>(
        &'a self,
        db: &'a mut DbConn,
        prefix: &'a TablePrefix,
        event: EntityEvent<'a>,
    ) -> HookFuture<'a> {
        Box::pin(async move {
            let key = event.key();
            let prefix = prefix.as_str();
            let name: Option<String> = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
                "SELECT name FROM `{prefix}entities` WHERE id=? AND type=? AND deleted_at IS NULL"
            )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .fetch_optional(&mut *db)
            .await?;
            let label = match event {
                EntityEvent::Created(_) => "create",
                EntityEvent::Updated(before) => {
                    assert_eq!(before.slug, "old-name");
                    "update"
                }
                EntityEvent::SoftDeleted(_) => "delete",
                EntityEvent::Restored(_) => "restore",
                EntityEvent::TagsSaved(_) => "tags",
                _ => return Ok(()),
            };
            let setting = format!("hook:{label}:{}", key.id);
            let name = name.as_deref().unwrap_or("not visible");
            oxshelf_core::db::query(AssertSqlSafe(format!(
                "INSERT INTO `{prefix}settings` (setting_key,value) VALUES (?,?)"
            )))
            .bind(setting)
            .bind(name)
            .execute(db)
            .await?;
            if name == "Rejected name" {
                return Err(DomainError::Invalid("fixture hook rejected update"));
            }
            Ok(())
        })
    }
}

fn input(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        ..Default::default()
    }
}

#[tokio::test]
async fn hooks_read_uncommitted_entity_and_errors_roll_back_both_writes() -> Result {
    live(|f| async move {
        let repo = f.repo.clone().with_domain_hook(TestIndex);
        let admin = repo.user_context(1).await?;
        let key = repo.create_book(&admin, &input("Old name")).await?.entity.key;
        let settings = f.table("settings");
        let observed = |label| {
            let setting = format!("hook:{label}:{}", key.id);
            sqlx::query_scalar::<_, String>(AssertSqlSafe(format!(
                "SELECT value FROM {settings} WHERE setting_key=?"
            )))
            .bind(setting)
            .fetch_optional(&f.pool)
        };
        assert_eq!(observed("create").await?.as_deref(), Some("Old name"));
        assert!(matches!(
            repo.update_container(&admin, key, &input("Rejected name")).await,
            Err(DomainError::Invalid("fixture hook rejected update"))
        ));
        assert_eq!(observed("update").await?, None);
        assert_eq!(repo.entity(key).await?.ok_or("lost book")?.slug, "old-name");
        repo.update_container(&admin, key, &input("New name")).await?;
        assert_eq!(observed("update").await?.as_deref(), Some("New name"));

        let trash = TrashCan::new(&repo);
        let deletion = trash.soft_destroy_book(&admin, key.id).await?;
        assert_eq!(observed("delete").await?.as_deref(), Some("not visible"));
        trash.restore_from_deletion(&admin, deletion).await?;
        assert_eq!(observed("restore").await?.as_deref(), Some("New name"));

        let mut tx = repo.begin_domain_transaction().await?;
        tx.notify_tags_saved(key).await?;
        tx.rollback().await?;
        assert_eq!(observed("tags").await?, None);
        let mut tx = repo.begin_domain_transaction().await?;
        tx.notify_tags_saved(key).await?;
        tx.commit().await?;
        assert_eq!(observed("tags").await?.as_deref(), Some("New name"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn ownership_changes_in_permissions_and_user_delete_notify_hooks() -> Result {
    use oxshelf_core::{permissions::PermissionsUpdater, users::UserInput};
    use std::sync::{Arc, Mutex};

    type OwnerChange = (u64, Option<u32>, Option<u32>);

    #[derive(Clone, Default)]
    struct OwnerHook(Arc<Mutex<Vec<OwnerChange>>>);

    impl DomainHook for OwnerHook {
        fn on_entity_event<'a>(
            &'a self,
            db: &'a mut DbConn,
            prefix: &'a TablePrefix,
            event: EntityEvent<'a>,
        ) -> HookFuture<'a> {
            Box::pin(async move {
                let EntityEvent::Updated(before) = event else {
                    return Ok(());
                };
                let prefix = prefix.as_str();
                let after_owner: Option<u32> = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
                    "SELECT owned_by FROM `{prefix}entities` WHERE id=? AND type=?"
                )))
                .bind(before.key.id)
                .bind(before.key.kind.as_str())
                .fetch_one(db)
                .await?;
                if let Ok(mut log) = self.0.lock() {
                    log.push((before.key.id, before.owned_by, after_owner));
                }
                Ok(())
            })
        }
    }

    live(|f| async move {
        let hook = OwnerHook::default();
        let repo = f.repo.clone().with_domain_hook(hook.clone());
        let admin = repo.user_context(1).await?;
        let editor = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Jane Van Placeholder",
                    email: "jane-owner@example.test",
                    password: Some("strong-fixture-pass"),
                    role_ids: &[1],
                },
            )
            .await?;
        let book = repo.create_book(&admin, &input("Owned Book")).await?.entity.key;
        PermissionsUpdater::new(&repo)
            .update_entity_permissions(&admin, book, &[], Some(editor.id))
            .await?;
        repo.delete_user(&admin, editor.id, Some(1)).await?;

        let events = hook.0.lock().map_err(|_| "lock poisoned")?.clone();
        assert!(
            events.contains(&(book.id, Some(1), Some(editor.id))),
            "missing permission owner transfer hook event: {events:?}"
        );
        assert!(
            events.contains(&(book.id, Some(editor.id), Some(1))),
            "missing user deletion owner transfer hook event: {events:?}"
        );
        Ok(())
    })
    .await
}
