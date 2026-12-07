//! Socialite account link persistence (`social_accounts`).

use sqlx::{AssertSqlSafe, FromRow, MySqlConnection};
use time::OffsetDateTime;

use crate::{
    DomainError, DomainResult, access::php_trim, auth::UserContext, models::User, permissions::Permission,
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

/// Repository for `social_accounts` lookups, linking, and detaching.
pub struct SocialAccountRepo<'a>(pub(crate) &'a Repository);

impl<'a> SocialAccountRepo<'a> {
    /// Creates a `social_accounts` repository bound to `repo`.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Looks up a linked social account by `(driver, driver_id)` using exact byte matching on `driver_id`.
    pub async fn find_by_driver_id(
        &self,
        driver: &str,
        driver_id: &str,
    ) -> DomainResult<Option<SocialAccount>> {
        self.find_by_driver_id_on(&mut *self.0.pool.acquire().await?, driver, driver_id)
            .await
    }

    pub(crate) async fn find_by_driver_id_on(
        &self,
        db: &mut MySqlConnection,
        driver: &str,
        driver_id: &str,
    ) -> DomainResult<Option<SocialAccount>> {
        let driver = normalize_driver(driver);
        if driver.is_empty() || driver_id.is_empty() {
            return Ok(None);
        }
        let table = self.0.prefix.table("social_accounts");
        let rows: Vec<SocialAccount> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id, user_id, driver, driver_id, avatar, created_at, updated_at \
             FROM {table} WHERE driver=? AND driver_id=? ORDER BY id"
        )))
        .bind(&driver)
        .bind(driver_id)
        .fetch_all(db)
        .await?;
        Ok(rows.into_iter().find(|row| row.driver_id == driver_id))
    }

    /// Lists all social accounts linked to `user_id` in insertion order.
    pub async fn list_for_user(&self, user_id: u32) -> DomainResult<Vec<SocialAccount>> {
        let table = self.0.prefix.table("social_accounts");
        Ok(sqlx::query_as(AssertSqlSafe(format!(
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
        let mut tx = self.0.pool.begin().await?;
        self.0.lock_domain(&mut tx).await?;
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
        db: &mut MySqlConnection,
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
        let table = self.0.prefix.table("social_accounts");
        let res = sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (user_id, driver, driver_id, avatar, created_at, updated_at) \
             VALUES (?, ?, ?, '', NOW(), NOW())"
        )))
        .bind(user_id)
        .bind(&driver)
        .bind(driver_id)
        .execute(&mut *db)
        .await?;
        let id = u32::try_from(res.last_insert_id())
            .map_err(|_| DomainError::Invalid("social account ID out of range"))?;
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id, user_id, driver, driver_id, avatar, created_at, updated_at \
             FROM {table} WHERE id=?"
        )))
        .bind(id)
        .fetch_one(db)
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
        let mut tx = self.0.pool.begin().await?;
        self.0.lock_domain(&mut tx).await?;
        let _user = self.0.lock_account(&mut tx, user_id).await?;
        if managing_other {
            self.0.guard_admin(&mut tx, user_id, None, actor).await?;
        }
        let table = self.0.prefix.table("social_accounts");
        let removed = sqlx::query(AssertSqlSafe(format!(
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
