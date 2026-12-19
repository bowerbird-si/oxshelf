//! User administration and membership invariants.

use crate::db::DbTx;

use crate::db::{DbConn, QueryBuilder};
use crate::{
    DomainError, DomainResult,
    activity::{ActivityDetail, ActivityType},
    api_admin::UserPatch,
    auth::{AccountToken, UserContext},
    entities::SlugGenerator,
    hooks::EntityEvent,
    models::{Entity, User},
    permissions::{JointPermissionBuilder, Permission},
    repository::Repository,
    settings::SettingsRepo,
};
use rand::distr::{Alphanumeric, SampleString};
use sqlx::AssertSqlSafe;
use std::collections::BTreeSet;

pub(crate) const USER_COLUMNS: &str = "id,name,email,slug,external_auth_id,system_name,email_confirmed";

/// User input for administrative writes. Not printable or serializable.
///
/// ```
/// use oxshelf_core::users::UserInput;
/// let account = UserInput { name: "Example", email: "example@example.test", password: None, role_ids: &[3] };
/// assert_eq!(account.role_ids, &[3]);
/// ```
pub struct UserInput<'a> {
    /// Display name.
    pub name: &'a str,
    /// Unique email address.
    pub email: &'a str,
    /// Password, or none to keep the current hash (unusable for a new account).
    pub password: Option<&'a str>,
    /// Complete replacement role membership.
    pub role_ids: &'a [u32],
}

/// Changes an account without implicitly replacing its roles.
///
/// ```
/// use oxshelf_core::users::UpdateUserInput;
/// let edit = UpdateUserInput { name: "Example", email: "example@example.test", password: None, roles: None };
/// assert!(edit.roles.is_none());
/// ```
pub struct UpdateUserInput<'a> {
    /// Display name.
    pub name: &'a str,
    /// Unique email address.
    pub email: &'a str,
    /// Replacement password, if supplied.
    pub password: Option<&'a str>,
    /// Complete replacement, or none to preserve all memberships.
    pub roles: Option<Vec<u32>>,
}

fn validate(name: &str, email: &str) -> DomainResult<()> {
    let name = name.trim();
    let email = email.trim();
    if name.is_empty() || name.chars().count() > 191 {
        return Err(DomainError::Invalid("invalid account name"));
    }
    if email.chars().count() > 191
        || email.chars().any(|c| c.is_whitespace() || c.is_control())
        || !email
            .split_once('@')
            .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty() && !domain.contains('@'))
    {
        return Err(DomainError::Invalid("invalid email address"));
    }
    Ok(())
}

/// Validates a `users.external_auth_id` value.
///
/// Rejects whitespace-only values and values exceeding 191 characters while preserving exact
/// bytes (including trailing spaces) on non-blank identifiers. When `allow_empty` is `true`,
/// the exact empty string `""` is accepted to represent an unset/cleared binding.
pub(crate) fn validate_external_auth_id(value: &str, allow_empty: bool) -> DomainResult<()> {
    if value.is_empty() {
        return if allow_empty {
            Ok(())
        } else {
            Err(DomainError::Invalid("external_auth_id cannot be blank"))
        };
    }
    if value.trim().is_empty() {
        return Err(DomainError::Invalid("external_auth_id cannot be blank"));
    }
    if value.chars().count() > 191 {
        return Err(DomainError::Invalid("external_auth_id is too long"));
    }
    Ok(())
}

impl Repository {
    /// Lists accounts without returning secret fields.
    pub async fn list_users(&self, actor: &UserContext) -> DomainResult<Vec<User>> {
        self.list_users_sorted(actor, "name", false).await
    }

