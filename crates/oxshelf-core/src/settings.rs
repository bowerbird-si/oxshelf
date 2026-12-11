//! Typed application and per-user settings backed by BookStack's settings table.

use crate::db::DbConn;
use crate::{models::Setting, repository::Repository};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;

const REGISTRATION_ROLE: &str = "registration-role";
const REGISTRATION_DEFAULT_ROLE: &str = "registration-default-role";

pub(crate) struct RegistrationRoles {
    pub(crate) effective: Option<u32>,
    fallback: Option<u32>,
}

impl RegistrationRoles {
    pub(crate) fn references(&self, id: u32) -> bool {
        self.effective == Some(id) || self.fallback == Some(id)
    }
}

/// Converts a stored setting to its BookStack value, using the supplied fallback for empty strings.
///
/// ```
/// use oxshelf_core::settings::coerce;
/// use serde_json::json;
/// assert_eq!(coerce("true", "string", json!(false)), json!(true));
/// ```
pub fn coerce(value: &str, kind: &str, default: Value) -> Value {
    match (kind, value) {
        ("array", s) => serde_json::from_str::<Value>(s)
            .ok()
            .filter(|v| v.is_array() || v.is_object())
            .unwrap_or_else(|| json!([])),
        (_, "") => default,
        (_, "true") => json!(true),
        (_, "false") => json!(false),
        ("boolean", "1") => json!(true),
        ("boolean", "0") => json!(false),
        ("integer", s) => s.parse::<i64>().map_or(default, |n| json!(n)),
        (_, s) => json!(s),
    }
}

/// Returns the defaults from the pinned BookStack setting configuration.
pub fn default_value(key: &str) -> Value {
    match key {
        "app-name" => json!("BookStack"),
        "app-logo" => json!(""),
        "app-name-header" | "notifications#comment-mentions" => json!(true),
        "app-editor" => json!("wysiwyg"),
        "app-homepage-type" => json!("default"),
        "bookshelves_view_type" | "bookshelf_view_type" | "books_view_type" => json!("grid"),
        "ui-shortcuts" => json!("{}"),
        "app-color" | "link-color" | "page-color" => json!("#206ea7"),
        "app-color-light" | "app-color-light-dark" => json!("rgba(32,110,167,0.15)"),
        "bookshelf-color" => json!("#a94747"),
        "book-color" => json!("#077b70"),
        "chapter-color" => json!("#af4d0d"),
        "page-draft-color" => json!("#7e50b1"),
        "app-color-dark" => json!("#195785"),
        "link-color-dark" | "page-color-dark" => json!("#429fe3"),
        "bookshelf-color-dark" => json!("#ff5454"),
        "book-color-dark" => json!("#389f60"),
        "chapter-color-dark" => json!("#ee7a2d"),
        "page-draft-color-dark" => json!("#a66ce8"),
        _ => json!(false),
    }
}

impl Repository {
    pub(crate) fn with_setting_defaults(mut self, config: &crate::config::OxShelfConfig) -> Self {
        self.setting_defaults = std::sync::Arc::new(
            [
                ("dark-mode-enabled", "APP_DEFAULT_DARK_MODE"),
                ("bookshelves_view_type", "APP_VIEWS_BOOKSHELVES"),
                ("bookshelf_view_type", "APP_VIEWS_BOOKSHELF"),
                ("books_view_type", "APP_VIEWS_BOOKS"),
            ]
            .into_iter()
            .filter_map(|(key, env)| {
                let value = config.get(env)?;
                let value = if key == "dark-mode-enabled" {
                    json!(config.default_dark_mode())
                } else {
                    coerce(value, "string", default_value(key))
                };
                Some((key, value))
            })
            .collect(),
        );
        self
    }
}

/// Reads and writes settings for a namespace. Callers authorize writes.
pub struct SettingsRepo<'a>(pub(crate) &'a Repository);

impl<'a> SettingsRepo<'a> {
    /// Associates the settings store with a repository.
    pub fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Reads an application setting using its built-in default when absent.
    pub async fn get(&self, key: &str) -> sqlx::Result<Value> {
        self.get_with_default(key, default_value(key)).await
    }

