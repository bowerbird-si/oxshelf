//! JSON jobs stored in the existing BookStack database queue tables.

use crate::db::DbConn;
use crate::{
    config::AppKey,
    media::{MediaStorage, storage::Disk},
    notifications::{NotificationJob, NotificationManager},
    repository::Repository,
    schema::TablePrefix,
    search::{EmbeddingIndex, EmbeddingProvider},
    ssr::{SsrError, SsrUrlValidator},
    webhooks::{
        DEFAULT_WEBHOOK_MAX_ATTEMPTS, DELIVERY_HEADER, MAX_WEBHOOK_ATTEMPTS_CAP, MAX_WEBHOOK_EVENT_LEN,
        NewWebhookDelivery, SIGNATURE_HEADER, WebhookRepo, sign_webhook_payload,
    },
};
use oxshelf_mail::MailTransport;
use serde::{Deserialize, Serialize};
use sqlx::AssertSqlSafe;
use time::{Duration as TimeDuration, OffsetDateTime};
use ulid::Ulid;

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
    AttachmentCleanup {
        path: String,
    },
    Webhook {
        id: u32,
        body: serde_json::Value,
        #[serde(default)]
        delivery_id: Option<String>,
        #[serde(default)]
        event: Option<String>,
        #[serde(default)]
        max_attempts: Option<u8>,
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
        let event = body
            .get("event")
            .and_then(serde_json::Value::as_str)
            .map(|value| value.chars().take(MAX_WEBHOOK_EVENT_LEN).collect());
        self.enqueue_on(
            db,
            Job::Webhook {
                id,
                body,
                delivery_id: Some(Ulid::new().to_string()),
                event,
                max_attempts: None,
            },
        )
        .await
    }

    pub(crate) async fn enqueue_webhook_delivery_on(
        &self,
        db: &mut DbConn,
        id: u32,
        body: serde_json::Value,
        delivery_id: String,
        event: String,
        max_attempts: u8,
    ) -> sqlx::Result<u64> {
        let event: String = event.chars().take(MAX_WEBHOOK_EVENT_LEN).collect();
        self.enqueue_on(
            db,
            Job::Webhook {
                id,
                body,
                delivery_id: Some(delivery_id),
                event: Some(event),
                max_attempts: Some(max_attempts),
            },
        )
        .await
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

    pub(crate) async fn enqueue_attachment_cleanup_on(
        &self,
        db: &mut DbConn,
        path: String,
    ) -> sqlx::Result<u64> {
        self.enqueue_on(db, Job::AttachmentCleanup { path }).await
    }

    pub(crate) async fn has_pending_embed_page_on_prefix(
        db: &mut DbConn,
        prefix: &TablePrefix,
        page_id: u64,
    ) -> sqlx::Result<bool> {
        let table = prefix.quoted_table(db.kind(), "jobs");
        let pattern = format!("%\"embed_page\"%\"page_id\":{page_id}%");
        let payloads: Vec<String> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT payload FROM {table} WHERE queue=? AND payload LIKE ?"
        )))
        .bind(QUEUE)
        .bind(pattern)
        .fetch_all(&mut *db)
        .await?;
        Ok(payloads.into_iter().any(|raw| {
            matches!(
                serde_json::from_str::<Job>(&raw),
                Ok(Job::EmbedPage { page_id: pid, .. }) if pid == page_id
            )
        }))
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
        // Coalesce identical unreserved embedding jobs for the same page, revision and content hash.
        if let Some(existing_id) = crate::db::query_scalar::<u64>(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE queue=? AND reserved_at IS NULL AND payload=? LIMIT 1"
        )))
        .bind(QUEUE)
        .bind(&payload)
        .fetch_optional(&mut *db)
        .await?
        {
            return Ok(existing_id);
        }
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
    app_key: Option<&'a AppKey>,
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
            app_key: None,
            storage: None,
            notifications: None,
            embeddings: None,
        }
    }

    /// Supplies `APP_KEY` for decrypting webhook signing secrets before outbound delivery.
    ///
    /// ```no_run
    /// # fn example<'a>(worker: oxshelf_core::jobs::JobWorker<'a>, key: &'a oxshelf_core::config::AppKey) -> oxshelf_core::jobs::JobWorker<'a> {
    /// worker.with_app_key(Some(key))
    /// # }
    /// ```
    pub fn with_app_key(mut self, app_key: Option<&'a AppKey>) -> Self {
        self.app_key = app_key;
        self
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

        let parsed = serde_json::from_str::<Job>(&payload);
        let max_attempts = match &parsed {
            Ok(Job::Webhook {
                id: webhook_id,
                max_attempts: queued_max,
                ..
            }) => WebhookRepo::new(self.repo)
                .max_attempts_for(*webhook_id)
                .await
                .unwrap_or_else(|_| queued_max.unwrap_or(DEFAULT_WEBHOOK_MAX_ATTEMPTS))
                .clamp(1, MAX_WEBHOOK_ATTEMPTS_CAP),
            _ => MAX_ATTEMPTS,
        };

        let (result, terminal, retry_delay_secs, webhook_record): (
            Result<(), String>,
            bool,
            Option<i64>,
            Option<PendingWebhookRecord>,
        ) = if prior >= max_attempts {
            let already_delivered = match &parsed {
                Ok(Job::Webhook {
                    id: webhook_id,
                    delivery_id,
                    ..
                }) => {
                    let resolved_delivery_id = delivery_id
                        .as_deref()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("job-{id}"));
                    WebhookRepo::new(self.repo)
                        .has_succeeded_delivery(*webhook_id, &resolved_delivery_id)
                        .await?
                }
                _ => false,
            };
            if already_delivered {
                (Ok(()), false, None, None)
            } else {
                (
                    Err("Job reservation expired after the final attempt".into()),
                    true,
                    None,
                    None,
                )
            }
        } else {
            match parsed {
                Ok(Job::ImportCleanup { path }) => (
                    match self.storage {
                        Some(storage) => storage
                            .delete(Disk::Import, &path)
                            .await
                            .map_err(|_| "Import archive cleanup failed".into()),
                        None => Err("Import storage is unavailable".into()),
                    },
                    false,
                    None,
                    None,
                ),
                Ok(Job::AttachmentCleanup { path }) => (
                    match self.storage {
                        Some(storage) => {
                            let attachments = self.repo.table("attachments");
                            let owned = async {
                                let mut tx = self.repo.begin_domain().await?;
                                let refs: i64 = crate::db::query_scalar(AssertSqlSafe(format!(
                                    "SELECT COUNT(*) FROM {attachments} WHERE external=? AND path=?"
                                )))
                                .bind(false)
                                .bind(&path)
                                .fetch_one(&mut *tx)
                                .await?;
                                Ok::<_, sqlx::Error>(refs > 0)
                            }
                            .await;
                            match owned {
                                Ok(true) => Ok(()),
                                Ok(false) => storage
                                    .delete(Disk::Attachment, &path)
                                    .await
                                    .map_err(|_| "Attachment object cleanup failed".into()),
                                Err(_) => Err("Attachment cleanup ownership check failed".into()),
                            }
                        }
                        None => Err("Attachment storage is unavailable".into()),
                    },
                    false,
                    None,
                    None,
                ),
                Ok(Job::Webhook {
                    id: webhook_id,
                    body,
                    delivery_id,
                    event,
                    ..
                }) => {
                    let outcome = DispatchWebhookJob {
                        id: webhook_id,
                        body,
                        delivery_id: delivery_id.unwrap_or_else(|| format!("job-{id}")),
                        event,
                    }
                    .run(
                        self.repo,
                        self.validator,
                        self.app_key,
                        u16::from(attempts),
                        max_attempts,
                    )
                    .await;
                    match outcome {
                        WebhookRunOutcome::Skipped => (Ok(()), false, None, None),
                        WebhookRunOutcome::Succeeded { record } => (Ok(()), false, None, Some(record)),
                        WebhookRunOutcome::Retryable {
                            error,
                            delay_secs,
                            record,
                        } => (Err(error), false, Some(delay_secs), record),
                        WebhookRunOutcome::Terminal { error, record } => (Err(error), true, None, record),
                    }
                }
                Ok(Job::Notification { notification }) => {
                    (self.deliver_notification(notification).await, false, None, None)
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
                    None,
                    None,
                ),
                Err(_) => (Err("Malformed OxShelf queue payload".into()), true, None, None),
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
        if let Some(record) = webhook_record.as_ref() {
            record_webhook_result_on(&mut tx, self.repo, record).await?;
        }
        match result {
            Err(_) if !terminal && attempts < max_attempts => {
                let delay = retry_delay_secs.unwrap_or_else(|| i64::from(attempts) * 5);
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {jobs} SET reserved_at=NULL,available_at=? WHERE id=?"
                )))
                .bind(time::OffsetDateTime::now_utc().unix_timestamp() + delay)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            result => {
                if let Err(error) = result {
                    let failed = self.repo.table("failed_jobs");
                    crate::db::query(AssertSqlSafe(format!(
                        "INSERT INTO {failed} (uuid,connection,queue,payload,exception) VALUES (?,'database',?,?,?)"
                    )))
                    .bind(new_job_uuid())
                    .bind(QUEUE)
                    .bind(payload)
                    .bind(error)
                    .execute(&mut *tx)
                    .await?;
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

struct PendingWebhookRecord {
    webhook_id: u32,
    delivery_id: String,
    event: String,
    attempt: u16,
    status: &'static str,
    http_status: Option<u16>,
    duration_ms: u32,
    error_summary: String,
    response_excerpt: Option<String>,
    next_retry_at: Option<OffsetDateTime>,
    webhook_error: Option<String>,
}

enum WebhookRunOutcome {
    Skipped,
    Succeeded {
        record: PendingWebhookRecord,
    },
    Retryable {
        error: String,
        delay_secs: i64,
        record: Option<PendingWebhookRecord>,
    },
    Terminal {
        error: String,
        record: Option<PendingWebhookRecord>,
    },
}

struct DispatchWebhookJob {
    id: u32,
    body: serde_json::Value,
    delivery_id: String,
    event: Option<String>,
}

impl DispatchWebhookJob {
    async fn run(
        self,
        repo: &Repository,
        validator: &SsrUrlValidator,
        app_key: Option<&AppKey>,
        attempt: u16,
        max_attempts: u8,
    ) -> WebhookRunOutcome {
        let Self {
            id,
            body,
            delivery_id,
            event,
        } = self;
        let event_name: String = event
            .or_else(|| {
                body.get("event")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default()
            .chars()
            .take(MAX_WEBHOOK_EVENT_LEN)
            .collect();
        let webhook_repo = WebhookRepo::new(repo);
        match webhook_repo.has_succeeded_delivery(id, &delivery_id).await {
            Ok(true) => return WebhookRunOutcome::Skipped,
            Ok(false) => {}
            Err(_) => {
                return WebhookRunOutcome::Retryable {
                    error: "Webhook delivery bookkeeping failed".to_owned(),
                    delay_secs: webhook_retry_delay_secs(attempt, None),
                    record: None,
                };
            }
        }
        let target = match webhook_repo.load_active_delivery_target(id, app_key).await {
            Ok(Some(target)) => target,
            Ok(None) => return WebhookRunOutcome::Skipped,
            Err(crate::DomainError::Database(_)) => {
                return WebhookRunOutcome::Retryable {
                    error: "Webhook delivery bookkeeping failed".to_owned(),
                    delay_secs: webhook_retry_delay_secs(attempt, None),
                    record: None,
                };
            }
            Err(error) => {
                let summary: String = error.to_string().chars().take(500).collect();
                return WebhookRunOutcome::Terminal {
                    error: summary.clone(),
                    record: Some(PendingWebhookRecord {
                        webhook_id: id,
                        delivery_id,
                        event: event_name,
                        attempt,
                        status: "failed",
                        http_status: None,
                        duration_ms: 0,
                        error_summary: summary.clone(),
                        response_excerpt: None,
                        next_retry_at: None,
                        webhook_error: Some(summary),
                    }),
                };
            }
        };
        let Ok(exact_body) = serde_json::to_vec(&body) else {
            return WebhookRunOutcome::Terminal {
                error: "Invalid webhook payload".to_owned(),
                record: None,
            };
        };
        let signed = !target.signing_secrets.is_empty();
        let signature_header = if signed {
            let now = OffsetDateTime::now_utc().unix_timestamp();
            let refs: Vec<&str> = target
                .signing_secrets
                .iter()
                .map(|secret| secret.as_str())
                .collect();
            Some(sign_webhook_payload(now, &exact_body, &refs))
        } else {
            None
        };
        let mut headers: Vec<(&str, &str)> = vec![(DELIVERY_HEADER, delivery_id.as_str())];
        if let Some(sig) = signature_header.as_deref() {
            headers.push((SIGNATURE_HEADER, sig));
        }

        let outcome = validator
            .post_json_webhook(
                &target.endpoint,
                exact_body,
                &headers,
                target.timeout,
                !signed,
                target.store_response_excerpt,
            )
            .await;

        match outcome {
            Ok(http) => WebhookRunOutcome::Succeeded {
                record: PendingWebhookRecord {
                    webhook_id: id,
                    delivery_id,
                    event: event_name,
                    attempt,
                    status: "succeeded",
                    http_status: Some(http.status_code),
                    duration_ms: http.duration_ms,
                    error_summary: String::new(),
                    response_excerpt: http.response_excerpt,
                    next_retry_at: None,
                    webhook_error: None,
                },
            },
            Err(failure) => {
                let error_summary: String = failure.error.to_string().chars().take(500).collect();
                let retryable = is_retryable_webhook_error(&failure.error);
                let effective_max = max_attempts.min(target.max_attempts).max(1);
                let will_retry = retryable && attempt < u16::from(effective_max);
                let delay_secs = webhook_retry_delay_secs(attempt, failure.retry_after_secs);
                let next_retry_at =
                    will_retry.then(|| OffsetDateTime::now_utc() + TimeDuration::seconds(delay_secs));
                let status = if will_retry { "retrying" } else { "failed" };
                let record = PendingWebhookRecord {
                    webhook_id: id,
                    delivery_id,
                    event: event_name,
                    attempt,
                    status,
                    http_status: failure.status_code,
                    duration_ms: failure.duration_ms,
                    error_summary: error_summary.clone(),
                    response_excerpt: failure.response_excerpt,
                    next_retry_at,
                    webhook_error: Some(error_summary.clone()),
                };
                if will_retry {
                    WebhookRunOutcome::Retryable {
                        error: error_summary,
                        delay_secs,
                        record: Some(record),
                    }
                } else {
                    WebhookRunOutcome::Terminal {
                        error: error_summary,
                        record: Some(record),
                    }
                }
            }
        }
    }
}

async fn record_webhook_result_on(
    tx: &mut crate::db::DbConn,
    repo: &Repository,
    pending: &PendingWebhookRecord,
) -> sqlx::Result<()> {
    let table = repo.table("webhooks");
    let exists: Option<u32> = crate::db::query_scalar(AssertSqlSafe(format!(
        "SELECT id FROM {table} WHERE id=? FOR UPDATE"
    )))
    .bind(pending.webhook_id)
    .fetch_optional(&mut *tx)
    .await?;
    if exists.is_none() {
        return Ok(());
    }
    if let Some(error) = pending.webhook_error.as_deref() {
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET last_called_at=CURRENT_TIMESTAMP,last_errored_at=CURRENT_TIMESTAMP,last_error=? WHERE id=?"
        )))
        .bind(error)
        .bind(pending.webhook_id)
        .execute(&mut *tx)
        .await?;
    } else {
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {table} SET last_called_at=CURRENT_TIMESTAMP WHERE id=?"
        )))
        .bind(pending.webhook_id)
        .execute(&mut *tx)
        .await?;
    }
    WebhookRepo::new(repo)
        .record_delivery_attempt_on(
            tx,
            NewWebhookDelivery {
                webhook_id: pending.webhook_id,
                delivery_id: &pending.delivery_id,
                event: &pending.event,
                attempt: pending.attempt,
                status: pending.status,
                http_status: pending.http_status,
                duration_ms: pending.duration_ms,
                error_summary: &pending.error_summary,
                response_excerpt: pending.response_excerpt.as_deref(),
                next_retry_at: pending.next_retry_at,
            },
        )
        .await?;
    Ok(())
}

fn is_retryable_webhook_error(error: &SsrError) -> bool {
    match error {
        SsrError::Dns | SsrError::Request | SsrError::Timeout => true,
        SsrError::Status(code) => *code == 408 || *code == 429 || (500..=599).contains(code),
        SsrError::Url | SsrError::Pattern | SsrError::Address | SsrError::Redirect | SsrError::TooLarge => {
            false
        }
    }
}

fn webhook_retry_delay_secs(attempt: u16, retry_after_secs: Option<u64>) -> i64 {
    if let Some(seconds) = retry_after_secs {
        return i64::try_from(seconds.clamp(1, 300)).unwrap_or(300);
    }
    let shift = u32::from(attempt.saturating_sub(1).min(5));
    let base = 5u64.saturating_mul(1u64 << shift);
    let jitter_span = (base / 4).max(1);
    let jitter = rand::random::<u64>() % (jitter_span + 1);
    i64::try_from(base.saturating_add(jitter).min(300)).unwrap_or(300)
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
