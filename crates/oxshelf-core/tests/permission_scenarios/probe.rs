use crate::Result;
use oxshelf_core::{
    auth::UserContext,
    db::{DbKind, DbPool, Sql},
    entities::ContainerInput,
    models::EntityKey,
    permissions::{EntityPermissionRule, Permission, PermissionApplicator, PermissionsUpdater},
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::TablePrefix,
    users::UserInput,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy)]
pub(super) enum Scope {
    Book,
    Chapter,
    Page,
}
use Scope::{Book as B, Chapter as C, Page as P};
#[derive(Clone, Copy)]
pub(super) enum ScenarioRole {
    RoleA,
    RoleB,
}

impl ScenarioRole {
    fn id(self, roles: &[u32]) -> Result<u32> {
        roles
            .get(self as usize)
            .copied()
            .ok_or_else(|| "mutation references an absent scenario role".into())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Owner {
    Reader,
    Editor,
}
use Owner::{Editor, Reader};

#[derive(Clone, Copy)]
pub(super) enum Mutation {
    DisableInherited(Scope),
    SetFallback(Scope, bool),
    SetRole(Scope, ScenarioRole, bool),
    ChangeOwner(Scope, Owner),
    // BookStack's setEntityPermissions replaces the fallback and role together
    // and rebuilds once (test_01 and test_02).
    SetRestricted(Scope, ScenarioRole, bool),
}

impl Mutation {
    fn scope(self) -> Scope {
        match self {
            Self::DisableInherited(scope)
            | Self::SetFallback(scope, _)
            | Self::SetRole(scope, _, _)
            | Self::ChangeOwner(scope, _)
            | Self::SetRestricted(scope, _, _) => scope,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Scenario {
    pub first: &'static [Permission],
    pub second: Option<&'static [Permission]>,
    pub steps: &'static [Mutation],
    pub visible: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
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

struct Fixture<'a> {
    repo: &'a Repository,
    pool: &'a DbPool,
    prefix: &'a TablePrefix,
}

impl Fixture<'_> {
    fn table(&self, name: &str) -> String {
        self.prefix.quoted_table(self.pool.kind(), name)
    }
}

pub(super) async fn run(
    repo: &Repository,
    pool: &DbPool,
    prefix: &TablePrefix,
    case: Scenario,
) -> Result<Observation> {
    let f = Fixture { repo, pool, prefix };
    let admin = repo.user_context(1).await?;
    // Publish before creating scenario roles so role creation must index existing entities.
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
    let joint = f.table("joint_permissions");
    let keys = [book.entity.key, chapter.entity.key, page.entity.key];
    // Check before any entity rebuild can repair missing rows from role creation.
    for &role in &role_ids {
        for key in keys {
            let exists = f
                .pool
                .acquire()
                .await?
                .fetch_optional(
                    Sql::new(sqlx::AssertSqlSafe(format!(
                        "SELECT 1 FROM {joint} WHERE role_id=? AND entity_id=? AND entity_type=?"
                    )))
                    .bind(i64::from(role))
                    .bind(i64::try_from(key.id)?)
                    .bind(key.kind.as_str()),
                )
                .await?;
            if exists.is_none() {
                return Err(format!("role {role} was not materialized for {key:?}").into());
            }
        }
    }
    for &step in case.steps {
        let key = match step.scope() {
            B => book.entity.key,
            C => chapter.entity.key,
            P => page.entity.key,
        };
        mutate(&f, &admin, &user, &role_ids, key, step).await?;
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
    let roles = f.table("roles");
    let rows = f
        .pool
        .acquire()
        .await?
        .fetch_all(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "SELECT r.display_name, j.status, j.owner_id FROM {joint} j
        LEFT JOIN {roles} r ON r.id=j.role_id WHERE j.entity_type=? AND j.entity_id=?"
            )))
            .bind("page")
            .bind(i64::try_from(entity.key.id)?),
        )
        .await?;
    let mut joint_statuses = Vec::new();
    for row in rows {
        let role = row.text(0)?.to_owned();
        let status = u8::try_from(row.integer(1)?)?;
        let owner = row.try_get::<Option<u32>, _>(2)?;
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

async fn mutate(
    f: &Fixture<'_>,
    admin: &UserContext,
    user: &UserContext,
    role_ids: &[u32],
    key: EntityKey,
    step: Mutation,
) -> Result<()> {
    let table = f.table("entity_permissions");
    let q = match f.pool.kind() {
        DbKind::MySql | DbKind::MariaDb => '`',
        DbKind::Postgres | DbKind::Sqlite => '"',
    };
    let rows = f
        .pool
        .acquire()
        .await?
        .fetch_all(
            Sql::new(sqlx::AssertSqlSafe(format!(
                "SELECT role_id, CASE WHEN {q}view{q} THEN 1 ELSE 0 END,
         CASE WHEN {q}create{q} THEN 1 ELSE 0 END, CASE WHEN {q}update{q} THEN 1 ELSE 0 END,
         CASE WHEN {q}delete{q} THEN 1 ELSE 0 END FROM {table}
         WHERE entity_id=? AND entity_type=?"
            )))
            .bind(i64::try_from(key.id)?)
            .bind(key.kind.as_str()),
        )
        .await?;
    let mut rules = rows
        .iter()
        .map(|row| {
            Ok(EntityPermissionRule {
                role_id: u32::try_from(row.integer(0)?)?,
                view: row.integer(1)? != 0,
                create: row.integer(2)? != 0,
                update: row.integer(3)? != 0,
                delete: row.integer(4)? != 0,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut set_rule = |role_id, view| {
        rules.retain(|rule| rule.role_id != role_id);
        rules.push(EntityPermissionRule {
            role_id,
            view,
            ..Default::default()
        });
    };
    let mut owner = None;
    match step {
        Mutation::DisableInherited(_) => set_rule(0, false),
        Mutation::SetFallback(_, view) => set_rule(0, view),
        Mutation::SetRole(_, role, view) => set_rule(role.id(role_ids)?, view),
        Mutation::ChangeOwner(_, Reader) => owner = Some(user.id()),
        Mutation::ChangeOwner(_, Editor) => owner = Some(editor_id(f.repo, admin).await?),
        Mutation::SetRestricted(_, role, view) => {
            rules.clear();
            rules.push(EntityPermissionRule::default());
            rules.push(EntityPermissionRule {
                role_id: role.id(role_ids)?,
                view,
                ..Default::default()
            });
        }
    }
    // The updater replaces the rule set and rebuilds the entity in the same transaction.
    PermissionsUpdater::new(f.repo)
        .update_entity_permissions(admin, key, &rules, owner)
        .await?;
    Ok(())
}