    /// Reads a stored setting with a caller-provided fallback.
    pub async fn get_with_default(&self, key: &str, fallback: Value) -> sqlx::Result<Value> {
        Ok(match self.0.setting(key).await? {
            Some(row) => coerce(&row.value, &row.value_type, fallback),
            None => fallback,
        })
    }

    pub(crate) async fn get_on(&self, db: &mut DbConn, key: &str) -> sqlx::Result<Value> {
        Ok(match self.read_on(db, key, false).await? {
            Some(row) => coerce(&row.value, &row.value_type, default_value(key)),
            None => default_value(key),
        })
    }

    async fn read_on(&self, db: &mut DbConn, key: &str, lock: bool) -> sqlx::Result<Option<Setting>> {
        let table = self.0.table("settings");
        let locking = if lock { " FOR UPDATE" } else { "" };
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE setting_key=?{locking}"
        )))
        .bind(key)
        .fetch_optional(&mut *db)
        .await
    }

    /// Reads the effective signup role. An explicit zero suppresses the legacy default.
    ///
    /// ```no_run
    /// # async fn read(repo: &oxshelf_core::repository::Repository) -> sqlx::Result<()> {
    /// let role = oxshelf_core::settings::SettingsRepo::new(repo).effective_registration_role_id().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn effective_registration_role_id(&self) -> sqlx::Result<Option<u32>> {
        Ok(self
            .registration_roles_on(&mut self.0.pool.acquire().await?, false)
            .await?
            .effective)
    }

    // Lock both keys so registration and role deletion see the same precedence and references.
    pub(crate) async fn registration_roles(&self, db: &mut DbConn) -> sqlx::Result<RegistrationRoles> {
        self.registration_roles_on(db, true).await
    }

    async fn registration_roles_on(&self, db: &mut DbConn, lock: bool) -> sqlx::Result<RegistrationRoles> {
        let primary = self.read_on(db, REGISTRATION_ROLE, lock).await?;
        let default = self.read_on(db, REGISTRATION_DEFAULT_ROLE, lock).await?;
        let role_id = |row: Setting| {
            integer(&coerce(&row.value, &row.value_type, Value::Null))
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
        };
        let fallback = default.and_then(role_id);
        Ok(RegistrationRoles {
            effective: primary
                .filter(|row| !row.value.is_empty())
                .map_or(fallback, role_id),
            fallback,
        })
    }

    /// Reads a bounded integer, accepting numeric strings used by BookStack.
    pub async fn get_integer(&self, key: &str, fallback: i64, min: i64, max: i64) -> sqlx::Result<i64> {
        Ok(integer(&self.get_with_default(key, json!(fallback)).await?)
            .map_or(fallback, |v| v.max(min).min(max)))
    }

    /// Writes a value in BookStack's string or JSON array encoding.
    pub async fn set(&self, key: &str, value: &Value) -> sqlx::Result<()> {
        let mut tx = self.0.pool.begin_write().await?;
        // Serialize app-name changes with consent, including equivalent keys
        // under the settings table's collation.
        self.0.lock_domain(&mut tx).await?;
        self.set_on(&mut tx, key, value).await?;
        tx.commit().await
    }

    // The caller must hold the domain lock when writing app-name.
    pub(crate) async fn set_on(&self, db: &mut DbConn, key: &str, value: &Value) -> sqlx::Result<()> {
        let table = self.0.table("settings");
        let (encoded, kind) = match value {
            Value::String(s) => (s.clone(), "string"),
            Value::Array(items) => {
                let items: Vec<_> = items
                    .iter()
                    .filter(|v| match v {
                        Value::Array(values) => values.iter().any(truthy),
                        Value::Object(values) => values.values().any(truthy),
                        other => truthy(other),
                    })
                    .collect();
                (json!(items).to_string(), "array")
            }
            Value::Object(_) => (value.to_string(), "array"),
            Value::Null => (String::new(), "string"),
            value => (value.to_string(), "string"),
        };
        let conflict = if db.kind().mysql_family() {
            "ON DUPLICATE KEY UPDATE value=VALUES(value),type=VALUES(type),updated_at=CURRENT_TIMESTAMP"
        } else {
            "ON CONFLICT (setting_key) DO UPDATE SET value=excluded.value,type=excluded.type,updated_at=CURRENT_TIMESTAMP"
        };
        crate::db::query(AssertSqlSafe(format!("INSERT INTO {table} (setting_key,value,type,created_at,updated_at) VALUES (?,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP) {conflict}")))
            .bind(key).bind(encoded).bind(kind).execute(&mut *db).await?;
        Ok(())
    }

    /// Removes an explicit setting so its default applies again.
    pub async fn remove(&self, key: &str) -> sqlx::Result<()> {
        let mut tx = self.0.begin_domain().await?;
        self.remove_on(&mut tx, key).await?;
        tx.commit().await
    }

    async fn remove_on(&self, db: &mut DbConn, key: &str) -> sqlx::Result<()> {
        let table = self.0.table("settings");
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE setting_key=?")))
            .bind(key)
            .execute(&mut *db)
            .await?;
        Ok(())
    }

    /// Lists stored app settings or the settings for one user.
    pub async fn list(&self, user: Option<u32>) -> sqlx::Result<Vec<Setting>> {
        let table = self.0.table("settings");
        Ok(if let Some(id) = user {
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {table} WHERE setting_key LIKE ? ORDER BY setting_key"
            )))
            .bind(format!("user:{id}:%"))
            .fetch_all(&self.0.pool)
            .await?
        } else {
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {table} WHERE setting_key NOT LIKE ? ORDER BY setting_key"
            )))
            .bind("user:%")
            .fetch_all(&self.0.pool)
            .await?
        })
    }

    /// Reads a persisted user setting. Guest settings belong in the web session.
    pub async fn get_user(&self, id: u32, key: &str) -> sqlx::Result<Value> {
        let fallback = self
            .0
            .setting_defaults
            .get(key)
            .cloned()
            .unwrap_or_else(|| default_value(key));
        self.get_with_default(&format!("user:{id}:{key}"), fallback).await
    }

    pub(crate) async fn get_user_on(&self, db: &mut DbConn, id: u32, key: &str) -> sqlx::Result<Value> {
        let fallback = self
            .0
            .setting_defaults
            .get(key)
            .cloned()
            .unwrap_or_else(|| default_value(key));
        Ok(
            match self.read_on(db, &format!("user:{id}:{key}"), false).await? {
                Some(row) => coerce(&row.value, &row.value_type, fallback),
                None => fallback,
            },
        )
    }

    /// Writes a persisted user setting.
    pub async fn set_user(&self, id: u32, key: &str, value: &str) -> sqlx::Result<()> {
        self.set_on(
            &mut self.0.pool.acquire().await?,
            &format!("user:{id}:{key}"),
            &json!(value),
        )
        .await
    }

    /// Removes a persisted user setting.
    pub async fn remove_user(&self, id: u32, key: &str) -> sqlx::Result<()> {
        self.remove_on(&mut self.0.pool.acquire().await?, &format!("user:{id}:{key}"))
            .await
    }
}

