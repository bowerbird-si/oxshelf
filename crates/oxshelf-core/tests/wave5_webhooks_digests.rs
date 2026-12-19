//! Wave 5 integration tests: signed webhooks (HMAC-SHA256, secret rotation, APP_KEY AAD binding,
//! no cross-origin redirects, retry/backoff/Retry-After, crash-after-send dedup, opt-in sanitized
//! response excerpts, bounded 100-row retention), watch digests (hourly/daily batching with
//! send-time permission/ancestor/ignore re-verification), and Wave 4 -> Wave 5 `migrate-db` cutover.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[path = "common/multi_engine.rs"]
mod multi_engine;
use futures_util::FutureExt;
use multi_engine::{Namespace, close};
use oxshelf_core::{
    activity::{ActivityDispatcher, ActivityEvent, DispatchFuture},
    collaboration::{WatchLevel, Watches},
    config::{AppKey, OxShelfConfig},
    db::{
        DbKind, DbPool, Sql,
        cutover::{Mode, cutover},
    },
    entities::ContainerInput,
    jobs::{JobQueue, JobWorker},
    notifications::{DigestCadence, NotificationManager, digest_cadence},
    permissions::{EntityPermissionRule, Permission, PermissionsUpdater},
    references::CrossLinkParser,
    repository::Repository,
    revisions::PageInput,
    roles::RoleInput,
    schema::{self, TablePrefix},
    search::SearchIndex,
    settings::SettingsRepo,
    ssr::SsrUrlValidator,
    users::UserInput,
    webhooks::{
        DELIVERY_HEADER, MAX_DELIVERIES_PER_WEBHOOK, SIGNATURE_HEADER, WebhookFormatter, WebhookInput,
        WebhookRepo, verify_webhook_signature,
    },
};
use oxshelf_mail::{ArrayTransport, EmailMessage, MailConfig, MailError, MailTransport, SendFuture};
use serde_json::json;
use sqlx::AssertSqlSafe;
use std::panic::{AssertUnwindSafe, resume_unwind};
use time::OffsetDateTime;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Debug)]
struct CapturedRequest {
    _method: String,
    _path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl CapturedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

struct MockHttpServer {
    port: u16,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

type MockResponse = (u16, Vec<(String, String)>, String);

impl MockHttpServer {
    async fn start(responses: Vec<MockResponse>) -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let captured_task = Arc::clone(&captured);
        let plan = Arc::new(Mutex::new(responses));
        let idx = Arc::new(AtomicUsize::new(0));
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let captured_inner = Arc::clone(&captured_task);
                let plan_inner = Arc::clone(&plan);
                let idx_inner = Arc::clone(&idx);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let Ok(n) = stream.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = head.split("\r\n");
                    let first = lines.next().unwrap_or_default();
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_owned();
                    let path = parts.next().unwrap_or_default().to_owned();
                    let mut headers = Vec::new();
                    let mut content_len = 0usize;
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            let key = k.trim().to_owned();
                            let val = v.trim().to_owned();
                            if key.eq_ignore_ascii_case("content-length") {
                                content_len = val.parse().unwrap_or(0);
                            }
                            headers.push((key, val));
                        }
                    }
                    while buf.len().saturating_sub(header_end) < content_len {
                        let Ok(n) = stream.read(&mut tmp).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = buf[header_end..header_end + content_len.min(buf.len() - header_end)].to_vec();
                    captured_inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(CapturedRequest {
                            _method: method,
                            _path: path,
                            headers,
                            body,
                        });
                    let step = idx_inner.fetch_add(1, Ordering::SeqCst);
                    let (status, extra_headers, resp_body) = {
                        let guard = plan_inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard
                            .get(step)
                            .or_else(|| guard.last())
                            .cloned()
                            .unwrap_or_else(|| (200, Vec::new(), "ok".to_owned()))
                    };
                    let mut raw = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                        resp_body.len()
                    );
                    for (k, v) in extra_headers {
                        raw.push_str(&format!("{k}: {v}\r\n"));
                    }
                    raw.push_str("\r\n");
                    raw.push_str(&resp_body);
                    let _ = stream.write_all(raw.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Ok(Self {
            port,
            captured,
            handle,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn requests(&self) -> Vec<CapturedRequest> {
        self.captured.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

struct FailingMail;

impl MailTransport for FailingMail {
    fn send(&self, _message: EmailMessage) -> SendFuture<'_> {
        Box::pin(async move { Err(MailError::Delivery) })
    }
}

struct DigestTestDispatcher {
    config: Arc<OxShelfConfig>,
    mail: Arc<MailConfig>,
}

impl ActivityDispatcher for DigestTestDispatcher {
    fn enqueue<'a>(
        &'a self,
        repo: &'a Repository,
        db: &'a mut oxshelf_core::db::DbConn,
        event: &'a ActivityEvent,
    ) -> DispatchFuture<'a> {
        Box::pin(async move {
            WebhookFormatter::new(repo, &self.config)
                .enqueue_on(db, event, "updated")
                .await?;
            NotificationManager::new(repo, &self.config, &self.mail)
                .enqueue_on(db, event)
                .await?;
            Ok(())
        })
    }
}

fn test_app_key() -> AppKey {
    AppKey::from_bytes(*b"oxshelf-wave5-test-app-key-32byt")
}

fn page_input<'a>(name: &'a str, html: &'a str) -> PageInput<'a> {
    PageInput {
        name: Some(name),
        html: Some(html),
        ..Default::default()
    }
}

async fn run_signed_webhook_suite(pool: DbPool, prefix: TablePrefix) -> TestResult {
    let repo = Repository::new(pool.clone(), prefix.clone());
    let admin = repo.user_context(1).await?;
    let key = test_app_key();
    let webhooks = WebhookRepo::new(&repo);
    let queue = JobQueue::new(&repo);
    let mail = ArrayTransport::default();
    let validator = SsrUrlValidator::new("http://127.0.0.1:*", true);

    let receiver =
        MockHttpServer::start(vec![(200, Vec::new(), "accepted\r\nsecret-response".into())]).await?;
    let endpoint = receiver.url("/events");

    let webhook_id = webhooks
        .save(
            &admin,
            None,
            WebhookInput {
                name: "Signed Hook",
                endpoint: &endpoint,
                events: &["page_update"],
                active: true,
                timeout: 10,
            },
        )
        .await?;

    // 1. Generate secret -> sign exact transmitted bytes + stable delivery header.
    let secret1 = webhooks.generate_secret(&admin, webhook_id, &key).await?;
    assert!(secret1.starts_with("oxwhsec_"));
    let state = webhooks.signing_state(&admin, webhook_id).await?;
    assert!(state.has_secret);
    assert!(!state.rotation_active);
    assert!(!state.store_response_excerpt);
    assert_eq!(state.max_attempts, 5);

    queue
        .enqueue_webhook(
            webhook_id,
            json!({"event": "page_update", "text": "Initial signed delivery", "seq": 1}),
        )
        .await?;
    let worker = JobWorker::new(&repo, &validator, &mail).with_app_key(Some(&key));
    assert_eq!(worker.drain(4).await?, 1);

    let reqs = receiver.requests();
    assert_eq!(reqs.len(), 1);
    let sig1 = reqs[0]
        .header(SIGNATURE_HEADER)
        .ok_or("missing X-OxShelf-Signature")?;
    let deliv1 = reqs[0]
        .header(DELIVERY_HEADER)
        .ok_or("missing X-OxShelf-Delivery")?;
    assert!(!deliv1.is_empty());
    let now = OffsetDateTime::now_utc().unix_timestamp();
    assert!(
        verify_webhook_signature(sig1, &reqs[0].body, &secret1, now, 300),
        "signature must verify against exact transmitted HTTP body bytes"
    );
    assert!(
        !verify_webhook_signature(sig1, br#"{"tampered":true}"#, &secret1, now, 300),
        "tampered body must fail verification"
    );
    assert!(
        !verify_webhook_signature(sig1, &reqs[0].body, &secret1, now + 600, 300),
        "expired replay window must fail verification"
    );

    // Default omits response excerpts even though receiver returned body text.
    let logs = webhooks.list_deliveries(&admin, webhook_id, None, 20).await?;
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].delivery_id, deliv1);
    assert_eq!(logs[0].status, "succeeded");
    assert_eq!(logs[0].http_status, Some(200));
    assert_eq!(logs[0].response_excerpt, None);

    // 2. Rotate secret -> emits dual v1= signatures verifiable with BOTH old and new secrets.
    let secret2 = webhooks.rotate_secret(&admin, webhook_id, &key, 24).await?;
    assert_ne!(secret1.as_str(), secret2.as_str());
    let rotating = webhooks.signing_state(&admin, webhook_id).await?;
    assert!(rotating.has_secret);
    assert!(rotating.has_previous_secret);
    assert!(rotating.rotation_active);

    queue
        .enqueue_webhook(
            webhook_id,
            json!({"event": "page_update", "text": "Rotation overlap delivery", "seq": 2}),
        )
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    let reqs = receiver.requests();
    assert_eq!(reqs.len(), 2);
    let sig2 = reqs[1]
        .header(SIGNATURE_HEADER)
        .ok_or("missing rotation signature")?;
    assert_eq!(
        sig2.matches(",v1=").count(),
        2,
        "rotation delivery must emit two v1= signatures: {sig2}"
    );
    assert!(verify_webhook_signature(sig2, &reqs[1].body, &secret2, now, 300));
    assert!(verify_webhook_signature(sig2, &reqs[1].body, &secret1, now, 300));

    // 3. Finalize rotation -> only new secret verifies.
    webhooks.finalize_rotation(&admin, webhook_id).await?;
    queue
        .enqueue_webhook(webhook_id, json!({"event": "page_update", "seq": 3}))
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    let reqs = receiver.requests();
    assert_eq!(reqs.len(), 3);
    let sig3 = reqs[2].header(SIGNATURE_HEADER).ok_or("missing finalized sig")?;
    assert_eq!(sig3.matches(",v1=").count(), 1);
    assert!(verify_webhook_signature(sig3, &reqs[2].body, &secret2, now, 300));
    assert!(!verify_webhook_signature(sig3, &reqs[2].body, &secret1, now, 300));

    // 4. Missing APP_KEY must fail closed (never silently downgrade to unsigned delivery!).
    queue
        .enqueue_webhook(webhook_id, json!({"event": "page_update", "seq": 4}))
        .await?;
    let keyless_worker = JobWorker::new(&repo, &validator, &mail);
    assert_eq!(keyless_worker.drain(4).await?, 1);
    assert_eq!(
        receiver.requests().len(),
        3,
        "missing APP_KEY must NOT send an unsigned delivery when a secret is configured"
    );
    let failed_logs = webhooks
        .list_deliveries(&admin, webhook_id, Some("failed"), 10)
        .await?;
    assert_eq!(failed_logs.len(), 1);
    assert!(failed_logs[0].error_summary.contains("APP_KEY"));

    // 5. Cross-webhook ciphertext swap fails AEAD AAD check and fails closed.
    let webhook_b = webhooks
        .save(
            &admin,
            None,
            WebhookInput {
                name: "Swapped Hook",
                endpoint: &endpoint,
                events: &["page_update"],
                active: true,
                timeout: 10,
            },
        )
        .await?;
    let secrets_tbl = prefix.quoted_table(pool.kind(), "oxshelf_webhook_secrets");
    let ct_a: String = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
        "SELECT secret_ciphertext FROM {secrets_tbl} WHERE webhook_id=?"
    )))
    .bind(webhook_id)
    .fetch_one(&pool)
    .await?;
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "INSERT INTO {secrets_tbl} (webhook_id,secret_ciphertext,store_response_excerpt,max_attempts,created_at,updated_at) VALUES (?,?,FALSE,5,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
    )))
    .bind(webhook_b)
    .bind(&ct_a)
    .execute(&pool)
    .await?;
    queue
        .enqueue_webhook(webhook_b, json!({"event": "page_update", "seq": 5}))
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    assert_eq!(
        receiver.requests().len(),
        3,
        "swapped ciphertext with wrong webhook_id AAD must fail closed"
    );

    // 6. Revoke secret -> returns to unsigned legacy delivery mode.
    webhooks.revoke_secret(&admin, webhook_id).await?;
    queue
        .enqueue_webhook(webhook_id, json!({"event": "page_update", "seq": 6}))
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    let reqs = receiver.requests();
    assert_eq!(reqs.len(), 4);
    assert!(reqs[3].header(SIGNATURE_HEADER).is_none());

    // 7. Signed webhook blocks cross-origin 307 redirect without contacting target origin!
    let target_origin = MockHttpServer::start(vec![(200, Vec::new(), "stolen".into())]).await?;
    let redirect_origin = MockHttpServer::start(vec![
        (
            307,
            vec![("Location".into(), target_origin.url("/steal"))],
            String::new(),
        ),
        (
            302,
            vec![("Location".into(), "/same-origin-get".into())],
            String::new(),
        ),
    ])
    .await?;
    let redirect_hook = webhooks
        .save(
            &admin,
            None,
            WebhookInput {
                name: "Redirect Guard Hook",
                endpoint: &redirect_origin.url("/entry"),
                events: &["page_update"],
                active: true,
                timeout: 10,
            },
        )
        .await?;
    let _ = webhooks.generate_secret(&admin, redirect_hook, &key).await?;
    queue
        .enqueue_webhook(redirect_hook, json!({"event": "page_update", "seq": 7}))
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    assert_eq!(
        target_origin.requests().len(),
        0,
        "signed webhook MUST NOT follow cross-origin 307 redirect or leak X-OxShelf-Signature"
    );
    let redir_logs = webhooks
        .list_deliveries(&admin, redirect_hook, Some("failed"), 10)
        .await?;
    assert_eq!(redir_logs.len(), 1);
    // Non-retryable redirect error fails terminally on attempt 1 (no pending job left).
    let jobs_tbl = prefix.quoted_table(pool.kind(), "jobs");
    let remaining_jobs: i64 =
        oxshelf_core::db::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {jobs_tbl}")))
            .fetch_one(&pool)
            .await?;
    assert_eq!(remaining_jobs, 0, "redirect rejection must be terminal");

    // 8. Retryable 429 (with Retry-After: 1) retries with SAME delivery_id & succeeds;
    //    opt-in sanitized excerpt stores <=512 chars without control characters;
    //    terminal 404 does NOT retry; 503 exhausts max_attempts = 2.
    let retry_server = MockHttpServer::start(vec![
        (
            429,
            vec![("Retry-After".into(), "1".into())],
            "rate\r\nlimited\x00body".into(),
        ),
        (200, Vec::new(), "recovered\tok".into()),
        (404, Vec::new(), "not-found".into()),
        (503, vec![("Retry-After".into(), "1".into())], "down-1".into()),
        (503, vec![("Retry-After".into(), "1".into())], "down-2".into()),
    ])
    .await?;
    let retry_hook = webhooks
        .save(
            &admin,
            None,
            WebhookInput {
                name: "Retry Hook",
                endpoint: &retry_server.url("/hook"),
                events: &["page_update"],
                active: true,
                timeout: 10,
            },
        )
        .await?;
    webhooks
        .update_delivery_options(&admin, retry_hook, true, 2)
        .await?;
    queue
        .enqueue_webhook(
            retry_hook,
            json!({"event": "page_update", "kind": "429_then_200"}),
        )
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    let after_429 = webhooks.list_deliveries(&admin, retry_hook, None, 10).await?;
    assert_eq!(after_429.len(), 1);
    assert_eq!(after_429[0].status, "retrying");
    assert_eq!(after_429[0].http_status, Some(429));
    assert!(after_429[0].next_retry_at.is_some());
    assert_eq!(
        after_429[0].response_excerpt.as_deref(),
        Some("rate limited body"),
        "opt-in response excerpt must sanitize control chars"
    );

    // Wait for Retry-After: 1 and drain attempt 2 -> succeeds with same X-OxShelf-Delivery!
    tokio::time::sleep(Duration::from_millis(1150)).await;
    assert_eq!(worker.drain(4).await?, 1);
    let r_reqs = retry_server.requests();
    assert_eq!(r_reqs.len(), 2);
    assert_eq!(
        r_reqs[0].header(DELIVERY_HEADER),
        r_reqs[1].header(DELIVERY_HEADER),
        "retries must carry identical X-OxShelf-Delivery header"
    );
    let after_200 = webhooks.list_deliveries(&admin, retry_hook, None, 10).await?;
    assert_eq!(after_200.len(), 2);
    assert_eq!(after_200[0].status, "succeeded");
    assert_eq!(after_200[0].attempt, 2);

    // 404 is terminal (no retry).
    queue
        .enqueue_webhook(
            retry_hook,
            json!({"event": "page_update", "kind": "terminal_404"}),
        )
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    let remaining_jobs: i64 =
        oxshelf_core::db::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {jobs_tbl}")))
            .fetch_one(&pool)
            .await?;
    assert_eq!(remaining_jobs, 0, "HTTP 404 must not schedule a retry");

    // 503 exhausts max_attempts = 2 -> attempt 1 retrying, attempt 2 failed.
    queue
        .enqueue_webhook(retry_hook, json!({"event": "page_update", "kind": "exhaust_503"}))
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    tokio::time::sleep(Duration::from_millis(1150)).await;
    assert_eq!(worker.drain(4).await?, 1);
    let remaining_jobs: i64 =
        oxshelf_core::db::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {jobs_tbl}")))
            .fetch_one(&pool)
            .await?;
    assert_eq!(remaining_jobs, 0, "exhausted 503 must move to failed_jobs");

    // 9. Bounded 100-row retention + crash-after-send dedup on (webhook_id, delivery_id, attempt).
    let deliveries_tbl = prefix.quoted_table(pool.kind(), "oxshelf_webhook_deliveries");
    for i in 0..105u32 {
        let did = format!("01JBOUNDED{i:016}");
        oxshelf_core::db::query(AssertSqlSafe(format!(
            "INSERT INTO {deliveries_tbl} (webhook_id,delivery_id,event,attempt,status,http_status,duration_ms,error_summary,created_at) VALUES (?,?,?,1,'succeeded',200,5,'',CURRENT_TIMESTAMP)"
        )))
        .bind(webhook_id)
        .bind(&did)
        .bind("page_update")
        .execute(&pool)
        .await?;
    }
    // Trigger one real delivery so bounded pruning enforces MAX_DELIVERIES_PER_WEBHOOK (100).
    queue
        .enqueue_webhook(webhook_id, json!({"event": "page_update", "seq": 999}))
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    let total_rows: i64 = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {deliveries_tbl} WHERE webhook_id=?"
    )))
    .bind(webhook_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        total_rows,
        i64::from(MAX_DELIVERIES_PER_WEBHOOK),
        "delivery history must prune to newest 100 rows per webhook"
    );

    // 10. Blocking #1 regression: empty non-NULL secret_ciphertext must fail closed (never send unsigned).
    let before_empty_ct = receiver.requests().len();
    let empty_ct_hook = webhooks
        .save(
            &admin,
            None,
            WebhookInput {
                name: "Empty Ciphertext Hook",
                endpoint: &receiver.url("/empty-ct"),
                events: &["page_update"],
                active: true,
                timeout: 10,
            },
        )
        .await?;
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "INSERT INTO {secrets_tbl} (webhook_id,secret_ciphertext,previous_secret_ciphertext,rotation_expires_at,store_response_excerpt,max_attempts,created_at,updated_at) VALUES (?,'',NULL,NULL,FALSE,5,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
    )))
    .bind(empty_ct_hook)
    .execute(&pool)
    .await?;
    queue
        .enqueue_webhook(empty_ct_hook, json!({"event": "page_update", "case": "empty_ct"}))
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    assert_eq!(
        receiver.requests().len(),
        before_empty_ct,
        "empty non-NULL secret_ciphertext must fail closed without sending an unsigned HTTP request"
    );
    let empty_ct_rows = webhooks.list_deliveries(&admin, empty_ct_hook, None, 5).await?;
    assert_eq!(empty_ct_rows.len(), 1);
    assert_eq!(empty_ct_rows[0].status, "failed");

    // 10b. Malformed non-NULL previous_secret_ciphertext must ALSO fail closed even when
    //      rotation_expires_at is NULL / expired.
    let before_bad_prev = receiver.requests().len();
    let bad_prev_hook = webhooks
        .save(
            &admin,
            None,
            WebhookInput {
                name: "Malformed Previous Ciphertext Hook",
                endpoint: &receiver.url("/bad-prev"),
                events: &["page_update"],
                active: true,
                timeout: 10,
            },
        )
        .await?;
    let _valid_primary = webhooks.generate_secret(&admin, bad_prev_hook, &key).await?;
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "UPDATE {secrets_tbl} SET previous_secret_ciphertext='corrupt-envelope',rotation_expires_at=NULL WHERE webhook_id=?"
    )))
    .bind(bad_prev_hook)
    .execute(&pool)
    .await?;
    queue
        .enqueue_webhook(bad_prev_hook, json!({"event": "page_update", "case": "bad_prev"}))
        .await?;
    assert_eq!(worker.drain(4).await?, 1);
    assert_eq!(
        receiver.requests().len(),
        before_bad_prev,
        "malformed previous_secret_ciphertext must fail closed even with expired/NULL overlap"
    );
    let bad_prev_rows = webhooks.list_deliveries(&admin, bad_prev_hook, None, 5).await?;
    assert_eq!(bad_prev_rows.len(), 1);
    assert_eq!(bad_prev_rows[0].status, "failed");

    // 11. Blocking #2 regression: recovered job whose delivery_id already succeeded skips duplicate POST.
    let before_dedup = receiver.requests().len();
    let pre_did = "01JPRESUCCEEDEDDELIVERY00001";
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "INSERT INTO {deliveries_tbl} (webhook_id,delivery_id,event,attempt,status,http_status,duration_ms,error_summary,created_at) VALUES (?,?,?,1,'succeeded',200,7,'',CURRENT_TIMESTAMP)"
    )))
    .bind(webhook_id)
    .bind(pre_did)
    .bind("page_update")
    .execute(&pool)
    .await?;
    let payload_json = json!({
        "kind": "webhook",
        "id": webhook_id,
        "body": {"event": "page_update", "dedup": true},
        "delivery_id": pre_did,
        "event": "page_update",
        "max_attempts": 5
    })
    .to_string();
    let now_ts = OffsetDateTime::now_utc().unix_timestamp();
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "INSERT INTO {jobs_tbl} (queue,payload,attempts,reserved_at,available_at,created_at) VALUES ('oxshelf',?,1,NULL,?,?)"
    )))
    .bind(&payload_json)
    .bind(now_ts - 1)
    .bind(now_ts - 1)
    .execute(&pool)
    .await?;
    assert_eq!(worker.drain(4).await?, 1);
    assert_eq!(
        receiver.requests().len(),
        before_dedup,
        "recovered job with already-succeeded delivery_id must skip sending another POST"
    );
    let jobs_after_dedup: i64 =
        oxshelf_core::db::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {jobs_tbl}")))
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        jobs_after_dedup, 0,
        "skipped duplicate job must be acknowledged/deleted"
    );

    // 12. Blocking #4 regression: revoking SettingsManage invalidates stale UserContext on list_deliveries and signing_state.
    let temp_admin_role = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Revocable Webhook Manager",
                description: "Temporarily holds settings-manage",
                external_auth_id: "",
                mfa_enforced: false,
                permissions: &[Permission::SettingsManage],
            },
        )
        .await?;
    let temp_admin_user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "jane.revoked.wh@example.test",
                password: Some("fixture-only-pass-12345"),
                role_ids: &[temp_admin_role.id],
            },
        )
        .await?;
    let stale_manager = repo.user_context(temp_admin_user.id).await?;
    assert!(
        webhooks
            .list_deliveries(&stale_manager, webhook_id, None, 5)
            .await
            .is_ok()
    );
    repo.update_role(
        &admin,
        temp_admin_role.id,
        &RoleInput {
            name: "Revocable Webhook Manager",
            description: "SettingsManage revoked",
            external_auth_id: "",
            mfa_enforced: false,
            permissions: &[],
        },
    )
    .await?;
    assert!(matches!(
        webhooks
            .list_deliveries(&stale_manager, webhook_id, None, 5)
            .await,
        Err(oxshelf_core::DomainError::Forbidden)
    ));
    assert!(matches!(
        webhooks.signing_state(&stale_manager, webhook_id).await,
        Err(oxshelf_core::DomainError::Forbidden)
    ));

    // 13. Blocking #6 regression: stalled body after 200 or 400 headers must preserve received HTTP status.
    let stall_listener = TcpListener::bind("127.0.0.1:0").await?;
    let stall_addr = stall_listener.local_addr()?;
    let stall_task = tokio::spawn(async move {
        for status_line in ["200 OK", "400 Bad Request"] {
            let Ok((mut stream, _)) = stall_listener.accept().await else {
                break;
            };
            let line = status_line.to_owned();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let partial = format!(
                    "HTTP/1.1 {line}\r\nContent-Length: 4096\r\nContent-Type: text/plain\r\n\r\npartial-excerpt"
                );
                let _ = stream.write_all(partial.as_bytes()).await;
                let _ = stream.flush().await;
                tokio::time::sleep(Duration::from_secs(10)).await;
            });
        }
    });
    let stall_url = format!("http://127.0.0.1:{}/stall", stall_addr.port());
    let ok_stall = validator
        .post_json_webhook(&stall_url, br#"{"a":1}"#.to_vec(), &[], 1, false, true)
        .await
        .map_err(|e| e.error)?;
    assert_eq!(ok_stall.status_code, 200);
    assert_eq!(ok_stall.response_excerpt.as_deref(), Some("partial-excerpt"));
    let Err(err_stall) = validator
        .post_json_webhook(&stall_url, br#"{"a":2}"#.to_vec(), &[], 1, false, true)
        .await
    else {
        return Err("HTTP 400 with stalled body must stay Status(400), not Ok".into());
    };
    assert_eq!(err_stall.status_code, Some(400));
    assert!(matches!(
        err_stall.error,
        oxshelf_core::ssr::SsrError::Status(400)
    ));
    assert_eq!(err_stall.response_excerpt.as_deref(), Some("partial-excerpt"));
    stall_task.abort();

    Ok(())
}

async fn run_watch_digest_suite(pool: DbPool, prefix: TablePrefix) -> TestResult {
    let config = Arc::new(OxShelfConfig::from_pairs([
        ("APP_URL", "https://wiki.example.test"),
        ("MAIL_DRIVER", "array"),
        ("MAIL_FROM", "noreply@wiki.example.test"),
    ])?);
    let mail_cfg = Arc::new(MailConfig::from_env(|key| config.get(key))?);
    let dispatcher = DigestTestDispatcher {
        config: Arc::clone(&config),
        mail: Arc::clone(&mail_cfg),
    };
    let repo = Repository::new(pool.clone(), prefix.clone())
        .with_activity_dispatcher(dispatcher)
        .with_domain_hook(SearchIndex);
    let admin = repo.user_context(1).await?;

    // Create a member role with View + ReceiveNotifications.
    let role = repo
        .create_role(
            &admin,
            &RoleInput {
                name: "Digest Reader",
                description: "Reads books and receives digests",
                external_auth_id: "",
                mfa_enforced: false,
                permissions: &[
                    Permission::BookViewAll,
                    Permission::ChapterViewAll,
                    Permission::PageViewAll,
                    Permission::ReceiveNotifications,
                ],
            },
        )
        .await?;
    let reader_user = repo
        .create_user(
            &admin,
            &UserInput {
                name: "Jane Van Placeholder",
                email: "jane.digest@example.test",
                password: Some("fixture-only-pass-12345"),
                role_ids: &[role.id],
            },
        )
        .await?;
    let reader_id = reader_user.id;
    let reader = repo.user_context(reader_id).await?;

    // Configure reader for Hourly watch digests.
    SettingsRepo::new(&repo)
        .update_digest_cadence(&reader, DigestCadence::Hourly)
        .await?;
    assert_eq!(digest_cadence(&repo, reader_id).await?, DigestCadence::Hourly);

    let book1 = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Allowed Book",
                ..Default::default()
            },
        )
        .await?;
    let book2 = repo
        .create_book(
            &admin,
            &ContainerInput {
                name: "Revoked Book",
                ..Default::default()
            },
        )
        .await?;

    let watches = Watches::new(&repo);
    watches
        .set(&reader, book1.entity.key, WatchLevel::Comments)
        .await?;
    watches
        .set(&reader, book2.entity.key, WatchLevel::Comments)
        .await?;

    // Create 4 pages:
    // 1. kept_page in book1 (remains visible & watched)
    // 2. ignored_page in book1 (user later sets explicit ignore level=0)
    // 3. parent_page -> child_subpage in book1 (parent_page access revoked before flush)
    // 4. revoked_book_page in book2 (book2 access revoked before flush)
    let kept_page = repo
        .create_page(
            &admin,
            book1.entity.key.id,
            None,
            &page_input("Kept Digest Page", "<p>Visible update</p>"),
        )
        .await?;
    let ignored_page = repo
        .create_page(
            &admin,
            book1.entity.key.id,
            None,
            &page_input("Ignored Secret Page", "<p>Muted update</p>"),
        )
        .await?;
    let parent_page = repo
        .create_page(
            &admin,
            book1.entity.key.id,
            None,
            &page_input("Restricted Parent Page", "<p>Parent</p>"),
        )
        .await?;
    let child_subpage = repo
        .create_page(
            &admin,
            book1.entity.key.id,
            None,
            &page_input("Nested Child Under Revoked Parent", "<p>Nested secret</p>"),
        )
        .await?;
    repo.move_page_under(&admin, child_subpage.entity.key.id, parent_page.entity.key.id)
        .await?;
    let revoked_book_page = repo
        .create_page(
            &admin,
            book2.entity.key.id,
            None,
            &page_input("Revoked Book Confidential Page", "<p>Revoked book secret</p>"),
        )
        .await?;

    // Zero immediate notification jobs should exist in `jobs` because reader is on Hourly cadence.
    let jobs_tbl = prefix.quoted_table(pool.kind(), "jobs");
    let immediate_jobs: i64 =
        oxshelf_core::db::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {jobs_tbl}")))
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        immediate_jobs, 0,
        "hourly digest user must not receive immediate email jobs"
    );

    // Revoke access / set ignore BEFORE digest flush:
    // 1. Ignore `ignored_page`.
    watches
        .set(&reader, ignored_page.entity.key, WatchLevel::Ignore)
        .await?;
    // 2. Revoke view on `book2` for `role.id`.
    let perms = PermissionsUpdater::new(&repo);
    perms
        .update_entity_permissions(
            &admin,
            book2.entity.key,
            &[EntityPermissionRule {
                role_id: role.id,
                view: false,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;
    // 3. Revoke view on `parent_page` for `role.id` (child_subpage inherits ancestor restriction!).
    perms
        .update_entity_permissions(
            &admin,
            parent_page.entity.key,
            &[EntityPermissionRule {
                role_id: role.id,
                view: false,
                create: false,
                update: false,
                delete: false,
            }],
            None,
        )
        .await?;

    let manager = NotificationManager::new(&repo, &config, &mail_cfg);
    let tr = |_locale: &str, key: &str| key.to_owned();

    // First flush with failing transport must release claimed kept rows for retry.
    let fail_summary = manager
        .flush_digests(DigestCadence::Hourly, &tr, &FailingMail)
        .await?;
    assert_eq!(fail_summary.emails_sent, 0);
    assert_eq!(fail_summary.delivery_failures, 1);
    assert!(
        fail_summary.items_dropped >= 4,
        "revoked book, revoked parent, child under revoked parent, and ignored page must be dropped: {fail_summary:?}"
    );

    // Retry with working transport -> sends ONE clean digest with ONLY kept_page!
    let mail = ArrayTransport::default();
    let ok_summary = manager.flush_digests(DigestCadence::Hourly, &tr, &mail).await?;
    assert_eq!(ok_summary.emails_sent, 1);
    assert_eq!(ok_summary.items_sent, 1);
    assert_eq!(ok_summary.delivery_failures, 0);

    let sent = mail.take()?;
    assert_eq!(sent.len(), 1);
    let msg = &sent[0];
    assert_eq!(msg.to.len(), 1);
    assert_eq!(msg.to[0].address, "jane.digest@example.test");
    assert!(msg.text_body.contains("Kept Digest Page"));
    assert!(
        !msg.text_body.contains("Ignored Secret Page"),
        "ignored page leaked into digest: {}",
        msg.text_body
    );
    assert!(
        !msg.text_body.contains("Revoked Book Confidential Page"),
        "revoked book page leaked into digest: {}",
        msg.text_body
    );
    assert!(
        !msg.text_body.contains("Restricted Parent Page"),
        "revoked parent page leaked into digest: {}",
        msg.text_body
    );
    assert!(
        !msg.text_body.contains("Nested Child Under Revoked Parent"),
        "child of revoked parent sub-page leaked into digest: {}",
        msg.text_body
    );
    let html = msg.html_body.as_deref().unwrap_or_default();
    assert!(html.contains("Kept Digest Page"));
    assert!(!html.contains("Nested Child Under Revoked Parent"));
    assert!(!html.contains("Revoked Book Confidential Page"));
    let _ = (child_subpage, revoked_book_page);

    // Second flush is a no-op (already marked sent).
    let second = manager.flush_digests(DigestCadence::Hourly, &tr, &mail).await?;
    assert_eq!(second.emails_sent, 0);
    assert_eq!(second.items_sent, 0);

    // Blocking #5 + Non-blocking #2 regression:
    // (a) Simulate a process crash between claim and SMTP (expired `claimed_at`, `sent_at IS NULL`)
    //     plus a duplicate row for the same `(kind, page_id)` -> flush recovers both rows,
    //     sends ONE deduplicated email, and reports `items_sent == 1`.
    let digest_tbl = prefix.quoted_table(pool.kind(), "oxshelf_watch_digest_events");
    let expired_claim = OffsetDateTime::now_utc() - time::Duration::seconds(600);
    for _ in 0..2 {
        oxshelf_core::db::query(AssertSqlSafe(format!(
            "INSERT INTO {digest_tbl} (recipient_user_id,initiator_user_id,kind,page_id,comment_id,cadence,created_at,claimed_at,sent_at) VALUES (?,1,'page_update',?,NULL,'hourly',CURRENT_TIMESTAMP,?,NULL)"
        )))
        .bind(reader_id)
        .bind(kept_page.entity.key.id)
        .bind(expired_claim)
        .execute(&pool)
        .await?;
    }
    let recovered = manager.flush_digests(DigestCadence::Hourly, &tr, &mail).await?;
    assert_eq!(recovered.emails_sent, 1, "expired claim lease must be recovered");
    assert_eq!(
        recovered.items_sent, 1,
        "items_sent must reflect deduplicated updates shown in the email"
    );
    assert_eq!(recovered.delivery_failures, 0);
    let sent_recovered = mail.take()?;
    assert_eq!(sent_recovered.len(), 1);
    assert!(sent_recovered[0].subject.contains("(1 update)"));

    // (b) Message construction failure (malformed recipient address) must count delivery_failures
    //     and leave kept rows unclaimed/unsent so fixing the address delivers them cleanly.
    let users_tbl = prefix.quoted_table(pool.kind(), "users");
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "INSERT INTO {digest_tbl} (recipient_user_id,initiator_user_id,kind,page_id,comment_id,cadence,created_at,claimed_at,sent_at) VALUES (?,1,'page_update',?,NULL,'hourly',CURRENT_TIMESTAMP,NULL,NULL)"
    )))
    .bind(reader_id)
    .bind(kept_page.entity.key.id)
    .execute(&pool)
    .await?;
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "UPDATE {users_tbl} SET email='not-a-valid-email' WHERE id=?"
    )))
    .bind(reader_id)
    .execute(&pool)
    .await?;
    let broken_summary = manager.flush_digests(DigestCadence::Hourly, &tr, &mail).await?;
    assert_eq!(broken_summary.emails_sent, 0);
    assert_eq!(broken_summary.delivery_failures, 1);
    // Repairing the recipient's email delivers the unstranded row cleanly!
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "UPDATE {users_tbl} SET email='jane.digest@example.test' WHERE id=?"
    )))
    .bind(reader_id)
    .execute(&pool)
    .await?;
    let repaired = manager.flush_digests(DigestCadence::Hourly, &tr, &mail).await?;
    assert_eq!(repaired.emails_sent, 1);
    assert_eq!(repaired.items_sent, 1);

    // (c) Fenced claim lease: if Worker B reclaims a row with a newer `claimed_at` while
    //     Worker A's SMTP send fails, Worker A's release must NOT clear Worker B's claim!
    oxshelf_core::db::query(AssertSqlSafe(format!(
        "INSERT INTO {digest_tbl} (recipient_user_id,initiator_user_id,kind,page_id,comment_id,cadence,created_at,claimed_at,sent_at) VALUES (?,1,'page_update',?,NULL,'hourly',CURRENT_TIMESTAMP,NULL,NULL)"
    )))
    .bind(reader_id)
    .bind(kept_page.entity.key.id)
    .execute(&pool)
    .await?;
    let newer_claim = {
        let ts = OffsetDateTime::now_utc() + time::Duration::seconds(30);
        ts.replace_nanosecond((ts.nanosecond() / 1_000) * 1_000)
            .unwrap_or(ts)
    };
    struct HijackClaimThenFailMail {
        pool: DbPool,
        table: String,
        newer_claim: OffsetDateTime,
    }
    impl MailTransport for HijackClaimThenFailMail {
        fn send(&self, _message: EmailMessage) -> SendFuture<'_> {
            Box::pin(async move {
                // Simulate Worker B reclaiming the row with a newer lease before Worker A fails.
                oxshelf_core::db::query(AssertSqlSafe(format!(
                    "UPDATE {} SET claimed_at=? WHERE sent_at IS NULL AND claimed_at IS NOT NULL",
                    self.table
                )))
                .bind(self.newer_claim)
                .execute(&self.pool)
                .await
                .map_err(|_| MailError::Delivery)?;
                Err(MailError::Delivery)
            })
        }
    }
    let hijack_mail = HijackClaimThenFailMail {
        pool: pool.clone(),
        table: digest_tbl.clone(),
        newer_claim,
    };
    let fenced_fail = manager
        .flush_digests(DigestCadence::Hourly, &tr, &hijack_mail)
        .await?;
    assert_eq!(fenced_fail.delivery_failures, 1);
    // Worker B's active claim must STILL be intact (so Worker C sees 0 claimable rows!).
    let worker_c = manager.flush_digests(DigestCadence::Hourly, &tr, &mail).await?;
    assert_eq!(
        worker_c.emails_sent, 0,
        "Worker A's late failure must not clear Worker B's newer claim lease"
    );
    let still_claimed: i64 = oxshelf_core::db::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM {digest_tbl} WHERE sent_at IS NULL AND claimed_at IS NOT NULL"
    )))
    .fetch_one(&pool)
    .await?;
    assert_eq!(still_claimed, 1, "Worker B's claim must remain set");

    Ok(())
}

