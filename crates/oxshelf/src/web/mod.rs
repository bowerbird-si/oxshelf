mod admin;
mod api;
mod api_docs;
mod api_tokens_web;
mod auth;
mod block_editor;
mod duplicates;
mod github;
mod graph;
mod inertia;
mod inertia_api;
mod input;
mod ldap;
mod m2;
mod m3c;
mod m4a_exports;
mod m4b_imports;
mod m4c_themes;
mod mcp;
mod mcp_oauth;
mod mcp_tools;
mod meta;
mod mfa;
mod oidc;
mod openapi;
mod saml2;
mod social;
mod wiki;

use self::input::{Fields, ParsedBody, QueryParams, UploadLimiter, UploadPermit, UploadedFile};
use crate::Services;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{Html, IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use oxshelf_core::{
    DomainError,
    auth::UserContext,
    config::OxShelfConfig,
    entities::ContentOptions,
    permissions::Permission,
    repository::Repository,
    search::{EmbeddingProvider, HttpEmbeddingProvider},
    settings::{SettingsRepo, coerce, default_value},
};
use oxshelf_lang::LocaleManager;
use oxshelf_lang::Translator as _;
use oxshelf_views::{RenderRequestContext, ViewEngine, ViewError, resolve_public_asset};
use rand::{
    RngExt,
    distr::{Alphanumeric, SampleString},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    io::Read,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

/// Application state for the mounted wiki, including the session and mail adapters.
///
/// ```no_run
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let root = std::path::Path::new(".");
/// let config = oxshelf_core::config::OxShelfConfig::load(".env")?;
/// let (repo, _) = oxshelf::boot_database(&config).await?;
/// let services = oxshelf::Services::load(&config, root)?;
/// let app = oxshelf::WebApp::new(config, repo, services, root)?;
/// let router = oxshelf::web_router(app);
/// # Ok(())
/// # }
/// ```
pub struct WebApp {
    config: Arc<OxShelfConfig>,
    repo: Repository,
    services: Services,
    views: ViewEngine,
    inertia_assets: inertia::InertiaAssets,
    public: PathBuf,
    theme: m4c_themes::ActiveTheme,
    root: PathBuf,
    media_storage: oxshelf_core::media::MediaStorage,
    secure: bool,
    locks: [tokio::sync::Mutex<()>; 64],
    session_io: Arc<tokio::sync::RwLock<()>>,
    next_gc: std::sync::Mutex<Instant>,
    mcp_documents: Arc<dyn mcp_oauth::DocumentSource>,
    mcp_limits: std::sync::Mutex<mcp_oauth::Limits>,
    next_mcp_gc: std::sync::Mutex<Instant>,
    next_cache_gc: std::sync::Mutex<Instant>,
    auth_limits: std::sync::Mutex<auth::Limits>,
    mfa_limits: std::sync::Mutex<oxshelf_core::access::mfa::MfaVerificationLimiter>,
    api_limits: std::sync::Mutex<api::Limits>,
    export_limits: std::sync::Mutex<m4a_exports::WebLimits>,
    saml2_acs_max_entries: usize,
    saml2_acs_max_bytes: usize,
    reset_jobs: Arc<tokio::sync::Semaphore>,
    upload_limiter: UploadLimiter,
    job_pump: tokio::sync::Mutex<()>,
    activity_queue: m3c::ActivityQueue,
    ssr_validator: oxshelf_core::ssr::SsrUrlValidator,
    embeddings: Option<Arc<dyn EmbeddingProvider>>,
    embeddings_enabled: Arc<AtomicBool>,
    oidc_transport: Option<Arc<dyn laravel_rust_oidc_core::HttpTransport>>,
    social_transport: Option<Arc<dyn laravel_rust_socialite_providers_core::HttpTransport>>,
    github_check_deadline: Duration,
    unix_clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ldap_transport: Option<Arc<dyn laravel_rust_ldap_core::LdapTransport>>,
    saml2_metadata_fetcher: Option<Arc<dyn oxshelf_core::access::saml2::Saml2MetadataFetcher>>,
    oidc_discovery_lock: tokio::sync::Mutex<()>,
    saml2_metadata_lock: tokio::sync::Mutex<()>,
}

impl WebApp {
    /// Loads the confined view tree and applies runtime options to the repository.
    ///
    /// ```no_run
    /// # fn example(config: oxshelf_core::config::OxShelfConfig, repo: oxshelf_core::repository::Repository, services: oxshelf::Services) -> Result<(), oxshelf_views::ViewError> {
    /// let app = oxshelf::WebApp::new(config, repo, services, std::path::Path::new("."))?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(
        config: OxShelfConfig,
        repo: Repository,
        services: Services,
        root: &Path,
    ) -> std::result::Result<Self, ViewError> {
        config
            .validate_server_transport()
            .map_err(std::io::Error::other)?;
        let mcp_documents =
            laravel_rust_mcp_oauth::fetch::HttpDocuments::new().map_err(std::io::Error::other)?;
        let theme = m4c_themes::ActiveTheme::load(&config, root)?;
        let assets = services.assets.clone();
        let views =
            ViewEngine::with_theme_modules(assets.root(), theme.root.as_deref(), &theme.module_roots)?;
        let secure = config.url(&[]).is_ok_and(|url| url.scheme() == "https")
            || config
                .get("SESSION_SECURE_COOKIE")
                .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "true" | "(true)" | "1"));
        let upload_limiter = UploadLimiter::new(
            config.upload_spool_limit_bytes(),
            config.file_upload_limit_bytes(),
        )
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "FILE_UPLOAD_SIZE_LIMIT exceeds OXSHELF_UPLOAD_SPOOL_LIMIT_MIB",
            )
        })?;
        let media_storage = oxshelf_core::media::MediaStorage::new(&config, root)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
        let social_transport = if config.social().github_allowed_orgs().is_empty() {
            None
        } else {
            Some(Arc::new(
                laravel_rust_socialite_providers_core::ReqwestTransport::new()
                    .map_err(std::io::Error::other)?,
            ) as _)
        };
        let config = Arc::new(config);
        let activity_queue = m3c::ActivityQueue {
            wake: Default::default(),
            config: config.clone(),
            lang: oxshelf_lang::Catalogs::load_layered(
                assets.root().join("lang"),
                theme.lang_roots().iter().map(PathBuf::as_path),
                config.get("APP_LANG").unwrap_or("en"),
            )?,
            mail: oxshelf_mail::MailConfig::from_env(|key| config.get(key))
                .ok()
                .map(Arc::new),
        };
        let public = assets.root().join("public");
        let inertia_assets = inertia::InertiaAssets::load(&public);
        let embeddings: Option<Arc<dyn EmbeddingProvider>> =
            HttpEmbeddingProvider::from_config(config.embeddings()).map(|p| Arc::new(p) as _);
        let embeddings_enabled = Arc::new(AtomicBool::new(embeddings.is_some()));
        Ok(Self {
            media_storage,
            ssr_validator: oxshelf_core::ssr::SsrUrlValidator::from_config(&config),
            embeddings,
            embeddings_enabled: embeddings_enabled.clone(),
            job_pump: Default::default(),
            repo: crate::domain_repository::configure(repo, &config, embeddings_enabled)
                .with_activity_dispatcher(activity_queue.clone())
                .with_activity_listener(activity_queue.clone()),
            config,
            activity_queue,
            services,
            views,
            inertia_assets,
            theme,
            public,
            root: root.to_path_buf(),
            secure,
            locks: std::array::from_fn(|_| tokio::sync::Mutex::new(())),
            session_io: Default::default(),
            next_gc: std::sync::Mutex::new(Instant::now()),
            mcp_documents: Arc::new(mcp_oauth::ErasedDocuments(Arc::new(mcp_documents))),
            mcp_limits: Default::default(),
            next_mcp_gc: std::sync::Mutex::new(Instant::now() + Duration::from_secs(600)),
            next_cache_gc: std::sync::Mutex::new(Instant::now()),
            auth_limits: Default::default(),
            mfa_limits: Default::default(),
            api_limits: Default::default(),
            export_limits: Default::default(),
            saml2_acs_max_entries: oxshelf_core::access::saml2::SAML2_ACS_MAX_ENTRIES,
            saml2_acs_max_bytes: oxshelf_core::access::saml2::SAML2_ACS_MAX_TOTAL_BYTES,
            reset_jobs: Arc::new(tokio::sync::Semaphore::new(16)),
            upload_limiter,
            oidc_transport: None,
            social_transport,
            github_check_deadline: Duration::from_secs(10),
            unix_clock: Arc::new(|| mfa::now_unix().try_into().unwrap_or_default()),
            ldap_transport: None,
            saml2_metadata_fetcher: None,
            oidc_discovery_lock: tokio::sync::Mutex::new(()),
            saml2_metadata_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Replaces the semantic embeddings provider (code-level test or custom provider injection)
    /// and enables automatic background embedding jobs for page mutations.
    ///
    /// ```no_run
    /// # fn example(app: oxshelf::WebApp, provider: std::sync::Arc<dyn oxshelf_core::search::EmbeddingProvider>) -> oxshelf::WebApp {
    /// app.with_embedding_provider(provider)
    /// # }
    /// ```
    pub fn with_embedding_provider(mut self, provider: Arc<dyn EmbeddingProvider>) -> Self {
        self.embeddings = Some(provider);
        self.embeddings_enabled.store(true, Ordering::Relaxed);
        self
    }

    pub(super) fn embedding_provider(&self) -> Option<&dyn EmbeddingProvider> {
        self.embeddings.as_deref()
    }

    /// Replaces the outbound HTTP transport used for OIDC discovery, JWKS, token, and UserInfo
    /// requests while keeping OxShelf's HTTPS, timeout, redirect, Content-Type, and byte caps.
    pub fn with_oidc_transport(mut self, transport: Arc<dyn laravel_rust_oidc_core::HttpTransport>) -> Self {
        self.oidc_transport = Some(transport);
        self
    }

    /// Replaces the outbound HTTP transport used for Socialite OAuth 2.0 and OAuth 1.0a drivers.
    pub fn with_social_transport(
        mut self,
        transport: Arc<dyn laravel_rust_socialite_providers_core::HttpTransport>,
    ) -> Self {
        self.social_transport = Some(transport);
        self
    }

    /// Replaces the deadlines for GitHub membership and verified-email lookups.
    /// Each lookup receives its own budget. This is useful with a fake transport in tests.
    ///
    /// ```no_run
    /// # fn example(app: oxshelf::WebApp) -> oxshelf::WebApp {
    /// app.with_github_check_deadline(std::time::Duration::from_millis(100))
    /// # }
    /// ```
    pub fn with_github_check_deadline(mut self, deadline: Duration) -> Self {
        self.github_check_deadline = deadline;
        self
    }

    /// Overrides the UTC Unix-seconds clock used for authentication evidence and sign-in codes.
    ///
    /// ```no_run
    /// # fn example(app: oxshelf::WebApp) -> oxshelf::WebApp {
    /// app.with_clock(|| 1_800_000_000)
    /// # }
    /// ```
    pub fn with_clock(mut self, clock: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        self.unix_clock = Arc::new(clock);
        self
    }

    /// Replaces the outbound LDAP transport (code-level test injection only; never from config).
    pub fn with_ldap_transport(mut self, transport: Arc<dyn laravel_rust_ldap_core::LdapTransport>) -> Self {
        self.ldap_transport = Some(transport);
        self
    }

    /// Replaces the outbound SAML2 IdP metadata fetcher used when `SAML2_AUTOLOAD_METADATA=true`
    /// (code-level test injection only; production always uses DNS-pinned `SsrUrlValidator`).
    pub fn with_saml2_metadata_fetcher(
        mut self,
        fetcher: Arc<dyn oxshelf_core::access::saml2::Saml2MetadataFetcher>,
    ) -> Self {
        self.saml2_metadata_fetcher = Some(fetcher);
        self
    }

    /// Configures maximum concurrent outstanding SAML2 ACS handoff entry count and cumulative
    /// byte budget enforced against the shared cache store (defaults to `SAML2_ACS_MAX_ENTRIES`
    /// and `SAML2_ACS_MAX_TOTAL_BYTES`).
    pub fn with_saml2_acs_limits(mut self, max_entries: usize, max_bytes: usize) -> Self {
        self.saml2_acs_max_entries = max_entries;
        self.saml2_acs_max_bytes = max_bytes;
        self
    }

    /// Replaces the hardened HTTP metadata fetcher, for example with canned documents in tests.
    ///
    /// The published OAuth crate's `Documents` trait is not object-safe, so this method
    /// accepts an `Arc<D>` and erases the concrete fetcher internally.
    ///
    /// ```
    /// # fn example(app: oxshelf::WebApp) -> oxshelf::WebApp {
    /// use laravel_rust_mcp_oauth::fetch::FakeDocuments;
    /// app.with_mcp_documents(std::sync::Arc::new(FakeDocuments::default()))
    /// # }
    /// ```
    pub fn with_mcp_documents<D: laravel_rust_mcp_oauth::fetch::Documents + 'static>(
        mut self,
        documents: Arc<D>,
    ) -> Self {
        self.mcp_documents = Arc::new(mcp_oauth::ErasedDocuments(documents));
        self
    }

    /// Sweeps expired entries from the application cache without removing any live entry.
    pub fn prune_expired_cache(&self) -> std::io::Result<usize> {
        self.services.cache.prune_expired()
    }

    /// Runs one bounded batch of ready jobs, sharing the background pump's lock.
    ///
    /// The count does not include jobs already processed by the background pump.
    pub async fn drain_jobs(&self) -> sqlx::Result<usize> {
        let _hold = self.job_pump.lock().await;
        let worker =
            oxshelf_core::jobs::JobWorker::new(&self.repo, &self.ssr_validator, self.services.mail.as_ref())
                .with_app_key(self.config.app_key())
                .with_import_storage(&self.media_storage)
                .with_embeddings(self.embedding_provider());
        let translate = |locale: &str, key: &str| self.activity_queue.translate_notification(locale, key);
        let worker = if let Some(mail) = &self.activity_queue.mail {
            worker.with_notifications(
                oxshelf_core::notifications::NotificationManager::new(&self.repo, &self.config, mail),
                &translate,
            )
        } else {
            worker
        };
        worker.drain(64).await
    }

    /// Flushes queued watch digest emails for `cadence` (`Hourly` or `Daily`), re-verifying
    /// recipient permissions and watches at send time.
    ///
    /// ```no_run
    /// # async fn example(app: &oxshelf::WebApp) -> oxshelf_core::DomainResult<()> {
    /// use oxshelf_core::notifications::DigestCadence;
    /// let summary = app.flush_watch_digests(DigestCadence::Hourly).await?;
    /// assert_eq!(summary.cadence, "hourly");
    /// # Ok(())
    /// # }
    /// ```
    pub async fn flush_watch_digests(
        &self,
        cadence: oxshelf_core::notifications::DigestCadence,
    ) -> oxshelf_core::DomainResult<oxshelf_core::notifications::DigestFlushSummary> {
        let _hold = self.job_pump.lock().await;
        let Some(mail_config) = &self.activity_queue.mail else {
            return Ok(oxshelf_core::notifications::DigestFlushSummary {
                cadence: cadence.as_str().to_owned(),
                ..Default::default()
            });
        };
        let translate = |locale: &str, key: &str| self.activity_queue.translate_notification(locale, key);
        oxshelf_core::notifications::NotificationManager::new(&self.repo, &self.config, mail_config)
            .flush_digests(cadence, &translate, self.services.mail.as_ref())
            .await
    }

    /// Builds a router with manually managed queue processing.
    ///
    /// Call [Self::drain_jobs] to run jobs, or use [web_router] to start a background worker.
    pub fn manual_queue_router(self: &Arc<Self>) -> Router {
        Router::new().fallback(serve).with_state(self.clone())
    }

    fn cookie_name(&self) -> &str {
        self.config.session_cookie_name()
    }

    async fn lock_session(&self, id: &str) -> tokio::sync::MutexGuard<'_, ()> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        id.hash(&mut h);
        self.locks[(h.finish() % self.locks.len() as u64) as usize]
            .lock()
            .await
    }

    fn mount(&self) -> &str {
        self.config.mount_path()
    }

    fn location(&self, path: &str) -> String {
        format!("{}{path}", self.mount())
    }

    pub(super) fn uses_v2_shell(&self) -> bool {
        !self.theme.has_legacy_view_overrides()
    }

    pub(super) fn scripts_filtered(&self) -> bool {
        m4c_themes::scripts_filtered(&self.config)
    }
}