    /// Lists accounts using an allowlisted administration sort column.
    ///
    /// ```no_run
    /// # async fn list(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let accounts = repo.list_users_sorted(actor, "email", false).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_users_sorted(
        &self,
        actor: &UserContext,
        field: &str,
        descending: bool,
    ) -> DomainResult<Vec<User>> {
        actor.require(Permission::UsersManage)?;
        let users = self.table("users");
        let activities = self.table("activities");
        let sort = match field {
            "email" => "email",
            "created_at" => "created_at",
            "updated_at" => "updated_at",
            "last_activity_at" => "last_activity_at",
            _ => "name",
        };
        let direction = if descending {
            self.kind().desc()
        } else {
            self.kind().asc()
        };
        let projection = if sort == "last_activity_at" {
            format!(
                ", (SELECT MAX(a.created_at) FROM {activities} a WHERE a.user_id=u.id) AS last_activity_at"
            )
        } else {
            String::new()
        };
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {USER_COLUMNS}{projection} FROM {users} u ORDER BY {sort}{direction},id"
        )))
        .fetch_all(&self.pool)
        .await?)
    }

    /// Creates an account with the supplied memberships.
    pub async fn create_user(&self, actor: &UserContext, input: &UserInput<'_>) -> DomainResult<User> {
        Ok(self.create_user_inner(actor, input, false).await?.0)
    }

    /// Creates a pending account and its initial invitation in the same transaction.
    ///
    /// ```no_run
    /// # async fn invite(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, input: &oxshelf_core::users::UserInput<'_>) -> oxshelf_core::DomainResult<()> {
    /// let (user, token) = repo.create_invited_user(actor, input).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_invited_user(
        &self,
        actor: &UserContext,
        input: &UserInput<'_>,
    ) -> DomainResult<(User, String)> {
        let (user, token) = self.create_user_inner(actor, input, true).await?;
        Ok((user, token.ok_or(DomainError::NotFound)?))
    }

    async fn create_user_inner(
        &self,
        actor: &UserContext,
        input: &UserInput<'_>,
        invite: bool,
    ) -> DomainResult<(User, Option<String>)> {
        self.create_user_with_metadata(actor, input, invite, None, None)
            .await
    }

    /// Creates an API-managed user together with optional identity, locale and invitation.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, input: &oxshelf_core::users::UserInput<'_>) -> oxshelf_core::DomainResult<()> {
    /// let (user, invite) = repo.create_user_with_metadata(actor, input, true, None, Some("en")).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_user_with_metadata(
        &self,
        actor: &UserContext,
        input: &UserInput<'_>,
        invite: bool,
        external_auth_id: Option<&str>,
        language: Option<&str>,
    ) -> DomainResult<(User, Option<String>)> {
        self.create_user_transaction(
            actor,
            input,
            invite,
            external_auth_id,
            language,
            None,
            async |_, _| Ok(()),
        )
        .await
    }

    /// Creates a user together with optional identity, locale, invitation, and avatar in one transaction.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_user_with_avatar(
        &self,
        actor: &UserContext,
        disks: &crate::media::MediaStorage,
        input: &UserInput<'_>,
        invite: bool,
        external_auth_id: Option<&str>,
        language: Option<&str>,
        avatar: Option<crate::media::PreparedAvatar>,
    ) -> DomainResult<(User, Option<String>)> {
        self.create_user_transaction(
            actor,
            input,
            invite,
            external_auth_id,
            language,
            avatar.map(|prepared| (disks, prepared)),
            async |_, _| Ok(()),
        )
        .await
    }

    /// Creates an invited account and commits it only after the supplied delivery succeeds.
    ///
    /// The callback receives the stored email and invite token while the transaction is open.
    /// It must not depend on reading the uncommitted account through another connection.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, input: &oxshelf_core::users::UserInput<'_>) -> oxshelf_core::DomainResult<()> {
    /// let result = repo.create_user_with_invitation(actor, input, None, None, async |_email, _token| {
    ///     Err(oxshelf_core::DomainError::InviteDelivery)
    /// }).await;
    /// assert!(result.is_err());
    /// # Ok(())
    /// # }
    /// ```
    pub async fn create_user_with_invitation(
        &self,
        actor: &UserContext,
        input: &UserInput<'_>,
        external_auth_id: Option<&str>,
        language: Option<&str>,
        deliver: impl AsyncFnOnce(&str, &str) -> DomainResult<()>,
    ) -> DomainResult<User> {
        Ok(self
            .create_user_transaction(actor, input, true, external_auth_id, language, None, deliver)
            .await?
            .0)
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_user_transaction(
        &self,
        actor: &UserContext,
        input: &UserInput<'_>,
        invite: bool,
        external_auth_id: Option<&str>,
        language: Option<&str>,
        avatar: Option<(&crate::media::MediaStorage, crate::media::PreparedAvatar)>,
        deliver: impl AsyncFnOnce(&str, &str) -> DomainResult<()>,
    ) -> DomainResult<(User, Option<String>)> {
        actor.require(Permission::UsersManage)?;
        if invite && input.password.is_some() {
            return Err(DomainError::Invalid("invited accounts cannot have a password"));
        }
        if let Some(ext) = external_auth_id {
            validate_external_auth_id(ext, true)?;
        }
        self.authorize_roles(actor, input.role_ids).await?;
        let hash = match input.password {
            Some(password) => self.hash_in_background(password).await?,
            None => "!".into(),
        };
        let (images, prepared_avatar) = match avatar {
            Some((disks, prepared)) => (Some(crate::media::ImageService::new(self, disks)), Some(prepared)),
            None => (None, None),
        };
        let mut created = Vec::new();
        let mut commit_attempted = false;
        let result: DomainResult<(User, Option<String>)> = async {
            let mut tx = self.begin_domain().await?;
            let id = self
                .insert_user(&mut tx, input, &hash, input.password.is_some())
                .await?;
            self.save_user_metadata(&mut tx, id, external_auth_id, language)
                .await?;
            if let (Some(images), Some(prepared)) = (&images, prepared_avatar) {
                images
                    .change_user_avatar_on(&mut tx, id, Some(prepared), &mut created)
                    .await?;
            }
            let token = if invite {
                Some(
                    self.issue_account_token(&mut tx, id, AccountToken::Invite)
                        .await?,
                )
            } else {
                None
            };
            let user = self.lock_account(&mut tx, id).await?;
            let mut event = self
                .record_activity_with_ip(
                    &mut tx,
                    actor.id(),
                    ActivityType::USER_CREATE,
                    ActivityDetail::Text(format!("({id}) {}", user.name)),
                    None,
                )
                .await?;
            if let Some(token) = &token
                && let Err(error) = deliver(&user.email, token).await
            {
                tx.rollback().await?;
                return Err(error);
            }
            event.related_item = Some(crate::webhooks::user_snapshot(self, &mut tx, id).await?);
            commit_attempted = true;
            self.commit_with_activities(tx, [&event]).await?;
            Ok((user, token))
        }
        .await;
        if result.is_err()
            && let Some(images) = &images
        {
            if commit_attempted {
                images.clean_created_after_uncertain_commit(&created).await;
            } else {
                images.clean_created(&created).await;
            }
        }
        result
    }

    pub(crate) async fn insert_user(
        &self,
        db: &mut DbConn,
        input: &UserInput<'_>,
        hash: &str,
        confirmed: bool,
    ) -> DomainResult<u32> {
        validate(input.name, input.email)?;
        let users = self.table("users");
        let slug = SlugGenerator(self).user_slug(db, input.name, None).await?;
        let result = crate::db::query(AssertSqlSafe(format!("INSERT INTO {users} (name,email,slug,password,email_confirmed,external_auth_id,created_at,updated_at) VALUES (?,?,?,?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)")))
            .bind(input.name.trim()).bind(input.email.trim()).bind(slug).bind(hash).bind(confirmed).bind("").insert_id(&mut *db).await?;
        let id = u32::try_from(result).map_err(|_| DomainError::Invalid("user ID out of range"))?;
        self.sync_user_roles(db, id, input.role_ids).await?;
        Ok(id)
    }

    /// Updates a non-public account while preserving at least one system admin.
    pub async fn update_user(
        &self,
        actor: &UserContext,
        id: u32,
        input: &UpdateUserInput<'_>,
    ) -> DomainResult<User> {
        self.patch_user(
            actor,
            id,
            &UserPatch {
                name: Some(input.name),
                email: Some(input.email),
                password: input.password,
                roles: input.roles.as_deref(),
                ..Default::default()
            },
        )
        .await
    }

    /// Applies changes to an account while preserving omitted fields.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::api_admin::UserPatch;
    /// repo.patch_user(actor, 7, &UserPatch { name: Some("New name"), ..Default::default() }).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn patch_user(
        &self,
        actor: &UserContext,
        id: u32,
        input: &UserPatch<'_>,
    ) -> DomainResult<User> {
        self.patch_user_inner(actor, id, input, None).await
    }

    /// Applies account changes and optional avatar replacement/removal in one transaction.
    pub async fn patch_user_with_avatar(
        &self,
        actor: &UserContext,
        disks: &crate::media::MediaStorage,
        id: u32,
        input: &UserPatch<'_>,
        avatar: crate::entities::FieldUpdate<Option<crate::media::PreparedAvatar>>,
    ) -> DomainResult<User> {
        self.patch_user_inner(actor, id, input, Some((disks, avatar)))
            .await
    }

    async fn patch_user_inner(
        &self,
        actor: &UserContext,
        id: u32,
        input: &UserPatch<'_>,
        avatar: Option<(
            &crate::media::MediaStorage,
            crate::entities::FieldUpdate<Option<crate::media::PreparedAvatar>>,
        )>,
    ) -> DomainResult<User> {
        actor.require(Permission::UsersManage)?;
        if let Some(ext) = input.external_auth_id {
            validate_external_auth_id(ext, true)?;
        }
        let roles = input.roles;
        if let Some(roles) = roles {
            actor.require(Permission::UserRolesManage)?;
            self.authorize_roles(actor, roles).await?;
        }
        let hash = match input.password {
            Some(password) => Some(self.hash_in_background(password).await?),
            None => None,
        };
        let (images, avatar_change) = match avatar {
            Some((disks, change)) => (Some(crate::media::ImageService::new(self, disks)), Some(change)),
            None => (None, None),
        };
        let mut created = Vec::new();
        let mut commit_attempted = false;
        let result: DomainResult<Option<u32>> = async {
            let mut tx = self.begin_domain().await?;
            let user = self.lock_account(&mut tx, id).await?;
            self.guard_admin(&mut tx, id, roles, actor).await?;
            let users = self.table("users");
            let name = input.name.unwrap_or(&user.name).trim();
            let email = input.email.unwrap_or(&user.email).trim();
            validate(name, email)?;
            let slug = if user.name != name {
                SlugGenerator(self).user_slug(&mut tx, name, Some(id)).await?
            } else {
                user.slug
            };
            crate::db::query(AssertSqlSafe(format!("UPDATE {users} SET name=?,email=?,slug=?,password=COALESCE(?,password),remember_token=CASE WHEN ? THEN NULL ELSE remember_token END,updated_at=CURRENT_TIMESTAMP WHERE id=?")))
                .bind(name).bind(email).bind(slug).bind(hash).bind(input.password.is_some()).bind(id).execute(&mut *tx).await?;
            let email_changed = user.email != email;
            if email_changed || input.password.is_some() {
                let resets = self.table("password_resets");
                crate::db::query(AssertSqlSafe(format!("DELETE FROM {resets} WHERE LOWER(email)=LOWER(?)")))
                    .bind(&user.email)
                    .execute(&mut *tx)
                    .await?;
            }
            if email_changed {
                let confirmations = self.table("email_confirmations");
                crate::db::query(AssertSqlSafe(format!(
                    "DELETE FROM {confirmations} WHERE user_id=?"
                )))
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            if email_changed || input.password.is_some() {
                self.clear_invites(&mut tx, id).await?;
            }
            if input.password.is_some() {
                self.advance_security_epoch_on(&mut tx, id).await?;
            }
            if let Some(roles) = roles {
                self.sync_user_roles(&mut tx, id, roles).await?;
            }
            self.save_user_metadata(&mut tx, id, input.external_auth_id, input.language)
                .await?;
            let old_avatar = match (&images, avatar_change) {
                (Some(images), Some(crate::entities::FieldUpdate::Set(avatar))) => {
                    images
                        .change_user_avatar_on(&mut tx, id, avatar, &mut created)
                        .await?
                }
                _ => None,
            };
            let mut event = self
                .record_activity_with_ip(
                    &mut tx,
                    actor.id(),
                    ActivityType::USER_UPDATE,
                    ActivityDetail::Text(format!("({id}) {name}")),
                    None,
                )
                .await?;
            event.related_item = Some(crate::webhooks::user_snapshot(self, &mut tx, id).await?);
            commit_attempted = true;
            self.commit_with_activities(tx, [&event]).await?;
            Ok(old_avatar)
        }
        .await;
        match result {
            Ok(old_avatar) => {
                if let (Some(images), Some(old)) = (&images, old_avatar)
                    && let Err(error) = images.cleanup_replaced_avatar(old).await
                {
                    log::warn!("Failed to clean up replaced avatar {old}: {error}");
                }
                self.user(id).await?.ok_or(DomainError::NotFound)
            }
            Err(error) => {
                if let Some(images) = &images {
                    if commit_attempted {
                        images.clean_created_after_uncertain_commit(&created).await;
                    } else {
                        images.clean_created(&created).await;
                    }
                }
                Err(error)
            }
        }
    }

    /// Returns all users whose `external_auth_id` matches `external_auth_id` byte-for-byte.
    ///
    /// MariaDB's `utf8mb4_bin` uses PAD SPACE semantics (`'alice' = 'alice '`), so this query
    /// uses the exact database collation and rechecks the bytes in Rust.
    pub(crate) async fn find_exact_external_auth_id_rows_on(
        &self,
        db: &mut DbConn,
        external_auth_id: &str,
        for_update: bool,
    ) -> DomainResult<Vec<User>> {
        let users = self.table("users");
        let external_id_bytes = db.kind().exact_text("external_auth_id");
        let lock_clause = if for_update { " FOR UPDATE" } else { "" };
        let rows: Vec<User> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {USER_COLUMNS} FROM {users} \
             WHERE {external_id_bytes} = ? \
             ORDER BY id{lock_clause}"
        )))
        .bind(external_auth_id)
        .fetch_all(&mut *db)
        .await?;
        Ok(rows
            .into_iter()
            .filter(|user| user.external_auth_id.as_bytes() == external_auth_id.as_bytes())
            .collect())
    }

    /// Validates `external_auth_id` and enforces exact-byte uniqueness across all users.
    ///
    /// Caller MUST hold `self.lock_domain(db)` in the active transaction.
    pub(crate) async fn ensure_external_auth_id_unique_on(
        &self,
        db: &mut DbConn,
        external_auth_id: &str,
        exclude_user_id: Option<u32>,
    ) -> DomainResult<()> {
        validate_external_auth_id(external_auth_id, true)?;
        if external_auth_id.is_empty() {
            return Ok(());
        }
        let matches = self
            .find_exact_external_auth_id_rows_on(db, external_auth_id, true)
            .await?;
        if matches.iter().any(|user| Some(user.id) != exclude_user_id) {
            return Err(DomainError::Invalid("external_auth_id is already in use"));
        }
        Ok(())
    }

    async fn save_user_metadata(
        &self,
        db: &mut DbConn,
        id: u32,
        external_auth_id: Option<&str>,
        language: Option<&str>,
    ) -> DomainResult<()> {
        if let Some(external_auth_id) = external_auth_id {
            self.ensure_external_auth_id_unique_on(db, external_auth_id, Some(id))
                .await?;
            let table = self.table("users");
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET external_auth_id=? WHERE id=?"
            )))
            .bind(external_auth_id)
            .bind(id)
            .execute(&mut *db)
            .await?;
        }
        if let Some(language) = language {
            SettingsRepo::new(self)
                .set_on(db, &format!("user:{id}:language"), &serde_json::json!(language))
                .await?;
        }
        Ok(())
    }

    /// Creates a confirmed operator-managed administrator under the account-domain lock.
    ///
    /// In initial mode, replaces the recognized seeded administrator or returns `None`
    /// if a non-default administrator already exists. With only an external ID, hashes
    /// an undisclosed random password so external sign-in can establish a session.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
    /// let created = repo.provision_admin("Admin", "admin@example.test", None, Some("sso-id"), true).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn provision_admin(
        &self,
        name: &str,
        email: &str,
        password: Option<&str>,
        external: Option<&str>,
        initial: bool,
    ) -> DomainResult<Option<u32>> {
        self.prepare_provision_admin(name, email, password, external, initial)
            .await?
            .commit()
            .await
    }

    /// Executes administrator provisioning up to, but not including, the final `COMMIT`.
    ///
    /// Interactive CLI callers can cancel this future safely before `commit()` is
    /// invoked, then await `commit()` to completion so an interrupt during `COMMIT`
    /// never reports cancellation after creating the account.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<Option<u32>> {
    /// let prepared = repo.prepare_provision_admin("Admin", "admin@example.test", None, Some("sso-id"), true).await?;
    /// prepared.commit().await
    /// # }
    /// ```
    pub async fn prepare_provision_admin(
        &self,
        name: &str,
        email: &str,
        password: Option<&str>,
        external: Option<&str>,
        initial: bool,
    ) -> DomainResult<PreparedAdminProvision> {
        validate(name, email)?;
        if let Some(external) = external {
            validate_external_auth_id(external, false)?;
        }
        let hash = match password {
            Some(password) => self.hash_in_background(password).await?,
            None if external.is_some() => {
                let password = Alphanumeric.sample_string(&mut rand::rng(), 32);
                self.hash_in_background(&password).await?
            }
            None => {
                return Err(DomainError::Invalid(
                    "provide a password or external authentication ID",
                ));
            }
        };
        let mut tx = self.begin_domain().await?;
        let roles = self.table("roles");
        let pivot = self.table("role_user");
        let users = self.table("users");
        let admin: u32 = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {roles} WHERE system_name='admin' FOR UPDATE"
        )))
        .fetch_one(&mut *tx)
        .await?;
        let mut seed = None;
        if initial {
            let accounts: Vec<(u32, String, u64)> = crate::db::query_as(AssertSqlSafe(format!(
                "SELECT u.id,u.email,(u.password='!') FROM {users} u
                JOIN {pivot} p ON p.user_id=u.id WHERE p.role_id=? FOR UPDATE"
            )))
            .bind(admin)
            .fetch_all(&mut *tx)
            .await?;
            for (id, email, placeholder) in accounts {
                let oxshelf_seed = ["admin@example.invalid", "admin@example.test"]
                    .iter()
                    .any(|address| email.eq_ignore_ascii_case(address));
                if seed.is_none()
                    && (email.eq_ignore_ascii_case("admin@admin.com") || (placeholder != 0 && oxshelf_seed))
                {
                    seed = Some((id, email));
                } else {
                    tx.rollback().await?;
                    return Ok(PreparedAdminProvision {
                        tx: None,
                        user_id: None,
                    });
                }
            }
        }
        let id = if let Some((id, old_email)) = seed {
            let slug = SlugGenerator(self)
                .user_slug(&mut tx, name.trim(), Some(id))
                .await?;
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {users} SET name=?,email=?,slug=?,password=?,email_confirmed=TRUE,remember_token=NULL,updated_at=CURRENT_TIMESTAMP WHERE id=?"
            ))).bind(name.trim()).bind(email.trim()).bind(slug).bind(&hash).bind(id).execute(&mut *tx).await?;
            let resets = self.table("password_resets");
            crate::db::query(AssertSqlSafe(format!(
                "DELETE FROM {resets} WHERE email IN (?,?)"
            )))
            .bind(old_email)
            .bind(email.trim())
            .execute(&mut *tx)
            .await?;
            let confirms = self.table("email_confirmations");
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {confirms} WHERE user_id=?")))
                .bind(id)
                .execute(&mut *tx)
                .await?;
            self.clear_invites(&mut tx, id).await?;
            self.mcp_oauth()
                .revoke_all_for_user_on(&mut tx, id, time::OffsetDateTime::now_utc())
                .await?;
            self.advance_security_epoch_on(&mut tx, id).await?;
            id
        } else {
            self.insert_user(
                &mut tx,
                &UserInput {
                    name,
                    email,
                    password,
                    role_ids: &[admin],
                },
                &hash,
                true,
            )
            .await?
        };
        self.save_user_metadata(&mut tx, id, Some(external.unwrap_or_default()), None)
            .await?;
        Ok(PreparedAdminProvision {
            tx: Some(tx),
            user_id: Some(id),
        })
    }

    /// Deletes only non-system, non-admin users, checking membership under the deletion lock.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// repo.delete_non_admin_user(actor, 42).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn delete_non_admin_user(&self, actor: &UserContext, id: u32) -> DomainResult<bool> {
        self.delete_user_inner(actor, id, None, true, false).await
    }

    /// Deletes an account and transfers entity ownership to the given user, or clears it.
    pub async fn delete_user(
        &self,
        actor: &UserContext,
        id: u32,
        new_owner: Option<u32>,
    ) -> DomainResult<()> {
        self.delete_user_inner(actor, id, new_owner, false, false)
            .await
            .map(|_| ())
    }

    /// Deletes the calling member's own account, protecting the last administrator and system accounts.
    pub async fn delete_own_account(&self, actor: &UserContext, new_owner: Option<u32>) -> DomainResult<()> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let owner = if actor.has(Permission::UsersManage) {
            new_owner
        } else {
            None
        };
        self.delete_user_inner(actor, actor.id(), owner, false, true)
            .await
            .map(|_| ())
    }

    async fn delete_user_inner(
        &self,
        actor: &UserContext,
        id: u32,
        new_owner: Option<u32>,
        non_admin_only: bool,
        self_delete: bool,
    ) -> DomainResult<bool> {
        if !self_delete {
            actor.require(Permission::UsersManage)?;
        }
        let mut tx = self.begin_domain().await?;
        let user = if non_admin_only {
            let users = self.table("users");
            let roles = self.table("roles");
            let pivot = self.table("role_user");
            let eligible: bool = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT EXISTS(SELECT 1 FROM {users} u WHERE u.id=? AND u.system_name IS NULL
                 AND NOT EXISTS(SELECT 1 FROM {pivot} p JOIN {roles} r ON r.id=p.role_id
                   WHERE p.user_id=u.id AND r.system_name='admin'))"
            )))
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            if !eligible {
                return Ok(false);
            }
            self.lock_account(&mut tx, id).await?
        } else {
            self.lock_account(&mut tx, id).await?
        };
        self.guard_admin(&mut tx, id, Some(&[]), actor).await?;
        if let Some(owner) = new_owner {
            if id == owner {
                return Err(DomainError::Invalid(
                    "cannot transfer ownership to the deleted user",
                ));
            }
            let users = self.table("users");
            crate::db::query_scalar::<u32>(AssertSqlSafe(format!(
                "SELECT id FROM {users} WHERE id=? FOR UPDATE"
            )))
            .bind(owner)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(DomainError::NotFound)?;
        }
        for table in [
            "api_tokens",
            "social_accounts",
            "favourites",
            "mfa_values",
            "watches",
            "email_confirmations",
            "user_invites",
            "views",
            "sessions",
        ] {
            let table = self.table(table);
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id=?")))
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        let mentions = self.table("mention_history");
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {mentions} WHERE from_user_id=? OR to_user_id=?"
        )))
        .bind(id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let resets = self.table("password_resets");
        let settings = self.table("settings");
        let users = self.table("users");
        let entities = self.table("entities");
        let affected_entities: Vec<Entity> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {entities} WHERE deleted_at IS NULL AND (owned_by=? OR created_by=? OR updated_by=?) ORDER BY id, type FOR UPDATE"
        )))
        .bind(id)
        .bind(id)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        for (table, cols) in [
            ("attachments", &["created_by", "updated_by"][..]),
            ("comments", &["created_by", "updated_by"]),
            ("deletions", &["deleted_by"]),
            ("entities", &["created_by", "updated_by"]),
            ("images", &["created_by", "updated_by"]),
            ("imports", &["created_by"]),
            ("page_revisions", &["created_by"]),
        ] {
            let table = self.table(table);
            for col in cols {
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {table} SET {col}=NULL WHERE {col}=?"
                )))
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
        }
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {resets} WHERE LOWER(email)=LOWER(?)"
        )))
        .bind(user.email)
        .execute(&mut *tx)
        .await?;
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {settings} WHERE setting_key LIKE ?"
        )))
        .bind(format!("user:{id}:%"))
        .execute(&mut *tx)
        .await?;
        let result = crate::db::query(AssertSqlSafe(format!(
            "UPDATE {entities} SET owned_by=? WHERE owned_by=?"
        )))
        .bind(new_owner)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        let snapshot = crate::webhooks::user_snapshot(self, &mut tx, id).await?;
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {users} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if result.rows_affected() > 0 {
            JointPermissionBuilder(self).rebuild(&mut tx, None, None).await?;
        }
        for previous in &affected_entities {
            self.emit_entity_event(&mut tx, EntityEvent::Updated(previous))
                .await?;
        }
        let mut event = self
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::USER_DELETE,
                ActivityDetail::Text(format!("({id}) {}", user.name)),
                None,
            )
            .await?;
        event.related_item = Some(snapshot);
        self.commit_with_activities(tx, [&event]).await?;
        Ok(true)
    }

    /// Resets all MFA methods for `id`, enforcing `users-manage` and the administrator guard.
    ///
    /// Deletes all MFA methods and database sessions, revokes MCP grants, and records the reset.
    /// Callers using file sessions must also invalidate the target user's other file sessions.
    pub async fn reset_user_mfa(&self, actor: &UserContext, id: u32) -> DomainResult<User> {
        actor.require(Permission::UsersManage)?;
        let mut tx = self.begin_domain().await?;
        let user = self.lock_account(&mut tx, id).await?;
        self.guard_admin(&mut tx, id, None, actor).await?;
        self.advance_security_epoch_on(&mut tx, id).await?;
        let mfa_values = self.table("mfa_values");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {mfa_values} WHERE user_id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let sessions = self.table("sessions");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {sessions} WHERE user_id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        self.mcp_oauth()
            .revoke_all_for_user_on(&mut tx, id, time::OffsetDateTime::now_utc())
            .await?;
        let mut event = self
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::USER_MFA_RESET,
                ActivityDetail::Text(format!("({id}) {}", user.name)),
                None,
            )
            .await?;
        event.related_item = Some(crate::webhooks::user_snapshot(self, &mut tx, id).await?);
        self.commit_with_activities(tx, [&event]).await?;
        Ok(user)
    }

    /// Consumes authenticated sign-in-code claims and returns the committed security epoch.
    ///
    /// The caller verifies the code's MAC first. Expiry is checked after the account lock is
    /// taken, so a code that expires while waiting cannot be consumed.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, claims: oxshelf_core::access::sign_in_code::Claims) -> oxshelf_core::DomainResult<()> {
    /// let committed = repo.redeem_sign_in_code(claims, || 100).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn redeem_sign_in_code(
        &self,
        claims: crate::access::sign_in_code::Claims,
        now: impl FnOnce() -> u64 + Send,
    ) -> DomainResult<Option<u64>> {
        let id = claims.user_id();
        let mut tx = self.begin_domain().await?;
        match self.lock_account(&mut tx, id).await {
            Ok(_) => {}
            Err(DomainError::NotFound | DomainError::Forbidden) => return Ok(None),
            Err(error) => return Err(error),
        }
        let epoch = self.security_epoch_on(&mut tx, id).await?;
        if now() >= claims.expires_at() || epoch != claims.epoch() {
            return Ok(None);
        }
        let next = self.advance_security_epoch_on(&mut tx, id).await?;
        tx.commit().await?;
        Ok(Some(next))
    }

    // Callers hold the account row lock for the lifetime of the transaction.
    pub(crate) async fn security_epoch_on(&self, db: &mut DbConn, id: u32) -> sqlx::Result<u64> {
        let settings = self.table("settings");
        let value: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT value FROM {settings} WHERE setting_key=? FOR UPDATE"
        )))
        .bind(security_epoch_key(id))
        .fetch_optional(&mut *db)
        .await?;
        value.map_or(Ok(0), |value| {
            value
                .parse()
                .map_err(|_| sqlx::Error::Protocol("invalid security epoch".into()))
        })
    }

    /// Advances the account's security epoch, ending its sessions and outstanding sign-in codes.
    // Callers hold the account row lock for the lifetime of the transaction.
    pub(crate) async fn advance_security_epoch_on(&self, db: &mut DbConn, id: u32) -> sqlx::Result<u64> {
        let next = self
            .security_epoch_on(db, id)
            .await?
            .checked_add(1)
            .ok_or_else(|| sqlx::Error::Protocol("security epoch overflow".into()))?;
        crate::settings::SettingsRepo::new(self)
            .set_on(db, &security_epoch_key(id), &serde_json::json!(next))
            .await?;
        Ok(next)
    }

    pub(crate) async fn lock_account(&self, db: &mut DbConn, id: u32) -> DomainResult<User> {
        let users = self.table("users");
        let user: User = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {USER_COLUMNS} FROM {users} WHERE id=? FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(DomainError::NotFound)?;
        if user.system_name.is_some() {
            return Err(DomainError::Forbidden);
        }
        Ok(user)
    }

    async fn sync_user_roles(&self, db: &mut DbConn, user: u32, roles: &[u32]) -> DomainResult<()> {
        let pivot = self.table("role_user");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {pivot} WHERE user_id=?")))
            .bind(user)
            .execute(&mut *db)
            .await?;
        for role in roles.iter().copied().collect::<BTreeSet<_>>() {
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {pivot} (user_id,role_id) VALUES (?,?)"
            )))
            .bind(user)
            .bind(role)
            .execute(&mut *db)
            .await?;
        }
        Ok(())
    }

    async fn authorize_roles(&self, actor: &UserContext, roles: &[u32]) -> DomainResult<()> {
        if actor.is_admin() {
            return Ok(());
        }
        let table = self.table("roles");
        let admin: u32 = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE system_name=?"
        )))
        .bind("admin")
        .fetch_one(&self.pool)
        .await?;
        if roles.contains(&admin) {
            return Err(DomainError::Forbidden);
        }
        if !actor.has(Permission::UserRolesManage) && !roles.is_empty() {
            return Err(DomainError::Forbidden);
        }
        Ok(())
    }

    pub(crate) async fn guard_admin(
        &self,
        db: &mut DbConn,
        id: u32,
        new_roles: Option<&[u32]>,
        actor: &UserContext,
    ) -> DomainResult<()> {
        let roles = self.table("roles");
        let pivot = self.table("role_user");
        let admin: u32 = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {roles} WHERE system_name=? FOR UPDATE"
        )))
        .bind("admin")
        .fetch_one(&mut *db)
        .await?;
        let ids: Vec<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT user_id FROM {pivot} WHERE role_id=? FOR UPDATE"
        )))
        .bind(admin)
        .fetch_all(&mut *db)
        .await?;
        if ids.contains(&id) && !actor.is_admin() {
            return Err(DomainError::Forbidden);
        }
        if ids.as_slice() == [id] && new_roles.is_some_and(|roles| !roles.contains(&admin)) {
            return Err(DomainError::Invalid("cannot remove the last admin"));
        }
        Ok(())
    }
}

