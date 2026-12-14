//! Effective watches and permission-aware queued activity notifications.

use std::collections::{BTreeMap, BTreeSet};

use crate::db::{DbConn, QueryBuilder};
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
use oxshelf_mail::{EmailMessage, MailConfig, MailTransport};
use serde::{Deserialize, Serialize};
use sqlx::AssertSqlSafe;
use time::{Duration as TimeDuration, OffsetDateTime};

/// Resolves inherited watches in book, chapter, entity order.
pub struct EntityWatchers(BTreeMap<u32, u8>);

impl EntityWatchers {
    /// Loads effective watch levels for this entity.
    pub async fn load(repo: &Repository, entity: &Entity) -> sqlx::Result<Self> {
        Self::load_on(repo, &mut repo.pool.acquire().await?, entity).await
    }

    pub(crate) async fn load_on(repo: &Repository, db: &mut DbConn, entity: &Entity) -> sqlx::Result<Self> {
        let table = repo.table("watches");
        let mut keys = parents(entity);
        keys.push(entity.key);
        let mut levels = BTreeMap::new();
        for key in keys {
            let rows: Vec<(i32, u8)> = crate::db::query_as(AssertSqlSafe(format!(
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

/// Per-user notification delivery cadence for watched activity.
///
/// ```
/// use oxshelf_core::notifications::DigestCadence;
/// assert_eq!(DigestCadence::parse("hourly"), Some(DigestCadence::Hourly));
/// assert_eq!(DigestCadence::Daily.as_str(), "daily");
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DigestCadence {
    /// Send every notification immediately (default BookStack behavior).
    #[default]
    Immediate,
    /// Batch authorized notifications into hourly digest emails.
    Hourly,
    /// Batch authorized notifications into daily digest emails.
    Daily,
}

impl DigestCadence {
    /// Returns the canonical lowercase string stored in user settings and CLI flags.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::Hourly => "hourly",
            Self::Daily => "daily",
        }
    }

    /// Parses a cadence name (`"immediate"`, `"hourly"`, or `"daily"`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "immediate" => Some(Self::Immediate),
            "hourly" => Some(Self::Hourly),
            "daily" => Some(Self::Daily),
            _ => None,
        }
    }
}

/// Summary returned after flushing pending watch digests for one cadence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DigestFlushSummary {
    /// Cadence that was flushed (`"hourly"` or `"daily"`).
    pub cadence: String,
    /// Number of recipient digest emails successfully delivered.
    pub emails_sent: u64,
    /// Number of authorized activity items included across delivered emails.
    pub items_sent: u64,
    /// Number of queued items dropped at send time due to revoked access, ignores, or missing targets.
    pub items_dropped: u64,
    /// Number of recipients whose email transport failed and remains queued for retry.
    pub delivery_failures: u64,
}

/// Reads a BookStack notification preference.
pub async fn preference(repo: &Repository, id: u32, key: &str) -> sqlx::Result<bool> {
    SettingsRepo::new(repo)
        .notification_preference_on(&mut repo.pool.acquire().await?, id, key)
        .await
}

/// Reads a user's watch digest cadence (defaults to [DigestCadence::Immediate]).
///
/// ```no_run
/// # async fn example(repo: &oxshelf_core::repository::Repository) -> sqlx::Result<()> {
/// use oxshelf_core::notifications::{DigestCadence, digest_cadence};
/// let cadence = digest_cadence(repo, 1).await?;
/// assert!(matches!(cadence, DigestCadence::Immediate | DigestCadence::Hourly | DigestCadence::Daily));
/// # Ok(())
/// # }
/// ```
pub async fn digest_cadence(repo: &Repository, user_id: u32) -> sqlx::Result<DigestCadence> {
    SettingsRepo::new(repo)
        .digest_cadence_on(&mut repo.pool.acquire().await?, user_id)
        .await
}

/// Lists custom watches whose entities are currently visible to this member.
pub async fn visible_watches(repo: &Repository, actor: &UserContext) -> DomainResult<Vec<(Entity, u8)>> {
    actor.require(Permission::ReceiveNotifications)?;
    let table = repo.table("watches");
    let mut query = QueryBuilder::new("WITH visible AS (SELECT e.*");
    repo.graph_from(&mut query, actor, true);
    PermissionApplicator::new(repo, actor).restrict_page_chapter_sql(&mut query);
    query.push(format!(
        ") SELECT e.*,w.level FROM {table} w JOIN visible e
         ON e.id=w.watchable_id AND e.type=w.watchable_type WHERE w.user_id="
    ));
    query.push_bind(actor.id()).push(" ORDER BY w.id DESC");
    let rows: Vec<VisibleWatch> = query.build_query_as().fetch_all(&repo.pool).await?;
    Ok(rows.into_iter().map(|row| (row.entity, row.level)).collect())
}

struct VisibleWatch {
    entity: Entity,
    level: u8,
}
crate::db::row_projection!(VisibleWatch { entity => (flatten), level });

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NotificationKind {
    PageCreation,
    PageUpdate,
    CommentCreation,
    CommentMention,
}

impl NotificationKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::PageCreation => "page_creation",
            Self::PageUpdate => "page_update",
            Self::CommentCreation => "comment_creation",
            Self::CommentMention => "comment_mention",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "page_creation" => Some(Self::PageCreation),
            "page_update" => Some(Self::PageUpdate),
            "comment_creation" => Some(Self::CommentCreation),
            "comment_mention" => Some(Self::CommentMention),
            _ => None,
        }
    }

    const fn translation_prefix(self) -> &'static str {
        match self {
            Self::PageCreation => "new_page",
            Self::PageUpdate => "updated_page",
            Self::CommentCreation => "new_comment",
            Self::CommentMention => "comment_mention",
        }
    }
}

