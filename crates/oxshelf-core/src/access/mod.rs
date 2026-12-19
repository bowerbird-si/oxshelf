//! Enterprise SSO, Socialite, MFA, group sync, and shared login gate foundation (`M5-base`).

use crate::db::DbTx;

/// GitHub organization pins and API response parsing.
pub mod github_org;
pub mod group_sync;
pub mod ldap;
pub mod mfa;
pub mod oidc;
pub mod saml2;
/// Operator sign-in code encoding and verification.
pub mod sign_in_code;
pub mod social;

use rand::distr::{Alphanumeric, SampleString};
use sqlx::AssertSqlSafe;

use crate::{
    DomainError,
    access::{
        mfa::{MfaSession, MfaSessionState, PendingLogin, SessionRotation},
        social::SocialAccountRepo,
    },
    activity::{ActivityDetail, ActivityType},
    auth::{AccountToken, UserContext},
    config::{AuthMethod, OxShelfConfig},
    models::User,
    repository::Repository,
    settings::{SettingsRepo, truthy},
    users::{UserInput, validate_external_auth_id},
};

/// Trims leading and trailing characters matching PHP's default `trim()` mask (`" \t\n\r\0\x0B"`).
pub fn php_trim(value: &str) -> &str {
    value.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\0' | '\x0B'))
}

/// Typed errors for external registration and the shared login gate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AccessError {
    /// Attempted to sign in as the built-in `public` guest account.
    #[error("login not allowed for guest user")]
    GuestLoginNotAllowed,
    /// Attempted to register an external/social user whose email already belongs to another account.
    #[error("a user with this email already exists with different credentials")]
    UserExistsDifferentCreds,
    /// Email domain failed the `registration-restrict` allowlist.
    #[error("email domain is not allowed for registration")]
    RegistrationEmailDomainInvalid,
    /// Social account `(driver, driver_id)` is already attached to an account.
    #[error("social account is already in use")]
    SocialAccountInUse,
    /// Multiple user rows share the same exact `external_auth_id` (ambiguous binding).
    #[error("multiple users share the same external authentication ID")]
    AmbiguousExternalAuthId,
    /// Attempted to register an account with an `external_auth_id` already bound to another user.
    #[error("external authentication ID is already in use")]
    ExternalAuthIdInUse,
    /// Reattempt login user does not match the active, unexpired partial login in the session.
    #[error("login reattempt user does not match current session state")]
    PendingLoginMismatch,
    /// Underlying domain or database failure.
    #[error(transparent)]
    Domain(#[from] DomainError),
}

impl From<sqlx::Error> for AccessError {
    fn from(err: sqlx::Error) -> Self {
        Self::Domain(DomainError::Database(err))
    }
}

/// Input for external or Socialite account creation (`RegistrationService::register_external`).
pub struct ExternalRegistrationInput<'a> {
    /// Display name (falls back to email local part when empty).
    pub name: &'a str,
    /// Email address.
    pub email: &'a str,
    /// Optional `users.external_auth_id` (OIDC/SAML2/LDAP).
    pub external_auth_id: Option<&'a str>,
    /// Optional `(driver, driver_id)` to attach atomically in `social_accounts`.
    pub social: Option<(&'a str, &'a str)>,
    /// Whether the account's email should be marked confirmed immediately.
    pub email_confirmed: bool,
}

/// Outcome of `find_or_register` or `register_external`.
#[derive(Clone, Eq, PartialEq)]
pub struct ExternalRegistration {
    /// Matched or newly created user record.
    pub user: User,
    /// `true` when a new account was created, `false` when an existing account matched.
    pub created: bool,
    /// Single-use email confirmation token issued when confirmation is required.
    pub confirmation_token: Option<String>,
}

impl std::fmt::Debug for ExternalRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalRegistration")
            .field("user_id", &self.user.id)
            .field("created", &self.created)
            .field(
                "confirmation_token",
                &self.confirmation_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// External and Socialite user lookup and registration (`RegistrationService.php`).
pub struct RegistrationService<'a>(pub(crate) &'a Repository);

fn resolve_external_auth_id_matches(mut matches: Vec<User>) -> Result<Option<User>, AccessError> {
    match matches.len() {
        0 => Ok(None),
        1 => {
            let user = matches.remove(0);
            if user.system_name.as_deref() == Some("public") {
                return Err(AccessError::GuestLoginNotAllowed);
            }
            Ok(Some(user))
        }
        _ => Err(AccessError::AmbiguousExternalAuthId),
    }
}

