use crate::fixture::{Fixture, Result};
use oxshelf_core::{
    auth::UserContext,
    entities::ContainerInput,
    permissions::{EntityPermissionRule, Permission, PermissionApplicator, PermissionsUpdater},
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    users::UserInput,
};
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Book,
    Chapter,
    Page,
}
use Scope::{Book as B, Chapter as C, Page as P};
type Rule = (Scope, usize, bool);

#[derive(Clone, Copy)]
pub(super) enum Owner {
    Admin,
    Reader,
    Editor,
}
use Owner::{Editor, Reader};

#[derive(Clone, Copy)]
pub(super) struct Scenario {
    pub first: &'static [Permission],
    pub second: Option<&'static [Permission]>,
    pub owner: Owner,
    pub rules: &'static [Rule],
    pub visible: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct Observation {
    pub func_view: bool,
    pub query_view: bool,
    pub expected_visible: bool,
    pub joint_statuses: Vec<(String, u8, bool)>,
}

async fn editor_id(repo: &Repository, admin: &UserContext) -> Result<u32> {
    Ok(repo
        .create_user(
            admin,
            &UserInput {
                name: "Scenario editor",
                email: "editor@example.test",
                password: None,
                role_ids: &[2],
            },
        )
        .await?
        .id)
}

pub(super) async fn run(f: &Fixture, case: Scenario) -> Result<Observation> {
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
            .filter(|(which, _, _)| *which == scope)
            .map(|&(_, role, view)| EntityPermissionRule {
                role_id: if role == 0 { 0 } else { role_ids[role - 1] },
                view,
                ..Default::default()
            })
            .collect();
        let owner = match (scope, case.owner) {
            (P, Reader) => Some(user.id()),
            (P, Editor) => Some(editor_id(repo, &admin).await?),
            _ => None,
        };
        if !rules.is_empty() || owner.is_some() {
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
    let func_view = access
        .check_ownable_user_access(&entity, Permission::View)
        .await?;
    let query_view = repo.visible_page(&user, entity.key.id).await?.is_some();
    let entity_view = repo.visible_entity(&user, entity.key).await?.is_some();
    if query_view != entity_view {
        return Err(format!(
            "SQL projections disagree: visible_page={query_view}, visible_entity={entity_view}"
        )
        .into());
    }
    let joint = f.table("joint_permissions");
    let roles = f.table("roles");
    let rows: Vec<(Option<String>, u8, Option<u32>)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT r.display_name, j.status, j.owner_id FROM {joint} j
        LEFT JOIN {roles} r ON r.id=j.role_id WHERE j.entity_type=? AND j.entity_id=?"
    )))
    .bind("page")
    .bind(entity.key.id)
    .fetch_all(&f.pool)
    .await?;
    let mut joint_statuses = Vec::new();
    for (role, status, owner) in rows {
        let role = role.ok_or("materialized permission references a missing role")?;
        if owner.is_some() && owner != entity.owned_by {
            return Err(format!("incorrect materialized owner for {role}: {owner:?}").into());
        }
        joint_statuses.push((role, status, owner.is_some()));
    }
    joint_statuses.sort_unstable();
    Ok(Observation {
        func_view,
        query_view,
        expected_visible: case.visible,
        joint_statuses,
    })
}
