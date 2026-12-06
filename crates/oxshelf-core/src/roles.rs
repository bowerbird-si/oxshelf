//! Role administration and synchronization of seeded role permissions.

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    models::Role,
    permissions::{JointPermissionBuilder, Permission},
    repository::Repository,
    settings::SettingsRepo,
};
use sqlx::{AssertSqlSafe, MySqlConnection};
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
    pub async fn list_roles(&self, actor: &UserContext) -> DomainResult<Vec<Role>> {
        actor.require(Permission::UserRolesManage)?;
        let roles = self.prefix.table("roles");
        Ok(sqlx::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {roles} ORDER BY display_name,id"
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
        let roles = self.prefix.table("roles");
        let membership = self.prefix.table("role_user");
        let grants = self.prefix.table("permission_role");
        let sort = match field {
            "users_count" => "users_count",
            "permissions_count" => "permissions_count",
            "created_at" => "r.created_at",
            "updated_at" => "r.updated_at",
            _ => "r.display_name",
        };
        let direction = if descending { "DESC" } else { "ASC" };
        let rows: Vec<Row> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT r.*,
                (SELECT CAST(COUNT(*) AS UNSIGNED) FROM {membership} m WHERE m.role_id=r.id) AS users_count,
                (SELECT COUNT(*) FROM {grants} p WHERE p.role_id=r.id) AS permissions_count
             FROM {roles} r ORDER BY {sort} {direction}, r.id"
        )))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|row| (row.role, row.users_count)).collect())
    }

    /// Creates a custom role, grants the selected permissions, and indexes its view permissions.
    pub async fn create_role(&self, actor: &UserContext, input: &RoleInput<'_>) -> DomainResult<Role> {
        actor.require(Permission::UserRolesManage)?;
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let roles = self.prefix.table("roles");
        let result = sqlx::query(AssertSqlSafe(format!("INSERT INTO {roles} (display_name,description,external_auth_id,mfa_enforced,system_name,created_at,updated_at) VALUES (?,?,?,?,?,NOW(),NOW())")))
            .bind(input.name.trim()).bind(input.description).bind(input.external_auth_id).bind(input.mfa_enforced).bind("").execute(&mut *tx).await?;
        let id = u32::try_from(result.last_insert_id())
            .map_err(|_| DomainError::Invalid("role ID out of range"))?;
        self.sync_permissions(&mut tx, id, input.permissions).await?;
        JointPermissionBuilder(self)
            .rebuild(&mut tx, None, Some(id))
            .await?;
        tx.commit().await?;
        self.role(id).await?.ok_or(DomainError::NotFound)
    }

    /// Updates a role, preserving the system admin’s vital administrative grants.
    pub async fn update_role(
        &self,
        actor: &UserContext,
        id: u32,
        input: &RoleInput<'_>,
    ) -> DomainResult<Role> {
        actor.require(Permission::UserRolesManage)?;
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let roles = self.prefix.table("roles");
        let role: Role = sqlx::query_as(AssertSqlSafe(format!(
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
            &role.external_auth_id
        };
        let mfa = if role.system_name == "public" {
            role.mfa_enforced
        } else {
            input.mfa_enforced
        };
        sqlx::query(AssertSqlSafe(format!("UPDATE {roles} SET display_name=?,description=?,external_auth_id=?,mfa_enforced=?,updated_at=NOW() WHERE id=?")))
            .bind(input.name.trim()).bind(input.description).bind(external_auth_id).bind(mfa).bind(id).execute(&mut *tx).await?;
        let mut selected = input.permissions.to_vec();
        if role.system_name == "admin" {
            selected.extend([
                Permission::UsersManage,
                Permission::UserRolesManage,
                Permission::RestrictionsManageAll,
                Permission::RestrictionsManageOwn,
                Permission::SettingsManage,
            ]);
        }
        self.sync_permissions(&mut tx, id, &selected).await?;
        JointPermissionBuilder(self)
            .rebuild(&mut tx, None, Some(id))
            .await?;
        tx.commit().await?;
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
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        let roles = self.prefix.table("roles");
        let system: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT system_name FROM {roles} WHERE id=? FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(DomainError::NotFound)?;
        if !system.is_empty() {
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
            let target: String = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT system_name FROM {roles} WHERE id=? FOR UPDATE"
            )))
            .bind(replacement)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(DomainError::NotFound)?;
            if target == "public" || target == "admin" && !actor.is_admin() {
                return Err(DomainError::Forbidden);
            }
            let members = self.prefix.table("role_user");
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {members} (role_id,user_id) SELECT ?,m.user_id FROM {members} m WHERE m.role_id=? AND NOT EXISTS (SELECT 1 FROM {members} n WHERE n.role_id=? AND n.user_id=m.user_id)"
            ))).bind(replacement).bind(id).bind(replacement).execute(&mut *tx).await?;
        }
        for table in ["entity_permissions", "joint_permissions"] {
            let table = self.prefix.table(table);
            sqlx::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE role_id=?")))
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {roles} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn sync_permissions(
        &self,
        db: &mut MySqlConnection,
        role: u32,
        selected: &[Permission],
    ) -> DomainResult<()> {
        let grants = self.prefix.table("role_permissions");
        let pivot = self.prefix.table("permission_role");
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {pivot} WHERE role_id=?")))
            .bind(role)
            .execute(&mut *db)
            .await?;
        for name in selected.iter().map(|p| p.as_str()).collect::<BTreeSet<_>>() {
            let result = sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO {pivot} (role_id,permission_id) SELECT ?,id FROM {grants} WHERE name=?"
            )))
            .bind(role)
            .bind(name)
            .execute(&mut *db)
            .await?;
            if result.rows_affected() != 1 {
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
        let table = self.prefix.table("roles");
        Ok(sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id,display_name,description,system_name,external_auth_id,mfa_enforced FROM {table} ORDER BY display_name,id"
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
        let perms = self.prefix.table("role_permissions");
        let pivot = self.prefix.table("permission_role");
        Ok(sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT p.name FROM {perms} p JOIN {pivot} r ON r.permission_id=p.id WHERE r.role_id=? ORDER BY p.name"
        )))
        .bind(id).fetch_all(&self.pool).await?)
    }
}
