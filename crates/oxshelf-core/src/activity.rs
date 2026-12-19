//! BookStack activity taxonomy, IP masking, and post-commit listeners.

use crate::db::DbTx;
use crate::db::QueryBuilder;

use crate::DomainResult;
use crate::db::DbConn;
use crate::{models::EntityKey, repository::Repository};
use sqlx::AssertSqlSafe;
use std::sync::Arc;

pub use crate::models::Activity as ActivityRecord;

/// Names of BookStack activity events.
///
/// ```
/// use oxshelf_core::activity::ActivityType;
/// assert!(ActivityType::all().contains(&ActivityType::PAGE_CREATE));
/// ```
pub struct ActivityType;

macro_rules! activity_types {
    ($( $name:ident = $value:literal, )+) => {
        impl ActivityType {
            $(
                #[doc = concat!("BookStack `", $value, "` event.")]
                pub const $name: &'static str = $value;
            )+

            /// Returns all event names in BookStack declaration order.
            pub const fn all() -> &'static [&'static str] {
                &[$(Self::$name),+]
            }
        }
    };
}

impl ActivityType {
    /// OxShelf's own audit-only event for a refused GitHub organization check. It isn't one of
    /// BookStack's types, so [Self::all] leaves it out, and it never reaches webhooks.
    pub const AUTH_LOGIN_REFUSED: &'static str = "auth_login_refused";
}

activity_types! {
    PAGE_CREATE = "page_create",
    PAGE_UPDATE = "page_update",
    PAGE_DELETE = "page_delete",
    PAGE_RESTORE = "page_restore",
    PAGE_MOVE = "page_move",
    CHAPTER_CREATE = "chapter_create",
    CHAPTER_UPDATE = "chapter_update",
    CHAPTER_DELETE = "chapter_delete",
    CHAPTER_MOVE = "chapter_move",
    BOOK_CREATE = "book_create",
    BOOK_CREATE_FROM_CHAPTER = "book_create_from_chapter",
    BOOK_UPDATE = "book_update",
    BOOK_DELETE = "book_delete",
    BOOK_SORT = "book_sort",
    BOOKSHELF_CREATE = "bookshelf_create",
    BOOKSHELF_CREATE_FROM_BOOK = "bookshelf_create_from_book",
    BOOKSHELF_UPDATE = "bookshelf_update",
    BOOKSHELF_DELETE = "bookshelf_delete",
    COMMENTED_ON = "commented_on",
    COMMENT_CREATE = "comment_create",
    COMMENT_UPDATE = "comment_update",
    COMMENT_DELETE = "comment_delete",
    PERMISSIONS_UPDATE = "permissions_update",
    REVISION_RESTORE = "revision_restore",
    REVISION_DELETE = "revision_delete",
    SETTINGS_UPDATE = "settings_update",
    MAINTENANCE_ACTION_RUN = "maintenance_action_run",
    RECYCLE_BIN_EMPTY = "recycle_bin_empty",
    RECYCLE_BIN_RESTORE = "recycle_bin_restore",
    RECYCLE_BIN_DESTROY = "recycle_bin_destroy",
    USER_CREATE = "user_create",
    USER_UPDATE = "user_update",
    USER_DELETE = "user_delete",
    USER_MFA_RESET = "user_mfa_reset",
    API_TOKEN_CREATE = "api_token_create",
    API_TOKEN_UPDATE = "api_token_update",
    API_TOKEN_DELETE = "api_token_delete",
    ROLE_CREATE = "role_create",
    ROLE_UPDATE = "role_update",
    ROLE_DELETE = "role_delete",
    AUTH_PASSWORD_RESET = "auth_password_reset_request",
    AUTH_PASSWORD_RESET_UPDATE = "auth_password_reset_update",
    AUTH_LOGIN = "auth_login",
    AUTH_REGISTER = "auth_register",
    MFA_SETUP_METHOD = "mfa_setup_method",
    MFA_REMOVE_METHOD = "mfa_remove_method",
    WEBHOOK_CREATE = "webhook_create",
    WEBHOOK_UPDATE = "webhook_update",
    WEBHOOK_DELETE = "webhook_delete",
    IMPORT_CREATE = "import_create",
    IMPORT_RUN = "import_run",
    IMPORT_DELETE = "import_delete",
    SORT_RULE_CREATE = "sort_rule_create",
    SORT_RULE_UPDATE = "sort_rule_update",
    SORT_RULE_DELETE = "sort_rule_delete",
}