/// Builds the full web router with every endpoint confined to the configured mount.
///
/// ```
/// # fn routes(app: oxshelf::WebApp) -> axum::Router {
/// oxshelf::web_router(app)
/// # }
/// ```
pub fn web_router(state: WebApp) -> Router {
    let state = Arc::new(state);
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let app = Arc::downgrade(&state);
        let wake = state.activity_queue.wake.clone();
        runtime.spawn(async move {
            loop {
                tokio::select! {
                    () = wake.notified() => {}
                    () = tokio::time::sleep(Duration::from_secs(2)) => {}
                }
                let Some(app) = app.upgrade() else {
                    break;
                };
                if app.drain_jobs().await.is_err() {
                    eprintln!("OxShelf job queue could not be processed");
                }
                maybe_spawn_cache_gc(&app);
                mcp_oauth::maybe_prune(&app);
            }
        });
    }
    let status_path: Arc<str> = Arc::from(state.location("/status"));
    state
        .manual_queue_router()
        .layer(axum::middleware::from_fn(move |request, next| {
            crate::telemetry::trace_request(status_path.clone(), request, next)
        }))
}

fn maybe_spawn_cache_gc(app: &Arc<WebApp>) {
    let cache_gc_due = app.next_cache_gc.lock().is_ok_and(|mut next| {
        let now = Instant::now();
        if now < *next {
            return false;
        }
        *next = now + Duration::from_secs(60);
        true
    });
    if cache_gc_due {
        let app = app.clone();
        tokio::spawn(async move {
            let _ = tokio::task::spawn_blocking(move || {
                if app.services.cache.prune_expired().is_err() {
                    eprintln!("OxShelf cache expiry cleanup failed");
                }
            })
            .await;
        });
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct AuthEvidence {
    user_id: u32,
    kind: AuthEvidenceKind,
    at: u64,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum AuthEvidenceKind {
    GithubOrg { github_user_id: u64, org_id: u64 },
    SignInCode,
}

impl AuthEvidenceKind {
    fn method(self) -> &'static str {
        match self {
            Self::GithubOrg { .. } => "github",
            Self::SignInCode => "sign_in_code",
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Session {
    csrf: String,
    user_id: Option<u32>,
    #[serde(default)]
    security_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auth_evidence: Option<AuthEvidence>,
    #[serde(default)]
    fingerprint: Option<String>,
    #[serde(default)]
    mfa: oxshelf_core::access::mfa::MfaSessionState,
    #[serde(default)]
    mfa_setup_totp_secret: Option<String>,
    #[serde(default)]
    mfa_setup_backup_codes: Option<String>,
    #[serde(default)]
    mcp_consent: Vec<mcp_oauth::ConsentSnapshot>,
    #[serde(default)]
    oidc_state: Option<String>,
    #[serde(default)]
    oidc_pkce_code: Option<String>,
    #[serde(default)]
    oidc_nonce: Option<String>,
    #[serde(default)]
    oidc_id_token: Option<String>,
    #[serde(default)]
    saml2_request_id: Option<String>,
    #[serde(default)]
    saml2_logout_request_id: Option<String>,
    #[serde(default)]
    saml2_session_index: Option<String>,
    #[serde(default)]
    saml2_name_id: Option<String>,
    #[serde(default)]
    saml2_name_id_format: Option<String>,
    #[serde(default)]
    social_callback: Option<String>,
    #[serde(default)]
    social_driver: Option<String>,
    #[serde(default)]
    social_oauth2_state: Option<String>,
    #[serde(default)]
    social_pkce_verifier: Option<String>,
    #[serde(default)]
    social_oauth1_token: Option<String>,
    #[serde(default)]
    social_oauth1_token_secret: Option<String>,
    intended: Option<String>,
    pending_email: Option<String>,
    #[serde(default)]
    context_bookshelf_id: Option<u64>,
    #[serde(default)]
    page_editor: Option<(u64, String)>,
    #[serde(default)]
    preferences: Map<String, Value>,
    #[serde(default)]
    api_token_context: Option<String>,
    flash: Map<String, Value>,
    old: Map<String, Value>,
    errors: Map<String, Value>,
}

impl Session {
    fn references_user(&self, user: u32) -> bool {
        self.user_id == Some(user)
            || self
                .mfa
                .pending_login
                .as_ref()
                .is_some_and(|pending| pending.user_id == user)
    }

    fn mfa_verified_for(&self, id: u32) -> bool {
        self.fingerprint
            .as_deref()
            .is_some_and(|fp| self.mfa.is_verified_for(id, fp))
    }

    fn has_auth_flow_state(&self) -> bool {
        self.oidc_state.is_some()
            || self.oidc_pkce_code.is_some()
            || self.oidc_nonce.is_some()
            || self.oidc_id_token.is_some()
            || self.saml2_request_id.is_some()
            || self.saml2_logout_request_id.is_some()
            || self.saml2_session_index.is_some()
            || self.saml2_name_id.is_some()
            || self.social_callback.is_some()
            || self.social_oauth2_state.is_some()
            || self.social_oauth1_token.is_some()
    }
}

fn token() -> String {
    Alphanumeric.sample_string(&mut rand::rng(), 40)
}

fn valid_token(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn session_cookies<'a>(headers: &'a HeaderMap, cookie_name: &str) -> impl Iterator<Item = &'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .flat_map(|line| line.as_bytes().split(|&byte| byte == b';'))
        .filter_map(move |part| {
            let part = part.trim_ascii();
            let equals = part.iter().position(|&byte| byte == b'=');
            let (name, value) = equals.map_or((part, &[][..]), |at| (&part[..at], &part[at + 1..]));
            (name.trim_ascii() == cookie_name.as_bytes())
                .then(|| std::str::from_utf8(value).unwrap_or_default())
        })
}

fn cookie<'a>(headers: &'a HeaderMap, cookie_name: &str) -> Option<&'a str> {
    let mut ids = session_cookies(headers, cookie_name);
    let first = ids.next()?;
    (ids.next().is_none() && valid_token(first)).then_some(first)
}

fn session_evidence_valid(app: &WebApp, session: &Session, user_id: u32) -> bool {
    let social = app.config.social();
    // A login started by another method before GitHub-only mode was turned on can't finish under it.
    if social.github_login_only()
        && session.user_id.is_none()
        && session
            .mfa
            .pending_login
            .as_ref()
            .is_some_and(|pending| !matches!(pending.method.as_str(), "github" | "sign_in_code"))
    {
        return false;
    }
    if social.github_allowed_orgs().is_empty() {
        return true;
    }
    let Some(evidence) = session.auth_evidence else {
        return !social.github_login_only();
    };
    if !social.github_login_only() && !matches!(evidence.kind, AuthEvidenceKind::GithubOrg { .. }) {
        return true;
    }
    evidence.user_id == user_id
        && (app.unix_clock)()
            < evidence
                .at
                .saturating_add(social.github_org_recheck_minutes() * 60)
}

async fn session_actor(app: &WebApp, session: &Session) -> Result<Option<UserContext>> {
    let Some(id) = session.user_id else {
        return Ok(None);
    };
    if !session_evidence_valid(app, session, id) {
        return Ok(None);
    }
    let mfa_verified = session.mfa_verified_for(id);
    let external_factor = session
        .auth_evidence
        .is_some_and(|evidence| evidence.user_id == id)
        || app.config.social().github_login_only();
    let candidate = if external_factor {
        app.repo
            .external_session_candidate(id, Some(mfa_verified))
            .await?
    } else {
        app.repo.session_user_with_mfa(id, mfa_verified).await?
    };
    Ok(candidate.filter(|actor| {
        actor.security_epoch() == session.security_epoch
            && actor
                .session_fingerprint(session.csrf.as_bytes())
                .zip(session.fingerprint.as_deref())
                .is_some_and(|(current, stored)| bool::from(current.as_bytes().ct_eq(stored.as_bytes())))
    }))
}

fn relative<'a>(mount: &str, path: &'a str) -> Option<&'a str> {
    oxshelf_core::config::relative_mount_path(mount, path)
}

