//! BookStack activity taxonomy, IP masking, and post-commit listeners.

use crate::{models::EntityKey, repository::Repository};
use sqlx::{AssertSqlSafe, MySqlConnection};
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

/// A committed audit record and the typed details available to listeners.
#[derive(Clone)]
pub struct ActivityEvent {
    /// The persisted audit record.
    pub record: ActivityRecord,
    /// Content entity reference or plain text.
    pub detail: ActivityDetail,
}

/// Post-commit side effects such as queueing a webhook.
///
/// Listeners must handle their own failures. The activity and mutation have
/// already committed, and listeners cannot roll them back.
pub trait ActivityListener: Send + Sync {
    /// Receives an activity after its database transaction commits.
    fn on_activity<'a>(&'a self, event: &'a ActivityEvent) -> ActivityFuture<'a>;
}

/// An object-safe listener future.
pub type ActivityFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

impl Repository {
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
    /// Call [Self::notify_activity] with the returned event only after the transaction commits.
    pub async fn record_activity_with_ip(
        &self,
        db: &mut MySqlConnection,
        actor: u32,
        event: &'static str,
        detail: ActivityDetail,
        masked_ip: Option<&str>,
    ) -> sqlx::Result<ActivityEvent> {
        let (text, target) = match &detail {
            ActivityDetail::Text(text) => (text, None),
            ActivityDetail::Entity { key, detail } => (detail, Some((key.id, key.kind.as_str()))),
        };
        let id = self
            .insert_activity(db, actor, event, target, text, masked_ip)
            .await?;
        let table = self.prefix.table("activities");
        let record = sqlx::query_as(AssertSqlSafe(format!("SELECT * FROM {table} WHERE id=?")))
            .bind(id)
            .fetch_one(db)
            .await?;
        Ok(ActivityEvent { record, detail })
    }

    pub(crate) async fn insert_activity(
        &self,
        db: &mut MySqlConnection,
        actor: u32,
        event: &'static str,
        target: Option<(u64, &str)>,
        detail: &str,
        masked_ip: Option<&str>,
    ) -> sqlx::Result<u64> {
        let table = self.prefix.table("activities");
        Ok(sqlx::query(AssertSqlSafe(format!("INSERT INTO {table} (type, detail, user_id, ip, loggable_id, loggable_type, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, NOW(), NOW())")))
            .bind(event).bind(detail).bind(actor).bind(masked_ip.unwrap_or_default())
            .bind(target.map(|target| target.0)).bind(target.map(|target| target.1))
            .execute(db).await?.last_insert_id())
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
