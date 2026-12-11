//! Regressions for domain invariants on a live MariaDB or MySQL database.

mod common;

use common::{Fixture, Result, live};
use oxshelf_core::{
    DomainError,
    auth::{AccountToken, UserContext},
    config::OxShelfConfig,
    entities::{ContainerInput, ContentOptions, FieldUpdate},
    models::EntityType,
    permissions::{
        EntityPermissionRule, JointPermissionBuilder, Permission, PermissionApplicator, PermissionsUpdater,
    },
    revisions::{PageInput, SavedDraft},
    roles::RoleInput,
    settings::SettingsRepo,
    users::UserInput,
};
use serde_json::json;
use sqlx::AssertSqlSafe;

fn container(name: &str) -> ContainerInput<'_> {
    ContainerInput {
        name,
        ..Default::default()
    }
}

async fn actor(f: &Fixture, admin: &UserContext, grants: &[Permission]) -> Result<UserContext> {
    let roles = if grants.is_empty() {
        vec![]
    } else {
        vec![
            f.repo
                .create_role(
                    admin,
                    &RoleInput {
                        name: "Custom role",
                        permissions: grants,
                        ..Default::default()
                    },
                )
                .await?
                .id,
        ]
    };
    let user = f
        .repo
        .create_user(
            admin,
            &UserInput {
                name: "Example user",
                email: "actor@example.test",
                password: None,
                role_ids: &roles,
            },
        )
        .await?;
    Ok(f.repo.user_context(user.id).await?)
}

#[tokio::test]
async fn administrators_and_active_accounts_are_protected_from_invites() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let manager = actor(&f, &admin, &[Permission::UsersManage]).await?;
        assert!(!manager.is_admin());
        // The seed admin is pending and otherwise eligible for an invitation.
        let invite = repo.create_invite(&admin, admin.id()).await?;
        let users = f.table("users");
        let invites = f.table("user_invites");
        let snapshot = || async {
            sqlx::query_as::<_, (String, u32, String)>(AssertSqlSafe(format!(
                "SELECT u.password,t.id,t.token FROM {users} u JOIN {invites} t ON t.user_id=u.id WHERE u.id=?"
            )))
            .bind(admin.id()).fetch_one(&f.pool).await
        };
        let before = snapshot().await?;
        assert!(matches!(repo.create_invite(&manager, admin.id()).await, Err(DomainError::Forbidden)));
        assert_eq!(snapshot().await?, before);
        assert_eq!(repo.verify_account_token(AccountToken::Invite, &invite).await?, Some(admin.id()));

        let active = repo.create_user(&admin, &UserInput {
            name: "Active account", email: "active@example.test", password: Some("example password"), role_ids: &[],
        }).await?;
        assert!(matches!(repo.create_invite(&admin, active.id).await, Err(DomainError::Invalid(_))));
        Ok(())
    }).await
}

type JointRows = Vec<(i32, u64, String, u8, Option<u32>)>;

async fn joint_rows(f: &Fixture) -> Result<JointRows> {
    let table = f.table("joint_permissions");
    Ok(sqlx::query_as(AssertSqlSafe(format!(
        "SELECT role_id,entity_id,entity_type,status,owner_id FROM {table} ORDER BY role_id,entity_type,entity_id"
    ))).fetch_all(&f.pool).await?)
}