impl Repository {
    /// Finds a profile by its public slug, excluding system accounts.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
    /// let profile = repo.user_by_slug("sam").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn user_by_slug(&self, slug: &str) -> DomainResult<Option<User>> {
        let users = self.table("users");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT {USER_COLUMNS} FROM {users} WHERE LOWER(slug)=LOWER(?) AND (system_name IS NULL OR system_name='')"
        )))
        .bind(slug)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Updates the member's own profile without writing role membership.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// repo.update_profile(actor, "Sam", None).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_profile(
        &self,
        actor: &UserContext,
        name: &str,
        email: Option<&str>,
    ) -> DomainResult<()> {
        self.update_profile_inner(actor, name, email, None, None).await
    }

    /// Updates the member's own profile, optional language preference, and avatar in one transaction.
    pub async fn update_profile_with_avatar(
        &self,
        actor: &UserContext,
        disks: &crate::media::MediaStorage,
        name: &str,
        email: Option<&str>,
        language: Option<&str>,
        avatar: crate::entities::FieldUpdate<Option<crate::media::PreparedAvatar>>,
    ) -> DomainResult<()> {
        self.update_profile_inner(actor, name, email, language, Some((disks, avatar)))
            .await
    }

    async fn update_profile_inner(
        &self,
        actor: &UserContext,
        name: &str,
        email: Option<&str>,
        language: Option<&str>,
        avatar: Option<(
            &crate::media::MediaStorage,
            crate::entities::FieldUpdate<Option<crate::media::PreparedAvatar>>,
        )>,
    ) -> DomainResult<()> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let (images, avatar_change) = match avatar {
            Some((disks, change)) => (Some(crate::media::ImageService::new(self, disks)), Some(change)),
            None => (None, None),
        };
        let mut created = Vec::new();
        let mut commit_attempted = false;
        let result: DomainResult<Option<u32>> = async {
            let mut tx = self.begin_domain().await?;
            let user = self.lock_account(&mut tx, actor.id()).await?;
            let email = email
                .filter(|_| actor.has(Permission::UsersManage))
                .unwrap_or(&user.email)
                .trim();
            validate(name, email)?;
            let slug = if name.trim() != user.name {
                SlugGenerator(self)
                    .user_slug(&mut tx, name, Some(user.id))
                    .await?
            } else {
                user.slug
            };
            let users = self.table("users");
            let taken: bool = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT EXISTS(SELECT 1 FROM {users} WHERE LOWER(email)=LOWER(?) AND id<>?)"
            )))
            .bind(email)
            .bind(user.id)
            .fetch_one(&mut *tx)
            .await?;
            if taken {
                return Err(DomainError::Invalid("email address already in use"));
            }
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {users} SET name=?,slug=?,email=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
            )))
            .bind(name.trim())
            .bind(slug)
            .bind(email)
            .bind(user.id)
            .execute(&mut *tx)
            .await?;
            if email != user.email {
                let resets = self.table("password_resets");
                let confirmations = self.table("email_confirmations");
                crate::db::query(AssertSqlSafe(format!(
                    "DELETE FROM {resets} WHERE LOWER(email)=LOWER(?)"
                )))
                .bind(&user.email)
                .execute(&mut *tx)
                .await?;
                crate::db::query(AssertSqlSafe(format!(
                    "DELETE FROM {confirmations} WHERE user_id=?"
                )))
                .bind(user.id)
                .execute(&mut *tx)
                .await?;
                self.clear_invites(&mut tx, user.id).await?;
            }
            if let Some(language) = language {
                SettingsRepo::new(self)
                    .set_on(
                        &mut tx,
                        &format!("user:{}:language", user.id),
                        &serde_json::json!(language),
                    )
                    .await?;
            }
            let old_avatar = match (&images, avatar_change) {
                (Some(images), Some(crate::entities::FieldUpdate::Set(avatar))) => {
                    images
                        .change_user_avatar_on(&mut tx, user.id, avatar, &mut created)
                        .await?
                }
                _ => None,
            };
            let mut event = self
                .record_activity_with_ip(
                    &mut tx,
                    actor.id(),
                    ActivityType::USER_UPDATE,
                    ActivityDetail::Text(format!("({}) {}", user.id, name.trim())),
                    None,
                )
                .await?;
            event.related_item = Some(crate::webhooks::user_snapshot(self, &mut tx, user.id).await?);
            commit_attempted = true;
            self.commit_with_activities(tx, [&event]).await?;
            Ok(old_avatar)
        }
        .await;
        match result {
            Ok(old_avatar) => {
                if let (Some(images), Some(old)) = (&images, old_avatar)
                    && let Err(error) = images.cleanup_replaced_avatar(old).await
                {
                    log::warn!("Failed to clean up replaced avatar {old}: {error}");
                }
                Ok(())
            }
            Err(error) => {
                if let Some(images) = &images {
                    if commit_attempted {
                        images.clean_created_after_uncertain_commit(&created).await;
                    } else {
                        images.clean_created(&created).await;
                    }
                }
                Err(error)
            }
        }
    }
}