/// Masks origin addresses without canonicalizing the retained groups.
///
/// ```
/// use oxshelf_core::activity::IpFormatter;
/// assert_eq!(IpFormatter::new("10.2.3.4", 2).format(), "10.2.x.x");
/// ```
pub struct IpFormatter<'a> {
    ip: &'a str,
    precision: u8,
}

impl<'a> IpFormatter<'a> {
    /// Trims the address and caps precision at four.
    pub fn new(ip: &'a str, precision: u8) -> Self {
        Self {
            ip: ip.trim(),
            precision: precision.min(4),
        }
    }

    /// Masks the last one or two groups per precision step for IPv4 or IPv6, respectively.
    pub fn format(&self) -> String {
        if self.ip.is_empty() || self.precision == 4 {
            return self.ip.to_owned();
        }
        let (separator, width, groups_per_step) = if self.ip.contains(':') {
            (':', 8, 2)
        } else {
            ('.', 4, 1)
        };
        let mut groups: Vec<_> = self.ip.split(separator).collect();
        // Mirrors PHP's insertion index, including its fallback when an empty group is first.
        while groups.len() < width {
            let at = groups
                .iter()
                .position(|group| group.is_empty())
                .filter(|index| *index != 0)
                .unwrap_or(groups.len() - 1);
            groups.insert(at, "0");
        }
        if let Some(empty) = groups.iter_mut().find(|group| group.is_empty()) {
            *empty = "0";
        }
        groups[usize::from(self.precision) * groups_per_step..width].fill("x");
        groups.join(if separator == ':' { ":" } else { "." })
    }
}

tokio::task_local! {
    static AUDIT_IP: String;
}

/// Runs a request with its masked IP attached to activity writes in that future.
///
/// Outside this scope activity writes keep their existing empty-IP default.
pub async fn with_request_ip<T>(
    ip: Option<std::net::IpAddr>,
    precision: u8,
    future: impl std::future::Future<Output = T>,
) -> T {
    let masked = ip.map_or_else(String::new, |ip| {
        IpFormatter::new(&ip.to_string(), precision).format()
    });
    AUDIT_IP.scope(masked, future).await
}

/// Detail attached to an activity event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ActivityDetail {
    /// A plain descriptor, without an entity link.
    Text(String),
    /// A descriptor attached to a content entity.
    Entity {
        /// Entity referenced by the record.
        key: EntityKey,
        /// Human-readable descriptor.
        detail: String,
    },
}

/// An audit record and its dispatch details.
#[derive(Clone)]
pub struct ActivityEvent {
    /// The persisted audit record.
    pub record: ActivityRecord,
    /// Content entity reference or plain text.
    pub detail: ActivityDetail,
    pub(crate) related_item: Option<serde_json::Value>,
    pub(crate) related_path: Vec<String>,
    pub(crate) comment_id: Option<u32>,
    pub(crate) new_mentions: Vec<u32>,
}

/// Post-commit observation, such as waking a worker for already queued jobs.
///
/// Listeners must handle their own failures. The activity and mutation have
/// already committed, and listeners cannot roll them back.
pub trait ActivityListener: Send + Sync {
    /// Receives an activity after its database transaction commits.
    fn on_activity<'a>(&'a self, event: &'a ActivityEvent) -> ActivityFuture<'a>;
}

/// An object-safe listener future.
pub type ActivityFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

/// Adds durable side effects to the same transaction as an activity.
pub trait ActivityDispatcher: Send + Sync {
    /// Formats and inserts jobs using the originating transaction, without sending anything.
    fn enqueue<'a>(
        &'a self,
        repo: &'a Repository,
        db: &'a mut DbConn,
        event: &'a ActivityEvent,
    ) -> DispatchFuture<'a>;
}

/// An object-safe future for transactional dispatch.
pub type DispatchFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = DomainResult<()>> + Send + 'a>>;

