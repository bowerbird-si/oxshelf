//! Webhook administration and safe outbound event projections.

use crate::access::mfa::AppKeyEncrypter;
use crate::db::{DbConn, DbKind, QueryBuilder};
use crate::{
    DomainError, DomainResult,
    activity::{ActivityDetail, ActivityEvent, ActivityType},
    auth::UserContext,
    config::{AppKey, OxShelfConfig},
    jobs::JobQueue,
    models::{Entity, EntityKey, EntityType},
    permissions::Permission,
    repository::Repository,
};
use hmac::{Hmac, KeyInit as HmacKeyInit, Mac};
use rand::Rng as _;
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::AssertSqlSafe;
use subtle::ConstantTimeEq;
use time::{Duration as TimeDuration, OffsetDateTime};
use ulid::Ulid;
use url::Url;
use zeroize::Zeroizing;

/// Header carrying timestamped HMAC-SHA256 webhook signatures (`t=<unix>,v1=<hex>`).
pub const SIGNATURE_HEADER: &str = "X-OxShelf-Signature";
/// Header carrying the stable ULID identifier shared across retries of one webhook delivery.
pub const DELIVERY_HEADER: &str = "X-OxShelf-Delivery";
/// Default replay tolerance window in seconds when verifying [SIGNATURE_HEADER].
pub const DEFAULT_REPLAY_WINDOW_SECS: i64 = 300;
/// Default maximum delivery attempts per webhook when no custom setting is stored.
pub const DEFAULT_WEBHOOK_MAX_ATTEMPTS: u8 = 5;
/// Maximum allowed delivery attempts per webhook.
pub const MAX_WEBHOOK_ATTEMPTS_CAP: u8 = 10;
/// Maximum number of recent delivery log rows retained per webhook.
pub const MAX_DELIVERIES_PER_WEBHOOK: u32 = 100;
/// Maximum stored character length for webhook delivery event names across all database engines.
pub(crate) const MAX_WEBHOOK_EVENT_LEN: usize = 100;
/// Default secret rotation overlap window in hours.
pub const DEFAULT_ROTATION_OVERLAP_HOURS: u32 = 24;
/// Maximum allowed secret rotation overlap window in hours (7 days).
pub const MAX_ROTATION_OVERLAP_HOURS: u32 = 168;

const WEBHOOK_SECRET_HKDF_INFO: &[u8] = b"oxshelf-webhook-secret-v1";
const WEBHOOK_SECRET_ENVELOPE_PREFIX: &str = "oxshelf:whsec:v1:";
const WEBHOOK_SECRET_PLAINTEXT_PREFIX: &str = "oxwhsec_";
const MAX_WEBHOOK_ENVELOPE_BYTES: usize = 4096;
const MAX_SIGNATURE_CANDIDATES: usize = 8;

/// Computes the `X-OxShelf-Signature` header value over exact UTF-8 JSON `body` bytes.
///
/// Each non-empty secret in `secrets` produces a `v1=<hex>` entry computed as
/// `HMAC-SHA256(secret, "{timestamp_unix}." || body)`. During secret rotation, passing
/// `[primary, previous]` emits both `v1=` values so receivers can migrate with zero downtime.
///
/// ```
/// use oxshelf_core::webhooks::{sign_webhook_payload, verify_webhook_signature};
/// let body = br#"{"event":"page_update"}"#;
/// let header = sign_webhook_payload(1_700_000_000, body, &["secret-new", "secret-old"]);
/// assert!(verify_webhook_signature(&header, body, "secret-new", 1_700_000_010, 300));
/// assert!(verify_webhook_signature(&header, body, "secret-old", 1_700_000_010, 300));
/// ```
pub fn sign_webhook_payload(timestamp_unix: i64, body: &[u8], secrets: &[&str]) -> String {
    let mut header = format!("t={timestamp_unix}");
    let prefix = format!("{timestamp_unix}.");
    for secret in secrets.iter().copied().filter(|secret| !secret.is_empty()) {
        if let Ok(mut mac) = <Hmac<Sha256> as HmacKeyInit>::new_from_slice(secret.as_bytes()) {
            mac.update(prefix.as_bytes());
            mac.update(body);
            let digest = mac.finalize().into_bytes();
            header.push_str(",v1=");
            header.push_str(&hex::encode(digest));
        }
    }
    header
}