async fn run_all_suites_for(kind: DbKind) -> TestResult {
    let ns = Namespace::create(kind).await?;
    let res = AssertUnwindSafe(async {
        let pool = DbPool::connect(ns.kind, ns.url.as_str(), 4).await?;
        let prefix = TablePrefix::new("w5_")?;
        schema::migrate_db(&pool, &prefix).await?;
        run_signed_webhook_suite(pool.clone(), prefix.clone()).await?;
        run_watch_digest_suite(pool.clone(), prefix.clone()).await?;
        close(&pool).await;
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })
    .catch_unwind()
    .await;
    let clean = ns.clean().await;
    res.unwrap_or_else(|p| resume_unwind(p))?;
    clean
}

#[tokio::test]
async fn sqlite_signed_webhooks_and_watch_digests() -> TestResult {
    run_all_suites_for(DbKind::Sqlite).await
}

#[tokio::test]
#[ignore = "requires live PostgreSQL (TEST_POSTGRES_URL)"]
async fn postgres_signed_webhooks_and_watch_digests() -> TestResult {
    run_all_suites_for(DbKind::Postgres).await
}

#[tokio::test]
#[ignore = "requires live MySQL (TEST_MYSQL_URL)"]
async fn mysql_signed_webhooks_and_watch_digests() -> TestResult {
    run_all_suites_for(DbKind::MySql).await
}

