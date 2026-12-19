//! Socialite account link persistence (`social_accounts`) and driver manager assembly (`M5b`).

use std::sync::Arc;

use crate::db::DbConn;
use laravel_rust_socialite_providers_core::{
    DriverConfig, Error as SocialiteError, HttpTransport as SocialHttpTransport, SocialiteManager,
};
use sqlx::{AssertSqlSafe, FromRow};
use time::OffsetDateTime;

use crate::{
    DomainError, DomainResult,
    access::php_trim,
    auth::UserContext,
    config::{OxShelfConfig, SocialDriver},
    models::User,
    permissions::Permission,
    repository::Repository,
};

/// A row in `social_accounts`.
#[derive(Clone, Debug, Eq, FromRow, PartialEq)]
pub struct SocialAccount {
    /// Row ID.
    pub id: u32,
    /// Owning user ID.
    #[sqlx(try_from = "i32")]
    pub user_id: u32,
    /// Lowercase driver identifier (e.g. `google`, `github`).
    pub driver: String,
    /// Provider-supplied subject identifier.
    pub driver_id: String,
    /// Always written as `""` under strict SQL modes (ADR 0009).
    pub avatar: String,
    /// Creation timestamp.
    pub created_at: Option<OffsetDateTime>,
    /// Last update timestamp.
    pub updated_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(SocialAccount {
    id,
    user_id => (try_from = i32),
    driver,
    driver_id,
    avatar,
    created_at,
    updated_at,
});

impl SocialAccount {
    /// Returns BookStack's `SocialAccount::logDescriptor()` (`"<driver>; (<id>) <name>"`).
    pub fn log_descriptor(&self, user: &User) -> String {
        format!("{}; ({}) {}", self.driver, user.id, user.name)
    }
}

/// Normalizes a driver name matching `trim(strtolower($driver))`.
pub fn normalize_driver(driver: &str) -> String {
    php_trim(driver).to_ascii_lowercase()
}

/// Returns BookStack's `Str::title($driver)` display spelling used in social notifications.
pub const fn driver_title_name(driver: SocialDriver) -> &'static str {
    match driver {
        SocialDriver::Google => "Google",
        SocialDriver::Github => "Github",
        SocialDriver::Facebook => "Facebook",
        SocialDriver::Slack => "Slack",
        SocialDriver::Twitter => "Twitter",
        SocialDriver::Azure => "Azure",
        SocialDriver::Okta => "Okta",
        SocialDriver::Gitlab => "Gitlab",
        SocialDriver::Twitch => "Twitch",
        SocialDriver::Discord => "Discord",
    }
}

/// Caps and strips control characters from a provider-supplied `error_description` before flashing.
pub fn sanitize_provider_error_description(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            other => other,
        })
        .filter(|c| !c.is_control())
        .take(512)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Configures a [`SocialiteManager`] with every active BookStack driver in `config`.
pub fn build_socialite_manager(
    config: &OxShelfConfig,
    transport: Option<Arc<dyn SocialHttpTransport>>,
) -> Result<SocialiteManager, SocialiteError> {
    let manager = match transport {
        Some(custom) => SocialiteManager::with_transport(custom),
        None => SocialiteManager::new()?,
    };
    let social = config.social();
    for driver_cfg in social.active_drivers() {
        let (Some(client_id), Some(client_secret)) =
            (driver_cfg.client_id.as_deref(), driver_cfg.client_secret.as_ref())
        else {
            continue;
        };
        let mut cfg = DriverConfig::new(
            client_id,
            client_secret.expose(),
            driver_cfg.redirect_uri.as_str(),
        );
        match driver_cfg.driver {
            SocialDriver::Google if social.google_select_account => {
                cfg = cfg.with_option("select_account", "true");
            }
            SocialDriver::Github if !social.github_allowed_orgs().is_empty() => {
                cfg = cfg.with_scopes(["read:org"]);
            }
            SocialDriver::Azure => {
                if let Some(tenant) = &social.azure_tenant {
                    cfg = cfg.with_option("tenant", tenant.as_str());
                }
            }
            SocialDriver::Okta => {
                if let Some(base_url) = &social.okta_base_url {
                    cfg = cfg.with_option("base_url", base_url.as_str());
                }
            }
            SocialDriver::Gitlab => {
                if let Some(base_uri) = &social.gitlab_base_uri {
                    cfg = cfg.with_option("instance_uri", base_uri.as_str());
                }
            }
            _ => {}
        }
        manager.configure(driver_cfg.driver.as_str(), cfg);
    }
    Ok(manager)
}

/// Repository for `social_accounts` lookups, linking, and detaching.
pub struct SocialAccountRepo<'a>(pub(crate) &'a Repository);

