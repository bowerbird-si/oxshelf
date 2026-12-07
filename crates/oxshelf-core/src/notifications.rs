//! Effective watches and permission-aware queued activity notifications.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    DomainError, DomainResult,
    activity::{ActivityDetail, ActivityEvent, ActivityType},
    auth::UserContext,
    config::OxShelfConfig,
    jobs::JobQueue,
    models::{Entity, EntityKey, EntityType},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
    settings::SettingsRepo,
};
use oxshelf_mail::{EmailMessage, MailConfig};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, MySqlConnection};

/// Resolves inherited watches in book, chapter, entity order.
pub struct EntityWatchers(BTreeMap<u32, u8>);

impl EntityWatchers {
    /// Loads effective watch levels for this entity.
    pub async fn load(repo: &Repository, entity: &Entity) -> sqlx::Result<Self> {
        Self::load_on(repo, &mut *repo.pool.acquire().await?, entity).await
    }

    pub(crate) async fn load_on(
        repo: &Repository,
        db: &mut MySqlConnection,
        entity: &Entity,
    ) -> sqlx::Result<Self> {
        let table = repo.prefix.table("watches");
        let mut keys = parents(entity);
        keys.push(entity.key);
        let mut levels = BTreeMap::new();
        for key in keys {
            let rows: Vec<(i32, u8)> = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT user_id,level FROM {table} WHERE watchable_type=? AND watchable_id=? ORDER BY id"
            )))
            .bind(key.kind.as_str())
            .bind(key.id)
            .fetch_all(&mut *db)
            .await?;
            levels.extend(
                rows.into_iter()
                    .filter_map(|(id, level)| Some((u32::try_from(id).ok()?, level))),
            );
        }
        Ok(Self(levels))
    }

    /// Returns watchers whose effective level meets the threshold.
    pub fn watcher_ids(&self, minimum: u8) -> impl Iterator<Item = u32> + '_ {
        self.0
            .iter()
            .filter_map(move |(&id, &level)| (level >= minimum && level != 0).then_some(id))
    }

    /// Returns whether the most specific watch suppresses activity for this user.
    pub fn is_ignoring(&self, id: u32) -> bool {
        self.0.get(&id) == Some(&0)
    }
}

fn parents(entity: &Entity) -> Vec<EntityKey> {
    [
        (entity.book_id, EntityType::Book),
        (entity.chapter_id, EntityType::Chapter),
    ]
    .into_iter()
    .filter_map(|(id, kind)| id.filter(|id| *id != 0).map(|id| EntityKey::new(id, kind)))
    .collect()
}

/// Notification settings stored under the BookStack per-user keys.
pub const PREFERENCES: &[&str] = &[
    "own-page-changes",
    "own-page-comments",
    "comment-replies",
    "comment-mentions",
];

/// Reads a BookStack notification preference.
pub async fn preference(repo: &Repository, id: u32, key: &str) -> sqlx::Result<bool> {
    SettingsRepo::new(repo)
        .notification_preference_on(&mut *repo.pool.acquire().await?, id, key)
        .await
}

/// Lists custom watches whose entities are currently visible to this member.
pub async fn visible_watches(repo: &Repository, actor: &UserContext) -> DomainResult<Vec<(Entity, u8)>> {
    actor.require(Permission::ReceiveNotifications)?;
    let table = repo.prefix.table("watches");
    let rows: Vec<(u64, String, u8)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT watchable_id,watchable_type,level FROM {table} WHERE user_id=? ORDER BY id DESC"
    )))
    .bind(actor.id())
    .fetch_all(&repo.pool)
    .await?;
    let access = PermissionApplicator::new(repo, actor);
    let mut visible = Vec::new();
    for (id, kind, level) in rows {
        if let Ok(kind) = EntityType::try_from(kind)
            && let Some(entity) = repo.entity(EntityKey::new(id, kind)).await?
            && access
                .check_ownable_user_access(&entity, Permission::View)
                .await?
        {
            visible.push((entity, level));
        }
    }
    Ok(visible)
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NotificationKind {
    PageCreation,
    PageUpdate,
    CommentCreation,
    CommentMention,
}