fn decode_path(path: &str) -> Option<String> {
    oxshelf_core::config::decode_confined_path(path)
}

fn intended(mount: &str, url: &str) -> Option<String> {
    oxshelf_core::config::confine_redirect_target(mount, url)
}

type Result<T> = std::result::Result<T, Failure>;

enum Failure {
    Status(StatusCode),
    Invalid(&'static str),
    Conflict(String),
    Unavailable(&'static str),
    Internal,
}

impl From<oxshelf_core::access::mfa::MfaError> for Failure {
    fn from(error: oxshelf_core::access::mfa::MfaError) -> Self {
        match error {
            oxshelf_core::access::mfa::MfaError::EncryptionUnavailable => {
                Self::Unavailable("application encryption key is not configured")
            }
            oxshelf_core::access::mfa::MfaError::Domain(domain) => domain.into(),
            _ => Self::Internal,
        }
    }
}

impl From<DomainError> for Failure {
    fn from(error: DomainError) -> Self {
        match error {
            DomainError::NotFound => Self::Status(StatusCode::NOT_FOUND),
            DomainError::Forbidden => Self::Status(StatusCode::FORBIDDEN),
            DomainError::RevisionConflict { .. }
            | DomainError::DraftGenerationConflict { .. }
            | DomainError::StaleDraftConflict { .. }
            | DomainError::ConversionLossConfirmationRequired(_) => Self::Status(StatusCode::CONFLICT),
            error @ DomainError::MirroredReadOnly { .. } => Self::Conflict(error.to_string()),
            DomainError::Invalid(message) => Self::Invalid(message),
            DomainError::Html(_) => Self::Invalid("Invalid HTML content"),
            _ => Self::Internal,
        }
    }
}

impl From<sqlx::Error> for Failure {
    fn from(_: sqlx::Error) -> Self {
        Self::Internal
    }
}

fn missing() -> Failure {
    Failure::Status(StatusCode::NOT_FOUND)
}
fn forbidden() -> Failure {
    Failure::Status(StatusCode::FORBIDDEN)
}
fn method_not_allowed() -> Failure {
    Failure::Status(StatusCode::METHOD_NOT_ALLOWED)
}

struct WebRequest<'a> {
    app: &'a Arc<WebApp>,
    rendered: AtomicBool,
    client_ip: Option<IpAddr>,
    session_id: Option<String>,
    session: Session,
    api_token_secret: Option<Value>,
    rotate: bool,
    actor: Option<UserContext>,
    ctx: RenderRequestContext,
    form: Fields,
    // Keep typed JSON alongside the scalar form projection.
    json_body: Option<Value>,
    editor_body: Option<Bytes>,
    files: Vec<UploadedFile>,
    _upload_permit: Option<UploadPermit>,
    headers: &'a HeaderMap,
    query: QueryParams,
    raw_query: String,
    method: Method,
}

impl WebRequest<'_> {
    fn actor(&self) -> Result<&UserContext> {
        self.actor.as_ref().ok_or_else(forbidden)
    }

