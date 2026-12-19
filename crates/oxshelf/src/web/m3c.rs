use super::{Failure, Result, WebRequest, admin, forbidden, json, method_not_allowed, missing, wiki};
use axum::{http::Method, response::Response};
use oxshelf_core::{
    access::mfa::AppKeyEncrypter,
    activity::{
        ActivityDispatcher, ActivityEvent, ActivityFuture, ActivityListener, ActivityType, AuditFilters,
        DispatchFuture,
    },
    config::{AppKey, OxShelfConfig},
    models::{Entity, EntityKey, EntityType},
    notifications::{self, DigestCadence, NotificationManager},
    permissions::{Permission, PermissionApplicator},
    repository::Repository,
    settings::SettingsRepo,
    webhooks::{
        DEFAULT_ROTATION_OVERLAP_HOURS, Webhook, WebhookFormatter, WebhookInput, WebhookRepo,
        WebhookSigningState,
    },
};
use oxshelf_lang::{Catalogs, Translator};
use oxshelf_mail::MailConfig;
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use time::OffsetDateTime;

#[derive(Clone)]
pub(super) struct ActivityQueue {
    pub config: std::sync::Arc<OxShelfConfig>,
    pub lang: Catalogs,
    pub mail: Option<std::sync::Arc<MailConfig>>,
    pub wake: std::sync::Arc<tokio::sync::Notify>,
}

impl ActivityDispatcher for ActivityQueue {
    fn enqueue<'a>(
        &'a self,
        repo: &'a Repository,
        db: &'a mut oxshelf_core::db::DbConn,
        event: &'a ActivityEvent,
    ) -> DispatchFuture<'a> {
        Box::pin(async move {
            let text = self
                .lang
                .translate(&format!("activities.{}", event.record.event), &[], None);
            WebhookFormatter::new(repo, &self.config)
                .enqueue_on(db, event, &text)
                .await?;
            if let Some(mail) = &self.mail {
                NotificationManager::new(repo, &self.config, mail)
                    .enqueue_on(db, event)
                    .await?;
            }
            Ok(())
        })
    }
}

impl ActivityListener for ActivityQueue {
    fn on_activity<'a>(&'a self, _: &'a ActivityEvent) -> ActivityFuture<'a> {
        Box::pin(async move { self.wake.notify_one() })
    }
}

impl ActivityQueue {
    pub fn translate_notification(&self, locale: &str, key: &str) -> String {
        self.lang
            .translate(&format!("notifications.{key}"), &[], Some(locale))
    }
}

const WEBHOOK_REVEAL_HKDF_INFO: &[u8] = b"oxshelf-webhook-reveal-v1";
const WEBHOOK_REVEAL_TTL_SECS: i64 = 300;
const WEBHOOK_REVEAL_STALE_SECS: u64 = 600;

#[derive(Serialize, Deserialize)]
struct WebhookRevealPayload {
    secret: String,
    expires_at: i64,
}

fn webhook_reveal_dir(root: &Path) -> PathBuf {
    root.join("storage").join("framework").join("webhook-reveals")
}

fn webhook_reveal_key(session_id: &str, webhook_id: u32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"oxshelf-webhook-reveal-path-v1:");
    hasher.update(session_id.as_bytes());
    hasher.update(b":");
    hasher.update(webhook_id.to_string().as_bytes());
    hex::encode(hasher.finalize())
}

fn webhook_reveal_aad(session_id: &str, user_id: u32, webhook_id: u32) -> String {
    format!("reveal:{session_id}:{user_id}:{webhook_id}")
}

fn random_hex_suffix() -> String {
    let bytes: [u8; 16] = rand::rng().random();
    hex::encode(bytes)
}

fn prune_stale_webhook_reveals(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let cutoff = Duration::from_secs(WEBHOOK_REVEAL_STALE_SECS);
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if let Ok(modified) = meta.modified()
            && now.duration_since(modified).is_ok_and(|age| age > cutoff)
        {
            let _ = fs::remove_file(path);
        }
    }
}

