//! Webhook administration and safe outbound event projections.

use crate::db::DbConn;
use crate::{
    DomainError, DomainResult,
    activity::{ActivityDetail, ActivityEvent, ActivityType},
    auth::UserContext,
    config::OxShelfConfig,
    jobs::JobQueue,
    models::{Entity, EntityKey, EntityType},
    permissions::Permission,
    repository::Repository,
};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use time::OffsetDateTime;
use url::Url;

/// The writable settings for a webhook.
pub struct WebhookInput<'a> {
    /// Display name.
    pub name: &'a str,
    /// HTTP or HTTPS delivery URL.
    pub endpoint: &'a str,
    /// Selected event names, or "all".
    pub events: &'a [&'a str],
    /// Whether delivery is enabled.
    pub active: bool,
    /// Delivery timeout in seconds.
    pub timeout: u32,
}

/// A stored webhook and its delivery history.
#[derive(sqlx::FromRow)]
pub struct Webhook {
    /// Webhook ID.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// HTTP or HTTPS delivery URL.
    pub endpoint: String,
    /// Whether delivery is enabled.
    pub active: bool,
    /// Delivery timeout in seconds.
    pub timeout: u32,
    /// Most recent delivery error, if any.
    pub last_error: String,
    /// Time of the last attempt.
    pub last_called_at: Option<OffsetDateTime>,
    /// Time of the last error.
    pub last_errored_at: Option<OffsetDateTime>,
    /// Creation time.
    pub created_at: Option<OffsetDateTime>,
    /// Last configuration update time.
    pub updated_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(Webhook {
    id,
    name,
    endpoint,
    active,
    timeout,
    last_error,
    last_called_at,
    last_errored_at,
    created_at,
    updated_at,
});

/// Manages stored webhook settings and event selections.
pub struct WebhookRepo<'a>(&'a Repository);

impl<'a> WebhookRepo<'a> {
    /// Binds webhook operations to a repository.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Lists webhooks for a settings manager.
    pub async fn list(&self, actor: &UserContext) -> DomainResult<Vec<Webhook>> {
        actor.require(Permission::SettingsManage)?;
        let table = self.0.table("webhooks");
        Ok(
            crate::db::query_as(AssertSqlSafe(format!("SELECT * FROM {table} ORDER BY name,id")))
                .fetch_all(&self.0.pool)
                .await?,
        )
    }

    /// Loads a webhook for a settings manager.
    pub async fn get(&self, actor: &UserContext, id: u32) -> DomainResult<Webhook> {
        actor.require(Permission::SettingsManage)?;
        let mut db = self.0.pool.acquire().await?;
        self.get_on(&mut db, id, false).await
    }

    async fn get_on(&self, db: &mut DbConn, id: u32, lock: bool) -> DomainResult<Webhook> {
        let table = self.0.table("webhooks");
        let suffix = if lock { " FOR UPDATE" } else { "" };
        crate::db::query_as(AssertSqlSafe(format!("SELECT * FROM {table} WHERE id=?{suffix}")))
            .bind(id)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(DomainError::NotFound)
    }