impl Repository {
    /// Finds at most 20 accounts for the user picker of an authorized member.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let matches = repo.users_for_picker(actor, "Sam").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn users_for_picker(&self, actor: &UserContext, search: &str) -> DomainResult<Vec<User>> {
        if actor.is_guest()
            || ![
                Permission::UsersManage,
                Permission::RestrictionsManageOwn,
                Permission::RestrictionsManageAll,
            ]
            .into_iter()
            .any(|permission| actor.has(permission))
        {
            return Err(DomainError::Forbidden);
        }
        self.picker_candidates(search).await
    }

    /// Lists mention candidates for a member with an editor grant.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let matches = repo.editor_mention_candidates(actor, "Jane").await?;
    /// assert!(matches.len() <= 20);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn editor_mention_candidates(
        &self,
        actor: &UserContext,
        search: &str,
    ) -> DomainResult<Vec<User>> {
        actor.require_editor_grant()?;
        self.picker_candidates(search).await
    }

    async fn picker_candidates(&self, search: &str) -> DomainResult<Vec<User>> {
        let users = self.table("users");
        let mut query = QueryBuilder::new(format!("SELECT {USER_COLUMNS} FROM {users} WHERE "));
        self.kind().contains_text(&mut query, "name", search, true);
        query.push(" ORDER BY name,id LIMIT 20");
        Ok(query.build_query_as().fetch_all(&self.pool).await?)
    }
}