struct PendingDigestRow {
    id: u64,
    initiator_user_id: u32,
    kind: String,
    page_id: u64,
    comment_id: Option<u32>,
}
crate::db::row_projection!(PendingDigestRow {
    id,
    initiator_user_id,
    kind,
    page_id,
    comment_id,
});

struct DigestEntry {
    label: String,
    page_name: String,
    path: Option<String>,
    initiator: String,
    comment_excerpt: Option<String>,
    url: String,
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
    pub async fn enqueue_on(&self, db: &mut DbConn, event: &ActivityEvent) -> DomainResult<()> {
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
        let comments = self.repo.table("comments");
        let (page_id, reply_to) = if let Some(id) = event.comment_id {
            let comment: Option<(u64, Option<u32>)> = crate::db::query_as(AssertSqlSafe(format!(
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
        let digest_table = self.repo.table("oxshelf_watch_digest_events");
        for (recipient_user_id, kind) in targets {
            if recipient_user_id != initiator_user_id
                && self
                    .eligible_on(db, recipient_user_id, &page, &watchers, kind)
                    .await?
                    .is_some()
            {
                let cadence = settings.digest_cadence_on(db, recipient_user_id).await?;
                match cadence {
                    DigestCadence::Immediate => {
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
                    DigestCadence::Hourly | DigestCadence::Daily => {
                        crate::db::query(AssertSqlSafe(format!(
                            "INSERT INTO {digest_table} (recipient_user_id,initiator_user_id,kind,page_id,comment_id,cadence,created_at,sent_at) VALUES (?,?,?,?,?,?,CURRENT_TIMESTAMP,NULL)"
                        )))
                        .bind(recipient_user_id)
                        .bind(initiator_user_id)
                        .bind(kind.as_str())
                        .bind(page_id)
                        .bind(event.comment_id)
                        .bind(cadence.as_str())
                        .execute(&mut *db)
                        .await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Flushes pending watch digest items for `cadence` (`Hourly` or `Daily`), re-verifying
    /// recipient permissions, ancestor visibility, watches, preferences, and target existence
    /// at send time before sending one batched email per recipient.
    ///
    /// ```no_run
    /// # async fn example(manager: &oxshelf_core::notifications::NotificationManager<'_>, mail: &dyn oxshelf_mail::MailTransport) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::notifications::DigestCadence;
    /// let summary = manager.flush_digests(DigestCadence::Hourly, &|_locale, key| key.to_owned(), mail).await?;
    /// assert_eq!(summary.cadence, "hourly");
    /// # Ok(())
    /// # }
    /// ```
    pub async fn flush_digests(
        &self,
        cadence: DigestCadence,
        translate: &(dyn Fn(&str, &str) -> String + Sync),
        mail: &dyn MailTransport,
    ) -> DomainResult<DigestFlushSummary> {
        let (summary, prune_error) = self
            .flush_digests_with_report(cadence, translate, mail)
            .await?;
        if let Some(err) = prune_error {
            log::warn!("watch digest retention cleanup failed after delivery: {err}");
        }
        Ok(summary)
    }

    /// Flushes pending watch digests for `cadence` and reports any retention pruning error
    /// separately from delivery results so acknowledged deliveries are never lost.
    ///
    /// ```no_run
    /// # async fn example(manager: &oxshelf_core::notifications::NotificationManager<'_>, mail: &dyn oxshelf_mail::MailTransport) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::notifications::DigestCadence;
    /// let (summary, prune_error) = manager.flush_digests_with_report(DigestCadence::Hourly, &|_locale, key| key.to_owned(), mail).await?;
    /// let _ = (summary, prune_error);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn flush_digests_with_report(
        &self,
        cadence: DigestCadence,
        translate: &(dyn Fn(&str, &str) -> String + Sync),
        mail: &dyn MailTransport,
    ) -> DomainResult<(DigestFlushSummary, Option<String>)> {
        const DIGEST_CLAIM_LEASE_SECS: i64 = 300;
        if cadence == DigestCadence::Immediate {
            return Err(DomainError::Invalid("Digest cadence must be hourly or daily"));
        }
        let table = self.repo.table("oxshelf_watch_digest_events");
        let claim_cutoff = OffsetDateTime::now_utc() - TimeDuration::seconds(DIGEST_CLAIM_LEASE_SECS);
        let mut summary = DigestFlushSummary {
            cadence: cadence.as_str().to_owned(),
            ..DigestFlushSummary::default()
        };

        // Capture a single invocation high-water mark so per-recipient inner pagination drains
        // arbitrarily large backlogs (> 500 events) cleanly while bounding the run against
        // concurrent arrivals.
        let max_event_id: Option<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT MAX(id) FROM {table} WHERE cadence=? AND sent_at IS NULL AND (claimed_at IS NULL OR claimed_at<=?)"
        )))
        .bind(cadence.as_str())
        .bind(claim_cutoff)
        .fetch_one(&self.repo.pool)
        .await?;

        if let Some(max_event_id) = max_event_id {
            // Paginate across the full invocation's recipient set via keyset pagination so a
            // recurring backlog or delivery failure among lower user IDs cannot starve later users.
            let mut last_recipient_id = 0u32;
            loop {
                let recipients: Vec<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
                    "SELECT DISTINCT recipient_user_id FROM {table} WHERE cadence=? AND sent_at IS NULL AND (claimed_at IS NULL OR claimed_at<=?) AND id<=? AND recipient_user_id>? ORDER BY recipient_user_id LIMIT 250"
                )))
                .bind(cadence.as_str())
                .bind(claim_cutoff)
                .bind(max_event_id)
                .bind(last_recipient_id)
                .fetch_all(&self.repo.pool)
                .await?;
                if recipients.is_empty() {
                    break;
                }
                for &recipient_user_id in &recipients {
                    last_recipient_id = recipient_user_id;
                    self.flush_recipient_digest(
                        recipient_user_id,
                        cadence,
                        claim_cutoff,
                        max_event_id,
                        translate,
                        mail,
                        &mut summary,
                    )
                    .await?;
                }
                if recipients.len() < 250 {
                    break;
                }
            }
        }

        // Prune already-sent digest rows older than 30 days to keep table growth bounded.
        // Surface any pruning error separately so acknowledged deliveries stay intact.
        let cutoff = OffsetDateTime::now_utc() - TimeDuration::days(30);
        let prune_error = crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE sent_at IS NOT NULL AND sent_at<?"
        )))
        .bind(cutoff)
        .execute(&self.repo.pool)
        .await
        .err()
        .map(|err| err.to_string());

        Ok((summary, prune_error))
    }