    /// Lists a webhook's tracked events for a settings manager.
    pub async fn events(&self, actor: &UserContext, id: u32) -> DomainResult<Vec<String>> {
        actor.require(Permission::SettingsManage)?;
        let table = self.0.table("webhook_tracked_events");
        Ok(crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT event FROM {table} WHERE webhook_id=? ORDER BY id"
        )))
        .bind(id)
        .fetch_all(&self.0.pool)
        .await?)
    }

    /// Creates or updates a webhook and atomically replaces its tracked events.
    pub async fn save(
        &self,
        actor: &UserContext,
        id: Option<u32>,
        input: WebhookInput<'_>,
    ) -> DomainResult<u32> {
        actor.require(Permission::SettingsManage)?;
        let name = input.name.trim();
        let endpoint = input.endpoint.trim();
        if name.is_empty() || name.chars().count() > 150 {
            return Err(DomainError::Invalid(
                "Webhook name must contain 1 to 150 characters",
            ));
        }
        if endpoint.chars().count() > 500
            || !Url::parse(endpoint)
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
        {
            return Err(DomainError::Invalid(
                "Webhook endpoint must be an HTTP or HTTPS URL (500 characters maximum)",
            ));
        }
        if !(1..=600).contains(&input.timeout) {
            return Err(DomainError::Invalid(
                "Webhook timeout must be between 1 and 600 seconds",
            ));
        }
        let events: Vec<_> = if input.events.contains(&"all") {
            vec!["all"]
        } else {
            ActivityType::all()
                .iter()
                .copied()
                .filter(|event| input.events.contains(event))
                .collect()
        };
        if events.is_empty() {
            return Err(DomainError::Invalid("Select at least one webhook event"));
        }

        let table = self.0.table("webhooks");
        let tracked = self.0.table("webhook_tracked_events");
        let mut tx = self.0.pool.begin_write().await?;
        let (id, kind) = if let Some(id) = id {
            self.get_on(&mut tx, id, true).await?;
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET name=?,endpoint=?,active=?,timeout=?,updated_at=CURRENT_TIMESTAMP WHERE id=?"
            )))
            .bind(name)
            .bind(endpoint)
            .bind(input.active)
            .bind(input.timeout)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            crate::db::query(AssertSqlSafe(format!("DELETE FROM {tracked} WHERE webhook_id=?")))
                .bind(id)
                .execute(&mut *tx)
                .await?;
            (id, ActivityType::WEBHOOK_UPDATE)
        } else {
            let id = crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {table} (name,endpoint,active,timeout,last_error,created_at,updated_at) VALUES (?,?,?,?,'',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            ))).bind(name).bind(endpoint).bind(input.active).bind(input.timeout).insert_id(&mut *tx).await?;
            (
                u32::try_from(id).map_err(|_| DomainError::Invalid("Webhook ID out of range"))?,
                ActivityType::WEBHOOK_CREATE,
            )
        };
        for event in events {
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {tracked} (webhook_id,event,created_at,updated_at) VALUES (?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(id)
            .bind(event)
            .execute(&mut *tx)
            .await?;
        }
        let webhook = self.get_on(&mut tx, id, false).await?;
        let event = self.activity(&mut tx, actor, kind, &webhook).await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(id)
    }

    /// Deletes a webhook, its subscriptions, and records the mutation.
    pub async fn delete(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        actor.require(Permission::SettingsManage)?;
        let table = self.0.table("webhooks");
        let tracked = self.0.table("webhook_tracked_events");
        let mut tx = self.0.pool.begin_write().await?;
        let webhook = self.get_on(&mut tx, id, true).await?;
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {tracked} WHERE webhook_id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let event = self
            .activity(&mut tx, actor, ActivityType::WEBHOOK_DELETE, &webhook)
            .await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(())
    }

    async fn activity(
        &self,
        db: &mut DbConn,
        actor: &UserContext,
        kind: &'static str,
        webhook: &Webhook,
    ) -> sqlx::Result<ActivityEvent> {
        let mut event = self
            .0
            .record_activity_with_ip(
                db,
                actor.id(),
                kind,
                ActivityDetail::Text(format!("({}) {}", webhook.id, webhook.name)),
                None,
            )
            .await?;
        event.related_path = vec!["settings".into(), "webhooks".into(), webhook.id.to_string()];
        Ok(event)
    }
}

/// Snapshots and queues matching webhook subscriptions within the activity transaction.
pub struct WebhookFormatter<'a> {
    repo: &'a Repository,
    config: &'a OxShelfConfig,
}

impl<'a> WebhookFormatter<'a> {
    /// Uses the repository and configured mounted application URL.
    pub const fn new(repo: &'a Repository, config: &'a OxShelfConfig) -> Self {
        Self { repo, config }
    }