fn store_webhook_secret_reveal(
    root: &Path,
    app_key: &AppKey,
    session_id: &str,
    user_id: u32,
    webhook_id: u32,
    secret: &str,
) -> Result<()> {
    let dir = webhook_reveal_dir(root);
    fs::create_dir_all(&dir).map_err(|_| Failure::Internal)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    prune_stale_webhook_reveals(&dir);

    let payload = WebhookRevealPayload {
        secret: secret.to_owned(),
        expires_at: OffsetDateTime::now_utc().unix_timestamp() + WEBHOOK_REVEAL_TTL_SECS,
    };
    let plaintext = serde_json::to_vec(&payload).map_err(|_| Failure::Internal)?;
    let aad = webhook_reveal_aad(session_id, user_id, webhook_id);
    let ciphertext = AppKeyEncrypter::new(app_key)
        .encrypt_aead(WEBHOOK_REVEAL_HKDF_INFO, aad.as_bytes(), &plaintext)
        .map_err(|_| Failure::Internal)?;

    let key = webhook_reveal_key(session_id, webhook_id);
    let tmp_path = dir.join(format!("{key}.{}.tmp", random_hex_suffix()));
    let final_path = dir.join(format!("{key}.enc"));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> std::io::Result<()> {
        let mut file = options.open(&tmp_path)?;
        file.write_all(ciphertext.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp_path, &final_path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return Err(Failure::Internal);
    }
    Ok(())
}

fn take_webhook_secret_reveal(
    root: &Path,
    app_key: &AppKey,
    session_id: &str,
    user_id: u32,
    webhook_id: u32,
) -> Option<String> {
    let dir = webhook_reveal_dir(root);
    let key = webhook_reveal_key(session_id, webhook_id);
    let final_path = dir.join(format!("{key}.enc"));
    let claim_path = dir.join(format!("{key}.{}.claim", random_hex_suffix()));
    // Atomic rename guarantees cross-process single-winner consumption: concurrent readers
    // race on the same directory entry and at most one succeeds.
    fs::rename(&final_path, &claim_path).ok()?;
    let ciphertext = fs::read_to_string(&claim_path).ok();
    let _ = fs::remove_file(&claim_path);
    let ciphertext = ciphertext?;
    let aad = webhook_reveal_aad(session_id, user_id, webhook_id);
    let plaintext = AppKeyEncrypter::new(app_key)
        .decrypt_aead(WEBHOOK_REVEAL_HKDF_INFO, aad.as_bytes(), ciphertext.trim(), 4096)
        .ok()?;
    let payload: WebhookRevealPayload = serde_json::from_slice(&plaintext).ok()?;
    if payload.expires_at < OffsetDateTime::now_utc().unix_timestamp() || payload.secret.is_empty() {
        return None;
    }
    Some(payload.secret)
}

fn delete_webhook_secret_reveal(root: &Path, session_id: &str, webhook_id: u32) {
    let path = webhook_reveal_dir(root).join(format!("{}.enc", webhook_reveal_key(session_id, webhook_id)));
    let _ = fs::remove_file(path);
}

pub(super) fn allowed(path: &[&str]) -> Option<&'static str> {
    match path {
        ["settings", "audit" | "webhooks"] => Some("GET, HEAD"),
        ["settings", "webhooks", "create"] => Some("GET, HEAD, POST"),
        ["settings", "webhooks", id] if id.parse::<u32>().is_ok() => Some("GET, HEAD, PUT, DELETE"),
        ["settings", "webhooks", id, "delete"] if id.parse::<u32>().is_ok() => Some("GET, HEAD"),
        ["settings", "webhooks", id, "secret"] if id.parse::<u32>().is_ok() => Some("POST"),
        ["my-account", "notifications"] => Some("GET, HEAD, PUT"),
        _ => None,
    }
}