impl<'a> SocialAccountRepo<'a> {
    /// Creates a `social_accounts` repository bound to `repo`.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Looks up a linked social account by `(driver, driver_id)` using exact byte matching on `driver_id`.
    ///
    /// ```no_run
    /// # async fn example(accounts: &oxshelf_core::access::social::SocialAccountRepo<'_>) -> oxshelf_core::DomainResult<()> {
    /// let account = accounts.find_by_driver_id("github", "123").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn find_by_driver_id(
        &self,
        driver: &str,
        driver_id: &str,
    ) -> DomainResult<Option<SocialAccount>> {
        self.find_by_driver_id_on(&mut self.0.pool.acquire().await?, driver, driver_id)
            .await
    }

    pub(crate) async fn find_by_driver_id_on(
        &self,
        db: &mut DbConn,
        driver: &str,
        driver_id: &str,
    ) -> DomainResult<Option<SocialAccount>> {
        let driver = normalize_driver(driver);
        if driver.is_empty() || driver_id.is_empty() {
            return Ok(None);
        }
        let table = self.0.table("social_accounts");
        let driver_id_bytes = db.kind().exact_text("driver_id");
        let rows: Vec<SocialAccount> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id, user_id, driver, driver_id, avatar, created_at, updated_at \
             FROM {table} WHERE driver=? AND {driver_id_bytes}=? ORDER BY id"
        )))
        .bind(&driver)
        .bind(driver_id)
        .fetch_all(&mut *db)
        .await?;
        Ok(rows.into_iter().find(|row| row.driver_id == driver_id))
    }

    /// Lists all social accounts linked to `user_id` in insertion order.
    pub async fn list_for_user(&self, user_id: u32) -> DomainResult<Vec<SocialAccount>> {
        let table = self.0.table("social_accounts");
        Ok(crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id, user_id, driver, driver_id, avatar, created_at, updated_at \
             FROM {table} WHERE user_id=? ORDER BY id"
        )))
        .bind(user_id)
        .fetch_all(&self.0.pool)
        .await?)
    }

    /// Attaches `(driver, driver_id)` to `user_id`, writing `avatar = ''` explicitly.
    ///
    /// Caller must be the target user (non-guest) or hold `users-manage` (with admin guard).
    pub async fn attach(
        &self,
        actor: &UserContext,
        user_id: u32,
        driver: &str,
        driver_id: &str,
    ) -> DomainResult<SocialAccount> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let managing_other = actor.id() != user_id;
        if managing_other {
            actor.require(Permission::UsersManage)?;
        }
        let mut tx = self.0.begin_domain().await?;
        let _user = self.0.lock_account(&mut tx, user_id).await?;
        if managing_other {
            self.0.guard_admin(&mut tx, user_id, None, actor).await?;
        }
        let account = self.attach_on(&mut tx, user_id, driver, driver_id).await?;
        tx.commit().await?;
        Ok(account)
    }

    pub(crate) async fn attach_on(
        &self,
        db: &mut DbConn,
        user_id: u32,
        driver: &str,
        driver_id: &str,
    ) -> DomainResult<SocialAccount> {
        let driver = normalize_driver(driver);
        if driver.is_empty() || driver.chars().count() > 191 {
            return Err(DomainError::Invalid("invalid social driver"));
        }
        if driver_id.is_empty() || driver_id.chars().count() > 191 {
            return Err(DomainError::Invalid("invalid social driver id"));
        }
        if let Some(existing) = self.find_by_driver_id_on(db, &driver, driver_id).await? {
            if existing.user_id == user_id {
                return Err(DomainError::Invalid(
                    "social account is already linked to this user",
                ));
            }
            return Err(DomainError::Invalid(
                "social account is already linked to another user",
            ));
        }
        let table = self.0.table("social_accounts");
        let res = crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (user_id, driver, driver_id, avatar, created_at, updated_at) \
             VALUES (?, ?, ?, '', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
        )))
        .bind(user_id)
        .bind(&driver)
        .bind(driver_id)
        .insert_id(&mut *db)
        .await?;
        let id = u32::try_from(res).map_err(|_| DomainError::Invalid("social account ID out of range"))?;
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id, user_id, driver, driver_id, avatar, created_at, updated_at \
             FROM {table} WHERE id=?"
        )))
        .bind(id)
        .fetch_one(&mut *db)
        .await
        .map_err(DomainError::from)
    }

    /// Detaches all `social_accounts` rows for `(user_id, driver)`.
    ///
    /// Caller must be the target user (non-guest) or hold `users-manage` (with admin guard).
    pub async fn detach(&self, actor: &UserContext, user_id: u32, driver: &str) -> DomainResult<u64> {
        if actor.is_guest() {
            return Err(DomainError::Forbidden);
        }
        let managing_other = actor.id() != user_id;
        if managing_other {
            actor.require(Permission::UsersManage)?;
        }
        let driver = normalize_driver(driver);
        if driver.is_empty() {
            return Ok(0);
        }
        let mut tx = self.0.begin_domain().await?;
        let _user = self.0.lock_account(&mut tx, user_id).await?;
        if managing_other {
            self.0.guard_admin(&mut tx, user_id, None, actor).await?;
        }
        let table = self.0.table("social_accounts");
        let removed = crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE user_id=? AND driver=?"
        )))
        .bind(user_id)
        .bind(&driver)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(removed)
    }
}