    /// Snapshots the payload and enqueues it for every active matching webhook.
    pub async fn enqueue_on(
        &self,
        db: &mut DbConn,
        event: &ActivityEvent,
        event_text: &str,
    ) -> sqlx::Result<()> {
        let hooks = self.repo.table("webhooks");
        let tracked = self.repo.table("webhook_tracked_events");
        let targets: Vec<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT w.id,w.name FROM {hooks} w WHERE w.active=TRUE AND EXISTS (SELECT 1 FROM {tracked} t WHERE t.webhook_id=w.id AND t.event IN ('all',?)) ORDER BY w.id"
        ))).bind(&event.record.event).fetch_all(&mut *db).await?;
        if targets.is_empty() {
            return Ok(());
        }
        let user = self.user(db, u32::try_from(event.record.user_id).ok()).await?;
        let profile = user["slug"]
            .as_str()
            .and_then(|slug| self.config.url(&["user", slug]).ok());
        let name = user["name"].as_str().unwrap_or_default();
        let entity = if let ActivityDetail::Entity { key, .. } = event.detail {
            self.repo.audit_entity_on(db, key).await?
        } else {
            None
        };
        let text = match &entity {
            Some(row) => format!("{name} {event_text} \"{}\"", row.name),
            None => format!("{name} {event_text}"),
        };
        let mut payload = json!({
            "event":event.record.event,"text":text,"triggered_at":stamp(event.record.created_at),
            "triggered_by":user,"triggered_by_profile_url":profile.map(|url| url.to_string())
        });
        if let Some(row) = entity {
            if let Some(url) = entity_link_on(self.repo, db, self.config, &row).await? {
                payload["url"] = json!(url.as_str());
            }
            payload["related_item"] = self.entity(db, &row, &event.record.event).await?;
        } else {
            if let Some(item) = &event.related_item {
                payload["related_item"] = item.clone();
            }
            if !event.related_path.is_empty() {
                let segments: Vec<_> = event.related_path.iter().map(String::as_str).collect();
                if let Ok(url) = self.config.url(&segments) {
                    payload["url"] = json!(url.as_str());
                }
            }
        }
        let queue = JobQueue::new(self.repo);
        for (id, name) in targets {
            payload["webhook_id"] = json!(id);
            payload["webhook_name"] = json!(name);
            queue.enqueue_webhook_on(db, id, payload.clone()).await?;
        }
        Ok(())
    }

    async fn user(&self, db: &mut DbConn, id: Option<u32>) -> sqlx::Result<Value> {
        let Some(id) = id else {
            return Ok(Value::Null);
        };
        user_snapshot(self.repo, db, id).await
    }

    async fn entity(&self, db: &mut DbConn, row: &Entity, event: &str) -> sqlx::Result<Value> {
        let mut item = json!({
            "id":row.key.id,"type":row.key.kind.as_str(),"name":row.name,"slug":row.slug,
            "book_id":row.book_id,"chapter_id":row.chapter_id,"priority":row.priority,
            "created_at":stamp(row.created_at),"updated_at":stamp(row.updated_at),"deleted_at":stamp(row.deleted_at),
            "owned_by":self.user(db, row.owned_by).await?,
            "created_by":self.user(db, row.created_by).await?,
            "updated_by":self.user(db, row.updated_by).await?
        });
        if row.key.kind == EntityType::Page {
            let pages = self.repo.table("entity_page_data");
            let page: Option<(bool, bool, u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
                "SELECT draft,template,revision_count,editor FROM {pages} WHERE page_id=?"
            )))
            .bind(row.key.id)
            .fetch_optional(&mut *db)
            .await?;
            if let Some((draft, template, revision_count, editor)) = page {
                item["draft"] = json!(draft);
                item["template"] = json!(template);
                item["revision_count"] = json!(revision_count);
                item["editor"] = json!(editor);
            }
            if let Some(object) = item.as_object_mut() {
                object.remove("deleted_at");
            }
            if matches!(event, ActivityType::PAGE_CREATE | ActivityType::PAGE_UPDATE) {
                let revisions = self.repo.table("page_revisions");
                let revision: Option<crate::revisions::Revision> = crate::db::query_as(AssertSqlSafe(format!(
                    "SELECT * FROM {revisions} WHERE page_id=? AND type='version' ORDER BY created_at{},id DESC LIMIT 1", self.repo.kind().desc()
                ))).bind(row.key.id).fetch_optional(&mut *db).await?;
                item["current_revision"] = revision.as_ref().map_or(Value::Null, revision_snapshot);
            }
        } else {
            let table = self.repo.table("entity_container_data");
            let data: Option<crate::models::ContainerData> = crate::db::query_as(AssertSqlSafe(format!(
                "SELECT * FROM {table} WHERE entity_id=? AND entity_type=?"
            )))
            .bind(row.key.id)
            .bind(row.key.kind.as_str())
            .fetch_optional(&mut *db)
            .await?;
            if let Some(data) = data {
                item["description"] = json!(data.description);
                item["description_html"] = json!(data.description_html);
                item["default_template_id"] = json!(data.default_template_id);
                item["image_id"] = json!(data.image_id);
                item["sort_rule_id"] = json!(data.sort_rule_id);
            }
        }
        Ok(item)
    }
}

pub(crate) async fn user_snapshot(repo: &Repository, db: &mut DbConn, id: u32) -> sqlx::Result<Value> {
    let table = repo.table("users");
    let row: Option<(String, String)> =
        crate::db::query_as(AssertSqlSafe(format!("SELECT name,slug FROM {table} WHERE id=?")))
            .bind(id)
            .fetch_optional(&mut *db)
            .await?;
    Ok(row.map_or(
        Value::Null,
        |(name, slug)| json!({"id":id,"name":name,"slug":slug}),
    ))
}

pub(crate) fn revision_snapshot(rev: &crate::revisions::Revision) -> Value {
    json!({
        "id":rev.id,"page_id":rev.page_id,"name":rev.name,
        "created_by":rev.created_by,"created_at":stamp(rev.created_at),"updated_at":stamp(rev.updated_at),
        "slug":rev.slug,"book_slug":rev.book_slug,"type":rev.kind,
        "summary":rev.summary,"revision_number":rev.revision_number
    })
}

pub(crate) fn stamp(time: Option<OffsetDateTime>) -> Option<String> {
    let time = time?.to_offset(time::UtcOffset::UTC);
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second(),
        time.microsecond()
    ))
}

async fn entity_link_on(
    repo: &Repository,
    db: &mut DbConn,
    config: &OxShelfConfig,
    entity: &Entity,
) -> sqlx::Result<Option<Url>> {
    Ok(match entity.key.kind {
        EntityType::Shelf => config.url(&["shelves", &entity.slug]).ok(),
        EntityType::Book => config.url(&["books", &entity.slug]).ok(),
        kind => {
            let Some(book) = entity.book_id else {
                return Ok(None);
            };
            let Some(book) = repo
                .audit_entity_on(db, EntityKey::new(book, EntityType::Book))
                .await?
            else {
                return Ok(None);
            };
            config
                .url(&["books", &book.slug, kind.as_str(), &entity.slug])
                .ok()
        }
    })
}
