use super::*;
use laravel_rust_oidc_core::{OidcClient, OidcDiscovery, OidcError};
use oxshelf_core::{
    access::{
        AccessError, CheckGuard, LoginService, RegistrationService,
        group_sync::GroupSyncService,
        oidc::{
            OIDC_DISCOVERY_CACHE_TTL, OidcUserDetails, OxShelfOidcTransport, build_oidc_client,
            build_oidc_end_session_url, configured_issuer, exchange_oidc_code, fetch_discovery_document,
            format_oidc_state, oidc_discovery_cache_key, verify_oidc_state,
        },
    },
    config::OidcEndSessionEndpoint,
    media::ImageService,
};
use oxshelf_lang::Translator;

pub(super) fn disallowed_method(segments: &[&str], method: &Method) -> Option<&'static str> {
    match segments {
        ["oidc", "login" | "logout"] if *method != Method::POST => Some("POST"),
        ["oidc", "callback"] if !matches!(*method, Method::GET | Method::HEAD) => Some("GET, HEAD"),
        _ => None,
    }
}

fn translate(req: &WebRequest<'_>, key: &str, replace: &[(&str, &str)]) -> String {
    req.app
        .services
        .translations
        .translate(key, replace, Some(&req.ctx.locale))
}

fn fail_oidc(req: &mut WebRequest<'_>) -> Response {
    let system = req.app.config.oidc().name.clone();
    let msg = translate(req, "errors.oidc_fail_authed", &[("system", &system)]);
    req.flash("error", &msg);
    req.redirect("/login")
}

fn build_transport(app: &WebApp) -> std::result::Result<OxShelfOidcTransport, OidcError> {
    match &app.oidc_transport {
        Some(custom) => Ok(OxShelfOidcTransport::with_custom(custom.clone())),
        None => OxShelfOidcTransport::production(),
    }
}

async fn resolve_discovery(
    app: &WebApp,
    transport: &OxShelfOidcTransport,
) -> std::result::Result<Option<OidcDiscovery>, OidcError> {
    if !app.config.oidc().discover {
        return Ok(None);
    }
    let issuer = configured_issuer(&app.config).ok_or_else(|| {
        OidcError::Configuration("Missing required configuration \"issuer\" value".to_owned())
    })?;
    let cache_key = oidc_discovery_cache_key(issuer);
    if let Ok(Some(bytes)) = app.services.cache.get(&cache_key)
        && let Ok(doc) = OidcDiscovery::parse_and_validate(&bytes, issuer, false)
    {
        return Ok(Some(doc));
    }

    let _guard = app.oidc_discovery_lock.lock().await;
    if let Ok(Some(bytes)) = app.services.cache.get(&cache_key)
        && let Ok(doc) = OidcDiscovery::parse_and_validate(&bytes, issuer, false)
    {
        return Ok(Some(doc));
    }

    let doc = fetch_discovery_document(issuer, transport).await?;
    if let Ok(bytes) = serde_json::to_vec(&doc) {
        let _ = app
            .services
            .cache
            .put(&cache_key, &bytes, OIDC_DISCOVERY_CACHE_TTL);
    }
    Ok(Some(doc))
}

async fn resolve_client(
    app: &WebApp,
) -> std::result::Result<
    (
        OidcClient<OxShelfOidcTransport>,
        OxShelfOidcTransport,
        Option<OidcDiscovery>,
    ),
    OidcError,
