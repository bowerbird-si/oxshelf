//! Role administration and synchronization of seeded role permissions.

use crate::{
    DomainError, DomainResult,
    auth::UserContext,
    models::Role,
    permissions::{JointPermissionBuilder, Permission},
    repository::Repository,
    settings::{REGISTRATION_ROLE, SettingsRepo, integer},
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
        if integer(&SettingsRepo(self).get_locked(&mut tx, REGISTRATION_ROLE).await?) == Some(i64::from(id)) {
            return Err(DomainError::Invalid("cannot delete the registration role"));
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
