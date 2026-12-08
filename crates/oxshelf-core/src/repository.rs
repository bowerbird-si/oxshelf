//! Prefix-aware storage projections and the shared handle for domain operations.
//!
//! Raw reads such as [Repository::page] do not enforce user visibility. Use the
//! `visible_*` methods for request-facing content queries.

use crate::models::{
    Activity, ApiToken, Book, Chapter, Entity, EntityKey, EntityType, JointPermission, MfaValue, Page, Role,
    SearchTerm, Setting, Shelf, User,
};
use crate::schema::{self, Baseline, MigrationError, TablePrefix};
use crate::{api_tokens::TOKEN_COLUMNS, config::OxShelfConfig};
use sqlx::mysql::{MySqlPoolOptions, MySqlRow};
use sqlx::{AssertSqlSafe, FromRow, MySqlPool};

/// Repository for typed, bound queries against a single BookStack namespace.
///
/// ```no_run
/// # async fn example(pool: sqlx::MySqlPool) -> Result<(), sqlx::Error> {
/// use oxshelf_core::{repository::Repository, schema::TablePrefix};
/// let repo = Repository::new(pool, TablePrefix::default());
/// let book = repo.book(42).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Repository {
    pub(crate) pool: MySqlPool,
    pub(crate) activity_dispatcher: Option<std::sync::Arc<dyn crate::activity::ActivityDispatcher>>,
    pub(crate) activity_listeners: std::sync::Arc<Vec<std::sync::Arc<dyn crate::activity::ActivityListener>>>,
    pub(crate) domain_hooks: std::sync::Arc<Vec<std::sync::Arc<dyn crate::hooks::DomainHook>>>,
    pub(crate) prefix: TablePrefix,
    pub(crate) auth: crate::auth::AuthPolicy,
    pub(crate) app_timezone: jiff::tz::TimeZone,
    pub(crate) content: crate::entities::ContentOptions,
    pub(crate) setting_defaults: std::sync::Arc<std::collections::BTreeMap<&'static str, serde_json::Value>>,
}

