//! Role administration and synchronization of seeded role permissions.

use crate::db::DbConn;
use crate::{
    DomainError, DomainResult,
    activity::{ActivityDetail, ActivityType},
    api_admin::RolePatch,
    auth::UserContext,
    models::Role,
    permissions::{JointPermissionBuilder, Permission},
    repository::Repository,
    settings::SettingsRepo,
};
use sqlx::AssertSqlSafe;
use std::collections::BTreeSet;

/// Role metadata and the complete replacement grant list.
///
/// ```
/// use oxshelf_core::{roles::RoleInput, permissions::Permission};
/// let role = RoleInput { name: "Readers", permissions: &[Permission::PageViewAll], ..Default::default() };
/// assert_eq!(role.permissions.len(), 1);
/// ```
#[derive(Default)]
pub struct RoleInput<'a> {
    /// Display name.
    pub name: &'a str,
    /// Description.
    pub description: &'a str,
    /// Optional external group mapping.
    pub external_auth_id: &'a str,
    /// Whether members must enroll in MFA.
    pub mfa_enforced: bool,
    /// Seeded role permission names.
    pub permissions: &'a [Permission],
}

impl Repository {
    /// Lists roles for administration.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let roles = repo.list_roles(actor).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_roles(&self, actor: &UserContext) -> DomainResult<Vec<Role>> {
        actor.require(Permission::UserRolesManage)?;
        let roles = self.table("roles");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {roles} ORDER BY display_name{},id",
            self.kind().asc()
        )))
        .fetch_all(&self.pool)
        .await?)
    }

    /// Lists roles in the chosen administration order, with their assigned user counts.
    ///
    /// ```no_run
    /// # async fn list(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let roles = repo.list_roles_sorted(actor, "users_count", true).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_roles_sorted(
        &self,
        actor: &UserContext,
        field: &str,
        descending: bool,
    ) -> DomainResult<Vec<(Role, u64)>> {
        actor.require(Permission::UserRolesManage)?;
        #[derive(sqlx::FromRow)]
        struct Row {
            #[sqlx(flatten)]
            role: Role,
            users_count: u64,
        }
        crate::db::row_projection!(Row {
            role => (flatten),
            users_count,
        });
        let roles = self.table("roles");
        let membership = self.table("role_user");
        let grants = self.table("permission_role");
        let sort = match field {
            "users_count" => "users_count",
            "permissions_count" => "permissions_count",
            "created_at" => "r.created_at",
            "updated_at" => "r.updated_at",
            _ => "r.display_name",
        };
        let direction = if descending {
            self.kind().desc()
        } else {
            self.kind().asc()
        };
        let rows: Vec<Row> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT r.*,
                (SELECT COUNT(*) FROM {membership} m WHERE m.role_id=r.id) AS users_count,
                (SELECT COUNT(*) FROM {grants} p WHERE p.role_id=r.id) AS permissions_count
             FROM {roles} r ORDER BY {sort}{direction}, r.id"
        )))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|row| (row.role, row.users_count)).collect())
    }

    /// Lists users currently assigned to the given role.
    pub async fn role_users(
        &self,
        actor: &UserContext,
        role_id: u32,
    ) -> DomainResult<Vec<crate::models::User>> {
        actor.require(Permission::UserRolesManage)?;
        let users = self.table("users");
        let membership = self.table("role_user");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT u.id, u.name, u.email, u.slug, u.external_auth_id, u.system_name, u.email_confirmed \
             FROM {users} u JOIN {membership} m ON m.user_id = u.id \
             WHERE m.role_id = ? ORDER BY u.name, u.id"
        )))
        .bind(role_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Creates a custom role, grants the selected permissions, and indexes its view permissions.
    pub async fn create_role(&self, actor: &UserContext, input: &RoleInput<'_>) -> DomainResult<Role> {
        let names: Vec<_> = input
            .permissions
            .iter()
            .map(|permission| permission.as_str())
            .collect();
        self.create_role_inner(
            actor,
            &RolePatch {
                name: Some(input.name),
                description: Some(input.description),
                external_auth_id: Some(input.external_auth_id),
                mfa_enforced: Some(input.mfa_enforced),
                permissions: Some(&names),
            },
            true,
        )
        .await
    }

    /// Creates a role from the REST projection, ignoring unknown permission names.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::api_admin::RolePatch;
    /// repo.create_api_role(actor, &RolePatch { name: Some("Operators"), ..Default::default() }).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_api_role(&self, actor: &UserContext, input: &RolePatch<'_>) -> DomainResult<Role> {
        self.create_role_inner(actor, input, false).await
    }

    async fn create_role_inner(
        &self,
        actor: &UserContext,
        input: &RolePatch<'_>,
        strict: bool,
    ) -> DomainResult<Role> {
        actor.require(Permission::UserRolesManage)?;
        let mut tx = self.begin_domain().await?;
        let roles = self.table("roles");
        let result = crate::db::query(AssertSqlSafe(format!("INSERT INTO {roles} (display_name,description,external_auth_id,mfa_enforced,system_name,created_at,updated_at) VALUES (?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")))
            .bind(input.name.unwrap_or_default().trim()).bind(input.description.unwrap_or_default()).bind(input.external_auth_id.unwrap_or_default()).bind(input.mfa_enforced.unwrap_or_default()).bind("").insert_id(&mut *tx).await?;
        let id = u32::try_from(result).map_err(|_| DomainError::Invalid("role ID out of range"))?;
        self.sync_permissions(&mut tx, id, input.permissions.unwrap_or_default(), strict)
            .await?;
        JointPermissionBuilder(self)
            .rebuild(&mut tx, None, Some(id))
            .await?;
        let name = input.name.unwrap_or_default().trim();
        let mut event = self
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::ROLE_CREATE,
                ActivityDetail::Text(format!("({id}) {name}")),
                None,
            )
            .await?;
        event.related_item = Some(role_snapshot(&self.lock_role(&mut tx, id).await?));
        self.commit_with_activities(tx, [&event]).await?;
        self.role(id).await?.ok_or(DomainError::NotFound)
    }

    /// Updates a role, preserving the system admin’s vital administrative grants.
    pub async fn update_role(
        &self,
        actor: &UserContext,
        id: u32,
        input: &RoleInput<'_>,
    ) -> DomainResult<Role> {
        let names: Vec<_> = input
            .permissions
            .iter()
            .map(|permission| permission.as_str())
            .collect();
        self.patch_role_inner(
            actor,
            id,
            &RolePatch {
                name: Some(input.name),
                description: Some(input.description),
                external_auth_id: Some(input.external_auth_id),
                mfa_enforced: Some(input.mfa_enforced),
                permissions: Some(&names),
            },
            true,
        )
        .await
    }

    /// Updates a role without overwriting omitted fields or grants.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::api_admin::RolePatch;
    /// repo.patch_role(actor, 7, &RolePatch { name: Some("Operators"), ..Default::default() }).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn patch_role(
        &self,
        actor: &UserContext,
        id: u32,
        input: &RolePatch<'_>,
    ) -> DomainResult<Role> {
        self.patch_role_inner(actor, id, input, false).await
    }

    async fn patch_role_inner(
        &self,
        actor: &UserContext,
        id: u32,
        input: &RolePatch<'_>,
        strict: bool,
    ) -> DomainResult<Role> {
        actor.require(Permission::UserRolesManage)?;
        let mut tx = self.begin_domain().await?;
        let roles = self.table("roles");
        let role: Role = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {roles} WHERE id=? FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(DomainError::NotFound)?;
        if role.system_name == "admin" && !actor.is_admin() {
            return Err(DomainError::Forbidden);
        }
        let external_auth_id = if role.system_name.is_empty() {
            input.external_auth_id
        } else {
            None
        };
        let mfa = if role.system_name == "public" {
            None
        } else {
            input.mfa_enforced
        };
        if input.name.is_some()
            || input.description.is_some()
            || external_auth_id.is_some()
            || mfa.is_some()
            || input.permissions.is_some()
        {
            crate::db::query(AssertSqlSafe(format!("UPDATE {roles} SET display_name=COALESCE(?,display_name),description=COALESCE(?,description),external_auth_id=COALESCE(?,external_auth_id),mfa_enforced=COALESCE(?,mfa_enforced),updated_at=CURRENT_TIMESTAMP WHERE id=?")))
                .bind(input.name.map(str::trim)).bind(input.description).bind(external_auth_id).bind(mfa).bind(id).execute(&mut *tx).await?;
        }
        if let Some(permissions) = input.permissions {
            let mut selected = permissions.to_vec();
            if role.system_name == "admin" {
                selected.extend(
                    [
                        Permission::UsersManage,
                        Permission::UserRolesManage,
                        Permission::RestrictionsManageAll,
                        Permission::RestrictionsManageOwn,
                        Permission::SettingsManage,
                    ]
                    .map(Permission::as_str),
                );
            }
            self.sync_permissions(&mut tx, id, &selected, strict).await?;
            JointPermissionBuilder(self)
                .rebuild(&mut tx, None, Some(id))
                .await?;
        }
        let name = input
            .name
            .map(str::trim)
            .or(role.display_name.as_deref())
            .unwrap_or_default();
        let mut event = self
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::ROLE_UPDATE,
                ActivityDetail::Text(format!("({id}) {name}")),
                None,
            )
            .await?;
        event.related_item = Some(role_snapshot(&self.lock_role(&mut tx, id).await?));
        self.commit_with_activities(tx, [&event]).await?;
        self.role(id).await?.ok_or(DomainError::NotFound)
    }

    /// Removes a custom role, its overrides, and its indexed permissions.
    pub async fn delete_role(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        self.delete_role_migrating(actor, id, None).await
    }

    /// Deletes a role, optionally transferring its memberships to another role in the same transaction.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// repo.delete_role_migrating(actor, 7, Some(8)).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn delete_role_migrating(
        &self,
        actor: &UserContext,
        id: u32,
        replacement: Option<u32>,
    ) -> DomainResult<()> {
        actor.require(Permission::UserRolesManage)?;
        let mut tx = self.begin_domain().await?;
        let roles = self.table("roles");
        let role: Role = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {roles} WHERE id=? FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(DomainError::NotFound)?;
        if !role.system_name.is_empty() {
            return Err(DomainError::Invalid("cannot delete a system role"));
        }
        if SettingsRepo(self)
            .registration_roles(&mut tx)
            .await?
            .references(id)
        {
            return Err(DomainError::Invalid("cannot delete the registration role"));
        }
        if let Some(replacement) = replacement {
            if replacement == id {
                return Err(DomainError::Invalid("choose a different replacement role"));
            }
            let target: String = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT system_name FROM {roles} WHERE id=? FOR UPDATE"
            )))
            .bind(replacement)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(DomainError::NotFound)?;
            if target == "public" || target == "admin" && !actor.is_admin() {
                return Err(DomainError::Forbidden);
            }
            let members = self.table("role_user");
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {members} (role_id,user_id) SELECT ?,m.user_id FROM {members} m WHERE m.role_id=? AND NOT EXISTS (SELECT 1 FROM {members} n WHERE n.role_id=? AND n.user_id=m.user_id)"
            ))).bind(replacement).bind(id).bind(replacement).execute(&mut *tx).await?;
        }
        for table in ["entity_permissions", "joint_permissions"] {
            let table = self.table(table);
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE role_id=?")))
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {roles} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let name = role.display_name.as_deref().unwrap_or_default();
        let mut event = self
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::ROLE_DELETE,
                ActivityDetail::Text(format!("({id}) {name}")),
                None,
            )
            .await?;
        event.related_item = Some(role_snapshot(&role));
        self.commit_with_activities(tx, [&event]).await?;
        Ok(())
    }

    async fn lock_role(&self, db: &mut DbConn, id: u32) -> DomainResult<Role> {
        let roles = self.table("roles");
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {roles} WHERE id=? FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(DomainError::NotFound)
    }

    async fn sync_permissions(
        &self,
        db: &mut DbConn,
        role: u32,
        selected: &[&str],
        strict: bool,
    ) -> DomainResult<()> {
        let grants = self.table("role_permissions");
        let pivot = self.table("permission_role");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {pivot} WHERE role_id=?")))
            .bind(role)
            .execute(&mut *db)
            .await?;
        for name in selected.iter().copied().collect::<BTreeSet<_>>() {
            let result = crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {pivot} (role_id,permission_id) SELECT ?,id FROM {grants} WHERE name=?"
            )))
            .bind(role)
            .bind(name)
            .execute(&mut *db)
            .await?;
            if strict && result.rows_affected() != 1 {
                return Err(DomainError::Invalid("not a stored role permission"));
            }
        }
        Ok(())
    }
}