pub(super) fn disallowed_method(path: &[&str], method: &Method) -> Option<&'static str> {
    allowed(path).filter(|allowed| !allowed.split(", ").any(|entry| entry == method.as_str()))
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    match path {
        ["settings", "audit"] => {
            let actor = req.member()?;
            if !actor.has(Permission::SettingsManage) {
                return Err(forbidden());
            }
            let github_refusals = !req.app.config.social().github_allowed_orgs().is_empty();
            let data = audit_data(&req.app.repo, actor, &req.query, &req.ctx.locale, github_refusals).await?;
            req.render("settings.audit", data).await
        }
        ["settings", "webhooks", rest @ ..] => webhooks(req, rest).await,
        ["my-account", "notifications"] => account(req).await,
        _ => Err(missing()),
    }
}

fn page(req: &WebRequest<'_>) -> u32 {
    req.query
        .text("page")
        .parse::<u32>()
        .unwrap_or(1)
        .clamp(1, 1_000_000)
}

fn link(query_params: &super::QueryParams, path: &str, set: (&str, &str)) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (field, value) in query_params.iter() {
        if field != "page" && field != set.0 {
            query.append_pair(field, value);
        }
    }
    if !set.1.is_empty() {
        query.append_pair(set.0, set.1);
    }
    let query = query.finish();
    if query.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{query}")
    }
}

fn pagination(req: &WebRequest<'_>, path: &str, more: bool) -> Value {
    let page = page(req);
    if page == 1 && !more {
        return json!({});
    }
    json!({
        "links":[{"label":page,"active":true}],
        "previous": (page>1).then(||link(&req.query,path,("page",&(page-1).to_string()))),
        "next": more.then(||link(&req.query,path,("page",&(page+1).to_string())))
    })
}

async fn entity_view(repo: &Repository, row: &Entity) -> Result<Value> {
    let parent = if let Some(id) = row.book_id {
        repo.audit_entity(EntityKey::new(id, EntityType::Book)).await?
    } else {
        None
    };
    Ok(wiki::entity_view(
        row,
        parent.as_ref().map_or("", |row| &row.slug),
        false,
    ))
}

pub(super) async fn audit_data(
    repo: &Repository,
    actor: &oxshelf_core::auth::UserContext,
    query_params: &super::QueryParams,
    locale: &str,
    github_refusals: bool,
) -> Result<Value> {
    let path = "/settings/audit";
    let query = |key| query_params.text(key);
    let filters = AuditFilters {
        event: query("event"),
        user: query("user"),
        date_from: query("date_from"),
        date_to: query("date_to"),
        ip: query("ip"),
        by_type: query("sort") == "type",
        ascending: query("order") == "asc",
        page: query("page").parse::<u32>().unwrap_or(1).clamp(1, 1_000_000),
    };
    let page = filters.page;
    let sort = if filters.by_type { "type" } else { "created_at" };
    let order = if filters.ascending { "asc" } else { "desc" };
    let (rows, more) = repo.audit_page(actor, filters).await?;
    let mut profile_ids: Vec<u32> = rows
        .iter()
        .filter_map(|row| u32::try_from(row.user_id).ok())
        .collect();
    if let Ok(id) = query("user").parse::<u32>() {
        profile_ids.push(id);
    }
    let profiles = repo.user_profiles_by_ids(&profile_ids).await?;
    let now = jiff::ZonedDateTime::now();
    let enrich_user = |user: &oxshelf_core::models::User| {
        let mut view = admin::user_view(user, &[]);
        if let Some(info) = profiles.get(&user.id)
            && let Some(map) = view.as_object_mut()
        {
            admin::apply_profile_info(map, info, &now, locale);
        }
        view
    };
    let filtered_user = match query("user").parse() {
        Ok(id) => repo.user(id).await?.map(|user| enrich_user(&user)),
        Err(_) => None,
    };
    let mut activity = Vec::with_capacity(rows.len());
    for row in rows {
        let loggable = if let (Some(id), Some(kind)) = (
            row.loggable_id,
            row.loggable_type
                .as_ref()
                .and_then(|kind| EntityType::try_from(kind.clone()).ok()),
        ) {
            match repo.audit_entity(EntityKey::new(id, kind)).await? {
                Some(entity) => entity_view(repo, &entity).await?,
                None => Value::Null,
            }
        } else {
            Value::Null
        };
        let user = if let Ok(id) = u32::try_from(row.user_id)
            && repo.audit_user_created_at(id).await? <= row.created_at
        {
            repo.user(id).await?.map(|user| enrich_user(&user))
        } else {
            None
        };
        let when = row.created_at.map(|time| time.to_string());
        activity.push(json!({
            "id":row.id, "type":row.event, "ip":row.ip, "detail":row.detail,"user_id":row.user_id,
            "created_at":when,"created_at_absolute":when,"user":user.map(|mut user|{user["created_at"]=json!(when);user}),
            "loggable":loggable,"is_for_entity": row.event.starts_with("page_") || row.event.starts_with("chapter_")
              || row.event.starts_with("book_") || row.event.starts_with("bookshelf_") || row.event=="commented_on" || row.event=="permissions_update"
        }));
    }
    let mut types = ActivityType::all().to_vec();
    if github_refusals {
        types.push(ActivityType::AUTH_LOGIN_REFUSED);
    }
    let urls: serde_json::Map<_, _> = types
        .iter()
        .map(|event| {
            (
                (*event).to_owned(),
                json!(link(query_params, path, ("event", event))),
            )
        })
        .collect();
    let pagination = if page == 1 && !more {
        json!({})
    } else {
        json!({
            "links": [{"label": page, "active": true}],
            "previous": (page > 1).then(|| link(query_params, path, ("page", &(page - 1).to_string()))),
            "previous_page": page - 1,
            "next": more.then(|| link(query_params, path, ("page", &(page + 1).to_string()))),
            "next_page": page + 1,
        })
    };
    Ok(json!({
        "activities":activity,"activities_pagination":pagination,
        "filters":{"event":query("event"),"user":query("user"),"date_from":query("date_from"),"date_to":query("date_to"),"ip":query("ip")},
        "filtered_user":filtered_user,"activity_types":types,"audit_filter_all_url":link(query_params,path,("event","")),"audit_filter_urls":urls,
        "page_title":"Audit Log",
        "list_options":{"sort_control":{"type":"audit","sort":sort,"order":order,"use_query":true,"audit_wire":true,"options":{"created_at":"Date","type":"Event"}}}
    }))
}

