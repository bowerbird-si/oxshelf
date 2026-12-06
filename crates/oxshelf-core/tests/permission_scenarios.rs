//! BookStack v26.09.3 permission scenario fixtures, adapted under MIT (see NOTICE).

mod common;

use common::{Fixture, Result, live};
use oxshelf_core::{
    entities::ContainerInput,
    permissions::{EntityPermissionRule, Permission, PermissionApplicator, PermissionsUpdater},
    revisions::PageInput,
    roles::RoleInput,
    users::UserInput,
};

use Permission::{PageViewAll as All, PageViewOwn as Own};

#[derive(Clone, Copy)]
enum Scope {
    Page,
    Chapter,
    Book,
}
use Scope::{Book as B, Chapter as C, Page as P};
type Rule = (Scope, usize, bool);

struct Scenario {
    first: &'static [Permission],
    second: Option<&'static [Permission]>,
    owner: bool,
    rules: &'static [Rule],
    visible: bool,
}

macro_rules! scenario {
    ($name:ident, $first:expr, $second:expr, $owner:expr, $rules:expr, $visible:expr) => {
        #[tokio::test]
        async fn $name() -> Result {
            live(|f| async move {
                run(
                    &f,
                    Scenario {
                        first: $first,
                        second: $second,
                        owner: $owner,
                        rules: $rules,
                        visible: $visible,
                    },
                )
                .await
            })
            .await
        }
    };
}

async fn run(f: &Fixture, case: Scenario) -> Result {
    let repo = &f.repo;
    let admin = repo.user_context(1).await?;
    let role_a = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Role A",
                permissions: case.first,
                ..Default::default()
            },
        )
        .await?;
    let mut role_ids = vec![role_a.id];
    if let Some(permissions) = case.second {
        role_ids.push(
            repo.create_role(
                &admin,
                &RoleInput {
                    name: "Role B",
                    permissions,
                    ..Default::default()
                },
            )
            .await?
            .id,
        );
    }
    let user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Scenario user",
                email: "reader@example.test",
                password: None,
                role_ids: &role_ids,
            },
        )
        .await?;
    let user = repo.user_context(user.id).await?;
    let book = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Scenario book",
                ..Default::default()
            },
        )
        .await?;
    let chapter = repo
        .create_chapter(
            &admin,
            book.entity.key.id,
            &ContainerInput {
                name: "Scenario chapter",
                ..Default::default()
            },
        )
        .await?;
    let page = repo
        .create_draft_page(&admin, book.entity.key.id, Some(chapter.entity.key.id))
        .await?;
    let page = repo
        .publish_draft(
            &admin,
            page.entity.key.id,
            &PageInput {
                name: Some("Scenario page"),
                ..Default::default()
            },
        )
        .await?;
    let updater = PermissionsUpdater::new(repo);
    for (scope, key) in [
        (B, book.entity.key),
        (C, chapter.entity.key),
        (P, page.entity.key),
    ] {
        let rules: Vec<_> = case
            .rules
            .iter()
            .filter(|(which, _, _)| std::mem::discriminant(which) == std::mem::discriminant(&scope))
            .map(|&(_, role, view)| EntityPermissionRule {
                role_id: if role == 0 { 0 } else { role_ids[role - 1] },
                view,
                ..Default::default()
            })
            .collect();
        if !rules.is_empty() || (matches!(scope, P) && case.owner) {
            let owner = (matches!(scope, P) && case.owner).then_some(user.id());
            updater
                .update_entity_permissions(&admin, key, &rules, owner)
                .await?;
        }
    }
    let entity = repo
        .entity(page.entity.key)
        .await?
        .ok_or("permission fixture page disappeared")?;
    let access = PermissionApplicator::new(repo, &user);
    assert_eq!(
        access
            .check_ownable_user_access(&entity, Permission::View)
            .await?,
        case.visible,
        "direct check"
    );
    assert_eq!(
        repo.visible_entity(&user, entity.key).await?.is_some(),
        case.visible,
        "SQL visibility"
    );
    assert_eq!(
        repo.visible_page(&user, entity.key.id).await?.is_some(),
        case.visible,
        "SQL content projection"
    );
    assert_eq!(
        repo.joint_permission(1, entity.key)
            .await?
            .ok_or("missing admin permission")?
            .owner_id,
        entity.owned_by
    );
    let table = f.table("joint_permissions");
    let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {table} WHERE entity_type=? AND entity_id=?"
    )))
    .bind("page")
    .bind(entity.key.id)
    .fetch_one(&f.pool)
    .await?;
    assert_eq!(rows, 4 + i64::try_from(role_ids.len())?);
    // Exercise the configured strict sql_mode independently of the pin's defaults.
    let mode: String = sqlx::query_scalar("SELECT @@SESSION.sql_mode")
        .fetch_one(&f.pool)
        .await?;
    assert!(mode.contains("ONLY_FULL_GROUP_BY"));
    Ok(())
}