impl<'a> RegistrationService<'a> {
    /// Creates a registration service bound to `repo`.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Looks up a non-public user strictly by exact-byte `external_auth_id`.
    ///
    /// Rejects empty or whitespace-only IDs and fails closed with
    /// [`AccessError::AmbiguousExternalAuthId`] when legacy duplicate bindings exist.
    pub async fn find_by_external_auth_id(
        &self,
        external_auth_id: &str,
    ) -> Result<Option<User>, AccessError> {
        validate_external_auth_id(external_auth_id, false)?;
        let mut conn = self.0.pool.acquire().await?;
        let matches = self
            .0
            .find_exact_external_auth_id_rows_on(&mut conn, external_auth_id, false)
            .await?;
        resolve_external_auth_id_matches(matches)
    }

    async fn find_by_external_auth_id_on(
        &self,
        db: &mut crate::db::DbConn,
        external_auth_id: &str,
        for_update: bool,
    ) -> Result<Option<User>, AccessError> {
        validate_external_auth_id(external_auth_id, false)?;
        let matches = self
            .0
            .find_exact_external_auth_id_rows_on(db, external_auth_id, for_update)
            .await?;
        resolve_external_auth_id_matches(matches)
    }

    /// Looks up a user by exact-byte `external_auth_id` only (no email auto-linking), or registers
    /// them atomically under the repository's serialized transaction lock so concurrent first
    /// sign-ins never create duplicate accounts.
    ///
    /// Existing users' name and email are NOT overwritten on subsequent logins (BookStack parity).
    pub async fn find_or_register(
        &self,
        name: &str,
        email: &str,
        external_auth_id: &str,
    ) -> Result<ExternalRegistration, AccessError> {
        validate_external_auth_id(external_auth_id, false)?;

        // Serialized lookup first: returning logins avoid bcrypt hashing while reading
        // under `lock_domain` + `FOR UPDATE`.
        {
            let mut tx = self.0.begin_domain().await?;
            if let Some(user) = self
                .find_by_external_auth_id_on(&mut tx, external_auth_id, true)
                .await?
            {
                tx.rollback().await?;
                return Ok(ExternalRegistration {
                    user,
                    created: false,
                    confirmation_token: None,
                });
            }
            tx.rollback().await?;
        }

        // Hash the random password outside the DB lock, then re-acquire the lock and re-check
        // exact-byte bindings before inserting so concurrent first sign-ins converge on one row.
        let random_password = Alphanumeric.sample_string(&mut rand::rng(), 32);
        let hash = self.0.hash_in_background(&random_password).await?;

        let mut tx = self.0.begin_domain().await?;
        if let Some(user) = self
            .find_by_external_auth_id_on(&mut tx, external_auth_id, true)
            .await?
        {
            tx.rollback().await?;
            return Ok(ExternalRegistration {
                user,
                created: false,
                confirmation_token: None,
            });
        }

        self.register_external_locked(
            tx,
            ExternalRegistrationInput {
                name,
                email,
                external_auth_id: Some(external_auth_id),
                social: None,
                email_confirmed: false,
            },
            &hash,
        )
        .await
    }

    /// Registers a new external or Socialite user with a random 32-character password,
    /// `registration-restrict` domain enforcement, existing-email rejection, exact-byte
    /// `external_auth_id` uniqueness, default role, optional `social_accounts` row (`avatar = ''`),
    /// and `auth_register` activity.
    pub async fn register_external(
        &self,
        input: ExternalRegistrationInput<'_>,
    ) -> Result<ExternalRegistration, AccessError> {
        if let Some(ext_id) = input.external_auth_id {
            validate_external_auth_id(ext_id, false)?;
        }

        let random_password = Alphanumeric.sample_string(&mut rand::rng(), 32);
        let hash = self.0.hash_in_background(&random_password).await?;

        let mut tx = self.0.begin_domain().await?;

        if let Some(ext_id) = input.external_auth_id
            && self
                .find_by_external_auth_id_on(&mut tx, ext_id, true)
                .await?
                .is_some()
        {
            return Err(AccessError::ExternalAuthIdInUse);
        }

        self.register_external_locked(tx, input, &hash).await
    }