/// Verifies an `X-OxShelf-Signature` header against exact raw `body` bytes in constant time.
///
/// Requires a single `t=<unix>` timestamp within `replay_window_secs` of `now_unix` and at least
/// one `v1=<hex>` signature matching `HMAC-SHA256(secret, "{t}." || body)`.
///
/// ```
/// use oxshelf_core::webhooks::{sign_webhook_payload, verify_webhook_signature};
/// let body = br#"{"id":42}"#;
/// let header = sign_webhook_payload(1_700_000_000, body, &["oxwhsec_demo"]);
/// assert!(verify_webhook_signature(&header, body, "oxwhsec_demo", 1_700_000_060, 300));
/// assert!(!verify_webhook_signature(&header, body, "oxwhsec_demo", 1_700_000_500, 300));
/// assert!(!verify_webhook_signature(&header, br#"{"id":43}"#, "oxwhsec_demo", 1_700_000_060, 300));
/// ```
pub fn verify_webhook_signature(
    header: &str,
    body: &[u8],
    secret: &str,
    now_unix: i64,
    replay_window_secs: i64,
) -> bool {
    if secret.is_empty() || replay_window_secs < 0 {
        return false;
    }
    let mut timestamp: Option<i64> = None;
    let mut signatures: Vec<[u8; 32]> = Vec::new();
    for part in header.split(',') {
        let Some((raw_key, raw_value)) = part.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let value = raw_value.trim();
        match key {
            "t" => {
                if timestamp.is_some() {
                    return false;
                }
                let Ok(ts) = value.parse::<i64>() else {
                    return false;
                };
                timestamp = Some(ts);
            }
            "v1" => {
                if signatures.len() >= MAX_SIGNATURE_CANDIDATES || value.len() != 64 {
                    continue;
                }
                let Ok(decoded) = hex::decode(value) else {
                    continue;
                };
                let Ok(bytes): Result<[u8; 32], _> = decoded.try_into() else {
                    continue;
                };
                signatures.push(bytes);
            }
            _ => {}
        }
    }
    let Some(ts) = timestamp else {
        return false;
    };
    if signatures.is_empty() {
        return false;
    }
    let delta = (i128::from(now_unix) - i128::from(ts)).abs();
    if delta > i128::from(replay_window_secs) {
        return false;
    }
    let Ok(mut mac) = <Hmac<Sha256> as HmacKeyInit>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    let prefix = format!("{ts}.");
    mac.update(prefix.as_bytes());
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    let mut matched = subtle::Choice::from(0u8);
    for candidate in &signatures {
        matched |= expected.as_slice().ct_eq(candidate.as_slice());
    }
    bool::from(matched)
}

/// Generates a random webhook signing secret with the `oxwhsec_` prefix.
fn generate_plaintext_secret() -> Zeroizing<String> {
    let mut raw = Zeroizing::new([0u8; 32]);
    rand::rng().fill_bytes(raw.as_mut());
    Zeroizing::new(format!("{WEBHOOK_SECRET_PLAINTEXT_PREFIX}{}", hex::encode(*raw)))
}

fn webhook_secret_aad(webhook_id: u32) -> String {
    format!("webhook:{webhook_id}")
}

/// Encrypts a webhook signing secret with `APP_KEY` via HKDF-SHA256 + AES-256-GCM bound to `webhook_id`.
pub(crate) fn encrypt_webhook_secret(
    app_key: &AppKey,
    webhook_id: u32,
    secret: &str,
) -> DomainResult<String> {
    if secret.is_empty() {
        return Err(DomainError::Invalid("Webhook signing secret cannot be empty"));
    }
    let aad = webhook_secret_aad(webhook_id);
    let encoded = AppKeyEncrypter::new(app_key)
        .encrypt_aead(WEBHOOK_SECRET_HKDF_INFO, aad.as_bytes(), secret.as_bytes())
        .map_err(|_| DomainError::Invalid("Webhook signing secret encryption failed"))?;
    Ok(format!("{WEBHOOK_SECRET_ENVELOPE_PREFIX}{encoded}"))
}

/// Decrypts an encrypted webhook signing secret and verifies its `webhook_id` AAD binding.
pub(crate) fn decrypt_webhook_secret(
    app_key: &AppKey,
    webhook_id: u32,
    stored: &str,
) -> DomainResult<Zeroizing<String>> {
    if stored.len() > MAX_WEBHOOK_ENVELOPE_BYTES {
        return Err(DomainError::Invalid(
            "Webhook signing secret envelope is too large",
        ));
    }
    let encoded = stored
        .strip_prefix(WEBHOOK_SECRET_ENVELOPE_PREFIX)
        .ok_or(DomainError::Invalid("Webhook signing secret format is invalid"))?;
    let aad = webhook_secret_aad(webhook_id);
    let bytes = AppKeyEncrypter::new(app_key)
        .decrypt_aead(
            WEBHOOK_SECRET_HKDF_INFO,
            aad.as_bytes(),
            encoded,
            MAX_WEBHOOK_ENVELOPE_BYTES,
        )
        .map_err(|_| DomainError::Invalid("Webhook signing secret could not be decrypted"))?;
    let secret = String::from_utf8(bytes.to_vec())
        .map_err(|_| DomainError::Invalid("Webhook signing secret is not valid UTF-8"))?;
    if secret.is_empty() {
        return Err(DomainError::Invalid("Webhook signing secret is empty"));
    }
    Ok(Zeroizing::new(secret))
}