// EntityRolePermissionsTest.php (roles 0, 1, and 2 are fallback, A, and B).
scenario!(
    entity_01_explicit_allow,
    &[],
    None,
    false,
    &[(P, 0, false), (P, 1, true)],
    true
);
scenario!(
    entity_02_explicit_deny,
    &[],
    None,
    false,
    &[(P, 0, false), (P, 1, false)],
    false
);
scenario!(
    entity_03_same_level_conflicting,
    &[],
    Some(&[]),
    false,
    &[(P, 0, false), (P, 1, false), (P, 2, true)],
    true
);
scenario!(
    entity_20_inherit_allow,
    &[],
    None,
    false,
    &[(C, 0, false), (C, 1, true)],
    true
);
scenario!(
    entity_21_inherit_deny,
    &[],
    None,
    false,
    &[(C, 0, false), (C, 1, false)],
    false
);
scenario!(
    entity_22_same_level_conflict_inherit,
    &[],
    Some(&[]),
    false,
    &[(C, 0, false), (C, 1, false), (C, 2, true)],
    true
);
scenario!(
    entity_30_child_inherit_override_allow,
    &[],
    None,
    false,
    &[(C, 0, false), (C, 1, false), (P, 1, true)],
    true
);
scenario!(
    entity_31_child_inherit_override_deny,
    &[],
    None,
    false,
    &[(C, 0, false), (C, 1, true), (P, 1, false)],
    false
);
scenario!(
    entity_40_multi_role_inherit_conflict_override_deny,
    &[],
    Some(&[]),
    false,
    &[(C, 0, false), (P, 1, false), (C, 2, true)],
    true
);
scenario!(
    entity_41_multi_role_inherit_conflict_retain_allow,
    &[],
    Some(&[]),
    false,
    &[(C, 0, false), (P, 1, true), (C, 2, false)],
    true
);
scenario!(
    entity_50_role_override_allow,
    &[],
    None,
    false,
    &[(P, 1, true)],
    true
);
scenario!(
    entity_51_role_override_deny,
    &[All],
    None,
    false,
    &[(P, 1, false)],
    false
);
scenario!(
    entity_60_inherited_role_override_allow,
    &[],
    None,
    false,
    &[(C, 1, true)],
    true
);
scenario!(
    entity_61_inherited_role_override_deny,
    &[All],
    None,
    false,
    &[(C, 1, false)],
    false
);
scenario!(
    entity_62_inherited_role_override_deny_on_own,
    &[Own],
    None,
    true,
    &[(C, 1, false)],
    false
);
scenario!(
    entity_70_multi_role_inheriting_deny,
    &[All],
    Some(&[]),
    false,
    &[(P, 2, false)],
    false
);
scenario!(
    entity_71_multi_role_inheriting_deny_on_own,
    &[Own],
    Some(&[]),
    true,
    &[(P, 2, false)],
    false
);
scenario!(
    entity_75_multi_role_inherited_deny_via_parent,
    &[All],
    Some(&[]),
    false,
    &[(C, 2, false)],
    false
);
scenario!(
    entity_76_multi_role_inherited_deny_via_parent_on_own,
    &[Own],
    Some(&[]),
    true,
    &[(C, 2, false)],
    false
);
scenario!(
    entity_80_fallback_override_allow,
    &[],
    None,
    false,
    &[(P, 0, false), (P, 1, true)],
    true
);
scenario!(
    entity_81_fallback_override_deny,
    &[],
    None,
    false,
    &[(P, 0, true), (P, 1, false)],
    false
);
scenario!(
    entity_84_fallback_override_allow_multi_role,
    &[],
    Some(&[]),
    false,
    &[(P, 0, false), (P, 1, true)],
    true
);
scenario!(
    entity_85_fallback_override_deny_multi_role,
    &[],
    Some(&[]),
    false,
    &[(P, 0, true), (P, 1, false)],
    false
);
scenario!(
    entity_86_fallback_override_allow_inherit,
    &[],
    None,
    false,
    &[(C, 0, false), (C, 1, true)],
    true
);
scenario!(
    entity_87_fallback_override_deny_inherit,
    &[],
    None,
    false,
    &[(C, 0, true), (C, 1, false)],
    false
);
scenario!(
    entity_88_fallback_override_allow_multi_role_inherit,
    &[],
    Some(&[]),
    false,
    &[(C, 0, false), (C, 1, true)],
    true
);
scenario!(
    entity_89_fallback_override_deny_multi_role_inherit,
    &[],
    Some(&[]),
    false,
    &[(C, 0, true), (C, 1, false)],
    false
);
scenario!(
    entity_90_fallback_overrides_parent_entity_role_deny,
    &[],
    None,
    false,
    &[(C, 0, false), (P, 0, false), (C, 1, true)],
    false
);
scenario!(
    entity_91_fallback_overrides_parent_entity_role_inherit,
    &[],
    None,
    false,
    &[(B, 0, false), (C, 0, false), (B, 1, true)],
    false
);

// RoleContentPermissionsTest.php (roles 0, 1, and 2 are fallback, A, and B).
scenario!(role_01_allow, &[All], None, false, &[], true);
scenario!(role_02_deny, &[], None, false, &[], false);
scenario!(role_10_allow_on_own_with_own, &[Own], None, true, &[], true);
scenario!(role_11_deny_on_other_with_own, &[Own], None, false, &[], false);
scenario!(
    role_20_multiple_role_conflicting_all,
    &[All],
    Some(&[]),
    false,
    &[],
    true
);
scenario!(
    role_21_multiple_role_conflicting_own,
    &[Own],
    Some(&[]),
    true,
    &[],
    true
);
