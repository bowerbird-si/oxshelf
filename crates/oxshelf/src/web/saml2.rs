use super::*;
use laravel_rust_saml2_core::{
    AuthnRequestOptions, IdpMetadata, LogoutRequestOptions, NAMEID_EMAIL_ADDRESS, Saml2Client, Saml2Error,
};
use oxshelf_core::access::{
    AccessError, CheckGuard, LoginService, RegistrationService,
    group_sync::GroupSyncService,
    mfa::MfaError,
    saml2::{
        SAML2_ACS_CACHE_TTL, SAML2_ACS_MAX_ENTRIES, SAML2_ACS_MAX_TOTAL_BYTES, SAML2_MAX_ACS_PAYLOAD_BYTES,
        SAML2_METADATA_CACHE_TTL, SlsMessageKind, build_saml2_client, build_saml2_dump_json,
        build_sp_metadata_xml, classify_raw_sls_query, decrypt_acs_response, encrypt_acs_response,
        extract_saml2_user_details, fetch_idp_metadata_bytes, generate_acs_id, is_valid_acs_id,
        parse_idp_metadata_bytes, replay_cache_ttl, saml2_acs_cache_key, saml2_metadata_cache_key,
        saml2_replay_cache_key, validate_sls_relay_state,
    },
};
use oxshelf_lang::Translator;
use std::collections::HashMap;

/// Bounds outstanding unconsumed `saml2_acs:` handoff entries by count and total bytes.
pub(super) struct Saml2AcsLimiter {
    entries: HashMap<String, (Instant, usize)>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for Saml2AcsLimiter {
    fn default() -> Self {
        Self::new(SAML2_ACS_MAX_ENTRIES, SAML2_ACS_MAX_TOTAL_BYTES)
    }
}

impl Saml2AcsLimiter {
    pub(super) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    fn take_expired(&mut self, now: Instant) -> Vec<String> {
        let mut expired = Vec::new();
        self.entries.retain(|id, (expires_at, bytes)| {
            if *expires_at <= now {
                self.total_bytes = self.total_bytes.saturating_sub(*bytes);
                expired.push(id.clone());
                false
            } else {
                true
            }
        });
        expired
    }

    fn try_reserve(&mut self, id: &str, bytes: usize, expires_at: Instant) -> bool {
        if self.entries.len() >= self.max_entries || self.total_bytes.saturating_add(bytes) > self.max_bytes {
            return false;
        }
        if let Some((_, prev)) = self.entries.insert(id.to_owned(), (expires_at, bytes)) {
            self.total_bytes = self.total_bytes.saturating_sub(prev);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        true
    }

    fn release(&mut self, id: &str) {
        if let Some((_, bytes)) = self.entries.remove(id) {
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
    }
}

pub(super) fn disallowed_method(segments: &[&str], method: &Method) -> Option<&'static str> {
    match segments {
        ["saml2", "login" | "logout"] if *method != Method::POST => Some("POST"),
        ["saml2", "metadata" | "sls"] if !matches!(*method, Method::GET | Method::HEAD) => Some("GET, HEAD"),
        ["saml2", "acs"] if !matches!(*method, Method::GET | Method::HEAD | Method::POST) => {
            Some("GET, HEAD, POST")
        }
        _ => None,
    }
}

fn translate(req: &WebRequest<'_>, key: &str, replace: &[(&str, &str)]) -> String {
    req.app
        .services
        .translations
        .translate(key, replace, Some(&req.ctx.locale))
}

fn fail_saml2(req: &mut WebRequest<'_>) -> Response {
    let system = req.app.config.saml2().name.clone();
    let msg = translate(req, "errors.saml_fail_authed", &[("system", &system)]);
    req.flash("error", &msg);
    req.redirect("/login")
}

async fn resolve_idp_metadata(app: &WebApp) -> std::result::Result<Option<IdpMetadata>, Saml2Error> {
    let saml2 = app.config.saml2();
    if !saml2.autoload_metadata {
        return Ok(None);
    }
    let metadata_url = saml2
        .idp_entity_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            Saml2Error::Configuration(
                "SAML2_IDP_ENTITYID must be set when SAML2_AUTOLOAD_METADATA is enabled".to_owned(),
            )
        })?;