    #[allow(clippy::too_many_arguments)]
    async fn flush_recipient_digest(
        &self,
        recipient_user_id: u32,
        cadence: DigestCadence,
        claim_cutoff: OffsetDateTime,
        max_event_id: u64,
        translate: &(dyn Fn(&str, &str) -> String + Sync),
        mail: &dyn MailTransport,
        summary: &mut DigestFlushSummary,
    ) -> DomainResult<()> {
        let table = self.repo.table("oxshelf_watch_digest_events");
        let mut tx = self.repo.begin_domain().await?;
        let mut rows: Vec<PendingDigestRow> = Vec::new();
        let mut last_event_id = 0u64;
        loop {
            let batch: Vec<PendingDigestRow> = crate::db::query_as(AssertSqlSafe(format!(
                "SELECT id,initiator_user_id,kind,page_id,comment_id FROM {table} WHERE recipient_user_id=? AND cadence=? AND sent_at IS NULL AND (claimed_at IS NULL OR claimed_at<=?) AND id>? AND id<=? ORDER BY id ASC LIMIT 500 FOR UPDATE"
            )))
            .bind(recipient_user_id)
            .bind(cadence.as_str())
            .bind(claim_cutoff)
            .bind(last_event_id)
            .bind(max_event_id)
            .fetch_all(&mut *tx)
            .await?;
            let batch_len = batch.len();
            if let Some(last) = batch.last() {
                last_event_id = last.id;
            }
            rows.extend(batch);
            if batch_len < 500 {
                break;
            }
        }
        if rows.is_empty() {
            tx.commit().await?;
            return Ok(());
        }

        let all_ids: Vec<u64> = rows.iter().map(|row| row.id).collect();
        let actor = match self.repo.user_context_on(&mut tx, recipient_user_id).await {
            Ok(actor)
                if !actor.is_guest()
                    && actor.has(Permission::ReceiveNotifications)
                    && !actor.user().email.trim().is_empty() =>
            {
                Some(actor)
            }
            Ok(_) | Err(DomainError::NotFound) => None,
            Err(error) => return Err(error),
        };

        let Some(actor) = actor else {
            mark_digest_rows_sent(&mut tx, &table, &all_ids).await?;
            tx.commit().await?;
            summary.items_dropped += all_ids.len() as u64;
            return Ok(());
        };

        let settings = SettingsRepo::new(self.repo);
        let app_name = settings
            .get_on(&mut tx, "app-name")
            .await?
            .as_str()
            .unwrap_or("OxShelf")
            .to_owned();
        let locale = settings
            .get_user_on(&mut tx, recipient_user_id, "language")
            .await?
            .as_str()
            .filter(|locale| !locale.is_empty())
            .unwrap_or(self.config.get("APP_LANG").unwrap_or("en"))
            .to_owned();

        let access = PermissionApplicator::new(self.repo, &actor);
        let users = self.repo.table("users");
        let comments_table = self.repo.table("comments");
        let mut kept_ids = Vec::new();
        let mut dropped_ids = Vec::new();
        let mut entries = Vec::new();
        let mut seen = BTreeSet::new();
        let mut url_build_failed = false;

        for row in rows {
            let Some(kind) = NotificationKind::parse(&row.kind) else {
                dropped_ids.push(row.id);
                continue;
            };
            let Some(page) = self.published_page_on(&mut tx, row.page_id).await? else {
                dropped_ids.push(row.id);
                continue;
            };
            let watchers = EntityWatchers::load_on(self.repo, &mut tx, &page).await?;
            if self
                .eligible_on(&mut tx, recipient_user_id, &page, &watchers, kind)
                .await?
                .is_none()
            {
                dropped_ids.push(row.id);
                continue;
            }

            let comment = if let Some(comment_id) = row.comment_id {
                let found: Option<(u32, String, Option<u32>)> = crate::db::query_as(AssertSqlSafe(format!(
                    "SELECT c.local_id,COALESCE(c.html,''),p.created_by FROM {comments_table} c LEFT JOIN {comments_table} p ON p.commentable_type=c.commentable_type AND p.commentable_id=c.commentable_id AND p.local_id=c.parent_id WHERE c.id=? AND c.commentable_type='page' AND c.commentable_id=?"
                )))
                .bind(comment_id)
                .bind(row.page_id)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(found) = found else {
                    dropped_ids.push(row.id);
                    continue;
                };
                Some(found)
            } else {
                None
            };

            let still_subscribed = match kind {
                NotificationKind::PageCreation => watchers.watcher_ids(1).any(|id| id == recipient_user_id),
                NotificationKind::PageUpdate => {
                    watchers.watcher_ids(2).any(|id| id == recipient_user_id)
                        || (page.owned_by == Some(recipient_user_id)
                            && settings
                                .notification_preference_on(&mut tx, recipient_user_id, "own-page-changes")
                                .await?)
                }
                NotificationKind::CommentCreation => {
                    let reply_author = comment.as_ref().and_then(|(_, _, parent_by)| *parent_by);
                    watchers.watcher_ids(3).any(|id| id == recipient_user_id)
                        || (page.owned_by == Some(recipient_user_id)
                            && settings
                                .notification_preference_on(&mut tx, recipient_user_id, "own-page-comments")
                                .await?)
                        || (reply_author == Some(recipient_user_id)
                            && settings
                                .notification_preference_on(&mut tx, recipient_user_id, "comment-replies")
                                .await?)
                }
                NotificationKind::CommentMention => true,
            };
            if !still_subscribed {
                dropped_ids.push(row.id);
                continue;
            }

            if !seen.insert((kind, row.page_id, row.comment_id)) {
                kept_ids.push(row.id);
                continue;
            }

            let mut path = Vec::new();
            let mut book_slug = None;
            for key in parents(&page) {
                if let Some(parent) = self
                    .repo
                    .audit_entity_on(&mut tx, key)
                    .await?
                    .filter(|parent| parent.deleted_at.is_none())
                    && access.check_on(&mut tx, &parent, Permission::View).await?
                {
                    path.push(parent.name);
                    if key.kind == EntityType::Book {
                        book_slug = Some(parent.slug);
                    }
                }
            }
            let page_id_str = row.page_id.to_string();
            let Ok(mut action_url) = self.config.url(&match &book_slug {
                Some(slug) => vec!["books", slug, "page", &page.slug],
                None => vec!["link", &page_id_str],
            }) else {
                url_build_failed = true;
                break;
            };
            let comment_excerpt = comment.map(|(local_id, html, _)| {
                action_url.set_fragment(Some(&format!("comment{local_id}")));
                let dom = dom_query::Document::from(html.as_str());
                let text = dom.root().text();
                let trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let mut excerpt: String = trimmed.chars().take(240).collect();
                if trimmed.chars().count() > 240 {
                    excerpt.push_str("...");
                }
                excerpt
            });
            let initiator: String =
                crate::db::query_scalar(AssertSqlSafe(format!("SELECT name FROM {users} WHERE id=?")))
                    .bind(row.initiator_user_id)
                    .fetch_optional(&mut *tx)
                    .await?
                    .unwrap_or_default();
            let label = match kind {
                NotificationKind::PageCreation => "New page",
                NotificationKind::PageUpdate => "Updated page",
                NotificationKind::CommentCreation => "New comment",
                NotificationKind::CommentMention => "Mentioned in comment",
            }
            .to_owned();
            kept_ids.push(row.id);
            entries.push(DigestEntry {
                label,
                page_name: page.name,
                path: (!path.is_empty()).then(|| path.join(" > ")),
                initiator,
                comment_excerpt,
                url: action_url.into(),
            });
        }

        if entries.is_empty() && !url_build_failed {
            if !dropped_ids.is_empty() {
                mark_digest_rows_sent(&mut tx, &table, &dropped_ids).await?;
            }
            tx.commit().await?;
            summary.items_dropped += dropped_ids.len() as u64;
            return Ok(());
        }

        // Construct the full message before stamping a recoverable claim so invalid URLs or
        // malformed addresses never strand queued digest rows.
        let built_message = if url_build_failed {
            None
        } else {
            self.config
                .url(&["my-account", "notifications"])
                .ok()
                .and_then(|footer_url| {
                    let cadence_label = match cadence {
                        DigestCadence::Hourly => "Hourly",
                        DigestCadence::Daily => "Daily",
                        DigestCadence::Immediate => "Activity",
                    };
                    let subject = format!(
                        "{app_name}: {cadence_label} watch digest ({} update{})",
                        entries.len(),
                        if entries.len() == 1 { "" } else { "s" }
                    );
                    let tr = |key: &str| translate(&locale, key);
                    let reason_link = tr("footer_reason_link");
                    let reason = tr("footer_reason");
                    let mut text_items = Vec::with_capacity(entries.len());
                    let mut html_items = String::new();
                    for entry in &entries {
                        let mut text_line = format!("- [{}] {}", entry.label, entry.page_name);
                        if let Some(path) = &entry.path {
                            text_line.push_str(&format!(" ({path})"));
                        }
                        if !entry.initiator.is_empty() {
                            text_line.push_str(&format!(" by {}", entry.initiator));
                        }
                        if let Some(excerpt) = &entry.comment_excerpt
                            && !excerpt.is_empty()
                        {
                            text_line.push_str(&format!(" — \"{excerpt}\""));
                        }
                        text_line.push_str(&format!("\n  {}", entry.url));
                        text_items.push(text_line);

                        html_items.push_str("<li><strong>");
                        html_items.push_str(&escape(&entry.label));
                        html_items.push_str("</strong>: <a href=\"");
                        html_items.push_str(&escape(&entry.url));
                        html_items.push_str("\">");
                        html_items.push_str(&escape(&entry.page_name));
                        html_items.push_str("</a>");
                        if let Some(path) = &entry.path {
                            html_items.push_str(" (");
                            html_items.push_str(&escape(path));
                            html_items.push(')');
                        }
                        if !entry.initiator.is_empty() {
                            html_items.push_str(" — ");
                            html_items.push_str(&escape(&entry.initiator));
                        }
                        if let Some(excerpt) = &entry.comment_excerpt
                            && !excerpt.is_empty()
                        {
                            html_items.push_str("<br><em>");
                            html_items.push_str(&escape(excerpt));
                            html_items.push_str("</em>");
                        }
                        html_items.push_str("</li>");
                    }
                    let body = format!(
                        "Here is your {} watch digest from {app_name}:\n\n{}\n\n{}\n{footer_url}",
                        cadence.as_str(),
                        text_items.join("\n"),
                        reason.replace(":link", &reason_link)
                    );
                    let mut message = self.mail.message(&actor.user().email, &subject, body).ok()?;
                    message.html_body = Some(format!(
                        "<p>Here is your {} watch digest from {}:</p><ul>{html_items}</ul><p>{}</p>",
                        escape(cadence.as_str()),
                        escape(&app_name),
                        escape(&reason).replace(
                            ":link",
                            &format!(
                                "<a href=\"{}\">{}</a>",
                                escape(footer_url.as_str()),
                                escape(&reason_link)
                            )
                        )
                    ));
                    Some(message)
                })
        };

        if !dropped_ids.is_empty() {
            mark_digest_rows_sent(&mut tx, &table, &dropped_ids).await?;
        }
        let Some(message) = built_message else {
            tx.commit().await?;
            summary.items_dropped += dropped_ids.len() as u64;
            summary.delivery_failures += 1;
            return Ok(());
        };

        // Stamp a recoverable claim lease (microsecond-aligned across all four SQL engines)
        // before releasing the transaction; completion and release both fence on `claim_ts` so an
        // expired worker resuming late can never overwrite or clear a newer worker's active claim.
        let now_utc = OffsetDateTime::now_utc();
        let claim_ts = now_utc
            .replace_nanosecond((now_utc.nanosecond() / 1_000) * 1_000)
            .unwrap_or(now_utc);
        mark_digest_rows_claimed(&mut tx, &table, &kept_ids, claim_ts).await?;
        tx.commit().await?;
        summary.items_dropped += dropped_ids.len() as u64;

        match tokio::time::timeout(std::time::Duration::from_secs(60), mail.send(message)).await {
            Ok(Ok(())) => {
                let mut tx = self.repo.pool.begin_write().await?;
                mark_digest_rows_sent_if_claimed(&mut tx, &table, &kept_ids, claim_ts).await?;
                tx.commit().await?;
                summary.emails_sent += 1;
                summary.items_sent += entries.len() as u64;
            }
            _ => {
                // Release claimed items only if this worker still owns `claim_ts`.
                let mut tx = self.repo.pool.begin_write().await?;
                release_digest_rows_claim(&mut tx, &table, &kept_ids, claim_ts).await?;
                tx.commit().await?;
                summary.delivery_failures += 1;
            }
        }
        Ok(())
    }