    fn member(&self) -> Result<&UserContext> {
        self.actor()?.filter_member()
    }

    async fn render(&self, view: &str, mut data: Value) -> Result<Response> {
        if self.app.uses_v2_shell()
            && let Some(response) = inertia::render_view(self, view, &data).await?
        {
            return Ok(response);
        }
        m4c_themes::apply_layout(self, view, &mut data);
        self.app
            .views
            .render(view, data, &self.ctx)
            .map(|s| {
                if self.method != Method::HEAD && s.contains(&self.ctx.csrf_token) {
                    self.rendered.store(true, Ordering::Relaxed);
                }
                Html(s).into_response()
            })
            .map_err(|error| {
                eprintln!("OxShelf view {view}: {error}");
                Failure::Internal
            })
    }

    async fn error(&self, failure: Failure, ajax: bool) -> Response {
        let (status, message) = match failure {
            Failure::Status(status) => (status, status.canonical_reason().unwrap_or("Page Expired").into()),
            Failure::Invalid(message) => (StatusCode::UNPROCESSABLE_ENTITY, message.into()),
            Failure::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message.into()),
            Failure::Conflict(message) => (StatusCode::CONFLICT, message),
            Failure::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error".into()),
        };
        if ajax {
            return (status, Json(json!({"message": message}))).into_response();
        }
        let view = match status {
            StatusCode::NOT_FOUND => "errors.404",
            StatusCode::FORBIDDEN => "errors.403",
            StatusCode::INTERNAL_SERVER_ERROR => "errors.500",
            _ => return (status, message).into_response(),
        };
        let data = if status == StatusCode::INTERNAL_SERVER_ERROR {
            json!({"message": message})
        } else if status == StatusCode::FORBIDDEN {
            json!({"page_title": "Error"})
        } else {
            json!({})
        };
        match self.render(view, data).await {
            Ok(mut response) => {
                *response.status_mut() = status;
                response
            }
            Err(_) => (status, message).into_response(),
        }
    }

    fn redirect(&self, path: &str) -> Response {
        inertia::redirect_response(self, &self.app.location(path))
    }

    fn external_redirect(&self, url: &str) -> Response {
        inertia::external_location(self, url)
    }

    fn validation(&mut self, destination: &str, field: &str, message: &str, keep: &[&str]) -> Response {
        let mut old = Map::new();
        let mut remaining = 32 * 1024;
        for &key in keep {
            let value = match key {
                "roles" => {
                    if !self
                        .actor()
                        .is_ok_and(|actor| actor.has(Permission::UserRolesManage))
                    {
                        continue;
                    }
                    json!(admin::submitted_roles(&self.form))
                }
                "permissions" => json!(
                    admin::submitted_grants(&self.form)
                        .iter()
                        .map(|p| p.as_str())
                        .collect::<Vec<_>>()
                ),
                _ => match self.form.get(key).filter(|value| value.len() <= 2048) {
                    Some(value) => json!(value),
                    None => continue,
                },
            };
            let size = value.to_string().len() + key.len() + 5;
            if size < remaining {
                remaining -= size;
                old.insert(key.into(), value);
            }
        }
        self.session.old = old;
        let bag = inertia::error_bag_name(self).to_owned();
        self.session.errors.insert(bag, json!({field: [message]}));
        self.session.flash.insert("error".into(), json!(message));
        self.redirect(destination)
    }

    fn flash(&mut self, kind: &str, message: &str) {
        self.session.flash.insert(kind.into(), json!(message));
    }

    fn sign_in(&mut self, actor: Option<&UserContext>) {
        self.rotate = true;
        self.session.csrf = token();
        self.session.user_id = actor.map(UserContext::id);
        self.session.auth_evidence = self
            .session
            .auth_evidence
            .filter(|evidence| self.session.user_id == Some(evidence.user_id));
        self.session.security_epoch = actor.map_or(0, UserContext::security_epoch);
        self.session.context_bookshelf_id = None;
        self.session.page_editor = None;
        self.session.api_token_context = None;
        self.session.mcp_consent.clear();
        self.session
            .flash
            .retain(|key, _| !key.starts_with(api_tokens_web::SECRET_PREFIX));
        self.session.fingerprint =
            actor.and_then(|actor| actor.session_fingerprint(self.session.csrf.as_bytes()));
        self.ctx.csrf_token.clone_from(&self.session.csrf);
    }

    async fn invalidate_other_sessions_for_user(&self, target_user_id: u32) -> Result<()> {
        let app = self.app.clone();
        let current_id = self.session_id.clone();
        let guard = app.session_io.clone().write_owned().await;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            app.services.sessions.destroy_where(&|id, bytes| {
                if current_id.as_deref() == Some(id) {
                    return false;
                }
                serde_json::from_slice::<Session>(bytes)
                    .is_ok_and(|session| session.references_user(target_user_id))
            })
        })
        .await
        .map_err(|_| Failure::Internal)?
        .map_err(|_| Failure::Internal)?;
        Ok(())
    }

    fn end_evidence_session(&mut self) {
        self.session = Session::default();
        self.sign_in(None);
        let message = self.app.services.translations.translate(
            "auth.github_session_ended",
            &[],
            Some(&self.ctx.locale),
        );
        self.flash("warning", &message);
    }

    async fn load_context(&mut self) -> Result<()> {
        let settings = SettingsRepo::new(&self.app.repo);
        self.ctx.settings = settings
            .list(None)
            .await?
            .into_iter()
            .map(|s| (s.setting_key, coerce(&s.value, &s.value_type, Value::Null)))
            .collect();
        self.ctx
            .settings
            .insert("app-public".into(), settings.get("app-public").await?);
        self.ctx.settings.entry("app-name").or_insert(json!("OxShelf"));
        self.ctx.settings.entry("app-name-header").or_insert(json!(true));
        self.ctx.settings.entry("app-footer-links").or_insert(json!([]));
        for key in [
            "app-color",
            "app-color-light",
            "link-color",
            "bookshelf-color",
            "book-color",
            "chapter-color",
            "page-color",
            "page-draft-color",
            "app-color-dark",
            "app-color-light-dark",
            "link-color-dark",
            "bookshelf-color-dark",
            "book-color-dark",
            "chapter-color-dark",
            "page-color-dark",
            "page-draft-color-dark",
            "app-homepage-type",
            "app-editor",
        ] {
            self.ctx.settings.entry(key).or_insert_with(|| default_value(key));
        }

        self.ctx.config.insert(
            "auth.method".into(),
            json!(self.app.config.auth_method().as_str()),
        );
        self.ctx.config.insert(
            "auth.github_only".into(),
            json!(self.app.config.social().github_login_only()),
        );
        self.ctx
            .config
            .insert("oidc.name".into(), json!(self.app.config.oidc().name));
        self.ctx
            .config
            .insert("saml2.name".into(), json!(self.app.config.saml2().name));
        self.ctx.config.insert(
            "services.drawio".into(),
            self.app
                .config
                .drawio()
                .map_or(json!(false), |url| json!(url.as_str())),
        );
        self.ctx.query = self
            .query
            .iter()
            .map(|(key, value)| (key.to_owned(), json!(value)))
            .collect();
        let evidence_user_id = self.session.user_id.or_else(|| {
            self.session
                .mfa
                .pending_login
                .as_ref()
                .map(|pending| pending.user_id)
        });
        if evidence_user_id.is_some_and(|id| !session_evidence_valid(self.app, &self.session, id)) {
            self.end_evidence_session();
        } else if self.session.user_id.is_some() {
            if let Some(actor) = session_actor(self.app, &self.session).await? {
                self.actor = Some(actor);
            } else {
                self.session = Session::default();
                self.sign_in(None);
            }
        }
        if self.actor.is_none() && self.ctx.settings.get("app-public").and_then(Value::as_bool) == Some(true)
        {
            self.actor = Some(self.app.repo.public_user().await?);
        }
        if let Some(actor) = &self.actor {
            self.ctx.permissions.extend(
                actor
                    .permission_names()
                    .map(|permission| (permission.into(), true)),
            );
            if !actor.is_guest() {
                let mut user_map = admin::user_view(actor.user(), &[]).as_object().cloned();
                if let Some(ref mut map) = user_map {
                    if let Some(profile) = self
                        .app
                        .repo
                        .user_profiles_by_ids(&[actor.id()])
                        .await?
                        .remove(&actor.id())
                    {
                        admin::apply_profile_info(
                            map,
                            &profile,
                            &jiff::ZonedDateTime::now(),
                            &self.ctx.locale,
                        );
                    }
                    let connected: Vec<String> =
                        oxshelf_core::access::social::SocialAccountRepo::new(&self.app.repo)
                            .list_for_user(actor.id())
                            .await?
                            .into_iter()
                            .map(|row| row.driver)
                            .collect();
                    map.insert("social_accounts".into(), json!(connected));
                }
                self.ctx.user = user_map;
                let prefix = format!("user:{}:", actor.id());
                self.ctx.preferences = settings
                    .list(Some(actor.id()))
                    .await?
                    .into_iter()
                    .filter_map(|s| {
                        Some((
                            s.setting_key.strip_prefix(&prefix)?.to_owned(),
                            coerce(&s.value, &s.value_type, Value::Null),
                        ))
                    })
                    .collect();
                for key in [
                    "dark-mode-enabled",
                    "books_view_type",
                    "bookshelf_view_type",
                    "bookshelves_view_type",
                    "ui-shortcuts-enabled",
                    "ui-shortcuts",
                ] {
                    if !self.ctx.preferences.contains_key(key) {
                        self.ctx
                            .preferences
                            .insert(key.into(), settings.get_user(actor.id(), key).await?);
                    }
                }
                let raw_shortcuts = self
                    .ctx
                    .preferences
                    .get("ui-shortcuts")
                    .and_then(Value::as_str)
                    .unwrap_or("{}");
                self.ctx.preferences.insert(
                    "shortcut-key-map".into(),
                    admin::shortcut_map_from_json(raw_shortcuts),
                );
            } else {
                self.ctx.preferences = self.session.preferences.clone();
            }
        }
        let default_locale = self.app.config.get("APP_LANG").unwrap_or("en");
        self.ctx.locale = if self.ctx.user.is_some() {
            LocaleManager::resolve_for_user(
                self.ctx.preferences.get("language").and_then(Value::as_str),
                default_locale,
            )
        } else {
            let accepted = self
                .headers
                .get_all(header::ACCEPT_LANGUAGE)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .collect::<Vec<_>>()
                .join(",");
            LocaleManager::resolve_for_guest_with_session(
                Some(&accepted),
                self.app.config.auto_lang_public(),
                self.session.preferences.get("language").and_then(Value::as_str),
                default_locale,
            )
        }
        .to_owned();
        self.ctx.theme.insert(
            "head".into(),
            self.app.theme.head(
                self.ctx
                    .settings
                    .get("app-custom-head")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                &self.ctx.csp_nonce,
            ),
        );
        Ok(())
    }
}