pub(crate) fn integer(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        let n = v.as_f64().or_else(|| v.as_str()?.trim().parse::<f64>().ok())?;
        n.is_finite().then_some(n as i64)
    })
}

pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_f64() != Some(0.0),
        Value::String(v) => !matches!(v.as_str(), "" | "0"),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
        Value::Null => false,
    }
}

impl SettingsRepo<'_> {
    /// Updates application settings atomically and emits one settings activity.
    pub async fn update_application_settings(
        &self,
        actor: &crate::auth::UserContext,
        category: &str,
        changes: &[(&str, Value)],
    ) -> crate::DomainResult<()> {
        self.update_application_settings_returning_previous(actor, category, changes)
            .await
            .map(|_| ())
    }

    /// Updates application settings atomically, emits one settings activity, and returns
    /// the previous stored value read under the transaction lock for each updated key.
    pub async fn update_application_settings_returning_previous(
        &self,
        actor: &crate::auth::UserContext,
        category: &str,
        changes: &[(&str, Value)],
    ) -> crate::DomainResult<std::collections::BTreeMap<String, Option<String>>> {
        use crate::{
            activity::{ActivityDetail, ActivityType},
            permissions::Permission,
        };
        actor.require(Permission::SettingsManage)?;
        let mut tx = self.0.begin_domain().await?;
        let mut previous = std::collections::BTreeMap::new();
        for (key, value) in changes {
            if !previous.contains_key(*key) {
                let existing = self.read_on(&mut tx, key, true).await?.map(|row| row.value);
                previous.insert((*key).to_owned(), existing);
            }
            self.set_on(&mut tx, key, value).await?;
        }
        let event = self
            .0
            .record_activity_with_ip(
                &mut tx,
                actor.id(),
                ActivityType::SETTINGS_UPDATE,
                ActivityDetail::Text(category.to_owned()),
                None,
            )
            .await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(previous)
    }

    pub(crate) async fn notification_preference_on(
        &self,
        db: &mut DbConn,
        id: u32,
        key: &str,
    ) -> sqlx::Result<bool> {
        let canonical = format!("notifications#{key}");
        let mut fallback = default_value(&canonical);
        let canonical = format!("user:{id}:{canonical}");
        let alias = format!("user:{id}:notifications_{}", key.replace('-', "_"));
        for key in [&canonical, &alias] {
            if let Some(row) = self.read_on(db, key, false).await? {
                fallback = coerce(&row.value, &row.value_type, fallback);
                break;
            }
        }
        Ok(truthy(&fallback))
    }

    /// Reads a user's watch digest cadence (`immediate`, `hourly`, or `daily`).
    pub(crate) async fn digest_cadence_on(
        &self,
        db: &mut DbConn,
        user_id: u32,
    ) -> sqlx::Result<crate::notifications::DigestCadence> {
        let key = format!("user:{user_id}:notifications#digest-cadence");
        let cadence = self
            .read_on(db, &key, false)
            .await?
            .and_then(|row| crate::notifications::DigestCadence::parse(&row.value))
            .unwrap_or(crate::notifications::DigestCadence::Immediate);
        Ok(cadence)
    }

    /// Updates notification preferences as a single transaction.
    pub async fn update_notification_preferences(
        &self,
        actor: &crate::auth::UserContext,
        changes: &[(&str, bool)],
    ) -> crate::DomainResult<()> {
        actor.require(crate::permissions::Permission::ReceiveNotifications)?;
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(crate::permissions::Permission::ReceiveNotifications)?;
        for (key, enabled) in changes {
            if crate::notifications::PREFERENCES.contains(key) {
                self.set_on(
                    &mut tx,
                    &format!("user:{}:notifications#{key}", fresh.id()),
                    &json!(enabled),
                )
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Updates a member's watch digest cadence (`immediate`, `hourly`, or `daily`).
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, member: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::{notifications::DigestCadence, settings::SettingsRepo};
    /// SettingsRepo::new(repo).update_digest_cadence(member, DigestCadence::Daily).await
    /// # }
    /// ```
    pub async fn update_digest_cadence(
        &self,
        actor: &crate::auth::UserContext,
        cadence: crate::notifications::DigestCadence,
    ) -> crate::DomainResult<()> {
        actor.require(crate::permissions::Permission::ReceiveNotifications)?;
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(crate::permissions::Permission::ReceiveNotifications)?;
        self.set_on(
            &mut tx,
            &format!("user:{}:notifications#digest-cadence", fresh.id()),
            &json!(cadence.as_str()),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bookstack_coercion() {
        assert_eq!(coerce("", "string", json!(42)), 42);
        assert_eq!(coerce("false", "string", json!(true)), false);
        assert_eq!(coerce("broken", "array", json!(false)), json!([]));
        assert_eq!(coerce("25", "integer", json!(false)), 25);
        assert_eq!(integer(&json!("2.9")), Some(2));
    }
}