    async fn published_page_on(&self, db: &mut DbConn, id: u64) -> DomainResult<Option<Entity>> {
        match self.repo.page_on(db, id).await {
            Ok(page) => Ok((!page.draft).then_some(page.entity)),
            Err(DomainError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn eligible_on(
        &self,
        db: &mut DbConn,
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
            || !self
                .repo
                .published_page_visible_on(db, &actor, page.key.id)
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
        let mut tx = self.repo.begin_domain().await?;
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
            let table = self.repo.table("comments");
            let comment: Option<(u32, String)> = crate::db::query_as(AssertSqlSafe(format!(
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
        let users = self.repo.table("users");
        let initiator_name: Option<String> =
            crate::db::query_scalar(AssertSqlSafe(format!("SELECT name FROM {users} WHERE id=?")))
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

    async fn debounced(&self, db: &mut DbConn, event: &ActivityEvent, key: EntityKey) -> sqlx::Result<bool> {
        let table = self.repo.table("activities");
        let prior: Option<(i32, bool)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT user_id,COALESCE(created_at>?,FALSE) FROM {table} WHERE loggable_type='page' AND loggable_id=? AND type='page_update' AND id<? ORDER BY created_at{},id DESC LIMIT 1", self.repo.kind().desc()
        )))
        .bind(event.record.created_at.map(|ts| ts - time::Duration::minutes(15))).bind(key.id).bind(event.record.id).fetch_optional(&mut *db).await?;
        Ok(prior.is_some_and(|(id, recent)| id == event.record.user_id && recent))
    }
}

async fn mark_digest_rows_claimed(
    db: &mut DbConn,
    table: &str,
    ids: &[u64],
    claimed_at: OffsetDateTime,
) -> sqlx::Result<()> {
    for chunk in ids.chunks(100) {
        let mut query = QueryBuilder::new(format!("UPDATE {table} SET claimed_at="));
        query.push_bind(claimed_at).push(" WHERE id IN (");
        for (index, id) in chunk.iter().enumerate() {
            if index > 0 {
                query.push(',');
            }
            query.push_bind(*id);
        }
        query.push(')');
        query.build().execute(&mut *db).await?;
    }
    Ok(())
}

async fn mark_digest_rows_sent(db: &mut DbConn, table: &str, ids: &[u64]) -> sqlx::Result<()> {
    for chunk in ids.chunks(100) {
        let mut query = QueryBuilder::new(format!(
            "UPDATE {table} SET sent_at=CURRENT_TIMESTAMP,claimed_at=NULL WHERE id IN ("
        ));
        for (index, id) in chunk.iter().enumerate() {
            if index > 0 {
                query.push(',');
            }
            query.push_bind(*id);
        }
        query.push(')');
        query.build().execute(&mut *db).await?;
    }
    Ok(())
}

async fn mark_digest_rows_sent_if_claimed(
    db: &mut DbConn,
    table: &str,
    ids: &[u64],
    claim_ts: OffsetDateTime,
) -> sqlx::Result<()> {
    for chunk in ids.chunks(100) {
        let mut query = QueryBuilder::new(format!(
            "UPDATE {table} SET sent_at=CURRENT_TIMESTAMP,claimed_at=NULL WHERE sent_at IS NULL AND claimed_at="
        ));
        query.push_bind(claim_ts).push(" AND id IN (");
        for (index, id) in chunk.iter().enumerate() {
            if index > 0 {
                query.push(',');
            }
            query.push_bind(*id);
        }
        query.push(')');
        query.build().execute(&mut *db).await?;
    }
    Ok(())
}

async fn release_digest_rows_claim(
    db: &mut DbConn,
    table: &str,
    ids: &[u64],
    claim_ts: OffsetDateTime,
) -> sqlx::Result<()> {
    for chunk in ids.chunks(100) {
        let mut query = QueryBuilder::new(format!(
            "UPDATE {table} SET claimed_at=NULL WHERE sent_at IS NULL AND claimed_at="
        ));
        query.push_bind(claim_ts).push(" AND id IN (");
        for (index, id) in chunk.iter().enumerate() {
            if index > 0 {
                query.push(',');
            }
            query.push_bind(*id);
        }
        query.push(')');
        query.build().execute(&mut *db).await?;
    }
    Ok(())
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