> {
    let transport = build_transport(app)?;
    let discovered = resolve_discovery(app, &transport).await?;
    let client = build_oidc_client(&app.config, transport.clone(), discovered.as_ref())?;
    Ok((client, transport, discovered))
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    if !CheckGuard::allows_oidc(req.app.config.auth_method()) {
        let msg = translate(req, "errors.permission", &[]);
        req.flash("error", &msg);
        return Ok(req.redirect("/"));
    }

    let get = matches!(req.method, Method::GET | Method::HEAD);
    let post = req.method == Method::POST;

    match path {
        ["oidc", "login"] if post => login(req).await,
        ["oidc", "callback"] if get => callback(req).await,
        ["oidc", "logout"] if post => logout(req).await,
        ["oidc", "login" | "callback" | "logout"] => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}

async fn login(req: &mut WebRequest<'_>) -> Result<Response> {
    let (client, _, _) = match resolve_client(req.app).await {
        Ok(resolved) => resolved,
        Err(err) => {
            log::warn!("OIDC login configuration/discovery failed: {err}");
            return Ok(fail_oidc(req));
        }
    };

    let auth_req = match client.authorization_url(&[]).await {
        Ok(auth_req) => auth_req,
        Err(err) => {
            log::warn!("OIDC authorization URL generation failed: {err}");
            return Ok(fail_oidc(req));
        }
    };

    req.session.oidc_state = Some(format_oidc_state(mfa::now_unix(), &auth_req.state.state));
    req.session.oidc_pkce_code = auth_req.state.code_verifier.clone();
    req.session.oidc_nonce = auth_req.state.nonce.clone();
    Ok(req.external_redirect(auth_req.url.as_str()))
}

async fn callback(req: &mut WebRequest<'_>) -> Result<Response> {
    // Always consume state, PKCE verifier, and nonce once before any validation or I/O.
    let stored_state = req.session.oidc_state.take();
    let stored_pkce = req.session.oidc_pkce_code.take();
    let stored_nonce = req.session.oidc_nonce.take();

    let returned_state = req.query.get("state");
    if !verify_oidc_state(stored_state.as_deref(), returned_state, mfa::now_unix()) {
        return Ok(fail_oidc(req));
    }
    if req.query.get("error").is_some() {
        return Ok(fail_oidc(req));
    }
    let Some(code) = req.query.get("code").filter(|c| !c.is_empty()) else {
        return Ok(fail_oidc(req));
    };
    let (Some(pkce_verifier), Some(nonce)) = (
        stored_pkce.filter(|v| !v.is_empty()),
        stored_nonce.filter(|v| !v.is_empty()),
    ) else {
        return Ok(fail_oidc(req));
    };

    let (client, transport, discovered) = match resolve_client(req.app).await {
        Ok(resolved) => resolved,
        Err(err) => {
            log::warn!("OIDC callback setup/discovery failed: {err}");
            return Ok(fail_oidc(req));
        }
    };

    let oidc_user = match exchange_oidc_code(&client, &transport, code, &pkce_verifier, &nonce).await {
        Ok(user) => user,
        Err(err) => {
            log::warn!("OIDC token exchange or ID token verification failed: {err}");
            return Ok(fail_oidc(req));
        }
    };

    let oidc_cfg = req.app.config.oidc();
    // Hardening (ADR 0009 §5 / T20): OIDC_DUMP_USER_DETAILS runs ONLY AFTER structure,
    // signature, iss, aud, azp, exp, iat, sub, and nonce verification succeed. Dumps claims
    // JSON only (never tokens, client secret, or PKCE verifier) with Cache-Control: no-store.
    if oidc_cfg.dump_user_details {
        return Ok((
            StatusCode::OK,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(Value::Object(oidc_user.raw)),
        )
            .into_response());
    }

    let mut details = OidcUserDetails::default();
    details.populate_from_claims(&oidc_user.raw, oidc_cfg);

    let has_userinfo_endpoint = oidc_cfg.userinfo_endpoint.is_some()
        || discovered
            .as_ref()
            .and_then(|d| d.userinfo_endpoint.as_deref())
            .is_some_and(|u| !u.is_empty());

    if !details.is_fully_populated(oidc_cfg.user_to_groups)
        && has_userinfo_endpoint
        && let Some(access_token) = oidc_user.tokens.access_token.as_deref()
    {
        match client.fetch_userinfo(access_token, &oidc_user.sub).await {
            Ok(userinfo_claims) => details.populate_from_claims(&userinfo_claims, oidc_cfg),
            Err(err) => {
                log::warn!("OIDC userinfo validation failed: {err}");
                return Ok(fail_oidc(req));
            }
        }
    }

    let Some(email) = details.email.as_deref().filter(|e| !e.is_empty()) else {
        let msg = translate(req, "errors.oidc_no_email_address", &[]);
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    };

    let Some(external_id) = details.external_id.as_deref().filter(|s| !s.trim().is_empty()) else {
        return Ok(fail_oidc(req));
    };

    let name = details
        .name
        .as_deref()
        .filter(|n| !n.is_empty())
        .unwrap_or(external_id);

    if req.actor.as_ref().is_some_and(|actor| !actor.is_guest()) {
        let msg = translate(req, "errors.oidc_already_logged_in", &[]);
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    }

    let registration = match RegistrationService::new(&req.app.repo)
        .find_or_register(name, email, external_id)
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
            log::warn!("OIDC login rejected due to ambiguous or conflicting external_auth_id");
            return Ok(fail_oidc(req));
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

    if oidc_cfg.fetch_avatar
        && let Some(picture_url) = details.picture.as_deref()
    {
        let images = ImageService::new(&req.app.repo, &req.app.media_storage);
        let has_avatar = images.user_has_avatar(registration.user.id).await.unwrap_or(true);
        if !has_avatar {
            let max_bytes = req.app.config.file_upload_limit_bytes().min(50 * 1024 * 1024);
            match req
                .app
                .ssr_validator
                .get_bytes(picture_url, max_bytes, Duration::from_secs(5), 2)
                .await
            {
                Ok(bytes) => {
                    if let Err(err) = images.assign_user_avatar(registration.user.id, bytes).await {
                        log::warn!(
                            "Failed to store OIDC avatar for user_id={}: {err}",
                            registration.user.id
                        );
                    }
                }
                Err(err) => {
                    log::warn!(
                        "Failed to fetch OIDC avatar for user_id={}: {err}",
                        registration.user.id
                    );
                }
            }
        }
    }

    if oidc_cfg.user_to_groups {
        GroupSyncService::new(&req.app.repo)
            .sync_user_with_found_groups(
                registration.user.id,
                details.groups.as_deref().unwrap_or(&[]),
                oidc_cfg.remove_from_groups,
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

    req.session.oidc_id_token = oidc_user.tokens.id_token.clone();

    let outcome = LoginService::new(&req.app.repo)
        .login(
            registration.user.id,
            "oidc",
            &mut req.session.mfa,
            req.session.csrf.as_bytes(),
            mfa::now_unix(),
        )
        .await
        .map_err(|err| match err {
            AccessError::GuestLoginNotAllowed => forbidden(),
            AccessError::Domain(domain) => Failure::from(domain),
            _ => Failure::Internal,
        })?;

    mfa::finish_login_outcome_with_confirmation(req, outcome, &old_fp, None, confirmation_sent)
}

async fn logout(req: &mut WebRequest<'_>) -> Result<Response> {
    let id_token = req.session.oidc_id_token.take();
    req.session = Session::default();
    req.sign_in(None);

    let default_path = LoginService::logout_redirect_path(&req.app.config);
    let default_url = if default_path == "/login?prevent_auto_init=true" {
        let mut url = req.app.config.url(&["login"]).map_err(|_| Failure::Internal)?;
        url.query_pairs_mut().append_pair("prevent_auto_init", "true");
        url
    } else {
        req.app.config.url(&[]).map_err(|_| Failure::Internal)?
    };

    let endpoint = match &req.app.config.oidc().end_session_endpoint {
        OidcEndSessionEndpoint::Disabled => None,
        OidcEndSessionEndpoint::Url(url) => Some(url.as_str().to_owned()),
        OidcEndSessionEndpoint::Discover => match build_transport(req.app) {
            Ok(transport) => match resolve_discovery(req.app, &transport).await {
                Ok(Some(doc)) => doc.end_session_endpoint.filter(|u| !u.is_empty()),
                Ok(None) => None,
                Err(err) => {
                    log::warn!("OIDC logout discovery lookup failed: {err}");
                    None
                }
            },
            Err(err) => {
                log::warn!("OIDC logout transport setup failed: {err}");
                None
            }
        },
    };

    if let Some(endpoint) = endpoint {
        match build_oidc_end_session_url(&endpoint, id_token.as_deref(), &default_url) {
            Ok(url) => return Ok(req.external_redirect(url.as_str())),
            Err(err) => {
                log::warn!("OIDC end_session_endpoint URL invalid: {err}");
            }
        }
    }

    Ok(req.redirect(default_path))
}