    async fn register_external_locked(
        &self,
        mut tx: DbTx,
        input: ExternalRegistrationInput<'_>,
        hash: &str,
    ) -> Result<ExternalRegistration, AccessError> {
        let email = input.email.trim();
        let name = {
            let trimmed = input.name.trim();
            if trimmed.is_empty() {
                email.split('@').next().unwrap_or("").trim()
            } else {
                trimmed
            }
        };

        let settings = SettingsRepo::new(self.0);
        let restriction = settings.get_on(&mut tx, "registration-restrict").await?;
        if let Some(domains) = restriction.as_str().filter(|s| !s.is_empty()) {
            let domain = email.rsplit_once('@').map(|(_, d)| d);
            let allowed = domains
                .split(',')
                .any(|entry| Some(entry.replace(' ', "").as_str()) == domain);
            if !allowed {
                return Err(AccessError::RegistrationEmailDomainInvalid);
            }
        }

        let users = self.0.table("users");
        let email_exists: bool = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM {users} WHERE LOWER(email)=LOWER(?))"
        )))
        .bind(email)
        .fetch_one(&mut *tx)
        .await?;
        if email_exists {
            return Err(AccessError::UserExistsDifferentCreds);
        }

        if let Some((driver, driver_id)) = input.social
            && SocialAccountRepo::new(self.0)
                .find_by_driver_id_on(&mut tx, driver, driver_id)
                .await?
                .is_some()
        {
            return Err(AccessError::SocialAccountInUse);
        }

        let mut role_ids = Vec::new();
        if let Some(default_role) = settings.registration_roles(&mut tx).await?.effective {
            let roles = self.0.table("roles");
            let system_name: Option<String> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT system_name FROM {roles} WHERE id=? FOR UPDATE"
            )))
            .bind(default_role)
            .fetch_optional(&mut *tx)
            .await?;
            if system_name.as_deref() == Some("") {
                role_ids.push(default_role);
            }
        }

        let user_input = UserInput {
            name,
            email,
            password: None,
            role_ids: &role_ids,
        };
        let user_id = self
            .0
            .insert_user(&mut tx, &user_input, hash, input.email_confirmed)
            .await?;

        if let Some(ext_id) = input.external_auth_id {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {users} SET external_auth_id=? WHERE id=?"
            )))
            .bind(ext_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        }

        let user = self.0.lock_account(&mut tx, user_id).await?;
        let social_account = if let Some((driver, driver_id)) = input.social {
            Some(
                SocialAccountRepo::new(self.0)
                    .attach_on(&mut tx, user_id, driver, driver_id)
                    .await?,
            )
        } else {
            None
        };

        let detail = match &social_account {
            Some(account) => account.log_descriptor(&user),
            None => format!("({}) {}", user.id, user.name),
        };
        let mut activity = self
            .0
            .record_activity_with_ip(
                &mut tx,
                user_id,
                ActivityType::AUTH_REGISTER,
                ActivityDetail::Text(detail),
                None,
            )
            .await?;
        activity.related_item = Some(crate::webhooks::user_snapshot(self.0, &mut tx, user_id).await?);

        let confirm_required = truthy(&settings.get_on(&mut tx, "registration-confirmation").await?)
            || restriction.as_str().is_some_and(|s| !s.is_empty());
        let confirmation_token = if confirm_required && !input.email_confirmed {
            Some(
                self.0
                    .issue_account_token(&mut tx, user_id, AccountToken::EmailConfirmation)
                    .await?,
            )
        } else {
            None
        };

        self.0.commit_with_activities(tx, [&activity]).await?;
        Ok(ExternalRegistration {
            user,
            created: true,
            confirmation_token,
        })
    }
}

/// Reason a first-factor login was stopped in the shared `LoginService` gate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StoppedAuthReason {
    /// Account requires email confirmation before session creation.
    AwaitingEmailConfirmation,
    /// Account has MFA enrolled and must complete verification at `/mfa/verify`.
    NeedsMfaVerification,
    /// Account holds an `mfa_enforced` role with no methods enrolled yet (`/mfa/setup`).
    NeedsMfaSetup,
}

/// Result of running the shared `LoginService::login` gate.
pub enum LoginOutcome {
    /// Identity passed all gates; session ID + CSRF must rotate and `auth_login` was recorded.
    Authenticated {
        /// Authenticated user context with current credential hash.
        user: UserContext,
        /// Original authentication method recorded in `auth_login`.
        method: String,
        /// Required session rotation action (`RotateSessionAndCsrf`).
        rotation: SessionRotation,
    },
    /// First factor succeeded, but a secondary gate stopped full login and stored a `PendingLogin`.
    Stopped {
        /// Candidate user context.
        user: UserContext,
        /// Specific secondary gate that stopped the login.
        reason: StoppedAuthReason,
        /// Partial login stored in `MfaSessionState`.
        pending: PendingLogin,
        /// Required session rotation action (`RotateSessionAndCsrf` on partial-login entry).
        rotation: SessionRotation,
    },
}

/// Shared login gate (`LoginService.php`) through which every identity source passes.
pub struct LoginService<'a>(pub(crate) &'a Repository);

