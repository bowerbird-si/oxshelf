//! JSON jobs stored in the existing BookStack database queue tables.

use crate::db::DbConn;
use crate::{
    media::{MediaStorage, storage::Disk},
    notifications::{NotificationJob, NotificationManager},
    repository::Repository,
    schema::TablePrefix,
    search::{EmbeddingIndex, EmbeddingProvider},
    ssr::SsrUrlValidator,
};
use oxshelf_mail::MailTransport;
use serde::{Deserialize, Serialize};
use sqlx::AssertSqlSafe;

const QUEUE: &str = "oxshelf";
const MAX_ATTEMPTS: u8 = 3;
// The longest outbound request is 600 seconds. A dead worker leaves a longer lease.
const LEASE_SECONDS: u32 = 1200;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Job {
    ImportCleanup {
        path: String,
    },
    Webhook {
        id: u32,
        body: serde_json::Value,
    },
    Notification {
        notification: NotificationJob,
    },
    EmbedPage {
        page_id: u64,
        expected_revision: u32,
        expected_content_hash: String,
    },
}

/// Enqueues OxShelf jobs in the repository's table namespace.
pub struct JobQueue<'a>(&'a Repository);

impl<'a> JobQueue<'a> {
    /// Binds the queue to a repository.
    pub const fn new(repo: &'a Repository) -> Self {
        Self(repo)
    }

    /// Enqueues a webhook ID and a snapshot of its formatted event.
    pub async fn enqueue_webhook(&self, id: u32, body: serde_json::Value) -> sqlx::Result<u64> {
        self.enqueue_webhook_on(&mut self.0.pool.acquire().await?, id, body)
            .await
    }

    pub(crate) async fn enqueue_webhook_on(
        &self,
        db: &mut DbConn,
        id: u32,
        body: serde_json::Value,
    ) -> sqlx::Result<u64> {
        self.enqueue_on(db, Job::Webhook { id, body }).await
    }

    pub(crate) async fn enqueue_notification_on(
        &self,
        db: &mut DbConn,
        notification: NotificationJob,
    ) -> sqlx::Result<u64> {
        self.enqueue_on(db, Job::Notification { notification }).await
    }

    pub(crate) async fn enqueue_import_cleanup_on(&self, db: &mut DbConn, path: String) -> sqlx::Result<u64> {
        self.enqueue_on(db, Job::ImportCleanup { path }).await
    }

    pub(crate) async fn enqueue_embed_page_on_prefix(
        db: &mut DbConn,
        prefix: &TablePrefix,
        page_id: u64,
        expected_revision: u32,
        expected_content_hash: String,
    ) -> sqlx::Result<u64> {
        let table = prefix.quoted_table(db.kind(), "jobs");
        let payload = serde_json::to_string(&Job::EmbedPage {
            page_id,
            expected_revision,
            expected_content_hash,
        })
        .map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (queue,payload,attempts,available_at,created_at) VALUES (?,?,0,?,?)"
        )))
        .bind(QUEUE)
        .bind(payload)
        .bind(now)
        .bind(now)
        .insert_id(&mut *db)
        .await
    }

    pub(crate) async fn finish_import_cleanup(&self, id: u64) -> sqlx::Result<()> {
        let table = self.0.table("jobs");
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE id=? AND queue=? AND reserved_at IS NULL"
        )))
        .bind(id)
        .bind(QUEUE)
        .execute(&self.0.pool)
        .await?;
        Ok(())
    }

    async fn enqueue_on(&self, db: &mut DbConn, job: Job) -> sqlx::Result<u64> {
        let table = self.0.table("jobs");
        let payload = serde_json::to_string(&job).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        crate::db::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (queue,payload,attempts,available_at,created_at) VALUES (?,?,0,?,?)"
        )))
        .bind(QUEUE)
        .bind(payload)
        .bind(now)
        .bind(now)
        .insert_id(&mut *db)
        .await
    }
}

type Translate<'a> = &'a (dyn Fn(&str, &str) -> String + Sync);

