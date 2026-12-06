//! Standard password authentication, principal loading, and single-use account tokens.

use crate::{
    DomainError, DomainResult,
    models::User,
    permissions::Permission,
    repository::Repository,
    settings::{SettingsRepo, integer, truthy},
    users::UserInput,
};
use rand::distr::{Alphanumeric, SampleString};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, MySqlConnection};
use std::collections::HashSet;

const DUMMY_HASH: &str = "$2y$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy";

/// Returns a PHP-compatible `$2y$` bcrypt hash. This is CPU-bound.
///
/// ```
/// use oxshelf_core::auth::{hash_password, verify_password};
/// let hash = hash_password("example password")?;
/// assert!(hash.starts_with("$2y$"));
/// assert!(verify_password("example password", &hash));
/// # Ok::<(), oxshelf_core::DomainError>(())
/// ```
pub fn hash_password(password: &str) -> DomainResult<String> {
    if password.is_empty() || password.len() > 72 || password.as_bytes().contains(&0) {
        return Err(DomainError::Invalid("password must be 1–72 bytes with no NUL"));
    }
    bcrypt::non_truncating_hash_with_result(password, 10)
        .map(|parts| parts.format_for_version(bcrypt::Version::TwoY))
        .map_err(|_| DomainError::Password)
}

/// Checks a bcrypt verifier, rejecting empty and unusable passwords and hashes.
pub fn verify_password(password: &str, hash: &str) -> bool {
    // All rejected input takes the bcrypt path as well, including malformed DB verifiers.
    let acceptable = !password.is_empty() && password.len() <= 72 && !password.as_bytes().contains(&0);
    let valid_format = hash.parse::<bcrypt::HashParts>().is_ok();
    let candidate = if valid_format { hash } else { DUMMY_HASH };
    let password = if acceptable { password } else { "" };
    let result = bcrypt::verify(password, candidate).unwrap_or(false);
    result && acceptable && valid_format
}

pub(crate) async fn hash_in_background(password: &str) -> DomainResult<String> {
    let password = password.to_owned();
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|_| DomainError::Password)?
}

/// User identity and an authorization snapshot loaded once for a request.
#[derive(Clone)]
pub struct UserContext {
    user: User,
    roles: Vec<u32>,
    grants: HashSet<String>,
    admin: bool,
}

/// Authenticated or public account context. Passwords and tokens are never returned.
pub type AuthUser = UserContext;

impl UserContext {
    /// Returns public account metadata.
    pub fn user(&self) -> &User {
        &self.user
    }
    /// Returns the account ID.
    pub fn id(&self) -> u32 {
        self.user.id
    }
    /// Returns role IDs assigned to the user.
    pub fn role_ids(&self) -> &[u32] {
        &self.roles
    }
    /// Returns whether the account represents guests.
    pub fn is_guest(&self) -> bool {
        self.user.system_name.as_deref() == Some("public")
    }
    /// Returns whether a system admin role is assigned.
    pub fn is_admin(&self) -> bool {
        self.admin
    }
    /// Iterates over effective permission names, including custom stored names.
    pub fn permission_names(&self) -> impl Iterator<Item = &str> {
        self.grants.iter().map(String::as_str)
    }

    /// Checks a named role permission.
    pub fn has(&self, permission: Permission) -> bool {
        self.has_name(permission.as_str())
    }
    /// Checks a stored role permission name, including installation-specific names.
    pub fn has_name(&self, name: &str) -> bool {
        self.grants.contains(name)
    }

    pub(crate) fn require(&self, permission: Permission) -> DomainResult<()> {
        if self.has(permission) {
            Ok(())
        } else {
            Err(DomainError::Forbidden)
        }
    }
}

/// Result of registration. Send the confirmation token only to the registered address.
pub struct Registration {
    /// Newly created account metadata.
    pub user: User,
    /// Single-use email confirmation token, if required.
    pub confirmation_token: Option<String>,
}

/// The kinds of short-lived account token.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AccountToken {
    /// An email confirmation good for 24 hours.
    EmailConfirmation,
    /// An account invitation good for two weeks.
    Invite,
}

impl AccountToken {
    fn table(self) -> &'static str {
        match self {
            Self::EmailConfirmation => "email_confirmations",
            Self::Invite => "user_invites",
        }
    }
    fn hours(self) -> u32 {
        match self {
            Self::EmailConfirmation => 24,
            Self::Invite => 336,
        }
    }
}