fn webhook_view(hook: &Webhook, events: Vec<String>) -> Value {
    let called = hook.last_called_at.map(|time| time.to_string());
    let errored = hook.last_errored_at.map(|time| time.to_string());
    json!({
        "id":hook.id,"name":hook.name,"active":hook.active,"endpoint":hook.endpoint,
        "url":format!("/settings/webhooks/{}",hook.id),"timeout":hook.timeout,"last_error":hook.last_error,
        "last_called_at":called,"last_called_at_absolute":called,"last_called_at_relative":called,
        "last_errored_at":errored,"last_errored_at_absolute":errored,"last_errored_at_relative":errored,
        "tracked_events_count":events.len(),"events":events
    })
}

fn signing_view(state: &WebhookSigningState, app_key_configured: bool) -> Value {
    json!({
        "has_secret": state.has_secret,
        "has_previous_secret": state.has_previous_secret,
        "rotation_active": state.rotation_active,
        "rotation_expires_at": state.rotation_expires_at.map(|ts| ts.to_string()),
        "store_response_excerpt": state.store_response_excerpt,
        "max_attempts": state.max_attempts,
        "app_key_configured": app_key_configured,
    })
}

async fn webhooks(req: &mut WebRequest<'_>, rest: &[&str]) -> Result<Response> {
    if !req.member()?.has(Permission::SettingsManage) {
        return Err(forbidden());
    }
    let actor = req.member()?;
    let repo = WebhookRepo::new(&req.app.repo);
    let get = matches!(req.method, Method::GET | Method::HEAD);
    let path = "/settings/webhooks";
    let types = ActivityType::all();
    match rest {
        [] if get => {
            let search = req.query.text("search").trim().to_lowercase();
            let (sort, descending) = super::wiki::preferred_sort(req, "webhooks", "name", false);
            let mut rows = repo.list(actor).await?;
            rows.retain(|row| {
                row.name.to_lowercase().contains(&search) || row.endpoint.to_lowercase().contains(&search)
            });
            match sort {
                "endpoint" => rows.sort_by(|a, b| a.endpoint.cmp(&b.endpoint)),
                "created_at" => rows.sort_by_key(|row| row.created_at),
                "updated_at" => rows.sort_by_key(|row| row.updated_at),
                "active" => rows.sort_by_key(|row| row.active),
                _ => {}
            }
            if descending {
                rows.reverse();
            }
            let mut rows = rows.into_iter().skip((page(req) as usize - 1) * 20);
            let mut hooks = Vec::new();
            for hook in rows.by_ref().take(20) {
                hooks.push(webhook_view(&hook, repo.events(actor, hook.id).await?));
            }
            let mut list_options = super::wiki::preferred_list_options("webhooks", sort, descending);
            list_options["search"] = json!(search);
            req.render("settings.webhooks.index", json!({
                "webhooks":hooks,"webhooks_pagination":pagination(req,path,rows.next().is_some()),
                "page_title":"Webhooks",
                "list_options":list_options,
            }))
            .await
        }
        ["create"] if get => {
            req.render(
                "settings.webhooks.create",
                json!({"activity_types":types,"model":{"timeout":3,"active":true},"page_title":"Create New Webhook"}),
            )
            .await
        }
        ["create"] if req.method == Method::POST => save_webhook(req, None).await,
        [id, "secret"] if req.method == Method::POST => {
            let id: u32 = id.parse().map_err(|_| missing())?;
            manage_webhook_secret(req, id).await
        }
        [id] | [id, "delete"] => {
            let id: u32 = id.parse().map_err(|_| missing())?;
            if !get && rest.len() == 1 {
                if req.method == Method::PUT {
                    return save_webhook(req, Some(id)).await;
                }
                if req.method == Method::DELETE {
                    repo.delete(actor, id).await?;
                    if let Some(session_id) = req.session_id.as_deref() {
                        delete_webhook_secret_reveal(&req.app.root, session_id, id);
                    }
                    return Ok(req.redirect(path));
                }
                return Err(method_not_allowed());
            }
            let webhook = repo.get(actor, id).await?;
            let webhook_json = webhook_view(&webhook, repo.events(actor, id).await?);
            if rest.len() == 2 {
                return req
                    .render(
                        "settings.webhooks.delete",
                        json!({"webhook": webhook_json, "activity_types": types, "page_title": "Delete Webhook"}),
                    )
                    .await;
            }
            let signing = repo.signing_state(actor, id).await?;
            let app_key = req.app.config.app_key();
            let generated_secret = if req.method == Method::GET
                && !super::inertia::is_version_mismatch(req)
                && let (Some(key), Some(session_id)) = (app_key, req.session_id.as_deref())
                && let Some(candidate) =
                    take_webhook_secret_reveal(&req.app.root, key, session_id, actor.id(), id)
                && repo
                    .matches_primary_secret(actor, id, key, &candidate)
                    .await
                    .unwrap_or(false)
            {
                Some(candidate)
            } else {
                None
            };
            let deliveries: Vec<Value> = repo
                .list_deliveries(actor, id, None, 50)
                .await?
                .into_iter()
                .map(|row| {
                    json!({
                        "delivery_id": row.delivery_id,
                        "event": row.event,
                        "attempt": row.attempt,
                        "status": row.status,
                        "http_status": row.http_status,
                        "duration_ms": row.duration_ms,
                        "error_summary": row.error_summary,
                        "next_retry_at": row.next_retry_at.map(|t| t.to_string()),
                        "response_excerpt": row.response_excerpt,
                    })
                })
                .collect();
            req.render(
                "settings.webhooks.edit",
                json!({
                    "webhook": webhook_json,
                    "signing": signing_view(&signing, app_key.is_some()),
                    "generated_secret": generated_secret,
                    "deliveries": deliveries,
                    "activity_types": types,
                    "page_title": "Edit Webhook",
                }),
            )
            .await
        }
        _ => Err(missing()),
    }
}