trait Member {
    fn filter_member(&self) -> Result<&Self>;
}

impl Member for UserContext {
    fn filter_member(&self) -> Result<&Self> {
        if self.is_guest() {
            Err(forbidden())
        } else {
            Ok(self)
        }
    }
}

fn redirect(path: &str) -> Response {
    match HeaderValue::from_str(path) {
        Ok(location) => (StatusCode::FOUND, [(header::LOCATION, location)]).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

const SHELL_POLICY_HEADER: &str = "x-oxshelf-shell-policy";

fn headers(response: &mut Response, nonce: &str, dynamic: bool, config: &OxShelfConfig) {
    let h = response.headers_mut();
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "same-origin"),
        ("x-frame-options", "SAMEORIGIN"),
    ] {
        if name != "referrer-policy" || !h.contains_key(name) {
            h.insert(name, HeaderValue::from_static(value));
        }
    }
    if dynamic {
        // Preview validators are emitted only after the viewer passes all
        // graph visibility checks and already carry private revalidation.
        if !h.contains_key(header::ETAG) {
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
        }
        if !h.contains_key(SHELL_POLICY_HEADER) {
            h.insert(SHELL_POLICY_HEADER, HeaderValue::from_static("legacy"));
        }
        if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
            let (policy, allows_external_frames) = m4c_themes::content_security_policy(config, nonce);
            if allows_external_frames {
                h.remove("x-frame-options");
            }
            if let Ok(value) = HeaderValue::from_str(&policy) {
                h.insert(header::CONTENT_SECURITY_POLICY, value);
            }
        }
    }
}

