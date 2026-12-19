//! Standard password authentication, principal loading, and single-use account tokens.

use crate::db::DbConn;
use crate::{
    DomainError, DomainResult,
    activity::{ActivityDetail, ActivityType},
    config::OxShelfConfig,
    models::User,
    permissions::Permission,
    repository::Repository,
    settings::{SettingsRepo, truthy},
    users::UserInput,
};
use hmac::{Hmac, KeyInit, Mac};
use rand::distr::{Alphanumeric, SampleString};
use sha2::{Digest, Sha256};
use sqlx::AssertSqlSafe;
use std::collections::HashSet;
use subtle::ConstantTimeEq;

const DUMMY_HASH_BODY: &str = "N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy";
const BCRYPT_COSTS: std::ops::RangeInclusive<u32> = 4..=31;

/// Returns the lowercase hexadecimal SHA-256 digest of `bytes`.
///
/// ```
/// let digest = oxshelf_core::auth::sha256_hex(b"oxshelf");
/// assert_eq!(digest.len(), 64);
/// assert_eq!(digest, oxshelf_core::auth::sha256_hex(b"oxshelf"));
/// ```
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Deterministically derives an Oxwire session-binding secret for an existing
/// session that predates explicit `_oxwire_bind` pre-seeding, so concurrent
/// first mounts on the same session agree on one binding value.
///
/// ```
/// let key = [0x42u8; 32];
/// let first = oxshelf_core::auth::derive_session_binding(&key, "session-id", "csrf-token");
/// let second = oxshelf_core::auth::derive_session_binding(&key, "session-id", "csrf-token");
/// assert_eq!(first, second);
/// assert_eq!(first.len(), 64);
/// ```
pub fn derive_session_binding(key: &[u8; 32], session_id: &str, csrf: &str) -> String {
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(key) else {
        return String::new();
    };
    mac.update(b"oxshelf wire session binding\0");
    mac.update(&(session_id.len() as u64).to_be_bytes());
    mac.update(session_id.as_bytes());
    mac.update(b"\0");
    mac.update(&(csrf.len() as u64).to_be_bytes());
    mac.update(csrf.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[derive(Clone)]
pub(crate) struct AuthPolicy {
    method: String,
    cost: u32,
}

impl Default for AuthPolicy {
    fn default() -> Self {
        Self {
            method: "standard".into(),
            cost: bcrypt::DEFAULT_COST,
        }
    }
}

impl AuthPolicy {
    fn from_config(config: &OxShelfConfig) -> Self {
        Self {
            method: config.auth_method().as_str().into(),
            cost: config
                .get("BCRYPT_ROUNDS")
                .and_then(|value| value.parse().ok())
                .filter(|cost| BCRYPT_COSTS.contains(cost))
                .unwrap_or(bcrypt::DEFAULT_COST),
        }
    }
}

fn dummy_hash(cost: u32) -> String {
    format!("$2y${cost:02}${DUMMY_HASH_BODY}")
}

fn valid_bcrypt(hash: &str) -> bool {
    hash.parse::<bcrypt::HashParts>()
        .is_ok_and(|parts| BCRYPT_COSTS.contains(&parts.get_cost()))
}

fn has_usable_password(password: &str) -> bool {
    !matches!(password, "" | "!")
}

/// Returns a PHP-compatible `$2y$` bcrypt hash at cost 12. This is CPU-bound.
///
/// New passwords need at least eight characters and at most 71 UTF-8 bytes,
/// with no NUL. The non-truncating bcrypt API reserves the last byte for NUL.
///
/// ```
/// use oxshelf_core::auth::{hash_password, verify_password};
/// let hash = hash_password("example password")?;
/// assert!(hash.starts_with("$2y$12$"));
/// assert!(verify_password("example password", &hash));
/// # Ok::<(), oxshelf_core::DomainError>(())
/// ```
pub fn hash_password(password: &str) -> DomainResult<String> {
    hash_with_cost(password, bcrypt::DEFAULT_COST)
}

fn hash_with_cost(password: &str, cost: u32) -> DomainResult<String> {
    if password.chars().count() < 8 || password.len() > 71 || password.as_bytes().contains(&0) {
        return Err(DomainError::Invalid(
            "password must be at least 8 characters and at most 71 bytes, with no NUL",
        ));
    }
    bcrypt::non_truncating_hash_with_result(password, cost)
        .map(|parts| parts.format_for_version(bcrypt::Version::TwoY))
        .map_err(|_| DomainError::Password)
}

/// Checks a bcrypt verifier. Legacy passwords can be shorter than eight characters
/// and can use all 72 bytes, as in PHP bcrypt.
pub fn verify_password(password: &str, hash: &str) -> bool {
    verify_with_cost(password, Some(hash), bcrypt::DEFAULT_COST)
}

fn verify_with_cost(password: &str, hash: Option<&str>, cost: u32) -> bool {
    let acceptable = !password.is_empty() && password.len() <= 72 && !password.as_bytes().contains(&0);
    if let Some(hash) = hash.filter(|hash| acceptable && valid_bcrypt(hash)) {
        bcrypt::verify(password, hash).unwrap_or(false)
    } else {
        let _ = bcrypt::verify("", &dummy_hash(cost));
        false
    }
}

/// User identity and an authorization snapshot loaded once for a request.
#[derive(Clone)]
pub struct UserContext {
    user: User,
    roles: Vec<u32>,
    grants: HashSet<String>,
    admin: bool,
    credential: Option<[u8; 32]>,
    security_epoch: u64,
}

/// Authenticated or public account context. Passwords and tokens are never returned.
pub type AuthUser = UserContext;

impl UserContext {
    #[cfg(test)]
    pub(crate) fn guest_fixture() -> Self {
        Self {
            user: User {
                id: 0,
                name: "Guest".into(),
                email: String::new(),
                slug: "guest".into(),
                external_auth_id: String::new(),
                system_name: Some("public".into()),
                email_confirmed: false,
            },
            roles: Vec::new(),
            grants: HashSet::new(),
            admin: false,
            credential: None,
            security_epoch: 0,
        }
    }

    /// Security epoch captured with this authenticated session candidate.
    ///
    /// ```
    /// # fn epoch(user: &oxshelf_core::auth::UserContext) -> u64 {
    /// user.security_epoch()
    /// # }
    /// ```
    pub fn security_epoch(&self) -> u64 {
        self.security_epoch
    }

    /// Returns a credential binding keyed to a session's random CSRF secret.
    /// A context loaded only for authorization has no authenticated credential.
    ///
    /// ```
    /// # fn binding(user: &oxshelf_core::auth::UserContext, key: &[u8]) -> Option<String> {
    /// user.session_fingerprint(key)
    /// # }
    /// ```
    pub fn session_fingerprint(&self, key: &[u8]) -> Option<String> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
        mac.update(b"oxshelf session credential");
        mac.update(&self.id().to_be_bytes());
        mac.update(&self.credential?);
        // Keep pre-upgrade bindings valid at epoch zero, but also bind pending MFA
        // logins and verified markers to the epoch once the account has been reset.
        if self.security_epoch != 0 {
            mac.update(&self.security_epoch.to_be_bytes());
        }
        Some(
            mac.finalize()
                .into_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        )
    }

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

    pub(crate) fn require_editor_grant(&self) -> DomainResult<()> {
        if !self.is_guest()
            && (self.is_admin() || self.has(Permission::PageUpdateAll) || self.has(Permission::PageUpdateOwn))
        {
            Ok(())
        } else {
            Err(DomainError::Forbidden)
        }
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

fn restricted_registration(value: &serde_json::Value) -> bool {
    value.as_str().is_some_and(|domains| !domains.is_empty())
}

impl Repository {
    /// Applies `AUTH_METHOD`, `BCRYPT_ROUNDS`, `APP_TIMEZONE`, and `APP_URL` to domain operations.
    /// Without overrides, local registration is enabled by the standard auth
    /// method (subject to registration settings) and bcrypt uses cost 12.
    ///
    /// ```no_run
    /// # fn configure(repo: oxshelf_core::repository::Repository, config: &oxshelf_core::config::OxShelfConfig) {
    /// let repo = repo.with_auth_options(config);
    /// # let _ = repo;
    /// # }
    /// ```
    pub fn with_auth_options(mut self, config: &OxShelfConfig) -> Self {
        self.auth = AuthPolicy::from_config(config);
        self.app_timezone = config.app_timezone().clone();
        self.app_base_url = config.url(&[]).ok().map(|mut url| {
            url.set_query(None);
            url.set_fragment(None);
            if !url.path().ends_with('/') {
                let path = format!("{}/", url.path());
                url.set_path(&path);
            }
            url
        });
        self
    }

    pub(crate) async fn hash_in_background(&self, password: &str) -> DomainResult<String> {
        let password = password.to_owned();
        let cost = self.auth.cost;
        tokio::task::spawn_blocking(move || hash_with_cost(&password, cost))
            .await
            .map_err(|_| DomainError::Password)?
    }

    pub(crate) async fn confirmation_required(&self) -> DomainResult<bool> {
        let settings = SettingsRepo(self);
        Ok(truthy(&settings.get("registration-confirmation").await?)
            || restricted_registration(&settings.get("registration-restrict").await?))
    }

    /// Loads a user and their current role grants.
    pub async fn user_context(&self, id: u32) -> DomainResult<UserContext> {
        self.user_context_on(&mut self.pool.acquire().await?, id).await
    }

    pub(crate) async fn user_context_on(
        &self,
        db: &mut crate::db::DbConn,
        id: u32,
    ) -> DomainResult<UserContext> {
        let users = self.table("users");
        let columns = crate::users::USER_COLUMNS;
        let user = crate::db::query_as(AssertSqlSafe(format!("SELECT {columns} FROM {users} WHERE id=?")))
            .bind(id)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(DomainError::NotFound)?;
        let pivot = self.table("role_user");
        let roles = self.table("roles");
        let perms = self.table("role_permissions");
        let role_perms = self.table("permission_role");
        let rows: Vec<(u32, String, Option<String>)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT r.id,r.system_name,p.name FROM {pivot} u JOIN {roles} r ON r.id=u.role_id LEFT JOIN {role_perms} rp ON rp.role_id=r.id LEFT JOIN {perms} p ON p.id=rp.permission_id WHERE u.user_id=? ORDER BY r.id"
        ))).bind(id).fetch_all(&mut *db).await?;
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
            credential: None,
            security_epoch: 0,
        })
    }

    /// Loads the public system user independently of the app-public web setting.
    pub async fn public_user(&self) -> DomainResult<UserContext> {
        let table = self.table("users");
        let id = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE system_name=?"
        )))
        .bind("public")
        .fetch_optional(&self.pool)
        .await?
        .ok_or(DomainError::NotFound)?;
        self.user_context(id).await
    }

    /// Verifies login credentials. Missing, disabled and public accounts take
    /// the bcrypt path and return the same failure. Unconfirmed accounts fail
    /// when registration settings require confirmation. Accounts requiring MFA
    /// cannot use the password-only flow.
    pub async fn authenticate(&self, email: &str, password: &str) -> DomainResult<Option<AuthUser>> {
        let users = self.table("users");
        let require_confirmed = self.confirmation_required().await?;
        let row: Option<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!("SELECT id,password FROM {users} WHERE LOWER(email)=LOWER(?) AND (system_name IS NULL OR system_name<>?) AND (NOT ? OR email_confirmed=?)")))
            .bind(email.trim()).bind("public").bind(require_confirmed).bind(true).fetch_optional(&self.pool).await?;
        let (id, hash) = match row {
            Some((id, hash)) => (Some(id), Some(hash)),
            None => (None, None),
        };
        let credential = hash
            .as_ref()
            .map(|hash| <[u8; 32]>::from(Sha256::digest(hash.as_bytes())));
        let password = password.to_owned();
        let cost = self.auth.cost;
        let valid = tokio::task::spawn_blocking(move || verify_with_cost(&password, hash.as_deref(), cost))
            .await
            .map_err(|_| DomainError::Password)?;
        let Some(id) = id.filter(|_| valid) else {
            return Ok(None);
        };
        Ok(self
            .session_user(id)
            .await?
            .filter(|user| user.credential == credential))
    }

    /// Verifies email/password credentials without applying email-confirmation or MFA gates.
    ///
    /// Missing, disabled, and `public` accounts take the same bcrypt verification path.
    /// Pass the returned candidate into [`crate::access::LoginService::login`] to evaluate
    /// confirmation and MFA enforcement.
    pub async fn verify_standard_credentials(
        &self,
        email: &str,
        password: &str,
    ) -> DomainResult<Option<AuthUser>> {
        let users = self.table("users");
        let row: Option<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id,password FROM {users} WHERE LOWER(email)=LOWER(?) AND (system_name IS NULL OR system_name<>?)"
        )))
        .bind(email.trim())
        .bind("public")
        .fetch_optional(&self.pool)
        .await?;
        let (id, hash) = match row {
            Some((id, hash)) => (Some(id), Some(hash)),
            None => (None, None),
        };
        let credential = hash
            .as_ref()
            .map(|hash| <[u8; 32]>::from(Sha256::digest(hash.as_bytes())));
        let password = password.to_owned();
        let cost = self.auth.cost;
        let valid = tokio::task::spawn_blocking(move || verify_with_cost(&password, hash.as_deref(), cost))
            .await
            .map_err(|_| DomainError::Password)?;
        let Some(id) = id.filter(|_| valid) else {
            return Ok(None);
        };
        Ok(self
            .session_candidate(id)
            .await?
            .filter(|user| user.credential == credential))
    }

    /// Loads a non-public user candidate with its current credential digest, without
    /// applying email-confirmation or MFA gates. Used by `LoginService::login`.
    pub async fn session_candidate(&self, id: u32) -> DomainResult<Option<UserContext>> {
        self.load_session_candidate(id, None, false).await
    }

    /// Loads a candidate for a proven password-independent factor such as a sign-in code.
    ///
    /// The caller must first authenticate the user or validate their stored session
    /// binding. Pass `None` before the login gate or `Some(mfa_verified)` on restore.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
    /// let candidate = repo.external_session_candidate(42, None).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn external_session_candidate(
        &self,
        id: u32,
        mfa_verified: Option<bool>,
    ) -> DomainResult<Option<UserContext>> {
        self.load_session_candidate(id, mfa_verified, true).await
    }

    async fn load_session_candidate(
        &self,
        id: u32,
        require_verified: Option<bool>,
        external_factor: bool,
    ) -> DomainResult<Option<UserContext>> {
        let confirm = require_verified.is_some() && self.confirmation_required().await?;
        let mut tx = self.pool.begin_write().await?;
        match self.lock_account(&mut tx, id).await {
            Ok(_) => {}
            Err(DomainError::NotFound | DomainError::Forbidden) => return Ok(None),
            Err(error) => return Err(error),
        }
        let mut ctx = self.user_context_on(&mut tx, id).await?;
        let users = self.table("users");
        let hash: String =
            crate::db::query_scalar(AssertSqlSafe(format!("SELECT password FROM {users} WHERE id=?")))
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
        if (!external_factor && !has_usable_password(&hash)) || (confirm && !ctx.user().email_confirmed) {
            return Ok(None);
        }
        if require_verified == Some(false) {
            let (enrolled, enforced) = self.mfa_requirements_on(&mut tx, id).await?;
            if enrolled || enforced {
                return Ok(None);
            }
        }
        ctx.credential = Some(Sha256::digest(hash.as_bytes()).into());
        ctx.security_epoch = self.security_epoch_on(&mut tx, id).await?;
        tx.commit().await?;
        Ok(Some(ctx))
    }

    pub(crate) async fn mfa_requirements_on(&self, db: &mut DbConn, id: u32) -> sqlx::Result<(bool, bool)> {
        let values = self.table("mfa_values");
        let roles = self.table("roles");
        let membership = self.table("role_user");
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {values} WHERE user_id=?),
                    EXISTS(SELECT 1 FROM {roles} r JOIN {membership} m ON m.role_id=r.id
                           WHERE m.user_id=? AND r.mfa_enforced=TRUE)"
        )))
        .bind(id)
        .bind(id)
        .fetch_one(&mut *db)
        .await
    }

    /// Loads a session candidate with its current credential and checks eligibility,
    /// requiring MFA to be verified when `mfa_values` exist or a role enforces MFA.
    ///
    /// Pass `mfa_verified = false` to fail closed on MFA-required accounts.
    pub async fn session_user_with_mfa(
        &self,
        id: u32,
        mfa_verified: bool,
    ) -> DomainResult<Option<UserContext>> {
        self.load_session_candidate(id, Some(mfa_verified), false).await
    }

    /// Loads a session candidate with its current credential and checks password-only eligibility.
    /// The caller must still verify the session fingerprint before trusting this identity.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
    /// let candidate = repo.session_user(1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn session_user(&self, id: u32) -> DomainResult<Option<UserContext>> {
        self.session_user_with_mfa(id, false).await
    }

    /// Registers a standard account with the configured default role when sign-ups are enabled.
    pub async fn register(&self, name: &str, email: &str, password: &str) -> DomainResult<Registration> {
        let settings = SettingsRepo(self);
        if self.auth.method != "standard" || !truthy(&settings.get("registration-enabled").await?) {
            return Err(DomainError::Forbidden);
        }
        let hash = self.hash_in_background(password).await?;
        let mut tx = self.begin_domain().await?;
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
        let confirm = restricted_registration(&restriction)
            || truthy(&settings.get_on(&mut tx, "registration-confirmation").await?);
        let role = settings.registration_roles(&mut tx).await?.effective;
        let mut roles = Vec::new();
        if let Some(id) = role {
            let table = self.table("roles");
            let system: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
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
        let mut activity = self
            .record_activity_with_ip(
                &mut tx,
                id,
                ActivityType::AUTH_REGISTER,
                ActivityDetail::Text(String::new()),
                None,
            )
            .await?;
        activity.related_item = Some(crate::webhooks::user_snapshot(self, &mut tx, id).await?);
        self.commit_with_activities(tx, [&activity]).await?;
        let user = self.user(id).await?.ok_or(DomainError::NotFound)?;
        Ok(Registration {
            user,
            confirmation_token,
        })
    }

    pub(crate) async fn issue_account_token(
        &self,
        db: &mut DbConn,
        user: u32,
        kind: AccountToken,
    ) -> DomainResult<String> {
        let table = self.table(kind.table());
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id=?")))
            .bind(user)
            .execute(&mut *db)
            .await?;
        let raw = token();
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (user_id, token, created_at, updated_at) VALUES (?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        )))
        .bind(user)
        .bind(digest(&raw))
        .execute(&mut *db)
        .await?;
        Ok(raw)
    }

    pub(crate) async fn clear_invites(&self, db: &mut DbConn, user: u32) -> DomainResult<()> {
        let table = self.table(AccountToken::Invite.table());
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id=?")))
            .bind(user)
            .execute(&mut *db)
            .await?;
        Ok(())
    }

    /// Creates a fresh invitation for a non-public account without a usable password.
    /// Only a system administrator may invite another administrator.
    pub async fn create_invite(&self, actor: &UserContext, user: u32) -> DomainResult<String> {
        Ok(self.invite_account(actor, user, false).await?.1)
    }

    /// Reissues an invitation for an eligible pending account and returns its stored address.
    ///
    /// ```no_run
    /// # async fn resend(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext, id: u32) -> oxshelf_core::DomainResult<()> {
    /// let (email, token) = repo.resend_invite(actor, id).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn resend_invite(&self, actor: &UserContext, user: u32) -> DomainResult<(String, String)> {
        self.invite_account(actor, user, true).await
    }

    async fn invite_account(
        &self,
        actor: &UserContext,
        user: u32,
        pending_only: bool,
    ) -> DomainResult<(String, String)> {
        actor.require(Permission::UsersManage)?;
        let mut tx = self.begin_domain().await?;
        let account = self.lock_account(&mut tx, user).await?;
        self.guard_admin(&mut tx, user, None, actor).await?;
        if !self.pending_invite_on(&mut tx, &account, pending_only).await? {
            return Err(DomainError::Invalid("account is not eligible for an invitation"));
        }
        let token = self
            .issue_account_token(&mut tx, user, AccountToken::Invite)
            .await?;
        tx.commit().await?;
        Ok((account.email, token))
    }

    /// Checks whether to show the invitation action for an account.
    ///
    /// ```no_run
    /// # async fn show(repo: &oxshelf_core::repository::Repository, user: &oxshelf_core::models::User) -> oxshelf_core::DomainResult<()> {
    /// let show = repo.invitation_pending(user).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn invitation_pending(&self, account: &User) -> DomainResult<bool> {
        self.pending_invite_on(&mut self.pool.acquire().await?, account, true)
            .await
    }

    async fn pending_invite_on(
        &self,
        db: &mut DbConn,
        account: &User,
        pending_only: bool,
    ) -> DomainResult<bool> {
        if account.system_name.is_some() || (pending_only && account.email_confirmed) {
            return Ok(false);
        }
        let users = self.table("users");
        let password: Option<String> =
            crate::db::query_scalar(AssertSqlSafe(format!("SELECT password FROM {users} WHERE id=?")))
                .bind(account.id)
                .fetch_optional(&mut *db)
                .await?;
        Ok(password.is_some_and(|password| !has_usable_password(&password)))
    }

    /// Verifies an invitation or confirmation token without consuming it.
    pub async fn verify_account_token(&self, kind: AccountToken, token: &str) -> DomainResult<Option<u32>> {
        let mut db = self.pool.acquire().await?;
        self.find_account_token(&mut db, kind, token, false).await
    }

    async fn find_account_token(
        &self,
        db: &mut DbConn,
        kind: AccountToken,
        raw: &str,
        lock: bool,
    ) -> DomainResult<Option<u32>> {
        if !matches!(raw.len(), 24 | 25 | 40) || !raw.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Ok(None);
        }
        let table = self.table(kind.table());
        let users = self.table("users");
        let locking = if lock { " FOR UPDATE" } else { "" };
        // Redemption must see even ineligible invite targets so it can clear stale rows.
        let include_public = lock && kind == AccountToken::Invite;
        // A digest or an indexed legacy prefix narrows the lookup. SQL collation
        // does not decide equality. In particular, legacy tokens are case-sensitive.
        let digest = digest(raw);
        let prefix = format!("{}%", &raw[..12]);
        let token_bytes = db.kind().exact_text("t.token");
        let cutoff = time::OffsetDateTime::now_utc() - time::Duration::hours(i64::from(kind.hours()));
        let candidates: Vec<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT u.id,t.token FROM {table} t JOIN {users} u ON t.user_id=u.id WHERE ({token_bytes}=? OR t.token LIKE ?) AND (? OR u.system_name IS NULL OR u.system_name<>?) AND t.created_at>=? ORDER BY t.id{locking}"
        ))).bind(&digest).bind(prefix).bind(include_public).bind("public").bind(cutoff).fetch_all(&mut *db).await?;
        let mut matched = None;
        for (user, stored) in candidates {
            let bytes = stored.as_bytes();
            if bool::from(bytes.ct_eq(digest.as_bytes()) | bytes.ct_eq(raw.as_bytes())) {
                matched.get_or_insert(user);
            }
        }
        Ok(matched)
    }

    /// Consumes an email confirmation token and enables login.
    pub async fn confirm_email(&self, token: &str) -> DomainResult<bool> {
        self.consume_account_token(AccountToken::EmailConfirmation, token, None)
            .await
    }

    /// Consumes an invite, activates the account and sets its password.
    pub async fn consume_invite(&self, token: &str, password: &str) -> DomainResult<bool> {
        let hash = self.hash_in_background(password).await?;
        self.consume_account_token(AccountToken::Invite, token, Some(&hash))
            .await
    }

    async fn consume_account_token(
        &self,
        kind: AccountToken,
        token: &str,
        hash: Option<&str>,
    ) -> DomainResult<bool> {
        let mut tx = self.begin_domain().await?;
        let Some(user) = self.find_account_token(&mut tx, kind, token, true).await? else {
            return Ok(false);
        };
        let users = self.table("users");
        let table = self.table(kind.table());
        if kind == AccountToken::Invite {
            let (system_name, password): (Option<String>, String) = crate::db::query_as(AssertSqlSafe(
                format!("SELECT system_name,password FROM {users} WHERE id=? FOR UPDATE"),
            ))
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
            if system_name.is_some() || has_usable_password(&password) {
                self.clear_invites(&mut tx, user).await?;
                tx.commit().await?;
                return Ok(false);
            }
        }
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {users} SET email_confirmed=?, password=COALESCE(?,password), updated_at=CURRENT_TIMESTAMP WHERE id=?"
        )))
        .bind(true)
        .bind(hash)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE user_id=?")))
            .bind(user)
            .execute(&mut *tx)
            .await?;
        if hash.is_some() {
            self.advance_security_epoch_on(&mut tx, user).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Issues a one-hour password reset, returning the stored email and raw token.
    /// Web callers must return the same response even when no token is issued.
    pub async fn create_password_reset(&self, email: &str) -> DomainResult<Option<(String, String)>> {
        let users = self.table("users");
        let table = self.table("password_resets");
        let mut tx = self.pool.begin_write().await?;
        let account: Option<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id,email FROM {users} WHERE LOWER(email)=LOWER(?) AND (system_name IS NULL OR system_name<>?) FOR UPDATE"
        )))
        .bind(email.trim())
        .bind("public")
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, email)) = account else {
            return Ok(None);
        };
        let token = token();
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE LOWER(email)=LOWER(?)"
        )))
        .bind(&email)
        .execute(&mut *tx)
        .await?;
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (email,token,created_at) VALUES (?,?,CURRENT_TIMESTAMP)"
        )))
        .bind(&email)
        .bind(digest(&token))
        .execute(&mut *tx)
        .await?;
        let activity = self
            .record_activity_with_ip(
                &mut tx,
                id,
                ActivityType::AUTH_PASSWORD_RESET,
                ActivityDetail::Text(String::new()),
                None,
            )
            .await?;
        self.commit_with_activities(tx, [&activity]).await?;
        Ok(Some((email, token)))
    }

    /// Verifies a reset token without consuming it.
    pub async fn verify_password_reset(&self, email: &str, token: &str) -> DomainResult<bool> {
        let mut db = self.pool.acquire().await?;
        self.reset_matches(&mut db, email, token).await
    }

    async fn reset_matches(&self, db: &mut DbConn, email: &str, token: &str) -> DomainResult<bool> {
        let table = self.table("password_resets");
        let stored: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT token FROM {table} WHERE LOWER(email)=LOWER(?) AND created_at>=? ORDER BY created_at DESC LIMIT 1"
        )))
        .bind(email)
        .bind(time::OffsetDateTime::now_utc() - time::Duration::hours(1))
        .fetch_optional(&mut *db)
        .await?;
        let Some(stored) = stored else {
            return Ok(false);
        };
        // New rows use a high-entropy token digest. Legacy Laravel brokers use bcrypt.
        if stored.starts_with("$2") {
            let token = token.to_owned();
            let cost = self.auth.cost;
            return tokio::task::spawn_blocking(move || verify_with_cost(&token, Some(&stored), cost))
                .await
                .map_err(|_| DomainError::Password);
        }
        Ok(bool::from(stored.as_bytes().ct_eq(digest(token).as_bytes())))
    }

    /// Atomically changes the password and consumes the reset token.
    pub async fn consume_password_reset(
        &self,
        email: &str,
        token: &str,
        password: &str,
    ) -> DomainResult<bool> {
        let users = self.table("users");
        let table = self.table("password_resets");
        let hash = self.hash_in_background(password).await?;
        let mut tx = self.begin_domain().await?;
        let id: Option<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {users} WHERE LOWER(email)=LOWER(?) AND (system_name IS NULL OR system_name<>?) FOR UPDATE"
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
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {users} SET password=?,remember_token=NULL,updated_at=CURRENT_TIMESTAMP WHERE id=?"
        )))
        .bind(hash)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        self.clear_invites(&mut tx, id).await?;
        self.advance_security_epoch_on(&mut tx, id).await?;
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE LOWER(email)=LOWER(?)"
        )))
        .bind(email)
        .execute(&mut *tx)
        .await?;
        let mut activity = self
            .record_activity_with_ip(
                &mut tx,
                id,
                ActivityType::AUTH_PASSWORD_RESET_UPDATE,
                ActivityDetail::Text(String::new()),
                None,
            )
            .await?;
        activity.related_item = Some(crate::webhooks::user_snapshot(self, &mut tx, id).await?);
        self.commit_with_activities(tx, [&activity]).await?;
        Ok(true)
    }
}