    let cache_key = saml2_metadata_cache_key(metadata_url);
    if let Ok(Some(bytes)) = app.services.cache.get(&cache_key)
        && let Ok(meta) = parse_idp_metadata_bytes(&bytes)
    {
        return Ok(Some(meta));
    }

    let _guard = app.saml2_metadata_lock.lock().await;
    if let Ok(Some(bytes)) = app.services.cache.get(&cache_key)
        && let Ok(meta) = parse_idp_metadata_bytes(&bytes)
    {
        return Ok(Some(meta));
    }

    let bytes = fetch_idp_metadata_bytes(
        metadata_url,
        &app.ssr_validator,
        app.saml2_metadata_fetcher.as_deref(),
    )
    .await?;
    let meta = parse_idp_metadata_bytes(&bytes)?;
    let _ = app
        .services
        .cache
        .put(&cache_key, &bytes, SAML2_METADATA_CACHE_TTL);
    Ok(Some(meta))
}

async fn resolve_client(app: &WebApp) -> std::result::Result<Saml2Client, Saml2Error> {
    let metadata = resolve_idp_metadata(app).await?;
    build_saml2_client(&app.config, metadata.as_ref())
}

/// Stateless `POST /saml2/acs` handler running WITHOUT session, error-sharing, or CSRF middleware
/// (ADR 0009 §8 / BookStack `routes/web.php:362-366`).
///
/// Encrypts `SAMLResponse` under `APP_KEY` AEAD, caches it under `saml2_acs:<16 CSPRNG chars>`
/// with a 10 s TTL, and redirects (`302`) to `GET /saml2/acs?id=<id>` so the browser carries
/// its `SameSite=Lax` session cookie on the top-level GET.
pub(super) fn start_acs(app: &Arc<WebApp>, form: &Fields) -> Response {
    if !CheckGuard::allows_saml2(app.config.auth_method()) {
        return redirect(&app.location("/"));
    }

    let Some(app_key) = app.config.app_key() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "application encryption key is not configured",
        )
            .into_response();
    };

    let Some(saml_response) = form.get("SAMLResponse").filter(|s| !s.is_empty()) else {
        return redirect(&app.location("/login"));
    };

    if saml_response.len() > SAML2_MAX_ACS_PAYLOAD_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            "SAMLResponse exceeds maximum allowed size",
        )
            .into_response();
    }

    let acs_id = generate_acs_id();
    let encrypted = match encrypt_acs_response(app_key, &acs_id, saml_response) {
        Ok(enc) => enc,
        Err(MfaError::EnvelopeTooLarge) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                "SAMLResponse exceeds maximum allowed size",
            )
                .into_response();
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    let now = Instant::now();
    let expired_ids = match app.saml2_acs_limiter.lock() {
        Ok(mut limiter) => limiter.take_expired(now),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    for expired_id in expired_ids {
        let _ = app.services.cache.forget(&saml2_acs_cache_key(&expired_id));
    }

    let reserved = match app.saml2_acs_limiter.lock() {
        Ok(mut limiter) => limiter.try_reserve(&acs_id, encrypted.len(), now + SAML2_ACS_CACHE_TTL),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if !reserved {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, HeaderValue::from_static("10"))],
            "SAML2 handoff cache capacity exceeded",
        )
            .into_response();
    }

    if app
        .services
        .cache
        .put(
            &saml2_acs_cache_key(&acs_id),
            encrypted.as_bytes(),
            SAML2_ACS_CACHE_TTL,
        )
        .is_err()
    {
        if let Ok(mut limiter) = app.saml2_acs_limiter.lock() {
            limiter.release(&acs_id);
        }
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    redirect(&app.location(&format!("/saml2/acs?id={acs_id}")))
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    if !CheckGuard::allows_saml2(req.app.config.auth_method()) {
        let msg = translate(req, "errors.permission", &[]);
        req.flash("error", &msg);
        return Ok(req.redirect("/"));
    }

    let get = matches!(req.method, Method::GET | Method::HEAD);
    let post = req.method == Method::POST;

    match path {
        ["saml2", "login"] if post => login(req).await,
        ["saml2", "logout"] if post => logout(req).await,
        ["saml2", "metadata"] if get => metadata(req),
        ["saml2", "acs"] if get => process_acs(req).await,
        ["saml2", "sls"] if get => sls(req).await,
        ["saml2", "login" | "logout" | "metadata" | "acs" | "sls"] => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}

fn metadata(req: &WebRequest<'_>) -> Result<Response> {
    let xml = build_sp_metadata_xml(&req.app.config).map_err(|err| {
        log::warn!("SAML2 SP metadata generation failed: {err}");
        Failure::Internal
    })?;
    Ok((
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/xml; charset=utf-8"),
        )],
        xml,
    )
        .into_response())
}