impl Repository {
    /// Sets the dispatcher used when committing an activity transaction.
    pub fn with_activity_dispatcher(mut self, dispatcher: impl ActivityDispatcher + 'static) -> Self {
        self.activity_dispatcher = Some(Arc::new(dispatcher));
        self
    }

    /// Enqueues side effects and commits before notifying listeners.
    ///
    /// An enqueue failure rolls back the transaction, including all activity and job writes.
    pub async fn commit_with_activities<'a>(
        &self,
        mut tx: DbTx,
        events: impl IntoIterator<Item = &'a ActivityEvent>,
    ) -> DomainResult<()> {
        let events: Vec<_> = events.into_iter().collect();
        if let Some(dispatcher) = &self.activity_dispatcher {
            for event in &events {
                dispatcher.enqueue(self, &mut tx, event).await?;
            }
        }
        tx.commit().await?;
        for event in events {
            self.notify_activity(event).await;
        }
        Ok(())
    }

    /// Adds a post-commit listener to this repository handle.
    pub fn with_activity_listener(mut self, listener: impl ActivityListener + 'static) -> Self {
        Arc::make_mut(&mut self.activity_listeners).push(Arc::new(listener));
        self
    }

    /// Calls installed listeners. Only call this after the corresponding commit succeeds.
    pub async fn notify_activity(&self, event: &ActivityEvent) {
        for listener in self.activity_listeners.iter() {
            listener.on_activity(event).await;
        }
    }

    /// Writes an activity in the supplied transaction with an already masked IP, if available.
    ///
    /// Use [Self::commit_with_activities] to commit the record and its jobs together.
    pub async fn record_activity_with_ip(
        &self,
        db: &mut DbConn,
        actor: u32,
        event: &'static str,
        detail: ActivityDetail,
        masked_ip: Option<&str>,
    ) -> sqlx::Result<ActivityEvent> {
        let (text, target) = match &detail {
            ActivityDetail::Text(text) => (text, None),
            ActivityDetail::Entity { key, detail } => (detail, Some((key.id, key.kind.as_str()))),
        };
        self.write_activity(db, actor, event, target, text, masked_ip)
            .await
    }

    pub(crate) async fn write_activity(
        &self,
        db: &mut DbConn,
        actor: u32,
        event: &'static str,
        target: Option<(u64, &str)>,
        text: &str,
        masked_ip: Option<&str>,
    ) -> sqlx::Result<ActivityEvent> {
        let id = self
            .insert_activity(db, actor, event, target, text, masked_ip)
            .await?;
        let table = self.table("activities");
        let record = crate::db::query_as(AssertSqlSafe(format!("SELECT * FROM {table} WHERE id=?")))
            .bind(id)
            .fetch_one(&mut *db)
            .await?;
        let detail = target
            .and_then(|(id, kind)| {
                crate::models::EntityType::try_from(kind.to_owned())
                    .ok()
                    .map(|kind| ActivityDetail::Entity {
                        key: EntityKey::new(id, kind),
                        detail: text.to_owned(),
                    })
            })
            .unwrap_or_else(|| ActivityDetail::Text(text.to_owned()));
        Ok(ActivityEvent {
            record,
            detail,
            related_item: None,
            related_path: Vec::new(),
            comment_id: None,
            new_mentions: Vec::new(),
        })
    }

    pub(crate) async fn insert_activity(
        &self,
        db: &mut DbConn,
        actor: u32,
        event: &'static str,
        target: Option<(u64, &str)>,
        detail: &str,
        masked_ip: Option<&str>,
    ) -> sqlx::Result<u64> {
        let target = target.filter(|(_, kind)| {
            matches!(*kind, "bookshelf" | "book" | "chapter" | "page")
                || (*kind == "import"
                    && matches!(
                        event,
                        ActivityType::IMPORT_CREATE | ActivityType::IMPORT_DELETE | ActivityType::IMPORT_RUN
                    ))
        });
        let table = self.table("activities");
        let ip = masked_ip
            .map(str::to_owned)
            .or_else(|| AUDIT_IP.try_with(Clone::clone).ok())
            .unwrap_or_default();
        let id = crate::db::query(AssertSqlSafe(format!("INSERT INTO {table} (type, detail, user_id, ip, loggable_id, loggable_type, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")))
            .bind(event).bind(detail).bind(actor).bind(ip)
            .bind(target.map(|target| target.0)).bind(target.map(|target| target.1))
            .insert_id(&mut *db).await?;
        self.insert_mcp_attribution(db, crate::mcp::attribution::Target::Activity, id)
            .await?;
        Ok(id)
    }
}

