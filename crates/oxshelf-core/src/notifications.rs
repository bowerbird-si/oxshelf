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
    webhooks::entity_link,
};
use oxshelf_mail::MailConfig;
use sqlx::{AssertSqlSafe, MySqlConnection};

/// Resolves inherited watches in book, chapter, entity order.
pub struct EntityWatchers(BTreeMap<u32, u8>);

impl EntityWatchers {
    /// Loads effective watch levels for this entity.
    pub async fn load(repo: &Repository, entity: &Entity) -> sqlx::Result<Self> {
        Self::load_on(repo, &mut *repo.pool.acquire().await?, entity, true).await
    }

    pub(crate) async fn load_on(
        repo: &Repository,
        db: &mut MySqlConnection,
        entity: &Entity,
        direct: bool,
    ) -> sqlx::Result<Self> {
        let table = repo.prefix.table("watches");
        let mut keys = parents(entity);
        if direct {
            keys.push(entity.key);
        }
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

/// Resolves recipients and formats queued mail for committed page and comment events.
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

    /// Queues notifications. The translation callback takes locale and a notification key.
    pub async fn enqueue(
        &self,
        event: &ActivityEvent,
        translate: impl Fn(&str, &str) -> String,
    ) -> DomainResult<()> {
        let event_kind = event.record.event.as_str();
        let is_comment = matches!(
            event_kind,
            ActivityType::COMMENT_CREATE | ActivityType::COMMENT_UPDATE
        );
        let comment = event.related_item.as_ref().filter(|_| is_comment);
        let key = if let Some(comment) = comment {
            let Some(page_id) = comment["commentable_id"].as_u64() else {
                return Ok(());
            };
            EntityKey::new(page_id, EntityType::Page)
        } else if matches!(event_kind, ActivityType::PAGE_CREATE | ActivityType::PAGE_UPDATE) {
            let ActivityDetail::Entity { key, .. } = event.detail else {
                return Ok(());
            };
            key
        } else {
            return Ok(());
        };
        let Some(page) = self
            .repo
            .page(key.id)
            .await?
            .filter(|page| !page.draft)
            .map(|page| page.entity)
        else {
            return Ok(());
        };
        let Ok(initiator) = u32::try_from(event.record.user_id) else {
            return Ok(());
        };
        let initiator_name = self
            .repo
            .user(initiator)
            .await?
            .map(|user| user.name)
            .unwrap_or_default();
        let watchers = EntityWatchers::load_on(
            self.repo,
            &mut *self.repo.pool.acquire().await?,
            &page,
            event_kind != ActivityType::PAGE_CREATE,
        )
        .await?;
        let mut recipients = BTreeSet::new();
        let mut kind = match event_kind {
            ActivityType::PAGE_CREATE => "new_page",
            ActivityType::PAGE_UPDATE => "updated_page",
            ActivityType::COMMENT_CREATE => "new_comment",
            _ => "comment_mention",
        };
        if event_kind != ActivityType::COMMENT_UPDATE
            && !(event_kind == ActivityType::PAGE_UPDATE && self.debounced(event, key).await?)
        {
            recipients.extend(watchers.watcher_ids(if is_comment { 3 } else { 2 }));
            let preference_key = if is_comment {
                "own-page-comments"
            } else {
                "own-page-changes"
            };
            if event_kind != ActivityType::PAGE_CREATE {
                for owner in [page.owned_by, page.created_by].into_iter().flatten() {
                    if !watchers.is_ignoring(owner) && preference(self.repo, owner, preference_key).await? {
                        recipients.insert(owner);
                    }
                }
            }
            if let Some(parent) = comment.and_then(|comment| comment["parent_id"].as_u64()) {
                let table = self.repo.prefix.table("comments");
                let author: Option<Option<u32>> = sqlx::query_scalar(AssertSqlSafe(format!(
                    "SELECT created_by FROM {table} WHERE commentable_type='page' AND commentable_id=? AND local_id=?"
                ))).bind(key.id).bind(parent).fetch_optional(&self.repo.pool).await?;
                if let Some(author) = author.flatten()
                    && !watchers.is_ignoring(author)
                    && preference(self.repo, author, "comment-replies").await?
                {
                    recipients.insert(author);
                }
            }
        }
        let mut mentions = BTreeSet::new();
        for &id in &event.new_mentions {
            if !watchers.is_ignoring(id) && preference(self.repo, id, "comment-mentions").await? {
                mentions.insert(id);
            }
        }
        let settings = SettingsRepo::new(self.repo);
        let app_name = settings
            .get("app-name")
            .await?
            .as_str()
            .unwrap_or("OxShelf")
            .to_owned();
        let Some(page_url) = entity_link(self.repo, self.config, &page).await? else {
            return Ok(());
        };
        let Ok(footer_url) = self.config.url(&["my-account", "notifications"]) else {
            return Ok(());
        };
        for targets in [recipients, mentions] {
            for id in targets {
                if id == initiator {
                    continue;
                }
                let actor = match self.repo.user_context(id).await {
                    Ok(actor) => actor,
                    Err(DomainError::NotFound) => continue,
                    Err(error) => return Err(error),
                };
                let access = PermissionApplicator::new(self.repo, &actor);
                if actor.is_guest()
                    || !actor.has(Permission::ReceiveNotifications)
                    || !access.check_ownable_user_access(&page, Permission::View).await?
                {
                    continue;
                }
                let mut path = Vec::new();
                let mut hidden_parent = false;
                for parent in parents(&page) {
                    if let Some(parent) = self.repo.entity(parent).await?
                        && access
                            .check_ownable_user_access(&parent, Permission::View)
                            .await?
                    {
                        path.push(parent.name);
                    } else {
                        hidden_parent = true;
                    }
                }
                let locale = settings.get_user(id, "language").await?;
                let locale = locale
                    .as_str()
                    .filter(|locale| !locale.is_empty())
                    .unwrap_or(self.config.get("APP_LANG").unwrap_or("en"));
                let tr = |key: &str| translate(locale, key);
                let mut action_url = if hidden_parent {
                    let Ok(link) = self.config.url(&["link", &page.key.id.to_string()]) else {
                        continue;
                    };
                    link
                } else {
                    page_url.clone()
                };
                if let Some(local) = comment.and_then(|c| c["local_id"].as_u64()) {
                    action_url.set_fragment(Some(&format!("comment{local}")));
                }
                let page_name = if page.name.chars().count() > 25 {
                    format!("{}...", page.name.chars().take(22).collect::<String>())
                } else {
                    page.name.clone()
                };
                let subject = tr(&format!("{kind}_subject"))
                    .replace(":pageName", &page_name.replace(['\r', '\n'], " "));
                let intro = tr(&format!("{kind}_intro")).replace(":appName", &app_name);
                let by = if is_comment {
                    "detail_commenter"
                } else if kind == "new_page" {
                    "detail_created_by"
                } else {
                    "detail_updated_by"
                };
                let mut lines = vec![
                    format!("{} {}", tr("detail_page_name"), page.name),
                    format!("{} {}", tr(by), initiator_name),
                ];
                if !path.is_empty() {
                    lines.insert(1, format!("{} {}", tr("detail_page_path"), path.join(" > ")));
                }
                if let Some(body) = comment.and_then(|c| c["html"].as_str()) {
                    let dom = dom_query::Document::from(body);
                    lines.push(format!("{} {}", tr("detail_comment"), dom.root().text()));
                }
                let action = tr(if is_comment {
                    "action_view_comment"
                } else {
                    "action_view_page"
                });
                let reason_link = tr("footer_reason_link");
                let reason = tr("footer_reason");
                let body = format!(
                    "{intro}\n\n{}\n\n{action}: {action_url}\n\n{}\n{footer_url}",
                    lines.join("\n"),
                    reason.replace(":link", &reason_link)
                );
                let Ok(mut message) = self.mail.message(&actor.user().email, &subject, body) else {
                    continue;
                };
                let html_lines = lines
                    .iter()
                    .map(|line| format!("<li>{}</li>", escape(line)))
                    .collect::<String>();
                message.html_body = Some(format!(
                    "<p>{}</p><ul>{html_lines}</ul><p><a href=\"{}\">{}</a></p><p>{}</p>",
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
                JobQueue::new(self.repo).enqueue_mail(message).await?;
            }
            kind = "comment_mention";
        }
        Ok(())
    }

    async fn debounced(&self, event: &ActivityEvent, key: EntityKey) -> sqlx::Result<bool> {
        let table = self.repo.prefix.table("activities");
        let prior: Option<(i32, bool)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT user_id,COALESCE(created_at>TIMESTAMPADD(MINUTE,-15,?),0) FROM {table} WHERE loggable_type='page' AND loggable_id=? AND type='page_update' AND id<? ORDER BY created_at DESC,id DESC LIMIT 1"
        )))
        .bind(event.record.created_at).bind(key.id).bind(event.record.id).fetch_optional(&self.repo.pool).await?;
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