impl Repository {
    /// Checks that the configured namespace has a populated baseline migration ledger.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) {
    /// let healthy = repo.has_migration_ledger().await;
    /// # }
    /// ```
    pub async fn has_migration_ledger(&self) -> bool {
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {}",
            self.prefix.table("migrations")
        )))
        .fetch_one(&self.pool)
        .await
        .is_ok_and(|count| count > 0)
    }

    /// Opens a private pool and installs or recognizes the baseline.
    ///
    /// ```no_run
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// use oxshelf_core::{config::OxShelfConfig, repository::Repository};
    /// let config = OxShelfConfig::load(".env")?;
    /// let (repo, baseline) = Repository::boot(&config).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn boot(config: &OxShelfConfig) -> Result<(Self, Baseline), MigrationError> {
        // SQLx pools expose their original connect options, so keep the pool private.
        let pool = MySqlPoolOptions::new()
            .connect_with(config.database_options())
            .await?;
        let baseline = schema::migrate(&pool, config.table_prefix()).await?;
        schema::migrate_oxshelf(&pool, config.table_prefix()).await?;
        Ok((
            Self::new(pool, config.table_prefix().clone())
                .with_content_options(crate::entities::ContentOptions::from_config(config))
                .with_setting_defaults(config)
                .with_auth_options(config),
            baseline,
        ))
    }

    /// Wraps a pool and validated prefix.
    pub fn new(pool: MySqlPool, prefix: TablePrefix) -> Self {
        Self {
            pool,
            prefix,
            activity_dispatcher: None,
            activity_listeners: Default::default(),
            domain_hooks: Default::default(),
            auth: Default::default(),
            app_timezone: jiff::tz::TimeZone::UTC,
            content: Default::default(),
            setting_defaults: Default::default(),
        }
    }

    /// Looks up a non-deleted entity by both key components.
    pub async fn entity(&self, key: EntityKey) -> sqlx::Result<Option<Entity>> {
        let table = self.prefix.table("entities");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE id = ? AND type = ? AND deleted_at IS NULL",
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_optional(&self.pool)
        .await
    }

    /// Loads a non-deleted shelf.
    pub async fn shelf(&self, id: u64) -> sqlx::Result<Option<Shelf>> {
        self.container(EntityKey::new(id, EntityType::Shelf)).await
    }

    /// Loads a non-deleted book.
    pub async fn book(&self, id: u64) -> sqlx::Result<Option<Book>> {
        self.container(EntityKey::new(id, EntityType::Book)).await
    }

    /// Loads a non-deleted chapter.
    pub async fn chapter(&self, id: u64) -> sqlx::Result<Option<Chapter>> {
        self.container(EntityKey::new(id, EntityType::Chapter)).await
    }

    /// Loads a non-deleted page, including drafts. This does not check permissions.
    pub async fn page(&self, id: u64) -> sqlx::Result<Option<Page>> {
        let entities = self.prefix.table("entities");
        let page = self.prefix.table("entity_page_data");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT e.*, p.* FROM {entities} e JOIN {page} p ON p.page_id = e.id
             WHERE e.id = ? AND e.type = ? AND e.deleted_at IS NULL",
        )))
        .bind(id)
        .bind(EntityType::Page.as_str())
        .fetch_optional(&self.pool)
        .await
    }

    /// Looks up public account metadata by ID.
    pub async fn user(&self, id: u32) -> sqlx::Result<Option<User>> {
        let table = self.prefix.table("users");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id, name, email, slug, external_auth_id, system_name, email_confirmed
             FROM {table} WHERE id = ?",
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
    }

    /// Returns public names for a batch of account IDs, omitting deleted accounts.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository) -> sqlx::Result<()> {
    /// let names = repo.user_names(&[1, 2]).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn user_names(&self, ids: &[u32]) -> sqlx::Result<std::collections::BTreeMap<u32, String>> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let table = self.prefix.table("users");
        let mut query =
            sqlx::QueryBuilder::<sqlx::MySql>::new(format!("SELECT id,name FROM {table} WHERE id IN ("));
        let mut values = query.separated(",");
        for &id in ids {
            values.push_bind(id);
        }
        query.push(")");
        let rows: Vec<(u32, String)> = query.build_query_as().fetch_all(&self.pool).await?;
        Ok(rows.into_iter().collect())
    }

    /// Looks up a role by ID.
    pub async fn role(&self, id: u32) -> sqlx::Result<Option<Role>> {
        let table = self.prefix.table("roles");
        sqlx::query_as(AssertSqlSafe(format!("SELECT * FROM {table} WHERE id = ?")))
            .bind(id)
            .fetch_optional(&self.pool)
            .await
    }

    /// Looks up the stored grant without interpreting its status.
    pub async fn joint_permission(
        &self,
        role_id: i32,
        key: EntityKey,
    ) -> sqlx::Result<Option<JointPermission>> {
        let table = self.prefix.table("joint_permissions");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE role_id = ? AND entity_type = ? AND entity_id = ?",
        )))
        .bind(role_id)
        .bind(key.kind.as_str())
        .bind(key.id)
        .fetch_optional(&self.pool)
        .await
    }

    /// Returns a setting by its primary key.
    pub async fn setting(&self, key: &str) -> sqlx::Result<Option<Setting>> {
        let table = self.prefix.table("settings");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE setting_key = ?"
        )))
        .bind(key)
        .fetch_optional(&self.pool)
        .await
    }

    /// Loads one activity row by ID.
    pub async fn activity(&self, id: u32) -> sqlx::Result<Option<Activity>> {
        let table = self.prefix.table("activities");
        sqlx::query_as(AssertSqlSafe(format!("SELECT * FROM {table} WHERE id = ?")))
            .bind(id)
            .fetch_optional(&self.pool)
            .await
    }

    /// Lists the indexed terms for an entity in insertion order.
    pub async fn search_terms(&self, key: EntityKey) -> sqlx::Result<Vec<SearchTerm>> {
        let table = self.prefix.table("search_terms");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE entity_type = ? AND entity_id = ? ORDER BY id",
        )))
        .bind(key.kind.as_str())
        .bind(key.id)
        .fetch_all(&self.pool)
        .await
    }

    /// Looks up a token record by public identifier, without validating it.
    pub async fn api_token(&self, token_id: &str) -> sqlx::Result<Option<ApiToken>> {
        let table = self.prefix.table("api_tokens");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT {TOKEN_COLUMNS} FROM {table} WHERE token_id = ?"
        )))
        .bind(token_id)
        .fetch_optional(&self.pool)
        .await
    }

    /// Returns opaque MFA rows for a user in insertion order.
    pub async fn mfa_values(&self, user_id: i32) -> sqlx::Result<Vec<MfaValue>> {
        let table = self.prefix.table("mfa_values");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE user_id = ? ORDER BY id"
        )))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    async fn container<T>(&self, key: EntityKey) -> sqlx::Result<Option<T>>
    where
        T: for<'r> FromRow<'r, MySqlRow> + Send + Unpin,
    {
        let entities = self.prefix.table("entities");
        let extra = self.prefix.table("entity_container_data");
        sqlx::query_as(AssertSqlSafe(format!(
            "SELECT e.*, c.* FROM {entities} e JOIN {extra} c ON c.entity_id = e.id AND c.entity_type = e.type
             WHERE e.id = ? AND e.type = ? AND e.deleted_at IS NULL",
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_optional(&self.pool)
        .await
    }
}