/// Executes one job at a time and makes each reservation visible before delivery.
pub struct JobWorker<'a> {
    repo: &'a Repository,
    validator: &'a SsrUrlValidator,
    mail: &'a dyn MailTransport,
    storage: Option<&'a MediaStorage>,
    notifications: Option<(NotificationManager<'a>, Translate<'a>)>,
    embeddings: Option<&'a dyn EmbeddingProvider>,
}

impl<'a> JobWorker<'a> {
    /// Binds the delivery adapters to a queue.
    pub const fn new(
        repo: &'a Repository,
        validator: &'a SsrUrlValidator,
        mail: &'a dyn MailTransport,
    ) -> Self {
        Self {
            repo,
            validator,
            mail,
            storage: None,
            notifications: None,
            embeddings: None,
        }
    }

    /// Enables processing of queued page embedding jobs when an embeddings provider is configured.
    ///
    /// ```no_run
    /// # fn example<'a>(worker: oxshelf_core::jobs::JobWorker<'a>, provider: &'a dyn oxshelf_core::search::EmbeddingProvider) -> oxshelf_core::jobs::JobWorker<'a> {
    /// worker.with_embeddings(Some(provider))
    /// # }
    /// ```
    pub fn with_embeddings(mut self, embeddings: Option<&'a dyn EmbeddingProvider>) -> Self {
        self.embeddings = embeddings;
        self
    }

    /// Enables removal of committed, no-longer-pending import archives.
    pub fn with_import_storage(mut self, storage: &'a MediaStorage) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Enables rendering of queued notifications with fresh recipient and permission data.
    pub fn with_notifications(mut self, manager: NotificationManager<'a>, translate: Translate<'a>) -> Self {
        self.notifications = Some((manager, translate));
        self
    }

    /// Runs at most one available job. A failed delivery is retried with backoff.
    pub async fn run_next(&self) -> sqlx::Result<bool> {
        let jobs = self.repo.table("jobs");
        let mut tx = self.repo.pool.begin_write().await?;
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let row: Option<(u64, String, u8)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT id,payload,attempts FROM {jobs} WHERE queue=? AND ((reserved_at IS NULL AND available_at<=?) OR (reserved_at IS NOT NULL AND reserved_at<=?)) ORDER BY COALESCE(reserved_at,available_at),id LIMIT 1 FOR UPDATE SKIP LOCKED"
        ))).bind(QUEUE).bind(now).bind(now - i64::from(LEASE_SECONDS)).fetch_optional(&mut *tx).await?;
        let Some((id, payload, prior)) = row else {
            return Ok(false);
        };
        let attempts = prior.saturating_add(1);
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {jobs} SET reserved_at=?,attempts=? WHERE id=?"
        )))
        .bind(now)
        .bind(attempts)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let (result, terminal) = if prior >= MAX_ATTEMPTS {
            (
                Err("Job reservation expired after the final attempt".into()),
                true,
            )
        } else {
            match serde_json::from_str::<Job>(&payload) {
                Ok(Job::ImportCleanup { path }) => (
                    match self.storage {
                        Some(storage) => storage
                            .delete(Disk::Import, &path)
                            .await
                            .map_err(|_| "Import archive cleanup failed".into()),
                        None => Err("Import storage is unavailable".into()),
                    },
                    false,
                ),
                Ok(Job::Webhook { id, body }) => (
                    DispatchWebhookJob { id, body }
                        .run(self.repo, self.validator)
                        .await,
                    false,
                ),
                Ok(Job::Notification { notification }) => {
                    (self.deliver_notification(notification).await, false)
                }
                Ok(Job::EmbedPage {
                    page_id,
                    expected_revision,
                    expected_content_hash,
                }) => (
                    match self.embeddings {
                        Some(provider) => EmbeddingIndex::embed_page_if_current(
                            self.repo,
                            provider,
                            page_id,
                            expected_revision,
                            &expected_content_hash,
                        )
                        .await
                        .map(|_| ())
                        .map_err(|error| error.to_string().chars().take(500).collect()),
                        None => Ok(()),
                    },
                    false,
                ),
                Err(_) => (Err("Malformed OxShelf queue payload".into()), true),
            }
        };

        let mut tx = self.repo.pool.begin_write().await?;
        let owner: Option<u8> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT attempts FROM {jobs} WHERE id=? AND reserved_at IS NOT NULL FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if owner != Some(attempts) {
            return Ok(true);
        }
        match result {
            Err(_) if !terminal && attempts < MAX_ATTEMPTS => {
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {jobs} SET reserved_at=NULL,available_at=? WHERE id=?"
                )))
                .bind(time::OffsetDateTime::now_utc().unix_timestamp() + i64::from(attempts) * 5)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            result => {
                if let Err(error) = result {
                    let failed = self.repo.table("failed_jobs");
                    crate::db::query(AssertSqlSafe(format!(
                        "INSERT INTO {failed} (uuid,connection,queue,payload,exception) VALUES (?,'database',?,?,?)"
                    ))).bind(new_job_uuid()).bind(QUEUE).bind(payload).bind(error).execute(&mut *tx).await?;
                }
                crate::db::query(AssertSqlSafe(format!("DELETE FROM {jobs} WHERE id=?")))
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn deliver_notification(&self, notification: NotificationJob) -> Result<(), String> {
        let Some((manager, translate)) = &self.notifications else {
            return Ok(());
        };
        let Some(message) = manager
            .render(notification, *translate)
            .await
            .map_err(|_| "Notification preparation failed".to_owned())?
        else {
            return Ok(());
        };
        match tokio::time::timeout(std::time::Duration::from_secs(60), self.mail.send(message)).await {
            Ok(Ok(())) => Ok(()),
            _ => Err("Notification mail delivery failed".to_owned()),
        }
    }

    /// Processes at most `limit` available jobs, without waiting for delayed retries.
    pub async fn drain(&self, limit: usize) -> sqlx::Result<usize> {
        let mut count = 0;
        while count < limit && self.run_next().await? {
            count += 1;
        }
        Ok(count)
    }
}