fn static_file(app: &WebApp, file: &str, raw_query: &[u8]) -> Response {
    let result = resolve_public_asset(&app.public, file).and_then(|mut asset| {
        let mut bytes = Vec::new();
        asset.file.read_to_end(&mut bytes)?;
        Ok((asset.content_type, Bytes::from(bytes)))
    });
    let Ok((mime, bytes)) = result else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let cache = if input::query_has_version(raw_query) || file.starts_with("dist/app/assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, cache)],
        bytes,
    )
        .into_response()
}

pub(crate) fn invalidate_file_sessions(
    config: &OxShelfConfig,
    root: &Path,
    user_id: u32,
) -> std::io::Result<()> {
    use oxshelf_cache::{FileSessions, SessionStore};
    let minutes = config
        .get("SESSION_LIFETIME")
        .unwrap_or("120")
        .parse::<u64>()
        .ok()
        .and_then(|value| value.checked_mul(60))
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| std::io::Error::other("invalid SESSION_LIFETIME"))?;
    let sessions = FileSessions::new(
        root.join("storage/framework/sessions"),
        Duration::from_secs(minutes),
    );
    sessions.destroy_where(&|_, data| {
        serde_json::from_slice::<Session>(data).is_ok_and(|session| session.references_user(user_id))
    })?;
    Ok(())
}

pub(super) fn bundled_favicon_asset(app: &WebApp) -> Option<(&'static str, Bytes)> {
    let mut asset = resolve_public_asset(&app.public, "icon.ico").ok()?;
    let mut bytes = Vec::new();
    asset.file.read_to_end(&mut bytes).ok()?;
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else {
        asset.content_type
    };
    Some((mime, Bytes::from(bytes)))
}

fn static_meta(app: &WebApp, path: &str, raw_query: &[u8]) -> Option<Response> {
    Some(match path {
        "/favicon.ico" => match bundled_favicon_asset(app) {
            Some((mime, bytes)) => (
                [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "no-cache")],
                bytes,
            )
                .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        _ if path.starts_with("/dist/")
            || matches!(
                path,
                "/book_default_cover.png"
                    | "/icon.ico"
                    | "/logo.png"
                    | "/user_avatar.png"
                    | "/loading.gif"
                    | "/loading_error.png"
                    | "/icon.png"
                    | "/icon-32.png"
                    | "/icon-64.png"
                    | "/icon-128.png"
                    | "/icon-180.png"
            ) =>
        {
            static_file(app, path.trim_start_matches('/'), raw_query)
        }
        _ => return None,
    })
}

async fn serve(State(app): State<Arc<WebApp>>, request: Request) -> Response {
    let gc_due = app.next_gc.lock().is_ok_and(|mut next| {
        let now = Instant::now();
        if now < *next {
            return false;
        }
        *next = now + Duration::from_secs(600);
        true
    });
    if gc_due {
        let app = app.clone();
        tokio::spawn(async move {
            let guard = app.session_io.clone().write_owned().await;
            let _ = tokio::task::spawn_blocking(move || {
                let _guard = guard;
                if app.services.sessions.gc().is_err() {
                    eprintln!("OxShelf session cleanup failed");
                }
            })
            .await;
        });
    }
    maybe_spawn_cache_gc(&app);
    mcp_oauth::maybe_prune(&app);
    let ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip());
    let precision = app.config.ip_address_precision();
    oxshelf_core::activity::with_request_ip(ip, precision, serve_request(app, request)).await
}