impl Repository {
    /// Looks up an audit target, including items pending in the recycle bin.
    pub async fn audit_entity(&self, key: EntityKey) -> sqlx::Result<Option<crate::models::Entity>> {
        self.audit_entity_on(&mut self.pool.acquire().await?, key).await
    }

    pub(crate) async fn audit_entity_on(
        &self,
        db: &mut DbConn,
        key: EntityKey,
    ) -> sqlx::Result<Option<crate::models::Entity>> {
        let table = self.table("entities");
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT * FROM {table} WHERE id=? AND type=?"
        )))
        .bind(key.id)
        .bind(key.kind.as_str())
        .fetch_optional(&mut *db)
        .await
    }
}

/// Optional filters for the settings audit log.
#[derive(Default)]
pub struct AuditFilters<'a> {
    /// Event key.
    pub event: &'a str,
    /// Actor ID as supplied in the query. An empty string means no filter.
    pub user: &'a str,
    /// Lower bound on the activity timestamp.
    pub date_from: &'a str,
    /// Inclusive date or timestamp upper bound.
    pub date_to: &'a str,
    /// Literal prefix of the stored IP.
    pub ip: &'a str,
    /// Sort by event type instead of timestamp.
    pub by_type: bool,
    /// Sort in ascending order.
    pub ascending: bool,
    /// One-based page number. Pages contain a maximum of 100 rows.
    pub page: u32,
}