#[tokio::test]
async fn moving_pages_and_chapters_requires_source_delete() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let mover = actor(
            &f,
            &admin,
            &[
                Permission::BookViewAll,
                Permission::ChapterViewAll,
                Permission::PageViewAll,
                Permission::ChapterUpdateAll,
                Permission::PageUpdateAll,
                Permission::ChapterCreateAll,
                Permission::PageCreateAll,
            ],
        )
        .await?;
        let source = repo.create_book(&admin, &container("Source")).await?.entity;
        let dest = repo.create_book(&admin, &container("Destination")).await?.entity;
        let chapter = repo
            .create_chapter(&admin, source.key.id, &container("Section"))
            .await?
            .entity;
        let draft = repo
            .create_draft_page(&admin, source.key.id, Some(chapter.key.id))
            .await?;
        let page = repo
            .publish_draft(&admin, draft.entity.key.id, &Default::default())
            .await?
            .entity;
        let history = f.table("slug_history");
        let history_count = || async {
            sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!("SELECT COUNT(*) FROM {history}")))
                .fetch_one(&f.pool)
                .await
        };
        let history_before = history_count().await?;
        let joint_before = joint_rows(&f).await?;
        for key in [page.key, chapter.key] {
            assert!(matches!(
                repo.move_entity(&mover, key, dest.key.id, None).await,
                Err(DomainError::Forbidden)
            ));
            let current_page = repo.page(page.key.id).await?.ok_or("lost page")?.entity;
            assert_eq!(current_page.book_id, Some(source.key.id));
            assert_eq!(current_page.chapter_id, Some(chapter.key.id));
            assert_eq!(current_page.slug, page.slug);
            let current_chapter = repo.chapter(chapter.key.id).await?.ok_or("lost chapter")?.entity;
            assert_eq!(current_chapter.book_id, Some(source.key.id));
            assert_eq!(current_chapter.slug, chapter.slug);
            assert_eq!(joint_rows(&f).await?, joint_before);
            assert_eq!(history_count().await?, history_before);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn copying_permissions_requires_a_visible_source_shelf() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let manager = actor(
            &f,
            &admin,
            &[Permission::RestrictionsManageAll, Permission::BookViewAll],
        )
        .await?;
        let source = repo
            .create_shelf(&admin, &container("Hidden shelf"))
            .await?
            .entity;
        let book = repo.create_book(&admin, &container("Book")).await?.entity;
        repo.attach_shelf_book(&admin, source.key.id, book.key.id).await?;
        let updater = PermissionsUpdater::new(repo);
        updater
            .update_entity_permissions(
                &admin,
                source.key,
                &[EntityPermissionRule {
                    role_id: 0,
                    ..Default::default()
                }],
                None,
            )
            .await?;
        let before = joint_rows(&f).await?;
        assert!(matches!(
            updater
                .copy_shelf_permissions_to_books(&manager, source.key.id)
                .await,
            Err(DomainError::Forbidden)
        ));
        assert_eq!(joint_rows(&f).await?, before);
        let perms = f.table("entity_permissions");
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {perms} WHERE entity_id=? AND entity_type='book'"
        )))
        .bind(book.key.id)
        .fetch_one(&f.pool)
        .await?;
        assert_eq!(count, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn zero_roles_fail_closed_even_with_a_permissive_fallback() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let zero = actor(&f, &admin, &[]).await?;
        assert!(zero.role_ids().is_empty());
        let book = repo.create_book(&admin, &container("Book")).await?.entity;
        PermissionsUpdater::new(repo)
            .update_entity_permissions(
                &admin,
                book.key,
                &[EntityPermissionRule {
                    role_id: 0,
                    view: true,
                    update: true,
                    ..Default::default()
                }],
                Some(zero.id()),
            )
            .await?;
        let access = PermissionApplicator::new(repo, &zero);
        assert!(!access.check_ownable_user_access(&book, Permission::View).await?);
        assert!(repo.visible_book(&zero, book.key.id).await?.is_none());
        assert!(
            !access
                .check_ownable_user_access(&book, Permission::Update)
                .await?
        );
        assert!(matches!(
            repo.update_container(&zero, book.key, &container("Denied")).await,
            Err(DomainError::Forbidden)
        ));
        assert_eq!(
            repo.book(book.key.id).await?.ok_or("lost book")?.entity.name,
            book.name
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn hidden_and_missing_templates_return_the_same_error_without_persisting() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let editor = actor(
            &f,
            &admin,
            &[
                Permission::BookViewAll,
                Permission::BookUpdateAll,
                Permission::BookCreateAll,
            ],
        )
        .await?;
        let book = repo.create_book(&admin, &container("Book")).await?.entity;
        let draft = repo.create_draft_page(&admin, book.key.id, None).await?;
        let template = repo
            .publish_draft(
                &admin,
                draft.entity.key.id,
                &PageInput {
                    template: Some(true),
                    ..Default::default()
                },
            )
            .await?;
        assert!(template.template);
        assert!(
            repo.visible_page(&editor, template.entity.key.id)
                .await?
                .is_none()
        );
        let mut errors = Vec::new();
        for id in [template.entity.key.id, 99999] {
            let input = ContainerInput {
                default_template_id: FieldUpdate::Set(Some(id)),
                ..container("Denied")
            };
            let Err(err @ DomainError::Invalid(_)) = repo.update_container(&editor, book.key, &input).await
            else {
                return Err("expected invalid template assignment".into());
            };
            errors.push(err.to_string());
            assert!(matches!(
                repo.create_book(&editor, &input).await,
                Err(DomainError::Invalid(_))
            ));
            let stored = repo.book(book.key.id).await?.ok_or("lost book")?;
            assert_eq!(stored.entity.name, book.name);
            assert_eq!(stored.data.default_template_id, None);
            assert_eq!(
                repo.list_visible_entities(&admin, EntityType::Book).await?.len(),
                1
            );
        }
        assert_eq!(errors[0], errors[1]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn transferring_draft_ownership_transfers_visibility_editing_and_publish() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let creator = repo.user_context(1).await?;
        let owner = actor(
            &f,
            &creator,
            &[
                Permission::BookViewAll,
                Permission::PageViewOwn,
                Permission::PageUpdateOwn,
                Permission::PageCreateAll,
            ],
        )
        .await?;
        let book = repo.create_book(&creator, &container("Book")).await?.entity;
        let draft = repo.create_draft_page(&creator, book.key.id, None).await?.entity;
        PermissionsUpdater::new(repo)
            .update_entity_permissions(&creator, draft.key, &[], Some(owner.id()))
            .await?;
        let row = repo.page(draft.key.id).await?.ok_or("lost draft")?.entity;
        assert_eq!(row.created_by, Some(creator.id()));
        assert_eq!(row.owned_by, Some(owner.id()));
        assert!(repo.visible_page(&creator, draft.key.id).await?.is_none());
        assert!(
            !PermissionApplicator::new(repo, &creator)
                .check_ownable_user_access(&row, Permission::View)
                .await?
        );
        assert!(repo.visible_page(&owner, draft.key.id).await?.is_some());
        assert!(
            PermissionApplicator::new(repo, &owner)
                .check_ownable_user_access(&row, Permission::View)
                .await?
        );
        let input = PageInput {
            name: Some("New owner's draft"),
            ..Default::default()
        };
        assert!(matches!(
            repo.save_draft(&creator, draft.key.id, &input).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            repo.publish_draft(&creator, draft.key.id, &input).await,
            Err(DomainError::NotFound)
        ));
        assert!(matches!(
            repo.save_draft(&owner, draft.key.id, &input).await?,
            SavedDraft::Page(_)
        ));
        assert!(!repo.publish_draft(&owner, draft.key.id, &input).await?.draft);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn entity_rebuild_drops_stale_grants_for_it_and_its_children() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin, &container("Book")).await?.entity;
        let child = repo.create_draft_page(&admin, book.key.id, None).await?.entity;
        let joint = f.table("joint_permissions");
        let builder = JointPermissionBuilder::new(repo);
        let original = joint_rows(&f).await?;
        for key in [book.key, child.key] {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {joint} (role_id,entity_id,entity_type,status) VALUES (99999,?,?,3)"
            )))
            .bind(key.id)
            .bind(key.kind.as_str())
            .execute(&f.pool)
            .await?;
        }
        builder.rebuild_for_entity(book.key).await?;
        assert_eq!(joint_rows(&f).await?, original);
        builder.rebuild_for_all().await?;
        assert_eq!(joint_rows(&f).await?, original);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn setting_a_pending_users_password_invalidates_the_invite() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let pending = actor(&f, &admin, &[]).await?;
        let invite = repo.create_invite(&admin, pending.id()).await?;
        assert_eq!(
            repo.verify_account_token(AccountToken::Invite, &invite).await?,
            Some(pending.id())
        );
        repo.update_user(
            &admin,
            pending.id(),
            &oxshelf_core::users::UpdateUserInput {
                name: &pending.user().name,
                email: &pending.user().email,
                password: Some("example password"),
                roles: None,
            },
        )
        .await?;
        assert_eq!(
            repo.verify_account_token(AccountToken::Invite, &invite).await?,
            None
        );
        assert!(!repo.consume_invite(&invite, "different password").await?);
        let users = f.table("users");
        let hash: String =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT password FROM {users} WHERE id=?")))
                .bind(pending.id())
                .fetch_one(&f.pool)
                .await?;
        assert!(oxshelf_core::auth::verify_password("example password", &hash));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn resetting_a_pending_users_password_invalidates_the_invite() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let pending = actor(&f, &admin, &[]).await?;
        let email = &pending.user().email;
        let invite = repo.create_invite(&admin, pending.id()).await?;
        let (_, reset) = repo.create_password_reset(email).await?.ok_or("missing reset")?;
        assert!(
            repo.consume_password_reset(email, &reset, "example password")
                .await?
        );
        assert_eq!(
            repo.verify_account_token(AccountToken::Invite, &invite).await?,
            None
        );
        assert!(!repo.consume_invite(&invite, "different password").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn redemption_removes_stale_invites_without_changing_ineligible_users() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let pending = actor(&f, &admin, &[]).await?;
        let id = pending.id();
        let users = f.table("users");
        let invites = f.table("user_invites");
        // Simulate out-of-band changes from an import while an invite is outstanding.
        for (system_name, password) in [(None, "legacy-hash"), (Some("public"), "!")] {
            let invite = repo.create_invite(&admin, id).await?;
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE {users} SET system_name=?,password=? WHERE id=?"
            )))
            .bind(system_name)
            .bind(password)
            .bind(id)
            .execute(&f.pool)
            .await?;
            assert!(!repo.consume_invite(&invite, "different password").await?);
            let remaining: i64 = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {invites} WHERE user_id=?"
            )))
            .bind(id)
            .fetch_one(&f.pool)
            .await?;
            assert_eq!(remaining, 0);
            let state: (String, bool) = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT password,email_confirmed FROM {users} WHERE id=?"
            )))
            .bind(id)
            .fetch_one(&f.pool)
            .await?;
            assert_eq!(state, (password.to_owned(), false));
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE {users} SET system_name=NULL,password='!' WHERE id=?"
            )))
            .bind(id)
            .execute(&f.pool)
            .await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn registration_role_cannot_be_deleted_until_replaced() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let settings = SettingsRepo::new(&repo);
        settings.set("registration-enabled", &json!(true)).await?;
        let fallback = repo
            .create_role(
                &admin,
                &RoleInput {
                    name: "Fallback role",
                    ..Default::default()
                },
            )
            .await?
            .id;
        settings
            .set("registration-default-role", &json!(fallback))
            .await?;
        settings.set("registration-role", &json!("3")).await?;
        for id in [3, fallback] {
            assert!(matches!(
                repo.delete_role(&admin, id).await,
                Err(DomainError::Invalid(_))
            ));
        }
        let member = repo
            .register("New member", "member@example.test", "example password")
            .await?;
        assert_eq!(repo.user_context(member.user.id).await?.role_ids(), [3]);
        settings.set("registration-role", &json!("")).await?;
        let member = repo
            .register("Fallback member", "fallback@example.test", "example password")
            .await?;
        assert_eq!(repo.user_context(member.user.id).await?.role_ids(), [fallback]);
        settings.remove("registration-role").await?;
        let member = repo
            .register("Default member", "default@example.test", "example password")
            .await?;
        assert_eq!(repo.user_context(member.user.id).await?.role_ids(), [fallback]);
        assert!(matches!(
            repo.delete_role(&admin, fallback).await,
            Err(DomainError::Invalid(_))
        ));
        repo.delete_role(&admin, 3).await?;
        assert!(repo.role(3).await?.is_none());
        settings.remove("registration-default-role").await?;
        repo.delete_role(&admin, fallback).await?;
        assert!(repo.role(fallback).await?.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn login_honors_confirmation_settings_and_configured_bcrypt_cost() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let email = "import@example.test";
        let password = "example password";
        let account = repo
            .create_user(
                &admin,
                &UserInput {
                    name: "Imported user",
                    email,
                    password: Some(password),
                    role_ids: &[3],
                },
            )
            .await?;
        let users = f.table("users");
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email_confirmed=0 WHERE id=?"
        )))
        .bind(account.id)
        .execute(&f.pool)
        .await?;
        let hash: String =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT password FROM {users} WHERE id=?")))
                .bind(account.id)
                .fetch_one(&f.pool)
                .await?;
        assert!(hash.starts_with("$2y$04$"));
        assert!(repo.authenticate(email, password).await?.is_some());
        let settings = SettingsRepo::new(&repo);
        settings.set("registration-confirmation", &json!(true)).await?;
        assert!(repo.authenticate(email, password).await?.is_none());
        settings.set("registration-confirmation", &json!(false)).await?;
        settings
            .set("registration-restrict", &json!("example.test"))
            .await?;
        assert!(repo.authenticate(email, password).await?.is_none());
        settings.set("registration-restrict", &json!("")).await?;
        assert!(repo.authenticate(email, password).await?.is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn external_auth_methods_disable_standard_registration() -> Result {
    live(|f| async move {
        SettingsRepo::new(&f.repo)
            .set("registration-enabled", &json!(true))
            .await?;
        for method in ["ldap", "saml2", "oidc"] {
            let config = OxShelfConfig::from_pairs([
                ("APP_ENV", "testing"),
                ("AUTH_METHOD", method),
                ("BCRYPT_ROUNDS", "4"),
            ])?;
            let repo = f.repo.clone().with_auth_options(&config);
            assert!(matches!(
                repo.register("Denied", "denied@example.test", "example password")
                    .await,
                Err(DomainError::Forbidden)
            ));
        }
        let admin = f.repo.user_context(1).await?;
        assert_eq!(f.repo.list_users(&admin).await?.len(), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn system_role_updates_preserve_only_admin_vital_grants() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let vital = [
            Permission::UsersManage,
            Permission::UserRolesManage,
            Permission::RestrictionsManageAll,
            Permission::RestrictionsManageOwn,
            Permission::SettingsManage,
        ];
        for (optional, granted) in [(&[Permission::PageViewAll][..], true), (&[][..], false)] {
            repo.update_role(
                &admin,
                admin.role_ids()[0],
                &RoleInput {
                    name: "Admin",
                    permissions: optional,
                    ..Default::default()
                },
            )
            .await?;
            let updated = repo.user_context(admin.id()).await?;
            assert!(vital.iter().all(|permission| updated.has(*permission)));
            assert_eq!(updated.has(Permission::PageViewAll), granted);
            assert_eq!(updated.permission_names().count(), vital.len() + optional.len());
        }
        let public = repo.public_user().await?.role_ids()[0];
        repo.update_role(
            &admin,
            public,
            &RoleInput {
                name: "Public",
                permissions: &[Permission::PageCreateAll],
                ..Default::default()
            },
        )
        .await?;
        let guest = repo.public_user().await?;
        assert!(guest.has(Permission::PageCreateAll));
        assert_eq!(guest.permission_names().count(), 1);
        repo.update_role(
            &admin,
            public,
            &RoleInput {
                name: "Public",
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(repo.public_user().await?.permission_names().count(), 0);
        assert!(matches!(
            repo.delete_role(&admin, public).await,
            Err(DomainError::Invalid(_))
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn legacy_account_tokens_use_exact_case_and_expiry() -> Result {
    live(|f| async move {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("BCRYPT_ROUNDS", "4")])?;
        let repo = f.repo.clone().with_auth_options(&config);
        let admin = repo.user_context(1).await?;
        let pending = actor(&f, &admin, &[]).await?;
        let token = "abcdefghijkLMNOPQRSTUVWX";
        let case_changed = token.to_ascii_lowercase();
        for (kind, table) in [
            (AccountToken::Invite, f.table("user_invites")),
            (AccountToken::EmailConfirmation, f.table("email_confirmations")),
        ] {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (user_id,token,created_at) VALUES (?,?,NOW()),(?,?,DATE_SUB(NOW(), INTERVAL 15 DAY))"
            )))
            .bind(pending.id()).bind(token).bind(pending.id()).bind(&case_changed).execute(&f.pool).await?;
            assert_eq!(repo.verify_account_token(kind, token).await?, Some(pending.id()));
            assert_eq!(repo.verify_account_token(kind, &case_changed).await?, None);
        }
        assert!(!repo.confirm_email(&case_changed).await?);
        assert!(repo.confirm_email(token).await?);
        assert!(!repo.consume_invite(&case_changed, "example password").await?);
        assert!(repo.consume_invite(token, "example password").await?);
        assert!(!repo.consume_invite(token, "example password").await?);
        Ok(())
    }).await
}

#[tokio::test]
async fn public_page_creation_is_atomic_and_requires_create_permission() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let guest = repo.public_user().await?;
        let book = repo.create_book(&admin, &container("Book")).await?.entity;
        let input = PageInput {
            name: Some("Guest contribution"),
            markdown: Some("## From a guest"),
            ..Default::default()
        };
        assert!(matches!(
            repo.create_guest_page(&guest, book.key.id, None, &input).await,
            Err(DomainError::Forbidden)
        ));
        assert!(
            repo.list_visible_entities(&admin, EntityType::Page)
                .await?
                .is_empty()
        );
        repo.update_role(
            &admin,
            guest.role_ids()[0],
            &RoleInput {
                name: "Public",
                permissions: &[
                    Permission::BookViewAll,
                    Permission::PageCreateAll,
                    Permission::PageViewAll,
                ],
                ..Default::default()
            },
        )
        .await?;
        let guest = repo.public_user().await?;
        assert!(matches!(
            repo.create_draft_page(&guest, book.key.id, None).await,
            Err(DomainError::Forbidden)
        ));
        assert!(matches!(
            repo.create_guest_page(
                &guest,
                book.key.id,
                None,
                &PageInput {
                    name: Some(""),
                    ..Default::default()
                }
            )
            .await,
            Err(DomainError::Invalid(_))
        ));
        let page_data = f.table("entity_page_data");
        let count = || async {
            sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!("SELECT COUNT(*) FROM {page_data}")))
                .fetch_one(&f.pool)
                .await
        };
        assert_eq!(count().await?, 0);
        let page = repo.create_guest_page(&guest, book.key.id, None, &input).await?;
        assert_eq!(count().await?, 1);
        assert!(!page.draft);
        assert_eq!(page.entity.owned_by, Some(guest.id()));
        assert_eq!(page.entity.slug, "guest-contribution");
        assert_eq!(page.revision_count, 1);
        assert!(repo.visible_page(&guest, page.entity.key.id).await?.is_some());
        assert_eq!(repo.list_revisions(&admin, page.entity.key.id).await?.len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn markdown_is_authoritative_and_revision_actions_are_audited() -> Result {
    live(|f| async move {
        let repo = &f.repo;
        let admin = repo.user_context(1).await?;
        let book = repo.create_book(&admin, &container("Book")).await?.entity;
        let id = repo
            .create_draft_page(&admin, book.key.id, None)
            .await?
            .entity
            .key
            .id;
        let input = PageInput {
            html: Some("<p>Different editor HTML</p>"),
            markdown: Some("## Draft source"),
            ..Default::default()
        };
        let SavedDraft::Page(draft) = repo.save_draft(&admin, id, &input).await? else {
            return Err("expected page draft".into());
        };
        assert_eq!(draft.text, "Draft source");
        let publish = PageInput {
            markdown: Some("## Published source"),
            ..input
        };
        assert_eq!(
            repo.publish_draft(&admin, id, &publish).await?.text,
            "Published source"
        );
        let original = repo.list_revisions(&admin, id).await?.remove(0);
        let input = PageInput {
            markdown: Some("## Edited source"),
            ..publish
        };
        let SavedDraft::Update(saved) = repo.save_draft(&admin, id, &input).await? else {
            return Err("expected autosave".into());
        };
        assert_eq!(saved.text, "Edited source");
        assert_eq!(repo.update_page(&admin, id, &input).await?.text, "Edited source");
        assert_eq!(
            repo.visible_page(&admin, id)
                .await?
                .ok_or("lost page")?
                .html
                .trim(),
            "<h2>Edited source</h2>"
        );

        let revisions = f.table("page_revisions");
        sqlx::query(AssertSqlSafe(format!("UPDATE {revisions} SET html=? WHERE id=?")))
            .bind("<p>Imported divergent HTML</p>")
            .bind(original.id)
            .execute(&f.pool)
            .await?;
        let restored = repo.restore_revision(&admin, id, original.id).await?;
        assert_eq!(restored.text, "Published source");
        assert_eq!(restored.html.trim(), "<h2>Published source</h2>");
        assert_eq!(restored.markdown, "## Published source");
        repo.delete_revision(&admin, id, original.id).await?;
        type AuditRow = (String, Option<String>, Option<u64>, String, i32);
        let activities = f.table("activities");
        let audit: Vec<AuditRow> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT type,loggable_type,loggable_id,detail,user_id FROM {activities}
             WHERE type IN ('page_restore','revision_restore','revision_delete') ORDER BY id"
        )))
        .fetch_all(&f.pool)
        .await?;
        let rev_detail = format!(
            "Revision #{} (ID: {}) for page ID {id}",
            original.revision_number, original.id
        );
        assert_eq!(
            audit,
            [
                (
                    "page_restore".into(),
                    Some("page".into()),
                    Some(id),
                    format!("({id}) New Page"),
                    1
                ),
                ("revision_restore".into(), None, None, rev_detail.clone(), 1),
                ("revision_delete".into(), None, None, rev_detail, 1),
            ]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn pruning_uses_creation_order_preserves_private_drafts_and_caps_each_pass() -> Result {
    live(|f| async move {
        let base = f.repo.clone().with_content_options(ContentOptions {
            revision_limit: None,
            ..Default::default()
        });
        let admin = base.user_context(1).await?;
        let editor = actor(&f, &admin, &[Permission::PageViewAll, Permission::PageUpdateAll]).await?;
        let book = base.create_book(&admin, &container("Book")).await?.entity;
        let zero = base.clone().with_content_options(ContentOptions {
            revision_limit: Some(0),
            ..Default::default()
        });
        let simple = base
            .create_draft_page(&admin, book.key.id, None)
            .await?
            .entity
            .key
            .id;
        zero.publish_draft(&admin, simple, &Default::default()).await?;
        assert!(zero.list_revisions(&admin, simple).await?.is_empty());

        let revisions = f.table("page_revisions");
        let id = base
            .create_draft_page(&admin, book.key.id, None)
            .await?
            .entity
            .key
            .id;
        base.publish_draft(&admin, id, &Default::default()).await?;
        let initial = base.list_revisions(&admin, id).await?.remove(0);
        let SavedDraft::Update(autosave) = base.save_draft(&editor, id, &Default::default()).await? else {
            return Err("expected autosave".into());
        };
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {revisions} SET created_at='2000-01-01',revision_number=1000 WHERE id=?"
        )))
        .bind(initial.id)
        .execute(&f.pool)
        .await?;
        base.update_page(
            &admin,
            id,
            &PageInput {
                summary: Some("No pruning"),
                ..Default::default()
            },
        )
        .await?;
        let versions = base.list_revisions(&admin, id).await?;
        assert_eq!(versions.len(), 2);
        let current = &versions[0];
        assert_eq!(current.revision_number, 2);
        assert!(matches!(
            base.delete_revision(&admin, id, current.id).await,
            Err(DomainError::Invalid(_))
        ));
        base.delete_revision(&admin, id, initial.id).await?;
        let count = || async {
            sqlx::query_scalar::<_, i64>(AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {revisions} WHERE page_id=?"
            )))
            .bind(id)
            .fetch_one(&f.pool)
            .await
        };
        assert_eq!(count().await?, 2);
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {revisions} SET created_at='2001-01-01' WHERE id=?"
        )))
        .bind(autosave.id)
        .execute(&f.pool)
        .await?;
        let limited = base.clone().with_content_options(ContentOptions {
            revision_limit: Some(2),
            ..Default::default()
        });
        limited
            .update_page(
                &admin,
                id,
                &PageInput {
                    summary: Some("Prune published history only"),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(count().await?, 3);
        assert!(limited.user_draft(&editor, id).await?.is_some());
        assert_eq!(limited.list_revisions(&admin, id).await?.len(), 2);

        for _ in 0..11 {
            base.update_page(
                &admin,
                id,
                &PageInput {
                    summary: Some("Retain while disabled"),
                    ..Default::default()
                },
            )
            .await?;
        }
        assert_eq!(count().await?, 14);
        zero.update_page(
            &admin,
            id,
            &PageInput {
                summary: Some("At most 10 per pass"),
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(count().await?, 5);
        Ok(())
    })
    .await
}