#[tokio::test]
#[ignore = "requires live MariaDB (TEST_MARIADB_URL)"]
async fn mariadb_signed_webhooks_and_watch_digests() -> TestResult {
    run_all_suites_for(DbKind::MariaDb).await
}

#[tokio::test]
async fn wave4_to_wave5_migrate_db_cutover_upgrades_cleanly() -> TestResult {
    let src_ns = Namespace::create(DbKind::Sqlite).await?;
    let dst_ns = Namespace::create(DbKind::Sqlite).await?;
    let res = AssertUnwindSafe(async {
        let src_pool = DbPool::connect(DbKind::Sqlite, src_ns.url.as_str(), 4).await?;
        let src_prefix = TablePrefix::new("src_")?;
        let dst_prefix = TablePrefix::new("dst_")?;
        schema::migrate_db(&src_pool, &src_prefix).await?;

        // Emulate a Wave 4 source database (drop the later tables and migration markers).
        for table in [
            "oxshelf_mirror_entries",
            "oxshelf_mirrors",
            "oxshelf_watch_digest_events",
            "oxshelf_webhook_deliveries",
            "oxshelf_webhook_secrets",
        ] {
            let quoted = src_prefix.quoted_table(DbKind::Sqlite, table);
            src_pool
                .acquire()
                .await?
                .execute(Sql::new(AssertSqlSafe(format!("DROP TABLE {quoted}"))))
                .await?;
        }
        let ledger = src_prefix.quoted_table(DbKind::Sqlite, "oxshelf_migrations");
        oxshelf_core::db::query(AssertSqlSafe(format!(
            "DELETE FROM {ledger} WHERE migration IN ('2026_12_11_000002_add_signed_webhooks_and_digests','2026_12_19_000001_create_markdown_mirror_tables')"
        )))
        .execute(&src_pool)
        .await?;
        close(&src_pool).await;

        let parser = CrossLinkParser::from_config(&OxShelfConfig::from_pairs([(
            "APP_URL",
            "https://wiki.example.test",
        )])?);
        let report = cutover(
            Some((src_ns.url.as_str(), &src_prefix)),
            (dst_ns.url.as_str(), &dst_prefix),
            Mode::Copy {
                confirm_offline_source: true,
                verify: true,
            },
            &parser,
        )
        .await?;
        assert!(report.is_object(), "cutover should succeed: {report}");

        let dst_pool = DbPool::connect(DbKind::Sqlite, dst_ns.url.as_str(), 4).await?;
        let dst_secrets = dst_prefix.quoted_table(DbKind::Sqlite, "oxshelf_webhook_secrets");
        let dst_ledger = dst_prefix.quoted_table(DbKind::Sqlite, "oxshelf_migrations");
        let count: i64 =
            oxshelf_core::db::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {dst_secrets}")))
                .fetch_one(&dst_pool)
                .await?;
        assert_eq!(count, 0);

        // Blocking #9 regression: VerifyOnly must match on clean target, fail when the Wave 5
        // migration ledger entry is removed, and fail when unexpected rows exist in Wave 5 tables.
        let clean_verify = cutover(
            Some((src_ns.url.as_str(), &src_prefix)),
            (dst_ns.url.as_str(), &dst_prefix),
            Mode::VerifyOnly,
            &parser,
        )
        .await?;
        assert_eq!(clean_verify["matched"], true, "clean verify: {clean_verify}");

        oxshelf_core::db::query(AssertSqlSafe(format!(
            "DELETE FROM {dst_ledger} WHERE migration='2026_12_11_000002_add_signed_webhooks_and_digests'"
        )))
        .execute(&dst_pool)
        .await?;
        let missing_ledger = cutover(
            Some((src_ns.url.as_str(), &src_prefix)),
            (dst_ns.url.as_str(), &dst_prefix),
            Mode::VerifyOnly,
            &parser,
        )
        .await?;
        assert_eq!(
            missing_ledger["matched"], false,
            "VerifyOnly must fail when Wave 5 migration ledger entry is missing: {missing_ledger}"
        );

        // Restore ledger row, then seed an unexpected row in oxshelf_webhook_secrets.
        oxshelf_core::db::query(AssertSqlSafe(format!(
            "INSERT INTO {dst_ledger} (migration) VALUES ('2026_12_11_000002_add_signed_webhooks_and_digests')"
        )))
        .execute(&dst_pool)
        .await?;
        let dst_webhooks = dst_prefix.quoted_table(DbKind::Sqlite, "webhooks");
        oxshelf_core::db::query(AssertSqlSafe(format!(
            "INSERT INTO {dst_webhooks} (id,name,endpoint,active,timeout,last_error,created_at,updated_at) VALUES (99,'Extra','https://example.test',1,5,'',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        )))
        .execute(&dst_pool)
        .await?;
        oxshelf_core::db::query(AssertSqlSafe(format!(
            "INSERT INTO {dst_secrets} (webhook_id,secret_ciphertext,store_response_excerpt,max_attempts,created_at,updated_at) VALUES (99,NULL,0,5,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
        )))
        .execute(&dst_pool)
        .await?;
        let extra_wave5 = cutover(
            Some((src_ns.url.as_str(), &src_prefix)),
            (dst_ns.url.as_str(), &dst_prefix),
            Mode::VerifyOnly,
            &parser,
        )
        .await?;
        assert_eq!(
            extra_wave5["matched"], false,
            "VerifyOnly must fail when unexpected Wave 5 rows exist: {extra_wave5}"
        );
        let mismatches = extra_wave5["mismatches"].as_array().ok_or("mismatches array")?;
        assert!(
            mismatches
                .iter()
                .any(|m| m.as_str() == Some("oxshelf_webhook_secrets")),
            "expected oxshelf_webhook_secrets mismatch: {extra_wave5}"
        );

        close(&dst_pool).await;
        Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
    })
    .catch_unwind()
    .await;
    let c1 = src_ns.clean().await;
    let c2 = dst_ns.clean().await;
    res.unwrap_or_else(|p| resume_unwind(p))?;
    c1?;
    c2
}