/// Uncommitted administrator provisioning transaction ready for commit or rollback.
pub struct PreparedAdminProvision {
    tx: Option<DbTx>,
    user_id: Option<u32>,
}

impl PreparedAdminProvision {
    /// Commits the prepared administrator transaction and returns the created or updated user ID.
    ///
    /// ```no_run
    /// # async fn example(prepared: oxshelf_core::users::PreparedAdminProvision) -> oxshelf_core::DomainResult<Option<u32>> {
    /// prepared.commit().await
    /// # }
    /// ```
    pub async fn commit(mut self) -> DomainResult<Option<u32>> {
        if let Some(tx) = self.tx.take() {
            tx.commit().await?;
        }
        Ok(self.user_id)
    }

    /// Rolls back the prepared administrator transaction without creating or updating an account.
    ///
    /// ```no_run
    /// # async fn example(prepared: oxshelf_core::users::PreparedAdminProvision) -> oxshelf_core::DomainResult<()> {
    /// prepared.rollback().await
    /// # }
    /// ```
    pub async fn rollback(mut self) -> DomainResult<()> {
        if let Some(tx) = self.tx.take() {
            tx.rollback().await?;
        }
        Ok(())
    }
}

fn security_epoch_key(id: u32) -> String {
    format!("user:{id}:security_epoch")
}