async fn login(req: &mut WebRequest<'_>) -> Result<Response> {
    let client = match resolve_client(req.app).await {
        Ok(client) => client,
        Err(err) => {
            log::warn!("SAML2 login configuration/metadata failed: {err}");
            return Ok(fail_saml2(req));
        }
    };

    let acs_url = req
        .app
        .config
        .url(&["saml2", "acs"])
        .map_err(|_| Failure::Internal)?
        .to_string();
    let options = AuthnRequestOptions {
        relay_state: Some(acs_url),
        ..AuthnRequestOptions::new()
    };

    let authn_req = match client.build_authn_request(&options) {
        Ok(built) => built,
        Err(err) => {
            log::warn!("SAML2 AuthnRequest build failed: {err}");
            return Ok(fail_saml2(req));
        }
    };

    req.session.saml2_request_id = Some(authn_req.id);
    Ok(redirect(&authn_req.redirect_url))
}

async fn process_acs(req: &mut WebRequest<'_>) -> Result<Response> {
    // Always consume `saml2_request_id` once before any validation or I/O.
    let request_id = req.session.saml2_request_id.take();

    let app_key = req
        .app
        .config
        .app_key()
        .ok_or_else(|| Failure::from(MfaError::EncryptionUnavailable))?;

    let Some(acs_id) = req.query.get("id").filter(|id| is_valid_acs_id(id)) else {
        return Ok(fail_saml2(req));
    };

    // Atomically pull & delete `saml2_acs:<id>` (single use) and release its handoff slot.
    let encrypted_bytes = req
        .app
        .services
        .cache
        .pull(&saml2_acs_cache_key(acs_id))
        .map_err(|_| Failure::Internal)?;
    if let Ok(mut limiter) = req.app.saml2_acs_limiter.lock() {
        limiter.release(acs_id);
    }
    let Some(encrypted_bytes) = encrypted_bytes else {
        return Ok(fail_saml2(req));
    };
    let Ok(encrypted_str) = String::from_utf8(encrypted_bytes) else {
        return Ok(fail_saml2(req));
    };
    let Ok(saml_response) = decrypt_acs_response(app_key, acs_id, &encrypted_str) else {
        return Ok(fail_saml2(req));
    };

    let client = match resolve_client(req.app).await {
        Ok(client) => client,
        Err(err) => {
            log::warn!("SAML2 ACS setup/metadata failed: {err}");
            return Ok(fail_saml2(req));
        }
    };

    let now_unix = mfa::now_unix();
    let assertion = match client.process_response_at(&saml_response, request_id.as_deref(), now_unix) {
        Ok(assertion) => assertion,
        Err(Saml2Error::InvalidInResponseTo { .. }) => {
            let msg = translate(req, "errors.saml_invalid_response_id", &[]);
            req.flash("error", &msg);
            return Ok(req.redirect("/login"));
        }
        Err(err) => {
            log::warn!("SAML2 ACS response validation failed: {err}");
            return Ok(fail_saml2(req));
        }
    };

    // CRITICAL (ADR 0009 §8 / T21): atomically insert `assertion_id` if absent, retaining until
    // at least `assertion.replay_cache_until` (NEVER `not_on_or_after`). Concurrent replays fail.
    let replay_key = saml2_replay_cache_key(&assertion.issuer, &assertion.assertion_id);
    let replay_ttl = replay_cache_ttl(assertion.replay_cache_until, now_unix);
    let inserted = req
        .app
        .services
        .cache
        .add(
            &replay_key,
            assertion.replay_cache_until.to_string().as_bytes(),
            replay_ttl,
        )
        .map_err(|_| Failure::Internal)?;
    if !inserted {
        log::warn!("SAML2 assertion replay rejected for issuer={}", assertion.issuer);
        return Ok(fail_saml2(req));
    }

    let saml2_cfg = req.app.config.saml2();
    let details = match extract_saml2_user_details(&assertion, saml2_cfg) {
        Ok(details) => details,
        Err(err) => {
            log::warn!("SAML2 user detail extraction failed: {err}");
            return Ok(fail_saml2(req));
        }
    };

    // SAML2_DUMP_USER_DETAILS runs ONLY AFTER full cryptographic, claim, and replay verification.
    // Returns `{id_from_idp, attrs_from_idp, attrs_after_parsing}` (never raw XML, certs, or keys).
    if saml2_cfg.dump_user_details {
        return Ok((
            StatusCode::OK,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(build_saml2_dump_json(
                &assertion,
                &details,
                saml2_cfg.user_to_groups,
            )),
        )
            .into_response());
    }

    let Some(email) = details.email.as_deref().filter(|e| !e.is_empty()) else {
        let msg = translate(req, "errors.saml_no_email_address", &[]);
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    };

    if req.actor.as_ref().is_some_and(|actor| !actor.is_guest()) {
        let msg = translate(req, "errors.saml_already_logged_in", &[]);
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    }

    if details.external_id.trim().is_empty() {
        return Ok(fail_saml2(req));
    }

    let registration = match RegistrationService::new(&req.app.repo)
        .find_or_register(&details.name, email, &details.external_id)
        .await
    {
        Ok(reg) => reg,
        Err(AccessError::UserExistsDifferentCreds) => {
            let msg = translate(
                req,
                "errors.error_user_exists_different_creds",
                &[("email", email)],
            );
            req.flash("error", &msg);
            return Ok(req.redirect("/login"));
        }
        Err(AccessError::RegistrationEmailDomainInvalid) => {
            let msg = translate(req, "auth.registration_email_domain_invalid", &[]);
            req.flash("error", &msg);
            return Ok(req.redirect("/login"));
        }
        Err(AccessError::AmbiguousExternalAuthId | AccessError::ExternalAuthIdInUse) => {
            log::warn!("SAML2 login rejected due to ambiguous or conflicting external_auth_id");
            return Ok(fail_saml2(req));
        }
        Err(AccessError::GuestLoginNotAllowed) => return Err(forbidden()),
        Err(AccessError::Domain(DomainError::Invalid(message))) => {
            req.flash("error", message);
            return Ok(req.redirect("/login"));
        }
        Err(AccessError::Domain(domain)) => return Err(domain.into()),
        Err(_) => return Err(Failure::Internal),
    };

    let confirmation_sent = if let Some(token) = registration.confirmation_token.as_deref() {
        if auth::notify(
            req.app,
            &registration.user.email,
            "Confirm your OxShelf account",
            &["register", "confirm", token],
        )
        .await
        .is_err()
        {
            let msg = translate(req, "auth.email_confirm_send_error", &[]);
            req.flash("error", &msg);
            return Ok(req.redirect("/register/confirm"));
        }
        true
    } else {
        false
    };

    if saml2_cfg.user_to_groups {
        GroupSyncService::new(&req.app.repo)
            .sync_user_with_found_groups(
                registration.user.id,
                &details.groups,
                saml2_cfg.remove_from_groups,
            )
            .await?;
    }

    let candidate = req
        .app
        .repo
        .session_candidate(registration.user.id)
        .await?
        .ok_or_else(forbidden)?;
    let old_fp = candidate
        .session_fingerprint(req.session.csrf.as_bytes())
        .ok_or(Failure::Internal)?;

    // Preserve session index and NameID across session rotation and pending MFA handoff for SLO.
    req.session.saml2_session_index = assertion.session_index.clone();
    req.session.saml2_name_id = Some(assertion.name_id.clone());
    req.session.saml2_name_id_format = assertion.name_id_format.clone();

    let outcome = LoginService::new(&req.app.repo)
        .login(
            registration.user.id,
            "saml2",
            &mut req.session.mfa,
            req.session.csrf.as_bytes(),
            now_unix,
        )
        .await
        .map_err(|err| match err {
            AccessError::GuestLoginNotAllowed => forbidden(),
            AccessError::Domain(domain) => Failure::from(domain),
            _ => Failure::Internal,
        })?;

    mfa::finish_login_outcome_with_confirmation(req, outcome, &old_fp, None, confirmation_sent)
}