impl NotificationKind {
    const fn translation_prefix(self) -> &'static str {
        match self {
            Self::PageCreation => "new_page",
            Self::PageUpdate => "updated_page",
            Self::CommentCreation => "new_comment",
            Self::CommentMention => "comment_mention",
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct NotificationJob {
    pub(crate) recipient_user_id: u32,
    initiator_user_id: u32,
    kind: NotificationKind,
    page_id: u64,
    comment_id: Option<u32>,
}

/// Resolves recipients at dispatch and revalidates them before assembling mail.
pub struct NotificationManager<'a> {
    repo: &'a Repository,
    config: &'a OxShelfConfig,
    mail: &'a MailConfig,
}

impl<'a> NotificationManager<'a> {
    /// Uses the app URL and the configured sender for generated messages.
    pub const fn new(repo: &'a Repository, config: &'a OxShelfConfig, mail: &'a MailConfig) -> Self {
        Self { repo, config, mail }
    }

    /// Queues IDs and notification types using the originating activity transaction.
    pub async fn enqueue_on(&self, db: &mut MySqlConnection, event: &ActivityEvent) -> DomainResult<()> {
        let event_kind = event.record.event.as_str();
        let kind = match event_kind {
            ActivityType::PAGE_CREATE => NotificationKind::PageCreation,
            ActivityType::PAGE_UPDATE => NotificationKind::PageUpdate,
            ActivityType::COMMENT_CREATE => NotificationKind::CommentCreation,
            ActivityType::COMMENT_UPDATE if !event.new_mentions.is_empty() => {
                NotificationKind::CommentMention
            }
            _ => return Ok(()),
        };
        let comments = self.repo.prefix.table("comments");
        let (page_id, reply_to) = if let Some(id) = event.comment_id {
            let comment: Option<(u64, Option<u32>)> = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT c.commentable_id,p.created_by FROM {comments} c LEFT JOIN {comments} p ON p.commentable_type=c.commentable_type AND p.commentable_id=c.commentable_id AND p.local_id=c.parent_id WHERE c.id=? AND c.commentable_type='page'"
            )))
            .bind(id)
            .fetch_optional(&mut *db)
            .await?;
            let Some(comment) = comment else { return Ok(()) };
            comment
        } else if let ActivityDetail::Entity { key, .. } = event.detail {
            (key.id, None)
        } else {
            return Ok(());
        };
        let Some(page) = self.published_page_on(db, page_id).await? else {
            return Ok(());
        };
        let Ok(initiator_user_id) = u32::try_from(event.record.user_id) else {
            return Ok(());
        };
        let watchers = EntityWatchers::load_on(self.repo, db, &page).await?;
        let settings = SettingsRepo::new(self.repo);
        let mut recipients = BTreeSet::new();
        let (minimum, owner_pref) = match kind {
            NotificationKind::PageCreation => (1, None),
            NotificationKind::PageUpdate if !self.debounced(db, event, page.key).await? => {
                (2, Some("own-page-changes"))
            }
            NotificationKind::CommentCreation => (3, Some("own-page-comments")),
            _ => (0, None),
        };
        if minimum > 0 {
            recipients.extend(watchers.watcher_ids(minimum));
            if let Some((owner, preference)) = page.owned_by.zip(owner_pref)
                && settings.notification_preference_on(db, owner, preference).await?
            {
                recipients.insert(owner);
            }
            if let Some(author) = reply_to
                && settings
                    .notification_preference_on(db, author, "comment-replies")
                    .await?
            {
                recipients.insert(author);
            }
        }
        let targets = recipients.into_iter().map(|id| (id, kind)).chain(
            event
                .new_mentions
                .iter()
                .map(|&id| (id, NotificationKind::CommentMention)),
        );
        let queue = JobQueue::new(self.repo);
        for (recipient_user_id, kind) in targets {
            if recipient_user_id != initiator_user_id
                && self
                    .eligible_on(db, recipient_user_id, &page, &watchers, kind)
                    .await?
                    .is_some()
            {
                queue
                    .enqueue_notification_on(
                        db,
                        NotificationJob {
                            recipient_user_id,
                            initiator_user_id,
                            kind,
                            page_id,
                            comment_id: event.comment_id,
                        },
                    )
                    .await?;
            }
        }
        Ok(())
    }

    async fn published_page_on(&self, db: &mut MySqlConnection, id: u64) -> DomainResult<Option<Entity>> {
        match self.repo.page_on(db, id).await {
            Ok(page) => Ok((!page.draft).then_some(page.entity)),
            Err(DomainError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn eligible_on(
        &self,
        db: &mut MySqlConnection,
        id: u32,
        page: &Entity,
        watchers: &EntityWatchers,
        kind: NotificationKind,
    ) -> DomainResult<Option<UserContext>> {
        if watchers.is_ignoring(id) {
            return Ok(None);
        }
        let actor = match self.repo.user_context_on(db, id).await {
            Ok(actor) => actor,
            Err(DomainError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        if actor.is_guest()
            || !actor.has(Permission::ReceiveNotifications)
            || !PermissionApplicator::new(self.repo, &actor)
                .check_on(db, page, Permission::View)
                .await?
            || (kind == NotificationKind::CommentMention
                && !SettingsRepo::new(self.repo)
                    .notification_preference_on(db, id, "comment-mentions")
                    .await?)
        {
            return Ok(None);
        }
        Ok(Some(actor))
    }

    pub(crate) async fn render(
        &self,
        job: NotificationJob,
        translate: &(dyn Fn(&str, &str) -> String + Sync),
    ) -> DomainResult<Option<EmailMessage>> {
        let mut tx = self.repo.pool.begin().await?;
        let db = &mut *tx;
        let Some(page) = self.published_page_on(db, job.page_id).await? else {
            return Ok(None);
        };
        let watchers = EntityWatchers::load_on(self.repo, db, &page).await?;
        let Some(actor) = self
            .eligible_on(db, job.recipient_user_id, &page, &watchers, job.kind)
            .await?
        else {
            return Ok(None);
        };
        let access = PermissionApplicator::new(self.repo, &actor);
        let mut path = Vec::new();
        let mut book_slug = None;
        for key in parents(&page) {
            if let Some(parent) = self
                .repo
                .audit_entity_on(db, key)
                .await?
                .filter(|p| p.deleted_at.is_none())
                && access.check_on(db, &parent, Permission::View).await?
            {
                path.push(parent.name);
                if key.kind == EntityType::Book {
                    book_slug = Some(parent.slug);
                }
            }
        }
        let page_id = job.page_id.to_string();
        let Ok(mut action_url) = self.config.url(&match &book_slug {
            Some(slug) => vec!["books", slug, "page", &page.slug],
            None => vec!["link", &page_id],
        }) else {
            return Ok(None);
        };
        let Ok(footer_url) = self.config.url(&["my-account", "notifications"]) else {
            return Ok(None);
        };
        let comment = if let Some(id) = job.comment_id {
            let table = self.repo.prefix.table("comments");
            let comment: Option<(u32, String)> = sqlx::query_as(AssertSqlSafe(format!(
                "SELECT local_id,COALESCE(html,'') FROM {table} WHERE id=? AND commentable_type='page' AND commentable_id=?"
            )))
            .bind(id).bind(job.page_id).fetch_optional(&mut *db).await?;
            let Some((local, body)) = comment else {
                return Ok(None);
            };
            action_url.set_fragment(Some(&format!("comment{local}")));
            Some(body)
        } else {
            None
        };
        let users = self.repo.prefix.table("users");
        let initiator_name: Option<String> =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT name FROM {users} WHERE id=?")))
                .bind(job.initiator_user_id)
                .fetch_optional(&mut *db)
                .await?;
        let settings = SettingsRepo::new(self.repo);
        let name = settings.get_on(db, "app-name").await?;
        let app_name = name.as_str().unwrap_or("OxShelf");
        let locale = settings
            .get_user_on(db, job.recipient_user_id, "language")
            .await?;
        tx.commit().await?;
        let locale = locale
            .as_str()
            .filter(|locale| !locale.is_empty())
            .unwrap_or(self.config.get("APP_LANG").unwrap_or("en"));
        let tr = |key: &str| translate(locale, key);
        let kind = job.kind.translation_prefix();
        let page_name = if page.name.chars().count() > 25 {
            format!("{}...", page.name.chars().take(22).collect::<String>())
        } else {
            page.name.clone()
        };
        let subject =
            tr(&format!("{kind}_subject")).replace(":pageName", &page_name.replace(['\r', '\n'], " "));
        let intro = tr(&format!("{kind}_intro")).replace(":appName", app_name);
        let by = match job.kind {
            NotificationKind::PageCreation => "detail_created_by",
            NotificationKind::PageUpdate => "detail_updated_by",
            _ => "detail_commenter",
        };
        let mut lines = vec![
            format!("{} {}", tr("detail_page_name"), page.name),
            format!("{} {}", tr(by), initiator_name.unwrap_or_default()),
        ];
        if !path.is_empty() {
            lines.insert(1, format!("{} {}", tr("detail_page_path"), path.join(" > ")));
        }
        if let Some(body) = &comment {
            let dom = dom_query::Document::from(body.as_str());
            lines.push(format!("{} {}", tr("detail_comment"), dom.root().text()));
        }
        let action = tr(if comment.is_some() {
            "action_view_comment"
        } else {
            "action_view_page"
        });
        let reason_link = tr("footer_reason_link");
        let reason = tr("footer_reason");
        let (text_note, html_note) = if job.kind == NotificationKind::PageUpdate {
            let note = tr("updated_page_debounce");
            (format!("\n\n{note}"), format!("<p>{}</p>", escape(&note)))
        } else {
            (String::new(), String::new())
        };
        let body = format!(
            "{intro}\n\n{}{text_note}\n\n{action}: {action_url}\n\n{}\n{footer_url}",
            lines.join("\n"),
            reason.replace(":link", &reason_link)
        );
        let Ok(mut message) = self.mail.message(&actor.user().email, &subject, body) else {
            return Ok(None);
        };
        let html_lines = lines
            .iter()
            .map(|line| format!("<li>{}</li>", escape(line)))
            .collect::<String>();
        message.html_body = Some(format!(
            "<p>{}</p><ul>{html_lines}</ul>{html_note}<p><a href=\"{}\">{}</a></p><p>{}</p>",
            escape(&intro),
            escape(action_url.as_str()),
            escape(&action),
            escape(&reason).replace(
                ":link",
                &format!(
                    "<a href=\"{}\">{}</a>",
                    escape(footer_url.as_str()),
                    escape(&reason_link)
                )
            )
        ));
        Ok(Some(message))
    }

    async fn debounced(
        &self,
        db: &mut MySqlConnection,
        event: &ActivityEvent,
        key: EntityKey,
    ) -> sqlx::Result<bool> {
        let table = self.repo.prefix.table("activities");
        let prior: Option<(i32, bool)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT user_id,COALESCE(created_at>TIMESTAMPADD(MINUTE,-15,?),0) FROM {table} WHERE loggable_type='page' AND loggable_id=? AND type='page_update' AND id<? ORDER BY created_at DESC,id DESC LIMIT 1"
        )))
        .bind(event.record.created_at).bind(key.id).bind(event.record.id).fetch_optional(db).await?;
        Ok(prior.is_some_and(|(id, recent)| id == event.record.user_id && recent))
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
