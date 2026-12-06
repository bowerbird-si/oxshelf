//! Lifecycle hooks share the transaction that mutates the entity.

mod common;

use common::{Result, live};
use oxshelf_core::{
    DomainError,
    entities::ContainerInput,
    hooks::{DomainHook, EntityEvent, HookFuture},
    schema::TablePrefix,
    trash::TrashCan,
};
use sqlx::{AssertSqlSafe, MySqlConnection};

struct TestIndex;

impl DomainHook for TestIndex {
    fn on_entity_event<'a>(
        &'a self,
        db: &'a mut MySqlConnection,
        prefix: &'a TablePrefix,
        event: EntityEvent<'a>,
    ) -> HookFuture<'a> {
        Box::pin(async move {
            let key = event.key();
            let prefix = prefix.as_str();
            let name: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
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
            sqlx::query(AssertSqlSafe(format!(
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

        let mut tx = f.pool.begin().await?;
        repo.notify_tags_saved(&mut tx, key).await?;
        tx.rollback().await?;
        assert_eq!(observed("tags").await?, None);
        let mut tx = f.pool.begin().await?;
        repo.notify_tags_saved(&mut tx, key).await?;
        tx.commit().await?;
        assert_eq!(observed("tags").await?.as_deref(), Some("New name"));
        Ok(())
    })
    .await
}