/// Non-secret signing and retry settings for a webhook, safe to expose in admin views.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookSigningState {
    /// Owning webhook ID.
    pub webhook_id: u32,
    /// Whether a primary signing secret is currently configured.
    pub has_secret: bool,
    /// Whether a previous secret is still retained for dual-signature rotation.
    pub has_previous_secret: bool,
    /// Whether the rotation overlap window is currently active.
    pub rotation_active: bool,
    /// Expiry timestamp for the previous signing secret during rotation, if any.
    pub rotation_expires_at: Option<OffsetDateTime>,
    /// Whether bounded response excerpts are recorded in delivery history.
    pub store_response_excerpt: bool,
    /// Maximum delivery attempts for this webhook (1..=10).
    pub max_attempts: u8,
}

/// A single recorded outbound webhook delivery attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookDelivery {
    /// Delivery log row ID.
    pub id: u64,
    /// Owning webhook ID.
    pub webhook_id: u32,
    /// Stable delivery identifier sent in `X-OxShelf-Delivery`.
    pub delivery_id: String,
    /// BookStack/OxShelf activity event name.
    pub event: String,
    /// 1-based attempt number.
    pub attempt: u16,
    /// Outcome status: `"succeeded"`, `"retrying"`, or `"failed"`.
    pub status: String,
    /// HTTP status code received from the endpoint, if any.
    pub http_status: Option<u16>,
    /// Attempt duration in milliseconds.
    pub duration_ms: u32,
    /// Short, secret-free error summary on failure.
    pub error_summary: String,
    /// Opt-in sanitized response excerpt (always `None` unless enabled on the webhook).
    pub response_excerpt: Option<String>,
    /// Scheduled retry timestamp when `status == "retrying"`.
    pub next_retry_at: Option<OffsetDateTime>,
    /// Timestamp when this attempt was recorded.
    pub created_at: Option<OffsetDateTime>,
}
crate::db::row_projection!(WebhookDelivery {
    id,
    webhook_id,
    delivery_id,
    event,
    attempt,
    status,
    http_status,
    duration_ms,
    error_summary,
    response_excerpt,
    next_retry_at,
    created_at,
});

#[derive(Debug)]
struct SecretRow {
    secret_ciphertext: Option<String>,
    previous_secret_ciphertext: Option<String>,
    rotation_expires_at: Option<OffsetDateTime>,
    store_response_excerpt: bool,
    max_attempts: u8,
}
crate::db::row_projection!(SecretRow {
    secret_ciphertext,
    previous_secret_ciphertext,
    rotation_expires_at,
    store_response_excerpt,
    max_attempts,
});

#[derive(Debug)]
struct ActiveDeliveryRow {
    endpoint: String,
    timeout: u32,
    secret_ciphertext: Option<String>,
    previous_secret_ciphertext: Option<String>,
    rotation_expires_at: Option<OffsetDateTime>,
    store_response_excerpt: Option<bool>,
    max_attempts: Option<u8>,
}
crate::db::row_projection!(ActiveDeliveryRow {
    endpoint,
    timeout,
    secret_ciphertext,
    previous_secret_ciphertext,
    rotation_expires_at,
    store_response_excerpt,
    max_attempts,
});

pub(crate) struct WebhookDeliveryTarget {
    pub(crate) endpoint: String,
    pub(crate) timeout: u32,
    pub(crate) signing_secrets: Vec<Zeroizing<String>>,
    pub(crate) store_response_excerpt: bool,
    pub(crate) max_attempts: u8,
}