impl Repository {
    /// Reads one authorized audit page and indicates whether there are more rows.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// let (events, more) = repo.audit_page(actor, Default::default()).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn audit_page(
        &self,
        actor: &crate::auth::UserContext,
        filters: AuditFilters<'_>,
    ) -> crate::DomainResult<(Vec<ActivityRecord>, bool)> {
        use crate::permissions::Permission;
        actor.require(Permission::SettingsManage)?;
        actor.require(Permission::UsersManage)?;
        let table = self.table("activities");
        let mut query = QueryBuilder::new(format!("SELECT * FROM {table} WHERE 1=1"));
        if !filters.event.is_empty() {
            query.push(" AND type=").push_bind(filters.event);
        }
        if !filters.user.is_empty() {
            if let Ok(id @ 1..) = filters.user.parse::<i32>() {
                query.push(" AND user_id=").push_bind(id);
            } else {
                query.push(" AND 1=0");
            }
        }
        let timestamp_type = match self.kind() {
            crate::db::DbKind::MySql | crate::db::DbKind::MariaDb => " AS DATETIME)",
            crate::db::DbKind::Postgres => " AS TIMESTAMPTZ)",
            crate::db::DbKind::Sqlite => " AS TEXT)",
        };
        if !filters.date_from.is_empty() {
            query
                .push(" AND created_at>=CAST(")
                .push_bind(filters.date_from)
                .push(timestamp_type);
        }
        if !filters.date_to.is_empty() {
            query
                .push(" AND created_at<=CAST(")
                .push_bind(filters.date_to)
                .push(timestamp_type);
        }
        if !filters.ip.is_empty() {
            let prefix = format!(
                "{}%",
                filters
                    .ip
                    .replace('!', "!!")
                    .replace('%', "!%")
                    .replace('_', "!_")
            );
            query.push(" AND ip LIKE ").push_bind(prefix).push(" ESCAPE '!'");
        }
        query
            .push(if filters.by_type {
                " ORDER BY type"
            } else {
                " ORDER BY created_at"
            })
            .push(if filters.ascending {
                self.kind().asc()
            } else {
                self.kind().desc()
            })
            .push(if filters.ascending { ",id ASC" } else { ",id DESC" })
            .push(" LIMIT 101 OFFSET ")
            .push_bind(u64::from(filters.page.saturating_sub(1)) * 100);
        let mut rows = query.build_query_as().fetch_all(&self.pool).await?;
        let more = rows.len() > 100;
        rows.truncate(100);
        Ok((rows, more))
    }

    /// Records a successful standard HTTP authentication without including credentials.
    pub async fn audit_login(&self, user: &crate::models::User) -> DomainResult<()> {
        self.audit_login_with_method(user, "standard").await
    }

    /// Records a successful authentication with its originating method (`standard`, `ldap`, `oidc`, `saml2`, or social driver).
    pub async fn audit_login_with_method(
        &self,
        user: &crate::models::User,
        method: &str,
    ) -> DomainResult<()> {
        let mut tx = self.pool.begin_write().await?;
        let event = self
            .record_activity_with_ip(
                &mut tx,
                user.id,
                ActivityType::AUTH_LOGIN,
                ActivityDetail::Text(format!("{method}; ({}) {}", user.id, user.name)),
                None,
            )
            .await?;
        self.commit_with_activities(tx, [&event]).await?;
        Ok(())
    }

    /// Records a refused GitHub membership check using OxShelf's own `auth_login_refused` type.
    ///
    /// The row is audit-only: anyone with a GitHub account can cause one, so it doesn't reach webhooks
    /// or activity listeners.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, actor_id: u32) -> oxshelf_core::DomainResult<()> {
    /// repo.audit_github_login_refused(actor_id, "github; (42) jane; not_member").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn audit_github_login_refused(&self, actor_id: u32, detail: &str) -> DomainResult<()> {
        let mut tx = self.pool.begin_write().await?;
        self.record_activity_with_ip(
            &mut tx,
            actor_id,
            ActivityType::AUTH_LOGIN_REFUSED,
            ActivityDetail::Text(detail.to_owned()),
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Records an MFA self-service setup or removal event (`mfa_setup_method` or `mfa_remove_method`).
    pub async fn audit_mfa_method(
        &self,
        user_id: u32,
        event_type: &'static str,
        detail: &str,
    ) -> DomainResult<()> {
        let mut tx = self.pool.begin_write().await?;
        let event = self
            .record_activity_with_ip(
                &mut tx,
                user_id,
                event_type,
                ActivityDetail::Text(detail.to_owned()),
                None,
            )
            .await?;
        self.commit_with_activities(tx, [&event]).await?;
        Ok(())
    }

    /// Looks up the current creation time of an account referenced by the audit log.
    pub async fn audit_user_created_at(&self, id: u32) -> sqlx::Result<Option<time::OffsetDateTime>> {
        let table = self.table("users");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT created_at FROM {table} WHERE id=?"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .flatten())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_bookstack_precision() {
        let examples = [
            (
                " 192.168.10.24 ",
                [
                    "x.x.x.x",
                    "192.x.x.x",
                    "192.168.x.x",
                    "192.168.10.x",
                    "192.168.10.24",
                ],
            ),
            (
                "AB:02:3:4:5:6:7:8",
                [
                    "x:x:x:x:x:x:x:x",
                    "AB:02:x:x:x:x:x:x",
                    "AB:02:3:4:x:x:x:x",
                    "AB:02:3:4:5:6:x:x",
                    "AB:02:3:4:5:6:7:8",
                ],
            ),
            (
                "2001:DB8::a:1",
                [
                    "x:x:x:x:x:x:x:x",
                    "2001:DB8:x:x:x:x:x:x",
                    "2001:DB8:0:0:x:x:x:x",
                    "2001:DB8:0:0:0:0:x:x",
                    "2001:DB8::a:1",
                ],
            ),
            (
                "::1",
                [
                    "x:x:x:x:x:x:x:x",
                    "0::x:x:x:x:x:x",
                    "0::0:0:x:x:x:x",
                    "0::0:0:0:0:x:x",
                    "::1",
                ],
            ),
            ("", [""; 5]),
        ];
        for (ip, expected) in examples {
            for (precision, expected) in (0..=4).zip(expected) {
                assert_eq!(IpFormatter::new(ip, precision).format(), expected);
            }
        }
    }
}