impl Repository {
    /// Issues a new confirmation link for the still-unconfirmed account in a registration session.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
    /// let token = repo.resend_confirmation("sam@example.test").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn resend_confirmation(&self, email: &str) -> DomainResult<Option<String>> {
        let mut tx = self.begin_domain().await?;
        let users = self.table("users");
        let id: Option<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {users} WHERE LOWER(email)=LOWER(?) AND NOT email_confirmed AND (system_name IS NULL OR system_name<>?) FOR UPDATE"
        )))
        .bind(email)
        .bind("public")
        .fetch_optional(&mut *tx)
        .await?;
        let Some(id) = id else {
            return Ok(None);
        };
        let token = self
            .issue_account_token(&mut tx, id, AccountToken::EmailConfirmation)
            .await?;
        tx.commit().await?;
        Ok(Some(token))
    }

    /// Changes a member's own password after verifying the current hash.
    ///
    /// Advances the account's security epoch by one, which ends its other sessions and any outstanding
    /// sign-in codes. A caller that keeps the current session rebinds it to the new epoch.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
    /// let actor = repo.user_context(1).await?;
    /// repo.change_password(&actor, "old-password", "new-password").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn change_password(
        &self,
        actor: &UserContext,
        current: &str,
        password: &str,
    ) -> DomainResult<()> {
        if actor.is_guest() || self.auth.method != "standard" {
            return Err(DomainError::Forbidden);
        }
        let users = self.table("users");
        let stored: String =
            crate::db::query_scalar(AssertSqlSafe(format!("SELECT password FROM {users} WHERE id=?")))
                .bind(actor.id())
                .fetch_optional(&self.pool)
                .await?
                .ok_or(DomainError::NotFound)?;
        let current = current.to_owned();
        let cost = self.auth.cost;
        let (stored, valid) = tokio::task::spawn_blocking(move || {
            let valid = verify_with_cost(&current, Some(&stored), cost);
            (stored, valid)
        })
        .await
        .map_err(|_| DomainError::Password)?;
        if !valid {
            return Err(DomainError::Invalid("The current password is incorrect."));
        }
        let hash = self.hash_in_background(password).await?;
        let mut tx = self.begin_domain().await?;
        let password_bytes = tx.kind().exact_text("password");
        let result = crate::db::query(AssertSqlSafe(format!(
            "UPDATE {users} SET password=?,remember_token=NULL,updated_at=CURRENT_TIMESTAMP WHERE id=? AND {password_bytes}=?"
        )))
        .bind(hash).bind(actor.id()).bind(stored).execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            return Err(DomainError::Invalid("The current password is incorrect."));
        }
        let resets = self.table("password_resets");
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {resets} WHERE email=(SELECT email FROM {users} WHERE id=?)"
        )))
        .bind(actor.id())
        .execute(&mut *tx)
        .await?;
        self.clear_invites(&mut tx, actor.id()).await?;
        self.advance_security_epoch_on(&mut tx, actor.id()).await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_password_bounds_and_legacy_verification() -> DomainResult<()> {
        for invalid in [
            "1234567".into(),
            "x".repeat(72),
            "x".repeat(73),
            "abcd\0efgh".into(),
        ] {
            assert!(matches!(
                hash_with_cost(&invalid, 4),
                Err(DomainError::Invalid(_))
            ));
        }
        for valid in ["12345678".into(), "é".repeat(8), "x".repeat(71)] {
            let hash = hash_with_cost(&valid, 4)?;
            assert!(hash.starts_with("$2y$04$"));
            assert!(verify_password(&valid, &hash));
        }
        for legacy in ["1234567".into(), "x".repeat(72)] {
            let hash = bcrypt::hash(&legacy, 4).map_err(|_| DomainError::Password)?;
            assert!(verify_password(&legacy, &hash));
            assert!(!verify_with_cost(&(legacy + "XX"), Some(&hash), 4));
        }
        for cost in [4, bcrypt::DEFAULT_COST] {
            assert_eq!(
                dummy_hash(cost)
                    .parse::<bcrypt::HashParts>()
                    .ok()
                    .map(|hash| hash.get_cost()),
                Some(cost)
            );
            assert!(!verify_with_cost("example password", None, cost));
        }
        Ok(())
    }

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