fn token() -> String {
    Alphanumeric.sample_string(&mut rand::rng(), 40)
}
fn digest(raw: &str) -> String {
    Sha256::digest(raw.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Repository {
    /// Loads a user and their current role grants.
    pub async fn user_context(&self, id: u32) -> DomainResult<UserContext> {
        let user = self.user(id).await?.ok_or(DomainError::NotFound)?;
        let pivot = self.prefix.table("role_user");
        let roles = self.prefix.table("roles");
        let perms = self.prefix.table("role_permissions");
        let role_perms = self.prefix.table("permission_role");
        let rows: Vec<(u32, String, Option<String>)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT r.id,r.system_name,p.name FROM {pivot} u JOIN {roles} r ON r.id=u.role_id LEFT JOIN {role_perms} rp ON rp.role_id=r.id LEFT JOIN {perms} p ON p.id=rp.permission_id WHERE u.user_id=? ORDER BY r.id"
        ))).bind(id).fetch_all(&self.pool).await?;
        let mut roles = Vec::new();
        let mut grants = HashSet::new();
        let mut admin = false;
        for (role, system_name, permission) in rows {
            if roles.last() != Some(&role) {
                roles.push(role);
            }
            admin |= system_name == "admin";
            if let Some(permission) = permission {
                grants.insert(permission);
            }
        }
        Ok(UserContext {
            user,
            roles,
            grants,
            admin,
        })
    }

    /// Loads the public system user independently of the app-public web setting.
    pub async fn public_user(&self) -> DomainResult<UserContext> {
        let table = self.prefix.table("users");
        let id = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE system_name=?"
        )))
        .bind("public")
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DomainError::NotFound)?;
        self.user_context(id).await
    }

    /// Verifies login credentials. Missing, disabled, unconfirmed and public accounts take the bcrypt path and return the same failure.
    /// Accounts requiring MFA cannot use the password-only flow.
    pub async fn authenticate(&self, email: &str, password: &str) -> DomainResult<Option<AuthUser>> {
        let users = self.prefix.table("users");
        let row: Option<(u32, String)> = sqlx::query_as(AssertSqlSafe(format!("SELECT id,password FROM {users} WHERE email=? AND (system_name IS NULL OR system_name<>?) AND email_confirmed=?")))
            .bind(email.trim()).bind("public").bind(true).fetch_optional(&self.pool).await?;
        let (id, hash) = match row {
            Some((id, hash)) => (Some(id), hash),
            None => (None, DUMMY_HASH.to_owned()),
        };
        let password = password.to_owned();
        let valid = tokio::task::spawn_blocking(move || verify_password(&password, &hash))
            .await
            .map_err(|_| DomainError::Password)?;
        match id.filter(|_| valid) {
            Some(id) => match self.user_context(id).await {
                Ok(ctx) if !ctx.is_guest() && ctx.user().email_confirmed => {
                    let values = self.prefix.table("mfa_values");
                    let roles = self.prefix.table("roles");
                    let membership = self.prefix.table("role_user");
                    let mfa: bool = sqlx::query_scalar(AssertSqlSafe(format!(
                        "SELECT EXISTS(SELECT 1 FROM {values} WHERE user_id=?) OR EXISTS(SELECT 1 FROM {roles} r JOIN {membership} m ON m.role_id=r.id WHERE m.user_id=? AND r.mfa_enforced=?)"
                    ))).bind(id).bind(id).bind(true).fetch_one(&self.pool).await?;
                    Ok((!mfa).then_some(ctx))
                }
                Ok(_) | Err(DomainError::NotFound) => Ok(None),
                Err(err) => Err(err),
            },
            None => Ok(None),
        }
    }

    /// Registers a standard account with the configured default role when sign-ups are enabled.
    pub async fn register(&self, name: &str, email: &str, password: &str) -> DomainResult<Registration> {
        let settings = SettingsRepo(self);
        if !truthy(&settings.get("registration-enabled").await?) {
            return Err(DomainError::Forbidden);
        }
        let hash = hash_in_background(password).await?;
        let mut tx = self.pool.begin().await?;
        self.lock_domain(&mut tx).await?;
        if !truthy(&settings.get_on(&mut tx, "registration-enabled").await?) {
            return Err(DomainError::Forbidden);
        }
        let restriction = settings.get_on(&mut tx, "registration-restrict").await?;
        if let Some(domains) = restriction.as_str().filter(|s| !s.is_empty()) {
            let domain = email.trim().rsplit_once('@').map(|(_, d)| d);
            if !domains.split(',').any(|allowed| Some(allowed.trim()) == domain) {
                return Err(DomainError::Forbidden);
            }
        }
        let confirm =
            truthy(&restriction) || truthy(&settings.get_on(&mut tx, "registration-confirmation").await?);
        let role = integer(&settings.get_on(&mut tx, "registration-role").await?)
            .or(integer(
                &settings.get_on(&mut tx, "registration-default-role").await?,
            ))
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0);
        let mut roles = Vec::new();
        if let Some(id) = role {
            let table = self.prefix.table("roles");
            let system: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
                "SELECT system_name FROM {table} WHERE id=? FOR UPDATE"
            )))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            match system.as_deref() {
                Some("") => roles.push(id),
                Some(_) => {
                    return Err(DomainError::Invalid(
                        "registration role must not be a system role",
                    ));
                }
                None => return Err(DomainError::Invalid("registration role does not exist")),
            }
        }
        let input = UserInput {
            name,
            email,
            password: None,
            role_ids: &roles,
        };
        let id = self.insert_user(&mut tx, &input, &hash, !confirm).await?;
        let confirmation_token = if confirm {
            Some(
                self.issue_account_token(&mut tx, id, AccountToken::EmailConfirmation)
                    .await?,
            )
        } else {
            None
        };
        tx.commit().await?;
        let user = self.user(id).await?.ok_or(DomainError::NotFound)?;
        Ok(Registration {
            user,
            confirmation_token,
        })
    }

    async fn issue_account_token(
        &self,
        db: &mut MySqlConnection,
        user: u32,
        kind: AccountToken,
    ) -> DomainResult<String> {
        let table = self.prefix.table(kind.table());
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id=?")))
            .bind(user)
            .execute(&mut *db)
            .await?;
        let raw = token();
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (user_id, token, created_at, updated_at) VALUES (?,?,NOW(),NOW())"
        )))
        .bind(user)
        .bind(digest(&raw))
        .execute(db)
        .await?;
        Ok(raw)
    }

    /// Creates a fresh invitation for a non-public account.
    pub async fn create_invite(&self, actor: &UserContext, user: u32) -> DomainResult<String> {
        actor.require(Permission::UsersManage)?;
        let mut tx = self.pool.begin().await?;
        self.lock_account(&mut tx, user).await?;
        let token = self
            .issue_account_token(&mut tx, user, AccountToken::Invite)
            .await?;
        tx.commit().await?;
        Ok(token)
    }

    /// Verifies an invitation or confirmation token without consuming it.
    pub async fn verify_account_token(&self, kind: AccountToken, token: &str) -> DomainResult<Option<u32>> {
        let mut db = self.pool.acquire().await?;
        self.find_account_token(&mut db, kind, token, false).await
    }

    async fn find_account_token(
        &self,
        db: &mut MySqlConnection,
        kind: AccountToken,
        raw: &str,
        lock: bool,
    ) -> DomainResult<Option<u32>> {
        if !matches!(raw.len(), 24 | 25 | 40) || !raw.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Ok(None);
        }
        let table = self.prefix.table(kind.table());
        let users = self.prefix.table("users");
        let locking = if lock { " FOR UPDATE" } else { "" };
        Ok(sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT u.id FROM {table} t JOIN {users} u ON t.user_id=u.id WHERE (t.token=? OR t.token=?) AND (BINARY t.token=BINARY ? OR BINARY t.token=BINARY ?) AND (u.system_name IS NULL OR u.system_name<>?) AND t.created_at>=DATE_SUB(NOW(), INTERVAL ? HOUR) LIMIT 1{locking}"
        ))).bind(digest(raw)).bind(raw).bind(digest(raw)).bind(raw).bind("public").bind(kind.hours()).fetch_optional(db).await?)
    }

    /// Consumes an email confirmation token and enables login.
    pub async fn confirm_email(&self, token: &str) -> DomainResult<bool> {
        self.consume_account_token(AccountToken::EmailConfirmation, token, None)
            .await
    }

    /// Consumes an invite, activates the account and sets its password.
    pub async fn consume_invite(&self, token: &str, password: &str) -> DomainResult<bool> {
        let hash = hash_in_background(password).await?;
        self.consume_account_token(AccountToken::Invite, token, Some(&hash))
            .await
    }

    async fn consume_account_token(
        &self,
        kind: AccountToken,
        token: &str,
        hash: Option<&str>,
    ) -> DomainResult<bool> {
        let mut tx = self.pool.begin().await?;
        let Some(user) = self.find_account_token(&mut tx, kind, token, true).await? else {
            return Ok(false);
        };
        let users = self.prefix.table("users");
        let table = self.prefix.table(kind.table());
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email_confirmed=?, password=COALESCE(?,password), updated_at=NOW() WHERE id=?"
        )))
        .bind(true)
        .bind(hash)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id=?")))
            .bind(user)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Issues a one-hour password reset token for a known non-public account.
    /// Web callers must return the same response even when no token is issued.
    pub async fn create_password_reset(&self, email: &str) -> DomainResult<Option<String>> {
        let users = self.prefix.table("users");
        let table = self.prefix.table("password_resets");
        let mut tx = self.pool.begin().await?;
        let email: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT email FROM {users} WHERE email=? AND (system_name IS NULL OR system_name<>?) FOR UPDATE"
        )))
        .bind(email.trim())
        .bind("public")
        .fetch_optional(&mut *tx)
        .await?;
        let Some(email) = email else {
            return Ok(None);
        };
        let token = token();
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE email=?")))
            .bind(&email)
            .execute(&mut *tx)
            .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (email,token,created_at) VALUES (?,?,NOW())"
        )))
        .bind(email)
        .bind(digest(&token))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(token))
    }

    /// Verifies a reset token without consuming it.
    pub async fn verify_password_reset(&self, email: &str, token: &str) -> DomainResult<bool> {
        let mut db = self.pool.acquire().await?;
        self.reset_matches(&mut db, email, token).await
    }

    async fn reset_matches(&self, db: &mut MySqlConnection, email: &str, token: &str) -> DomainResult<bool> {
        let table = self.prefix.table("password_resets");
        let stored: Option<String> = sqlx::query_scalar(AssertSqlSafe(format!("SELECT token FROM {table} WHERE email=? AND created_at>=DATE_SUB(NOW(), INTERVAL ? MINUTE) ORDER BY created_at DESC LIMIT 1")))
            .bind(email).bind(60u32).fetch_optional(db).await?;
        let Some(stored) = stored else {
            return Ok(false);
        };
        // New rows use a high-entropy token digest. Legacy Laravel brokers use bcrypt.
        if stored.starts_with("$2") {
            let token = token.to_owned();
            return tokio::task::spawn_blocking(move || verify_password(&token, &stored))
                .await
                .map_err(|_| DomainError::Password);
        }
        use subtle::ConstantTimeEq;
        Ok(bool::from(stored.as_bytes().ct_eq(digest(token).as_bytes())))
    }

    /// Atomically changes the password and consumes the reset token.
    pub async fn consume_password_reset(
        &self,
        email: &str,
        token: &str,
        password: &str,
    ) -> DomainResult<bool> {
        let users = self.prefix.table("users");
        let table = self.prefix.table("password_resets");
        let hash = hash_in_background(password).await?;
        let mut tx = self.pool.begin().await?;
        let id: Option<u32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {users} WHERE email=? AND (system_name IS NULL OR system_name<>?) FOR UPDATE"
        )))
        .bind(email)
        .bind("public")
        .fetch_optional(&mut *tx)
        .await?;
        let Some(id) = id else {
            return Ok(false);
        };
        if !self.reset_matches(&mut tx, email, token).await? {
            return Ok(false);
        }
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {users} SET password=?,remember_token=NULL,updated_at=NOW() WHERE id=?"
        )))
        .bind(hash)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE email=?")))
            .bind(email)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bcrypt_php_format() {
        // PHP password_hash("password", PASSWORD_BCRYPT, ["cost" => 10]).
        assert!(verify_password(
            "password",
            "$2y$10$zX1zHolttuUCKY0ghy3V5.QbelXZHkJ4dA7PVOIkxJNOO/.YG777q"
        ));
        assert!(!verify_password("password", "!"));
        assert!(!verify_password("password", ""));
    }
}