impl<'a> LoginService<'a> {
    /// Creates a login service bound to `repo`.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Evaluates email-confirmation and MFA gates for `user_id`.
    ///
    /// - Rejects the `public` guest account.
    /// - If email confirmation or MFA is required (and not yet verified in `state`),
    ///   stores a 1-hour `PendingLogin` and signals session + CSRF rotation on entry.
    /// - Otherwise clears any partial login, records `auth_login` with `"<method>; (<id>) <name>"`,
    ///   and signals session + CSRF rotation on completion.
    ///
    /// `session_key` is the CSRF key the session holds now. Fingerprints are keyed by it, so after
    /// performing the returned rotation the caller must call
    /// [`MfaSessionState::rebind_fingerprint`] with the old and new fingerprints.
    pub async fn login(
        &self,
        user_id: u32,
        method: &str,
        state: &mut MfaSessionState,
        session_key: &[u8],
        now_unix: i64,
    ) -> Result<LoginOutcome, AccessError> {
        let user = self
            .0
            .session_candidate(user_id)
            .await?
            .ok_or(AccessError::GuestLoginNotAllowed)?;
        self.login_candidate(user, method, state, session_key, now_unix)
            .await
    }

    /// Performs a sign-in-code login bound to the committed epoch from redemption.
    ///
    /// A later security epoch invalidates this login even if it is committed before the
    /// application has written the session.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> Result<(), oxshelf_core::access::AccessError> {
    /// use oxshelf_core::access::{LoginService, mfa::MfaSessionState};
    /// let mut state = MfaSessionState::default();
    /// let result = LoginService::new(repo)
    ///     .login_with_sign_in_code(42, 1, &mut state, b"session key", 100).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn login_with_sign_in_code(
        &self,
        user_id: u32,
        committed_epoch: u64,
        state: &mut MfaSessionState,
        session_key: &[u8],
        now_unix: i64,
    ) -> Result<LoginOutcome, AccessError> {
        let user = self
            .0
            .external_session_candidate(user_id, None)
            .await?
            .filter(|user| user.security_epoch() == committed_epoch)
            .ok_or(AccessError::PendingLoginMismatch)?;
        self.login_candidate(user, "sign_in_code", state, session_key, now_unix)
            .await
    }

    /// Applies confirmation and MFA gates to a candidate authenticated by the caller.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, user: oxshelf_core::auth::UserContext) -> Result<(), oxshelf_core::access::AccessError> {
    /// use oxshelf_core::access::{LoginService, mfa::MfaSessionState};
    /// let mut state = MfaSessionState::default();
    /// let outcome = LoginService::new(repo)
    ///     .login_candidate(user, "github", &mut state, b"session key", 100).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn login_candidate(
        &self,
        user: UserContext,
        method: &str,
        state: &mut MfaSessionState,
        session_key: &[u8],
        now_unix: i64,
    ) -> Result<LoginOutcome, AccessError> {
        let user_id = user.id();
        if user.is_guest() {
            return Err(AccessError::GuestLoginNotAllowed);
        }

        let fingerprint = user
            .session_fingerprint(session_key)
            .ok_or(DomainError::Forbidden)?;

        let awaiting_email = self.0.confirmation_required().await? && !user.user().email_confirmed;
        let mfa_session = MfaSession::new(self.0);
        let mfa_required = mfa_session.is_required_for_user(user_id).await?;
        let mfa_verified = state.is_verified_for(user_id, &fingerprint);

        if awaiting_email || (mfa_required && !mfa_verified) {
            let reason = if awaiting_email {
                StoppedAuthReason::AwaitingEmailConfirmation
            } else if mfa_session.is_pending_mfa_setup(user_id).await? {
                StoppedAuthReason::NeedsMfaSetup
            } else {
                StoppedAuthReason::NeedsMfaVerification
            };
            let pending = PendingLogin {
                user_id,
                method: method.to_owned(),
                started_at: now_unix,
                credential_fingerprint: fingerprint,
                security_epoch: user.security_epoch(),
            };
            let rotation = state.start_pending_login(pending.clone());
            return Ok(LoginOutcome::Stopped {
                user,
                reason,
                pending,
                rotation,
            });
        }

        state.clear_pending_login();
        self.0.audit_login_with_method(user.user(), method).await?;
        Ok(LoginOutcome::Authenticated {
            user,
            method: method.to_owned(),
            rotation: SessionRotation::RotateSessionAndCsrf,
        })
    }

    /// Reattempts a previously stopped login after MFA verification or email confirmation,
    /// preserving the original login `method` and rejecting mismatched or expired pending logins.
    pub async fn reattempt_login_for(
        &self,
        user_id: u32,
        state: &mut MfaSessionState,
        session_key: &[u8],
        now_unix: i64,
    ) -> Result<LoginOutcome, AccessError> {
        let Some(pending) = state.active_pending_login(now_unix).cloned() else {
            return Err(AccessError::PendingLoginMismatch);
        };
        let user = if matches!(pending.method.as_str(), "github" | "sign_in_code") {
            self.0.external_session_candidate(user_id, None).await?
        } else {
            self.0.session_candidate(user_id).await?
        }
        .ok_or(AccessError::PendingLoginMismatch)?;
        let current_fp = user
            .session_fingerprint(session_key)
            .ok_or(AccessError::PendingLoginMismatch)?;
        if pending.security_epoch != user.security_epoch() || !pending.matches_user(user_id, &current_fp) {
            return Err(AccessError::PendingLoginMismatch);
        }
        // Preserve the epoch of the candidate that matched the pending login, even
        // if a reset is committed before the remaining checks or session writes.
        self.login_candidate(user, &pending.method, state, session_key, now_unix)
            .await
    }

    /// Returns whether `AUTH_AUTO_INITIATE` is active for this configuration.
    pub fn should_auto_initiate(config: &OxShelfConfig) -> bool {
        config.should_auto_initiate()
    }

    /// Returns the post-logout redirect path (`/login?prevent_auto_init=true` when auto-init is on, else `/`).
    pub fn logout_redirect_path(config: &OxShelfConfig) -> &'static str {
        if config.should_auto_initiate() {
            "/login?prevent_auto_init=true"
        } else {
            "/"
        }
    }
}