fn default_logout_absolute_url(config: &OxShelfConfig) -> Result<(String, &'static str)> {
    let default_path = LoginService::logout_redirect_path(config);
    let url = if default_path == "/login?prevent_auto_init=true" {
        let mut u = config.url(&["login"]).map_err(|_| Failure::Internal)?;
        u.query_pairs_mut().append_pair("prevent_auto_init", "true");
        u
    } else {
        config.url(&[]).map_err(|_| Failure::Internal)?
    };
    Ok((url.to_string(), default_path))
}

async fn logout(req: &mut WebRequest<'_>) -> Result<Response> {
    let Some(member) = req.actor.as_ref().filter(|actor| !actor.is_guest()).cloned() else {
        return Ok(req.redirect("/login"));
    };

    let session_index = req.session.saml2_session_index.take();
    let name_id = req
        .session
        .saml2_name_id
        .take()
        .unwrap_or_else(|| member.user().email.clone());
    let name_id_format = req
        .session
        .saml2_name_id_format
        .take()
        .or_else(|| Some(NAMEID_EMAIL_ADDRESS.to_owned()));

    let (return_url, default_path) = default_logout_absolute_url(&req.app.config)?;

    // Log out locally immediately (matching BookStack `Saml2Service::logout`), then store
    // `saml2_logout_request_id` on the fresh session so `/saml2/sls` verifies `InResponseTo`.
    req.session = Session::default();
    req.sign_in(None);

    let client = match resolve_client(req.app).await {
        Ok(client) => client,
        Err(err) => {
            log::warn!("SAML2 logout setup/metadata failed: {err}");
            return Ok(req.redirect(default_path));
        }
    };

    let options = LogoutRequestOptions {
        name_id: Some(name_id),
        name_id_format,
        session_index,
        relay_state: Some(return_url),
        ..Default::default()
    };

    match client.build_logout_request(&options) {
        Ok(built) => {
            req.session.saml2_logout_request_id = Some(built.id);
            Ok(redirect(&built.redirect_url))
        }
        Err(Saml2Error::SingleLogoutNotSupported) => Ok(req.redirect(default_path)),
        Err(err) => {
            log::warn!("SAML2 LogoutRequest build failed: {err}");
            Ok(req.redirect(default_path))
        }
    }
}