async fn serve_request(app: Arc<WebApp>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    if let Some(response) = mcp_oauth::discovery(&app, &parts) {
        return response;
    }
    let head = parts.method == Method::HEAD;
    let nonce = STANDARD_NO_PAD.encode(rand::rng().random::<[u8; 24]>());
    let Some(relative_path) = relative(app.mount(), parts.uri.path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(path) = decode_path(relative_path) else {
        if api::is_path(relative_path) {
            let mut response = api::invalid_path();
            if head {
                *response.body_mut() = Body::empty();
            }
            return response;
        }
        let mut response = StatusCode::NOT_FOUND.into_response();
        headers(&mut response, &nonce, true, &app.config);
        return response;
    };
    if auth::closed_by_github_mode(&app.config, &path, &parts.method) {
        let mut response = StatusCode::NOT_FOUND.into_response();
        headers(&mut response, &nonce, true, &app.config);
        return response;
    }
    if path.trim_end_matches('/') == "/mcp" {
        return mcp::serve(&app, parts, body).await;
    }
    let approval = path.starts_with("/oauth/approve/");
    if path == "/oauth" || path.starts_with("/oauth/") {
        if !app.config.mcp().enabled {
            let mut response = StatusCode::NOT_FOUND.into_response();
            if approval {
                mcp_oauth::approval_headers(&mut response);
            }
            return response;
        }
        if !approval {
            return mcp_oauth::serve(&app, &path, parts, body).await;
        }
    }
    if api::is_path(&path) && path.trim_end_matches('/') != "/api" {
        let mut response = api::serve(&app, path.trim_end_matches('/'), parts, body).await;
        if head {
            *response.body_mut() = Body::empty();
        }
        return response;
    }
    let raw_query_str = parts.uri.query().unwrap_or_default().to_owned();
    let raw_query = raw_query_str.as_bytes();
    let mut response = if let Some(asset_path) = path.strip_prefix("/theme/") {
        let mut response = m4c_themes::public_asset(&app.theme, asset_path, &parts.method).await;
        headers(&mut response, &nonce, false, &app.config);
        response
    } else if (parts.method == Method::GET || head)
        && let Some(mut response) = meta::dispatch(&app, &path, &parts.headers, &nonce)
            .await
            .or_else(|| static_meta(&app, &path, raw_query))
    {
        headers(&mut response, &nonce, path == "/licenses", &app.config);
        response
    } else {
        // `/saml2/sls` validates the raw unmodified HTTP-Redirect query string directly under
        // SAML2 bounds (preserving ADFS lowercase percent-encoding and allowing payloads > 4 KiB).
        let query = if path.trim_end_matches('/') == "/saml2/sls" {
            QueryParams::default()
        } else {
            match QueryParams::parse(raw_query) {
                Ok(query) => query,
                Err(Failure::Status(status)) => {
                    let mut response = status.into_response();
                    headers(&mut response, &nonce, true, &app.config);
                    if approval {
                        mcp_oauth::approval_headers(&mut response);
                    }
                    return response;
                }
                Err(_) => {
                    let mut response = StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    headers(&mut response, &nonce, true, &app.config);
                    if approval {
                        mcp_oauth::approval_headers(&mut response);
                    }
                    return response;
                }
            }
        };
        let mut response = dynamic(&app, &path, parts, body, nonce.clone(), query, raw_query_str).await;
        headers(&mut response, &nonce, true, &app.config);
        if approval {
            mcp_oauth::approval_headers(&mut response);
        }
        response
    };
    if head {
        *response.body_mut() = Body::empty();
    }
    response
}

async fn dynamic(
    app: &Arc<WebApp>,
    path: &str,
    parts: axum::http::request::Parts,
    body: Body,
    nonce: String,
    query: QueryParams,
    raw_query: String,
) -> Response {
    let ajax = path.starts_with("/ajax/");
    let changing = matches!(
        parts.method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    let mut editor_body = None;
    let segments: Vec<_> = path.trim_matches('/').split('/').collect();
    let editor_methods = block_editor::allowed(&segments);
    let parsed = if changing && editor_methods.is_some() {
        if !parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
            })
        {
            return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
        }
        match tokio::time::timeout(Duration::from_secs(30), axum::body::to_bytes(body, 2_621_440)).await {
            Ok(Ok(bytes)) => editor_body = Some(bytes),
            Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
        }
        ParsedBody::default()
    } else if changing {
        let page_content = matches!(
            segments.as_slice(),
            ["books", _, "create-page" | "create-guest-page"]
                | ["books", _, "chapter", _, "create-page" | "create-guest-page"]
                | ["books", _, "draft", _]
                | ["books", _, "page", _]
                | ["ajax", "page", _]
                | ["ajax", "page", _, "save-draft"]
        );
        match input::parse_body(
            &parts.headers,
            body,
            app.config.file_upload_limit_bytes(),
            &app.upload_limiter,
            input::BodyOptions {
                drawio: parts.method == Method::POST && path.trim_end_matches('/') == "/images/drawio",
                page_content,
            },
        )
        .await
        {
            Ok(parsed) => parsed,
            Err(Failure::Status(status)) => return status.into_response(),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        ParsedBody::default()
    };
    // `POST /saml2/acs` runs WITHOUT session, error-sharing, or CSRF middleware (ADR 0009 §8 /
    // BookStack `routes/web.php:362-366`), before `_method` overrides or session cookie reads.
    if parts.method == Method::POST && path.trim_end_matches('/') == "/saml2/acs" {
        return saml2::start_acs(app, &parsed.form);
    }
    let method = parsed.effective_method(parts.method);
    // Match route methods before session and CSRF middleware, including form overrides.
    let allow = if let Some(allowed) = editor_methods {
        (!allowed.split(", ").any(|name| name == method.as_str())).then_some(allowed)
    } else if matches!(segments.as_slice(), ["oauth", "approve", _])
        && !matches!(method, Method::GET | Method::HEAD | Method::POST)
    {
        Some("GET, HEAD, POST")
    } else if api_docs::matches_route(&segments) && !matches!(method, Method::GET | Method::HEAD) {
        Some("GET, HEAD")
    } else if let ["api-tokens", route @ ..] = segments.as_slice() {
        api_tokens_web::disallowed_method(route, &method)
    } else {
        m4c_themes::disallowed_method(&segments, &method)
            .or_else(|| inertia_api::disallowed_method(&segments, &method))
            .or_else(|| m3c::disallowed_method(&segments, &method))
            .or_else(|| mfa::disallowed_method(&segments, &method))
            .or_else(|| oidc::disallowed_method(&segments, &method))
            .or_else(|| saml2::disallowed_method(&segments, &method))
            .or_else(|| social::disallowed_method(&segments, &method))
    };
    if let Some(allow) = allow {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, HeaderValue::from_static(allow))],
        )
            .into_response();
    }
    // Serialization per incoming cookie prevents a racing refresh from recreating
    // an authenticated file after logout or ID rotation in this server process.
    let old_id = cookie(&parts.headers, app.cookie_name());
    let _guard = if let Some(id) = old_id {
        Some(app.lock_session(id).await)
    } else {
        None
    };
    let existing = match old_id.map(|id| app.services.sessions.read(id)).transpose() {
        Ok(value) => value
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Session>(&bytes).ok())
            .filter(|s| valid_token(&s.csrf)),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let fresh = existing.is_none();
    let mut session = existing.unwrap_or_else(|| Session {
        csrf: token(),
        ..Default::default()
    });
    if changing {
        let from_form = parsed.is_form.then(|| parsed.form.get("_token")).flatten();
        let from_header = parts
            .headers
            .get("x-csrf-token")
            .and_then(|value| value.to_str().ok());
        let from_xsrf: Option<String> = parts
            .headers
            .get("x-xsrf-token")
            .and_then(|value| value.to_str().ok())
            .and_then(|raw| percent_encoding::percent_decode_str(raw).decode_utf8().ok())
            .map(std::borrow::Cow::into_owned);
        if fresh
            || !from_form
                .or(from_header)
                .or(from_xsrf.as_deref())
                .is_some_and(|value| bool::from(session.csrf.as_bytes().ct_eq(value.as_bytes())))
        {
            let status = StatusCode::from_u16(419).unwrap_or(StatusCode::FORBIDDEN);
            return if ajax {
                (status, Json(json!({"message":"Page Expired"}))).into_response()
            } else {
                (status, "Page Expired").into_response()
            };
        }
    }
    let keep_flash = ajax
        || method != Method::GET
        || path.starts_with("/search/")
        || path.starts_with("/permissions/form-row/");
    let pre_drain_flash = (!keep_flash || method == Method::GET).then(|| session.flash.clone());
    let pre_drain_old = (!keep_flash).then(|| session.old.clone());
    let pre_drain_errors = (!keep_flash).then(|| session.errors.clone());
    let api_token_secret = if method == Method::GET {
        api_tokens_web::pull_secret(&mut session, path)
    } else {
        None
    };
    let mut flash = if keep_flash {
        session.flash.clone()
    } else {
        std::mem::take(&mut session.flash)
    };
    flash.retain(|key, _| !key.starts_with(api_tokens_web::SECRET_PREFIX));
    let ctx = RenderRequestContext {
        csp_nonce: nonce,
        csrf_token: session.csrf.clone(),
        app_url: app.mount().into(),
        base_url: app.config.url(&[]).map_or_else(
            |_| String::new(),
            |url| url.as_str().trim_end_matches('/').to_owned(),
        ),
        current_url: parts
            .uri
            .path_and_query()
            .map_or_else(|| parts.uri.path().into(), ToString::to_string),
        session: flash,
        old_input: (if keep_flash {
            session.old.clone()
        } else {
            std::mem::take(&mut session.old)
        })
        .into(),
        errors: if keep_flash {
            session.errors.clone()
        } else {
            std::mem::take(&mut session.errors)
        },
        ..Default::default()
    };
    let pending_id = old_id.map(str::to_owned).unwrap_or_else(token);
    let mut req = WebRequest {
        app,
        rendered: AtomicBool::new(false),
        client_ip: parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|address| address.0.ip()),
        session_id: Some(pending_id.clone()),
        session,
        api_token_secret,
        rotate: false,
        actor: None,
        ctx,
        form: parsed.form,
        json_body: parsed.json_body,
        editor_body,
        files: parsed.files,
        _upload_permit: parsed.upload_permit,
        headers: &parts.headers,
        query,
        raw_query,
        method,
    };
    let result = match req.load_context().await {
        Ok(()) => dispatch(&mut req, path, ajax).await,
        Err(error) => Err(error),
    };
    let mut response = match result {
        Ok(response) => response,
        Err(error) => req.error(error, ajax).await,
    };
    // Preserve drained flash/errors/old/one-time secrets if Inertia triggered a 409 hard reload so
    // the browser sees them on the subsequent full GET rather than losing them.
    if response.status() == StatusCode::CONFLICT && response.headers().contains_key("x-inertia-location") {
        if let Some(saved_flash) = pre_drain_flash {
            for (k, v) in saved_flash {
                req.session.flash.entry(k).or_insert(v);
            }
        }
        if let Some(saved_old) = pre_drain_old {
            for (k, v) in saved_old {
                req.session.old.entry(k).or_insert(v);
            }
        }
        if let Some(saved_errors) = pre_drain_errors {
            for (k, v) in saved_errors {
                req.session.errors.entry(k).or_insert(v);
            }
        }
    }
    if fresh
        && (response.status() == StatusCode::NOT_FOUND
            || (!req.rendered.load(Ordering::Relaxed)
                && req.session.intended.is_none()
                && req.session.flash.is_empty()
                && req.session.user_id.is_none()
                && req.session.mfa.pending_login.is_none()
                && !req.session.has_auth_flow_state()
                && !req.rotate))
    {
        return response;
    }
    let _io_guard = app.session_io.read().await;
    let replace = fresh || req.rotate;
    let id = if req.rotate {
        token()
    } else if fresh {
        pending_id
    } else {
        old_id.unwrap_or_default().to_owned()
    };
    let Ok(serialized) = serde_json::to_vec(&req.session) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    // Rotating an existing session must verify under `session_io` (and `SessionStore::rotate`'s
    // own lock) that the predecessor session is still live before persisting the successor. If an
    // admin MFA reset or GC invalidated the predecessor concurrently, discard the successor and
    // never issue an authenticated cookie.
    if !fresh && req.rotate {
        let Some(previous) = old_id else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        match app.services.sessions.rotate(previous, &id, &serialized) {
            Ok(true) => {}
            Ok(false) => {
                let mut aborted = if req.session.user_id.is_some() || req.session.mfa.pending_login.is_some()
                {
                    if ajax {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"message": "Unauthenticated"})),
                        )
                            .into_response()
                    } else {
                        redirect(&app.location("/login"))
                    }
                } else {
                    response
                };
                clear_session_cookie(&mut aborted, app);
                return aborted;
            }
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else if !replace {
        // Atomically verify the existing session is still live and persist the updated state under
        // a single conditional store operation so concurrent invalidation (including from another
        // worker process) can never be resurrected. On `Ok(false)`, discard the stale write without
        // emitting a cookie-clearing header so a late ordinary response cannot clobber a freshly
        // rotated session cookie from a concurrent login or MFA request.
        match app.services.sessions.write_if_live(&id, &serialized) {
            Ok(true) => {}
            Ok(false) => return response,
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else if app.services.sessions.write(&id, &serialized).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if replace {
        set_session_cookie(&mut response, app, &id);
        set_xsrf_cookie(&mut response, app, &req.session.csrf);
    }
    response
}

fn set_session_cookie(response: &mut Response, app: &WebApp, id: &str) {
    let scope = if app.mount().is_empty() { "/" } else { app.mount() };
    let secure = if app.secure { "; Secure" } else { "" };
    if let Ok(value) = HeaderValue::from_str(&format!(
        "{}={id}; Path={scope}; HttpOnly; SameSite=Lax{secure}",
        app.cookie_name()
    )) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

fn set_xsrf_cookie(response: &mut Response, app: &WebApp, csrf: &str) {
    let scope = if app.mount().is_empty() { "/" } else { app.mount() };
    let secure = if app.secure { "; Secure" } else { "" };
    if let Ok(value) =
        HeaderValue::from_str(&format!("XSRF-TOKEN={csrf}; Path={scope}; SameSite=Lax{secure}",))
    {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

fn clear_session_cookie(response: &mut Response, app: &WebApp) {
    let scope = if app.mount().is_empty() { "/" } else { app.mount() };
    let secure = if app.secure { "; Secure" } else { "" };
    if let Ok(value) = HeaderValue::from_str(&format!(
        "{}=; Path={scope}; HttpOnly; SameSite=Lax{secure}; Max-Age=0",
        app.cookie_name()
    )) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&format!(
        "XSRF-TOKEN=; Path={scope}; SameSite=Lax{secure}; Max-Age=0",
    )) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

async fn dispatch(req: &mut WebRequest<'_>, path: &str, ajax: bool) -> Result<Response> {
    let segments: Vec<_> = path
        .trim_start_matches('/')
        .trim_end_matches('/')
        .split('/')
        .collect();
    let segments = if segments == [""] { &[][..] } else { &segments[..] };
    if segments.first() == Some(&"oauth") {
        return mcp_oauth::approval(req, segments).await;
    }
    if segments.first() == Some(&"oidc") {
        return oidc::dispatch(req, segments).await;
    }
    if segments.first() == Some(&"saml2") {
        return saml2::dispatch(req, segments).await;
    }
    if matches!(segments, ["login" | "register", "service", ..]) {
        return social::dispatch(req, segments).await;
    }
    if matches!(
        segments.first(),
        Some(&("login" | "logout" | "register" | "password"))
    ) {
        return auth::dispatch(req, segments).await;
    }
    if segments.first() == Some(&"mfa") {
        return mfa::dispatch(req, segments).await;
    }
    if let ["help", page @ ("tinymce" | "wysiwyg")] = segments {
        if !matches!(req.method, Method::GET | Method::HEAD) {
            return Err(method_not_allowed());
        }
        return req.render(&format!("help.{page}"), json!({})).await;
    }
    // Public disks and system logos are available even on a private wiki.
    if matches!(segments, ["uploads", "images", ..]) {
        return m2::dispatch(req, segments)
            .await
            .unwrap_or_else(|| Err(missing()));
    }
    if block_editor::allowed(segments).is_some() {
        return block_editor::dispatch(req, segments).await;
    }
    if req.actor.is_none() {
        if ajax {
            return Ok((
                StatusCode::UNAUTHORIZED,
                Json(json!({"message":"Unauthenticated"})),
            )
                .into_response());
        }
        if req.method == Method::GET {
            req.session.intended = intended(req.app.mount(), &req.ctx.current_url);
        }
        return Ok(req.redirect("/login"));
    }
    if let Some(result) = api_docs::dispatch(req, segments).await {
        return result;
    }
    if let ["api-tokens", path @ ..] = segments {
        return api_tokens_web::dispatch(req, path).await;
    }
    if let ["layouts", route @ ..] = segments {
        return m4c_themes::layout(req, route).await;
    }
    if let Some(result) = inertia_api::dispatch(req, segments).await {
        return result;
    }
    if m3c::allowed(segments).is_some() {
        return m3c::dispatch(req, segments).await;
    }
    if duplicates::allowed(segments).is_some() {
        return duplicates::dispatch(req, segments).await;
    }
    if let ["import", route @ ..] = segments {
        return m4b_imports::dispatch(req, route).await;
    }
    if let Some(result) = m4a_exports::dispatch(req, segments).await {
        return result;
    }
    if let Some(result) = m2::dispatch(req, segments).await {
        return result;
    }
    if matches!(
        segments.first(),
        Some(&("settings" | "my-account" | "preferences" | "user"))
    ) {
        admin::dispatch(req, segments).await
    } else {
        wiki::dispatch(req, segments).await
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_path, intended, relative};

    #[test]
    fn intended_locations_stay_inside_mount_and_skip_auth_routes() {
        assert_eq!(
            intended("/books", "/books/books/guide?view=list").as_deref(),
            Some("/books/books/guide?view=list")
        );
        for location in [
            "https://outside.example/kb/books",
            "//outside.example/kb",
            "/kbx/books",
            "/kb//outside.example/",
            "/kb/../outside",
            "/kb/%2e%2e/outside",
            "/kb/%252e%252e/outside",
            "/kb/%2foutside",
            "/kb/\\outside",
            "/kb/%5coutside",
            "/kb/books?search=%0A",
            "/kb/login",
            "/kb/%6cogout",
            "/kb/register/confirm",
            "/kb/password/email",
            "/kb/mfa/verify",
            "/kb/mfa/setup",
            "/kb/%6dfa/totp/generate",
        ] {
            assert!(intended("/kb", location).is_none(), "{location}");
        }
        assert_eq!(relative("/kb", "/kb"), Some("/"));
        assert_eq!(relative("/kb", "/kbc"), None);
        assert!(decode_path("/dist/%2fshell.js").is_none());
    }
}