struct DispatchWebhookJob {
    id: u32,
    body: serde_json::Value,
}

impl DispatchWebhookJob {
    async fn run(self, repo: &Repository, validator: &SsrUrlValidator) -> Result<(), String> {
        let Self { id, body } = self;
        let table = repo.table("webhooks");
        let storage = |_| "Webhook delivery bookkeeping failed".to_owned();
        let row: Option<(String, u32)> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT endpoint,timeout FROM {table} WHERE id=? AND active=TRUE"
        )))
        .bind(id)
        .fetch_optional(&repo.pool)
        .await
        .map_err(storage)?;
        let Some((endpoint, timeout)) = row else {
            return Ok(());
        };
        let body = serde_json::to_vec(&body).map_err(|_| "Invalid webhook payload".to_owned())?;
        let outcome = validator
            .post_json(&endpoint, body, timeout)
            .await
            .map_err(|error| error.to_string().chars().take(500).collect::<String>());
        if let Err(error) = &outcome {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET last_called_at=CURRENT_TIMESTAMP,last_errored_at=CURRENT_TIMESTAMP,last_error=? WHERE id=?"
            )))
            .bind(error)
            .bind(id)
            .execute(&repo.pool)
            .await
            .map_err(storage)?;
        } else {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {table} SET last_called_at=CURRENT_TIMESTAMP WHERE id=?"
            )))
            .bind(id)
            .execute(&repo.pool)
            .await
            .map_err(storage)?;
        }
        outcome
    }
}

fn new_job_uuid() -> String {
    let n: u128 = rand::random();
    let time_hi = ((n >> 64) & 0x0fff) | 0x4000;
    let clock = ((n >> 48) & 0x3fff) | 0x8000;
    format!(
        "{:08x}-{:04x}-{time_hi:04x}-{clock:04x}-{:012x}",
        n >> 96,
        (n >> 80) & 0xffff,
        n & 0xffff_ffff_ffff
    )
}