impl Repository {
    /// Lists role labels for administration and authorized permissions forms.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let roles = repo.roles_for_forms(actor).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn roles_for_forms(&self, actor: &UserContext) -> DomainResult<Vec<Role>> {
        if actor.is_guest()
            || ![
                Permission::UserRolesManage,
                Permission::UsersManage,
                Permission::RestrictionsManageAll,
                Permission::RestrictionsManageOwn,
                Permission::SettingsManage,
            ]
            .into_iter()
            .any(|permission| actor.has(permission))
        {
            return Err(DomainError::Forbidden);
        }
        let table = self.table("roles");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id,display_name,description,system_name,external_auth_id,mfa_enforced FROM {table} ORDER BY display_name{},id", self.kind().asc()
        )))
        .fetch_all(&self.pool).await?)
    }

    /// Lists the exact grants currently assigned to an administrable role.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let grants = repo.role_grants(actor, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn role_grants(&self, actor: &UserContext, id: u32) -> DomainResult<Vec<String>> {
        actor.require(Permission::UserRolesManage)?;
        let perms = self.table("role_permissions");
        let pivot = self.table("permission_role");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT p.name FROM {perms} p JOIN {pivot} r ON r.permission_id=p.id WHERE r.role_id=? ORDER BY p.name"
        )))
        .bind(id).fetch_all(&self.pool).await?)
    }
}

fn role_snapshot(role: &Role) -> serde_json::Value {
    serde_json::json!({
        "id":role.id,"display_name":role.display_name,"description":role.description,
        "system_name":role.system_name,"external_auth_id":role.external_auth_id,"mfa_enforced":role.mfa_enforced
    })
}