async fn manage_webhook_secret(req: &mut WebRequest<'_>, id: u32) -> Result<Response> {
    let actor = req.member()?.clone();
    let repo = WebhookRepo::new(&req.app.repo);
    let action = req.form.text("action").trim().to_owned();
    let edit_url = format!("/settings/webhooks/{id}");
    match action.as_str() {
        "generate" => {
            let key = req.app.config.app_key().ok_or(Failure::Invalid(
                "APP_KEY must be configured to enable webhook signing",
            ))?;
            let session_id = req.session_id.as_deref().ok_or(Failure::Internal)?;
            let secret = repo.generate_secret(&actor, id, key).await?;
            if repo
                .matches_primary_secret(&actor, id, key, secret.as_str())
                .await
                .unwrap_or(false)
            {
                if store_webhook_secret_reveal(
                    &req.app.root,
                    key,
                    session_id,
                    actor.id(),
                    id,
                    secret.as_str(),
                )
                .is_ok()
                {
                    req.flash(
                        "success",
                        "Webhook signing secret generated. Copy it now — it will not be shown again.",
                    );
                } else {
                    req.flash(
                        "error",
                        "Webhook signing secret was saved, but one-time display staging failed. Regenerate or rotate to view a new secret.",
                    );
                }
            }
        }
        "rotate" => {
            let key = req.app.config.app_key().ok_or(Failure::Invalid(
                "APP_KEY must be configured to rotate webhook signing",
            ))?;
            let session_id = req.session_id.as_deref().ok_or(Failure::Internal)?;
            let overlap_hours = match req.form.get("overlap_hours").map(str::trim) {
                Some("") | None => DEFAULT_ROTATION_OVERLAP_HOURS,
                Some(raw) => raw.parse::<u32>().map_err(|_| {
                    Failure::Invalid("Rotation overlap window must be between 1 and 168 hours")
                })?,
            };
            let secret = repo.rotate_secret(&actor, id, key, overlap_hours).await?;
            if repo
                .matches_primary_secret(&actor, id, key, secret.as_str())
                .await
                .unwrap_or(false)
            {
                if store_webhook_secret_reveal(
                    &req.app.root,
                    key,
                    session_id,
                    actor.id(),
                    id,
                    secret.as_str(),
                )
                .is_ok()
                {
                    req.flash(
                        "success",
                        "Webhook signing secret rotated. Both secrets will sign deliveries during the overlap window.",
                    );
                } else {
                    req.flash(
                        "error",
                        "Webhook signing secret was rotated, but one-time display staging failed. Rotate again to view a new secret.",
                    );
                }
            }
        }
        "finalize" => {
            repo.finalize_rotation(&actor, id).await?;
            req.flash(
                "success",
                "Secret rotation finalized. Previous signing secret has been dropped.",
            );
        }
        "revoke" => {
            repo.revoke_secret(&actor, id).await?;
            if let Some(session_id) = req.session_id.as_deref() {
                delete_webhook_secret_reveal(&req.app.root, session_id, id);
            }
            req.flash(
                "success",
                "Webhook signing secret revoked. Deliveries are now unsigned.",
            );
        }
        "options" => {
            let store_response_excerpt =
                matches!(req.form.get("store_response_excerpt"), Some("true" | "1" | "on"));
            let max_attempts = req
                .form
                .text("max_attempts")
                .trim()
                .parse::<u8>()
                .map_err(|_| Failure::Invalid("Webhook maximum attempts must be between 1 and 10"))?;
            repo.update_delivery_options(&actor, id, store_response_excerpt, max_attempts)
                .await?;
            req.flash("success", "Webhook delivery options updated.");
        }
        _ => return Err(Failure::Invalid("Unsupported webhook secret action")),
    }
    Ok(req.redirect(&edit_url))
}

