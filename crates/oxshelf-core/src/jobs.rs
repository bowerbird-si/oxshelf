//! JSON jobs stored in the existing BookStack database queue tables.

use crate::{repository::Repository, ssr::SsrUrlValidator};
use oxshelf_mail::{EmailMessage, MailTransport};
use serde::{Deserialize, Serialize};
use sqlx::AssertSqlSafe;

const QUEUE: &str = "oxshelf";
const MAX_ATTEMPTS: u8 = 3;
// The longest outbound request is 600 seconds. A dead worker leaves a longer lease.
const LEASE_SECONDS: u32 = 1200;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Job {
    Webhook { id: u32, body: serde_json::Value },
    Mail { message: Box<EmailMessage> },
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
        self.enqueue(Job::Webhook { id, body }).await
    }

    /// Enqueues an assembled email without storing any transport credentials.
    pub async fn enqueue_mail(&self, message: EmailMessage) -> sqlx::Result<u64> {
        self.enqueue(Job::Mail {
            message: Box::new(message),
        })
        .await
    }

    async fn enqueue(&self, job: Job) -> sqlx::Result<u64> {
        let table = self.0.prefix.table("jobs");
        let payload = serde_json::to_string(&job).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        Ok(sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table} (queue,payload,attempts,available_at,created_at) VALUES (?,?,0,UNIX_TIMESTAMP(),UNIX_TIMESTAMP())"
        )))
        .bind(QUEUE).bind(payload).execute(&self.0.pool).await?.last_insert_id())
    }
}

/// Executes one job at a time and makes each reservation visible before delivery.
pub struct JobWorker<'a> {
    repo: &'a Repository,
    validator: &'a SsrUrlValidator,
    mail: &'a dyn MailTransport,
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
        }
    }

    /// Runs at most one available job. A failed delivery is retried with backoff.
    pub async fn run_next(&self) -> sqlx::Result<bool> {
        let jobs = self.repo.prefix.table("jobs");
        let mut tx = self.repo.pool.begin().await?;
        let row: Option<(u64, String, u8)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id,payload,attempts FROM {jobs} WHERE queue=? AND reserved_at IS NULL AND available_at<=UNIX_TIMESTAMP() ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED"
        ))).bind(QUEUE).fetch_optional(&mut *tx).await?;
        let row = if row.is_some() {
            row
        } else {
            sqlx::query_as(AssertSqlSafe(format!(
                "SELECT id,payload,attempts FROM {jobs} WHERE queue=? AND reserved_at<UNIX_TIMESTAMP()-? ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED"
            ))).bind(QUEUE).bind(LEASE_SECONDS).fetch_optional(&mut *tx).await?
        };
        let Some((id, payload, prior)) = row else {
            return Ok(false);
        };
        let attempts = prior.saturating_add(1);
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE {jobs} SET reserved_at=UNIX_TIMESTAMP(),attempts=? WHERE id=?"
        )))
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
                Ok(Job::Webhook { id, body }) => (
                    DispatchWebhookJob { id, body }
                        .run(self.repo, self.validator)
                        .await,
                    false,
                ),
                Ok(Job::Mail { message }) => {
                    let sent =
                        tokio::time::timeout(std::time::Duration::from_secs(60), self.mail.send(*message))
                            .await;
                    (
                        match sent {
                            Ok(Ok(())) => Ok(()),
                            _ => Err("Notification mail delivery failed".to_owned()),
                        },
                        false,
                    )
                }
                Err(_) => (Err("Malformed OxShelf queue payload".into()), true),
            }
        };

        let mut tx = self.repo.pool.begin().await?;
        let owner: Option<u8> = sqlx::query_scalar(AssertSqlSafe(format!(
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
                sqlx::query(AssertSqlSafe(format!(
                    "UPDATE {jobs} SET reserved_at=NULL,available_at=UNIX_TIMESTAMP()+? WHERE id=?"
                )))
                .bind(u32::from(attempts) * 5)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            result => {
                if let Err(error) = result {
                    let failed = self.repo.prefix.table("failed_jobs");
                    sqlx::query(AssertSqlSafe(format!(
                        "INSERT INTO {failed} (uuid,connection,queue,payload,exception) VALUES (UUID(),'database',?,?,?)"
                    ))).bind(QUEUE).bind(payload).bind(error).execute(&mut *tx).await?;
                }
                sqlx::query(AssertSqlSafe(format!("DELETE FROM {jobs} WHERE id=?")))
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(true)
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
        let table = repo.prefix.table("webhooks");
        let storage = |_| "Webhook delivery bookkeeping failed".to_owned();
        let row: Option<(String, u32)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT endpoint,timeout FROM {table} WHERE id=? AND active=1"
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
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE {table} SET last_called_at=NOW(),last_errored_at=NOW(),last_error=? WHERE id=?"
            )))
            .bind(error)
            .bind(id)
            .execute(&repo.pool)
            .await
            .map_err(storage)?;
        } else {
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE {table} SET last_called_at=NOW() WHERE id=?"
            )))
            .bind(id)
            .execute(&repo.pool)
            .await
            .map_err(storage)?;
        }
        outcome
    }
}