async fn sls(req: &mut WebRequest<'_>) -> Result<Response> {
    let expected_logout_id = req.session.saml2_logout_request_id.take();
    let raw_query = req.raw_query.clone();

    let kind = match classify_raw_sls_query(&raw_query) {
        Ok(kind) => kind,
        Err(err) => {
            log::warn!("SAML2 SLS query classification failed: {err}");
            return Ok(fail_saml2(req));
        }
    };

    let client = match resolve_client(req.app).await {
        Ok(client) => client,
        Err(err) => {
            log::warn!("SAML2 SLS setup/metadata failed: {err}");
            return Ok(fail_saml2(req));
        }
    };

    let default_path = LoginService::logout_redirect_path(&req.app.config);

    match kind {
        SlsMessageKind::LogoutResponse => {
            let parsed =
                match client.process_logout_response_redirect(&raw_query, expected_logout_id.as_deref()) {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        log::warn!("SAML2 SLS LogoutResponse verification failed: {err}");
                        return Ok(fail_saml2(req));
                    }
                };

            req.session = Session::default();
            req.sign_in(None);

            if let Some(ref relay_state) = parsed.relay_state {
                match validate_sls_relay_state(relay_state, &req.app.config) {
                    Ok(safe_target) => return Ok(redirect(&safe_target)),
                    Err(err) => {
                        log::warn!("SAML2 SLS rejected untrusted RelayState: {err}");
                    }
                }
            }
            Ok(req.redirect(default_path))
        }
        SlsMessageKind::LogoutRequest => {
            let parsed = match client.process_logout_request_redirect(&raw_query) {
                Ok(parsed) => parsed,
                Err(err) => {
                    log::warn!("SAML2 SLS LogoutRequest verification failed: {err}");
                    return Ok(fail_saml2(req));
                }
            };

            // Only terminate the local session AFTER cryptographic verification of the IdP's request.
            req.session = Session::default();
            req.sign_in(None);

            match client.build_logout_response(&parsed.id, parsed.relay_state.as_deref(), None) {
                Ok(built) => Ok(redirect(&built.redirect_url)),
                Err(Saml2Error::SingleLogoutNotSupported) => Ok(req.redirect(default_path)),
                Err(err) => {
                    log::warn!("SAML2 SLS LogoutResponse build failed: {err}");
                    Ok(req.redirect(default_path))
                }
            }
        }
    }
}