async fn save_webhook(req: &mut WebRequest<'_>, id: Option<u32>) -> Result<Response> {
    let repo = WebhookRepo::new(&req.app.repo);
    let events: Vec<_> = req
        .form
        .0
        .iter()
        .filter_map(|(key, value)| {
            (key.starts_with("events[") && key.ends_with(']')).then_some(value.as_str())
        })
        .collect();
    let active = match req.form.get("active") {
        Some("true" | "1") => true,
        Some("false" | "0") => false,
        _ => return Err(Failure::Invalid("Webhook active status is required")),
    };
    let timeout = req
        .form
        .text("timeout")
        .parse()
        .map_err(|_| Failure::Invalid("Webhook timeout must be between 1 and 600 seconds"))?;
    let input = WebhookInput {
        name: req.form.text("name"),
        endpoint: req.form.text("endpoint"),
        events: &events,
        active,
        timeout,
    };
    repo.save(req.member()?, id, input).await?;
    Ok(req.redirect("/settings/webhooks"))
}

async fn account(req: &mut WebRequest<'_>) -> Result<Response> {
    let actor = req.member()?;
    if !actor.has(Permission::ReceiveNotifications) {
        return Err(forbidden());
    }
    let repo = &req.app.repo;
    let path = "/my-account/notifications";
    if req.method == Method::PUT {
        let changes: Vec<_> = notifications::PREFERENCES
            .iter()
            .filter_map(|&pref| {
                let field = format!("preferences[{pref}]");
                req.form
                    .get(&field)
                    .filter(|value| !value.is_empty())
                    .map(|value| (pref, matches!(value, "true" | "1")))
            })
            .collect();
        if changes.is_empty()
            || notifications::PREFERENCES
                .iter()
                .any(|pref| req.form.get(&format!("preferences[{pref}]")) == Some(""))
        {
            return Err(Failure::Invalid("Notification preferences are required"));
        }
        let digest_cadence = match req.form.get("digest_cadence") {
            Some(raw) => Some(DigestCadence::parse(raw).ok_or(Failure::Invalid(
                "Digest cadence must be immediate, hourly, or daily",
            ))?),
            None => None,
        };
        SettingsRepo::new(repo)
            .update_notification_preferences(actor, &changes)
            .await?;
        if let Some(cadence) = digest_cadence {
            SettingsRepo::new(repo)
                .update_digest_cadence(actor, cadence)
                .await?;
        }
        req.flash("success", "Notification preferences have been updated!");
        return Ok(req.redirect(path));
    }
    let mut preferences = json!({});
    for pref in notifications::PREFERENCES {
        preferences[format!("notify_on_{}", pref.replace('-', "_"))] =
            json!(notifications::preference(repo, actor.id(), pref).await?);
    }
    let digest_cadence = notifications::digest_cadence(repo, actor.id()).await?;
    let mut watches = notifications::visible_watches(repo, actor)
        .await?
        .into_iter()
        .skip((page(req) as usize - 1) * 20);
    let mut projected = Vec::new();
    for (row, level) in watches.by_ref().take(20) {
        let name = match level {
            0 => "ignore",
            1 => "new",
            2 => "updates",
            _ => "comments",
        };
        let mut book_slug = None;
        if let Some(id) = row.book_id
            && let Some(book) = repo.entity(EntityKey::new(id, EntityType::Book)).await?
            && PermissionApplicator::new(repo, actor)
                .check_ownable_user_access(&book, Permission::View)
                .await?
        {
            book_slug = Some(book.slug);
        }
        let mut view = wiki::entity_view(&row, book_slug.as_deref().unwrap_or_default(), false);
        if book_slug.is_none() {
            match row.key.kind {
                EntityType::Page => view["url"] = json!(format!("/link/{}", row.key.id)),
                EntityType::Chapter => view["url"] = Value::Null,
                _ => {}
            }
        }
        projected.push(json!({"watchable":view,"ignoring":level==0,"level_name":name}));
    }
    req.render(
        "users.account.notifications",
        json!({
            "category":"notifications","preferences":preferences,"digest_cadence":digest_cadence.as_str(),"watches":projected,
            "watches_pagination":pagination(req,path,watches.next().is_some()),
            "page_title":"Notification Preferences"
        }),
    )
    .await
}