/// Route guard policy by active `AUTH_METHOD` (`CheckGuard.php`, ADR 0009 §1).
pub struct CheckGuard;

impl CheckGuard {
    /// Returns `true` when `active` is in `allowed`.
    pub fn allows(active: AuthMethod, allowed: &[AuthMethod]) -> bool {
        allowed.contains(&active)
    }

    /// `POST /login` is allowed for `standard` and `ldap`.
    pub const fn allows_password_login(active: AuthMethod) -> bool {
        matches!(active, AuthMethod::Standard | AuthMethod::Ldap)
    }

    /// `POST /logout` is allowed for `standard`, `ldap`, and `oidc`.
    pub const fn allows_standard_logout(active: AuthMethod) -> bool {
        matches!(active, AuthMethod::Standard | AuthMethod::Ldap | AuthMethod::Oidc)
    }

    /// `/oidc/*` requires `AUTH_METHOD=oidc`.
    pub const fn allows_oidc(active: AuthMethod) -> bool {
        matches!(active, AuthMethod::Oidc)
    }

    /// `/saml2/*` requires `AUTH_METHOD=saml2`.
    pub const fn allows_saml2(active: AuthMethod) -> bool {
        matches!(active, AuthMethod::Saml2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_guard_matrix_and_logout_redirect() -> Result<(), crate::config::ConfigError> {
        assert!(CheckGuard::allows_password_login(AuthMethod::Standard));
        assert!(CheckGuard::allows_password_login(AuthMethod::Ldap));
        assert!(!CheckGuard::allows_password_login(AuthMethod::Oidc));
        assert!(!CheckGuard::allows_password_login(AuthMethod::Saml2));

        assert!(CheckGuard::allows_standard_logout(AuthMethod::Standard));
        assert!(CheckGuard::allows_standard_logout(AuthMethod::Ldap));
        assert!(CheckGuard::allows_standard_logout(AuthMethod::Oidc));
        assert!(!CheckGuard::allows_standard_logout(AuthMethod::Saml2));

        assert!(CheckGuard::allows_oidc(AuthMethod::Oidc));
        assert!(!CheckGuard::allows_oidc(AuthMethod::Saml2));
        assert!(CheckGuard::allows_saml2(AuthMethod::Saml2));
        assert!(!CheckGuard::allows_saml2(AuthMethod::Oidc));

        let default_cfg = OxShelfConfig::from_pairs([("APP_ENV", "testing")])?;
        assert!(!LoginService::should_auto_initiate(&default_cfg));
        assert_eq!(LoginService::logout_redirect_path(&default_cfg), "/");

        let auto_cfg = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            ("AUTH_METHOD", "saml2"),
            ("AUTH_AUTO_INITIATE", "true"),
        ])?;
        assert!(LoginService::should_auto_initiate(&auto_cfg));
        assert_eq!(
            LoginService::logout_redirect_path(&auto_cfg),
            "/login?prevent_auto_init=true"
        );
        Ok(())
    }
}