pub(crate) struct NewWebhookDelivery<'a> {
    pub(crate) webhook_id: u32,
    pub(crate) delivery_id: &'a str,
    pub(crate) event: &'a str,
    pub(crate) attempt: u16,
    pub(crate) status: &'a str,
    pub(crate) http_status: Option<u16>,
    pub(crate) duration_ms: u32,
    pub(crate) error_summary: &'a str,
    pub(crate) response_excerpt: Option<&'a str>,
    pub(crate) next_retry_at: Option<OffsetDateTime>,
}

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

    /// Deletes a webhook, its subscriptions, signing secrets, delivery history, and records the mutation.
    pub async fn delete(&self, actor: &UserContext, id: u32) -> DomainResult<()> {
        actor.require(Permission::SettingsManage)?;
        let table = self.0.table("webhooks");
        let tracked = self.0.table("webhook_tracked_events");
        let secrets = self.0.table("oxshelf_webhook_secrets");
        let deliveries = self.0.table("oxshelf_webhook_deliveries");
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        let webhook = self.get_on(&mut tx, id, true).await?;
        crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {deliveries} WHERE webhook_id=?"
        )))
        .bind(id)
        .execute(&mut *tx)
        .await?;
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {secrets} WHERE webhook_id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {tracked} WHERE webhook_id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        crate::db::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE id=?")))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let event = self
            .activity(&mut tx, &fresh, ActivityType::WEBHOOK_DELETE, &webhook)
            .await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(())
    }

    /// Reads the non-secret signing and retry configuration for a webhook.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::webhooks::WebhookRepo;
    /// let state = WebhookRepo::new(repo).signing_state(admin, 1).await?;
    /// assert!(state.max_attempts >= 1);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn signing_state(
        &self,
        actor: &UserContext,
        webhook_id: u32,
    ) -> DomainResult<WebhookSigningState> {
        actor.require(Permission::SettingsManage)?;
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        self.get_on(&mut tx, webhook_id, false).await?;
        let state = self.signing_state_on(&mut tx, webhook_id).await?;
        tx.commit().await?;
        Ok(state)
    }

    async fn signing_state_on(&self, db: &mut DbConn, webhook_id: u32) -> DomainResult<WebhookSigningState> {
        let row = self.secret_row_on(db, webhook_id).await?;
        let now = OffsetDateTime::now_utc();
        Ok(match row {
            Some(row) => {
                let has_secret = row.secret_ciphertext.is_some();
                let has_previous_secret = row.previous_secret_ciphertext.is_some();
                let rotation_active =
                    has_previous_secret && row.rotation_expires_at.is_some_and(|expires| expires > now);
                WebhookSigningState {
                    webhook_id,
                    has_secret,
                    has_previous_secret,
                    rotation_active,
                    rotation_expires_at: row.rotation_expires_at,
                    store_response_excerpt: row.store_response_excerpt,
                    max_attempts: row.max_attempts.clamp(1, MAX_WEBHOOK_ATTEMPTS_CAP),
                }
            }
            None => WebhookSigningState {
                webhook_id,
                has_secret: false,
                has_previous_secret: false,
                rotation_active: false,
                rotation_expires_at: None,
                store_response_excerpt: false,
                max_attempts: DEFAULT_WEBHOOK_MAX_ATTEMPTS,
            },
        })
    }

    async fn secret_row_on(&self, db: &mut DbConn, webhook_id: u32) -> sqlx::Result<Option<SecretRow>> {
        let secrets = self.0.table("oxshelf_webhook_secrets");
        crate::db::query_as(AssertSqlSafe(format!(
            "SELECT secret_ciphertext,previous_secret_ciphertext,rotation_expires_at,store_response_excerpt,max_attempts FROM {secrets} WHERE webhook_id=?"
        )))
        .bind(webhook_id)
        .fetch_optional(&mut *db)
        .await
    }

    /// Generates and encrypts a fresh primary signing secret for `webhook_id`, returning the
    /// plaintext secret once. Any prior rotation overlap is cleared.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext, key: &oxshelf_core::config::AppKey) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::webhooks::WebhookRepo;
    /// let secret = WebhookRepo::new(repo).generate_secret(admin, 1, key).await?;
    /// assert!(secret.starts_with("oxwhsec_"));
    /// # Ok(())
    /// # }
    /// ```
    pub async fn generate_secret(
        &self,
        actor: &UserContext,
        webhook_id: u32,
        app_key: &AppKey,
    ) -> DomainResult<Zeroizing<String>> {
        actor.require(Permission::SettingsManage)?;
        let plaintext = generate_plaintext_secret();
        let ciphertext = encrypt_webhook_secret(app_key, webhook_id, &plaintext)?;
        let secrets = self.0.table("oxshelf_webhook_secrets");
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        let webhook = self.get_on(&mut tx, webhook_id, true).await?;
        let existing = self.secret_row_on(&mut tx, webhook_id).await?;
        if existing.is_some() {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {secrets} SET secret_ciphertext=?,previous_secret_ciphertext=NULL,rotation_expires_at=NULL,updated_at=CURRENT_TIMESTAMP WHERE webhook_id=?"
            )))
            .bind(&ciphertext)
            .bind(webhook_id)
            .execute(&mut *tx)
            .await?;
        } else {
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {secrets} (webhook_id,secret_ciphertext,previous_secret_ciphertext,rotation_expires_at,store_response_excerpt,max_attempts,created_at,updated_at) VALUES (?,?,NULL,NULL,FALSE,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(webhook_id)
            .bind(&ciphertext)
            .bind(DEFAULT_WEBHOOK_MAX_ATTEMPTS)
            .execute(&mut *tx)
            .await?;
        }
        let event = self
            .activity(&mut tx, &fresh, ActivityType::WEBHOOK_UPDATE, &webhook)
            .await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(plaintext)
    }

    /// Rotates a webhook's signing secret, retaining the prior secret for `overlap_hours`
    /// (`1..=168`) so outgoing deliveries emit dual `v1=` signatures until rotation expires or is finalized.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext, key: &oxshelf_core::config::AppKey) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::webhooks::WebhookRepo;
    /// let next_secret = WebhookRepo::new(repo).rotate_secret(admin, 1, key, 24).await?;
    /// assert!(next_secret.starts_with("oxwhsec_"));
    /// # Ok(())
    /// # }
    /// ```
    pub async fn rotate_secret(
        &self,
        actor: &UserContext,
        webhook_id: u32,
        app_key: &AppKey,
        overlap_hours: u32,
    ) -> DomainResult<Zeroizing<String>> {
        actor.require(Permission::SettingsManage)?;
        if !(1..=MAX_ROTATION_OVERLAP_HOURS).contains(&overlap_hours) {
            return Err(DomainError::Invalid(
                "Rotation overlap window must be between 1 and 168 hours",
            ));
        }
        let plaintext = generate_plaintext_secret();
        let ciphertext = encrypt_webhook_secret(app_key, webhook_id, &plaintext)?;
        let expires_at = OffsetDateTime::now_utc() + TimeDuration::hours(i64::from(overlap_hours));
        let secrets = self.0.table("oxshelf_webhook_secrets");
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        let webhook = self.get_on(&mut tx, webhook_id, true).await?;
        let existing = self.secret_row_on(&mut tx, webhook_id).await?;
        match existing {
            Some(row) => {
                let previous = match row.secret_ciphertext {
                    Some(ct) if ct.is_empty() => {
                        return Err(DomainError::Invalid(
                            "Existing webhook signing secret is corrupted",
                        ));
                    }
                    other => other,
                };
                let rotation_expires = previous.as_ref().map(|_| expires_at);
                crate::db::query(AssertSqlSafe(format!(
                    "UPDATE {secrets} SET secret_ciphertext=?,previous_secret_ciphertext=?,rotation_expires_at=?,updated_at=CURRENT_TIMESTAMP WHERE webhook_id=?"
                )))
                .bind(&ciphertext)
                .bind(previous)
                .bind(rotation_expires)
                .bind(webhook_id)
                .execute(&mut *tx)
                .await?;
            }
            None => {
                crate::db::query(AssertSqlSafe(format!(
                    "INSERT INTO {secrets} (webhook_id,secret_ciphertext,previous_secret_ciphertext,rotation_expires_at,store_response_excerpt,max_attempts,created_at,updated_at) VALUES (?,?,NULL,NULL,FALSE,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
                )))
                .bind(webhook_id)
                .bind(&ciphertext)
                .bind(DEFAULT_WEBHOOK_MAX_ATTEMPTS)
                .execute(&mut *tx)
                .await?;
            }
        }
        let event = self
            .activity(&mut tx, &fresh, ActivityType::WEBHOOK_UPDATE, &webhook)
            .await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(plaintext)
    }

    /// Ends an active secret rotation overlap immediately, dropping the previous secret.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::webhooks::WebhookRepo;
    /// WebhookRepo::new(repo).finalize_rotation(admin, 1).await
    /// # }
    /// ```
    pub async fn finalize_rotation(&self, actor: &UserContext, webhook_id: u32) -> DomainResult<()> {
        actor.require(Permission::SettingsManage)?;
        let secrets = self.0.table("oxshelf_webhook_secrets");
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        let webhook = self.get_on(&mut tx, webhook_id, true).await?;
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {secrets} SET previous_secret_ciphertext=NULL,rotation_expires_at=NULL,updated_at=CURRENT_TIMESTAMP WHERE webhook_id=?"
        )))
        .bind(webhook_id)
        .execute(&mut *tx)
        .await?;
        let event = self
            .activity(&mut tx, &fresh, ActivityType::WEBHOOK_UPDATE, &webhook)
            .await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(())
    }

    /// Revokes all signing secrets for `webhook_id`, returning it to unsigned delivery mode.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::webhooks::WebhookRepo;
    /// WebhookRepo::new(repo).revoke_secret(admin, 1).await
    /// # }
    /// ```
    pub async fn revoke_secret(&self, actor: &UserContext, webhook_id: u32) -> DomainResult<()> {
        actor.require(Permission::SettingsManage)?;
        let secrets = self.0.table("oxshelf_webhook_secrets");
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        let webhook = self.get_on(&mut tx, webhook_id, true).await?;
        crate::db::query(AssertSqlSafe(format!(
            "UPDATE {secrets} SET secret_ciphertext=NULL,previous_secret_ciphertext=NULL,rotation_expires_at=NULL,updated_at=CURRENT_TIMESTAMP WHERE webhook_id=?"
        )))
        .bind(webhook_id)
        .execute(&mut *tx)
        .await?;
        let event = self
            .activity(&mut tx, &fresh, ActivityType::WEBHOOK_UPDATE, &webhook)
            .await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(())
    }

    /// Updates opt-in response excerpt logging and maximum delivery attempts for `webhook_id`.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::webhooks::WebhookRepo;
    /// let state = WebhookRepo::new(repo).update_delivery_options(admin, 1, true, 6).await?;
    /// assert_eq!(state.max_attempts, 6);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_delivery_options(
        &self,
        actor: &UserContext,
        webhook_id: u32,
        store_response_excerpt: bool,
        max_attempts: u8,
    ) -> DomainResult<WebhookSigningState> {
        actor.require(Permission::SettingsManage)?;
        if !(1..=MAX_WEBHOOK_ATTEMPTS_CAP).contains(&max_attempts) {
            return Err(DomainError::Invalid(
                "Webhook maximum attempts must be between 1 and 10",
            ));
        }
        let secrets = self.0.table("oxshelf_webhook_secrets");
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        let webhook = self.get_on(&mut tx, webhook_id, true).await?;
        if self.secret_row_on(&mut tx, webhook_id).await?.is_some() {
            crate::db::query(AssertSqlSafe(format!(
                "UPDATE {secrets} SET store_response_excerpt=?,max_attempts=?,updated_at=CURRENT_TIMESTAMP WHERE webhook_id=?"
            )))
            .bind(store_response_excerpt)
            .bind(max_attempts)
            .bind(webhook_id)
            .execute(&mut *tx)
            .await?;
        } else {
            crate::db::query(AssertSqlSafe(format!(
                "INSERT INTO {secrets} (webhook_id,secret_ciphertext,previous_secret_ciphertext,rotation_expires_at,store_response_excerpt,max_attempts,created_at,updated_at) VALUES (?,NULL,NULL,NULL,?,?,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)"
            )))
            .bind(webhook_id)
            .bind(store_response_excerpt)
            .bind(max_attempts)
            .execute(&mut *tx)
            .await?;
        }
        let state = self.signing_state_on(&mut tx, webhook_id).await?;
        let event = self
            .activity(&mut tx, &fresh, ActivityType::WEBHOOK_UPDATE, &webhook)
            .await?;
        self.0.commit_with_activities(tx, [&event]).await?;
        Ok(state)
    }

    /// Lists recent delivery attempts for `webhook_id`, newest first (capped at 100 rows).
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::webhooks::WebhookRepo;
    /// let rows = WebhookRepo::new(repo).list_deliveries(admin, 1, None, 25).await?;
    /// assert!(rows.len() <= 25);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn list_deliveries(
        &self,
        actor: &UserContext,
        webhook_id: u32,
        status_filter: Option<&str>,
        limit: u32,
    ) -> DomainResult<Vec<WebhookDelivery>> {
        actor.require(Permission::SettingsManage)?;
        let deliveries = self.0.table("oxshelf_webhook_deliveries");
        let capped = limit.clamp(1, MAX_DELIVERIES_PER_WEBHOOK);
        let desc = self.0.kind().desc();
        let filter = status_filter
            .map(str::trim)
            .filter(|status| matches!(*status, "succeeded" | "retrying" | "failed"));
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        self.get_on(&mut tx, webhook_id, false).await?;
        let rows = if let Some(status) = filter {
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT id,webhook_id,delivery_id,event,attempt,status,http_status,duration_ms,error_summary,response_excerpt,next_retry_at,created_at FROM {deliveries} WHERE webhook_id=? AND status=? ORDER BY created_at{desc},id DESC LIMIT ?"
            )))
            .bind(webhook_id)
            .bind(status)
            .bind(capped)
            .fetch_all(&mut *tx)
            .await?
        } else {
            crate::db::query_as(AssertSqlSafe(format!(
                "SELECT id,webhook_id,delivery_id,event,attempt,status,http_status,duration_ms,error_summary,response_excerpt,next_retry_at,created_at FROM {deliveries} WHERE webhook_id=? ORDER BY created_at{desc},id DESC LIMIT ?"
            )))
            .bind(webhook_id)
            .bind(capped)
            .fetch_all(&mut *tx)
            .await?
        };
        tx.commit().await?;
        Ok(rows)
    }

    /// Deletes all recorded delivery attempts for `webhook_id`.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::webhooks::WebhookRepo;
    /// let _cleared = WebhookRepo::new(repo).clear_deliveries(admin, 1).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn clear_deliveries(&self, actor: &UserContext, webhook_id: u32) -> DomainResult<u64> {
        actor.require(Permission::SettingsManage)?;
        let deliveries = self.0.table("oxshelf_webhook_deliveries");
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        self.get_on(&mut tx, webhook_id, true).await?;
        let deleted = crate::db::query(AssertSqlSafe(format!(
            "DELETE FROM {deliveries} WHERE webhook_id=?"
        )))
        .bind(webhook_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(deleted.rows_affected())
    }

    pub(crate) async fn max_attempts_for(&self, webhook_id: u32) -> sqlx::Result<u8> {
        let mut db = self.0.pool.acquire().await?;
        Ok(self
            .secret_row_on(&mut db, webhook_id)
            .await?
            .map_or(DEFAULT_WEBHOOK_MAX_ATTEMPTS, |row| {
                row.max_attempts.clamp(1, MAX_WEBHOOK_ATTEMPTS_CAP)
            }))
    }

    /// Returns whether `candidate` matches the currently stored primary signing secret for
    /// `webhook_id` in constant time, verifying permissions under the domain lock.
    ///
    /// ```no_run
    /// # async fn example(repo: &oxshelf_core::repository::Repository, admin: &oxshelf_core::auth::UserContext, key: &oxshelf_core::config::AppKey) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::webhooks::WebhookRepo;
    /// let current = WebhookRepo::new(repo).matches_primary_secret(admin, 1, key, "oxwhsec_demo").await?;
    /// let _ = current;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn matches_primary_secret(
        &self,
        actor: &UserContext,
        webhook_id: u32,
        app_key: &AppKey,
        candidate: &str,
    ) -> DomainResult<bool> {
        actor.require(Permission::SettingsManage)?;
        let mut tx = self.0.begin_domain().await?;
        let fresh = self.0.user_context_on(&mut tx, actor.id()).await?;
        fresh.require(Permission::SettingsManage)?;
        self.get_on(&mut tx, webhook_id, false).await?;
        let row = self.secret_row_on(&mut tx, webhook_id).await?;
        tx.commit().await?;
        let Some(primary_ct) = row.and_then(|row| row.secret_ciphertext) else {
            return Ok(false);
        };
        let current = decrypt_webhook_secret(app_key, webhook_id, &primary_ct)?;
        Ok(bool::from(current.as_bytes().ct_eq(candidate.as_bytes())))
    }

    pub(crate) async fn has_succeeded_delivery(
        &self,
        webhook_id: u32,
        delivery_id: &str,
    ) -> sqlx::Result<bool> {
        let deliveries = self.0.table("oxshelf_webhook_deliveries");
        let found: Option<i64> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT 1 FROM {deliveries} WHERE webhook_id=? AND delivery_id=? AND status='succeeded' LIMIT 1"
        )))
        .bind(webhook_id)
        .bind(delivery_id)
        .fetch_optional(&self.0.pool)
        .await?;
        Ok(found.is_some())
    }

    /// Reads the active webhook endpoint and its signing configuration in a single database query
    /// snapshot, skipping deleted/inactive hooks and failing closed on any non-NULL malformed or
    /// empty ciphertext or missing `APP_KEY`.
    pub(crate) async fn load_active_delivery_target(
        &self,
        webhook_id: u32,
        app_key: Option<&AppKey>,
    ) -> DomainResult<Option<WebhookDeliveryTarget>> {
        let webhooks = self.0.table("webhooks");
        let secrets = self.0.table("oxshelf_webhook_secrets");
        let row: Option<ActiveDeliveryRow> = crate::db::query_as(AssertSqlSafe(format!(
            "SELECT w.endpoint,w.timeout,s.secret_ciphertext,s.previous_secret_ciphertext,s.rotation_expires_at,s.store_response_excerpt,s.max_attempts FROM {webhooks} w LEFT JOIN {secrets} s ON s.webhook_id=w.id WHERE w.id=? AND w.active=TRUE"
        )))
        .bind(webhook_id)
        .fetch_optional(&self.0.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut signing_secrets = Vec::new();
        match (
            row.secret_ciphertext.as_deref(),
            row.previous_secret_ciphertext.as_deref(),
        ) {
            (Some(primary_ct), prev_ct_opt) => {
                let key = app_key.ok_or(DomainError::Invalid(
                    "APP_KEY is required to sign webhook deliveries",
                ))?;
                signing_secrets.push(decrypt_webhook_secret(key, webhook_id, primary_ct)?);
                if let Some(prev_ct) = prev_ct_opt {
                    // Fail closed on ANY non-NULL malformed or empty previous ciphertext,
                    // even if its overlap window has expired or is missing.
                    let prev_secret = decrypt_webhook_secret(key, webhook_id, prev_ct)?;
                    let now = OffsetDateTime::now_utc();
                    if row.rotation_expires_at.is_some_and(|expires| expires > now) {
                        signing_secrets.push(prev_secret);
                    }
                }
            }
            (None, Some(_)) => {
                return Err(DomainError::Invalid("Webhook signing configuration is invalid"));
            }
            (None, None) => {}
        }
        Ok(Some(WebhookDeliveryTarget {
            endpoint: row.endpoint,
            timeout: row.timeout,
            signing_secrets,
            store_response_excerpt: row.store_response_excerpt.unwrap_or(false),
            max_attempts: row
                .max_attempts
                .unwrap_or(DEFAULT_WEBHOOK_MAX_ATTEMPTS)
                .clamp(1, MAX_WEBHOOK_ATTEMPTS_CAP),
        }))
    }

    /// Inserts a delivery log entry with crash-after-send deduplication on `(webhook_id, delivery_id, attempt)`
    /// and enforces the bounded retention cap of 100 rows per webhook.
    pub(crate) async fn record_delivery_attempt_on(
        &self,
        db: &mut DbConn,
        record: NewWebhookDelivery<'_>,
    ) -> sqlx::Result<()> {
        let table = self.0.table("oxshelf_webhook_deliveries");
        let sql = match self.0.kind() {
            DbKind::Sqlite => format!(
                "INSERT OR IGNORE INTO {table} (webhook_id,delivery_id,event,attempt,status,http_status,duration_ms,error_summary,response_excerpt,next_retry_at,created_at) VALUES (?,?,?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP)"
            ),
            DbKind::MySql | DbKind::MariaDb => format!(
                "INSERT IGNORE INTO {table} (webhook_id,delivery_id,event,attempt,status,http_status,duration_ms,error_summary,response_excerpt,next_retry_at,created_at) VALUES (?,?,?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP)"
            ),
            DbKind::Postgres => format!(
                "INSERT INTO {table} (webhook_id,delivery_id,event,attempt,status,http_status,duration_ms,error_summary,response_excerpt,next_retry_at,created_at) VALUES (?,?,?,?,?,?,?,?,?,?,CURRENT_TIMESTAMP) ON CONFLICT (webhook_id,delivery_id,attempt) DO NOTHING"
            ),
        };
        let event: String = record.event.chars().take(MAX_WEBHOOK_EVENT_LEN).collect();
        let error_summary: String = record.error_summary.chars().take(500).collect();
        let excerpt: Option<String> = record
            .response_excerpt
            .map(|text| text.chars().take(512).collect());
        crate::db::query(AssertSqlSafe(sql))
            .bind(record.webhook_id)
            .bind(record.delivery_id)
            .bind(event)
            .bind(record.attempt)
            .bind(record.status)
            .bind(record.http_status)
            .bind(record.duration_ms)
            .bind(error_summary)
            .bind(excerpt)
            .bind(record.next_retry_at)
            .execute(&mut *db)
            .await?;

        let desc = self.0.kind().desc();
        let keep_plus_one: Vec<u64> = crate::db::query_scalar(AssertSqlSafe(format!(
            "SELECT id FROM {table} WHERE webhook_id=? ORDER BY created_at{desc},id DESC LIMIT ?"
        )))
        .bind(record.webhook_id)
        .bind(MAX_DELIVERIES_PER_WEBHOOK + 1)
        .fetch_all(&mut *db)
        .await?;
        if keep_plus_one.len() > MAX_DELIVERIES_PER_WEBHOOK as usize {
            let mut delete = QueryBuilder::new(format!("DELETE FROM {table} WHERE webhook_id="));
            delete.push_bind(record.webhook_id).push(" AND id NOT IN (");
            for (index, id) in keep_plus_one
                .into_iter()
                .take(MAX_DELIVERIES_PER_WEBHOOK as usize)
                .enumerate()
            {
                if index > 0 {
                    delete.push(',');
                }
                delete.push_bind(id);
            }
            delete.push(')');
            delete.build().execute(&mut *db).await?;
        }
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
        let secrets = self.repo.table("oxshelf_webhook_secrets");
        for (id, name) in targets {
            let max_attempts: Option<u8> = crate::db::query_scalar(AssertSqlSafe(format!(
                "SELECT max_attempts FROM {secrets} WHERE webhook_id=?"
            )))
            .bind(id)
            .fetch_optional(&mut *db)
            .await?;
            let delivery_id = Ulid::new().to_string();
            payload["webhook_id"] = json!(id);
            payload["webhook_name"] = json!(name);
            queue
                .enqueue_webhook_delivery_on(
                    db,
                    id,
                    payload.clone(),
                    delivery_id,
                    event.record.event.clone(),
                    max_attempts
                        .unwrap_or(DEFAULT_WEBHOOK_MAX_ATTEMPTS)
                        .clamp(1, MAX_WEBHOOK_ATTEMPTS_CAP),
                )
                .await?;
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
