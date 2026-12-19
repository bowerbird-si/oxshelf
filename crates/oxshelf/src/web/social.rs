use super::*;
use laravel_rust_socialite_providers_core::{
    OAuth1RequestToken, SecretString as SocialSecretString, SocialDriver as ResolvedSocialDriver, SocialUser,
};
use oxshelf_core::{
    access::{
        AccessError, ExternalRegistrationInput, LoginService, RegistrationService,
        social::{
            SocialAccountRepo, build_socialite_manager, driver_title_name, normalize_driver,
            sanitize_provider_error_description,
        },
    },
    config::{AuthMethod, SocialDriver},
};
use oxshelf_lang::Translator;

const ACTION_LOGIN: &str = "login";
const ACTION_REGISTER: &str = "register";

pub(super) fn disallowed_method(segments: &[&str], method: &Method) -> Option<&'static str> {
    let is_get = matches!(*method, Method::GET | Method::HEAD);
    match segments {
        ["login", "service", _] | ["login", "service", _, "callback"] | ["register", "service", _]
            if !is_get =>
        {
            Some("GET, HEAD")
        }
        ["login", "service", _, "detach"] if *method != Method::POST => Some("POST"),
        _ => None,
    }
}

pub(super) fn active_drivers_map(app: &WebApp) -> Value {
    let mut map = Map::new();
    for driver in app.config.social().active_drivers() {
        map.insert(driver.driver.as_str().to_owned(), json!(driver.name));
    }
    Value::Object(map)
}

fn translate(req: &WebRequest<'_>, key: &str, replace: &[(&str, &str)]) -> String {
    req.app
        .services
        .translations
        .translate(key, replace, Some(&req.ctx.locale))
}

fn signed_in_member<'a>(req: &'a WebRequest<'_>) -> Option<&'a UserContext> {
    req.actor.as_ref().filter(|actor| !actor.is_guest())
}

async fn driver_not_found(req: &WebRequest<'_>) -> Result<Response> {
    let msg = translate(req, "errors.social_driver_not_found", &[]);
    let mut resp = req
        .render("errors.404", json!({"message": msg, "page_title": "Not Found"}))
        .await?;
    *resp.status_mut() = StatusCode::NOT_FOUND;
    Ok(resp)
}

async fn driver_not_configured(req: &WebRequest<'_>, driver: SocialDriver) -> Result<Response> {
    let title = driver_title_name(driver);
    let msg = translate(
        req,
        "errors.social_driver_not_configured",
        &[("socialAccount", title)],
    );
    let mut resp = req
        .render("errors.500", json!({"message": msg, "page_title": "Error"}))
        .await?;
    *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
    Ok(resp)
}

fn ensure_registration_allowed(req: &WebRequest<'_>) -> bool {
    req.app.config.auth_method() == AuthMethod::Standard
        && req
            .ctx
            .settings
            .get("registration-enabled")
            .and_then(Value::as_bool)
            == Some(true)
}

async fn resolve_active_driver(
    req: &WebRequest<'_>,
    raw_driver: &str,
) -> std::result::Result<SocialDriver, Result<Response>> {
    let normalized = normalize_driver(raw_driver);
    let Some(driver) = SocialDriver::parse(&normalized) else {
        return Err(driver_not_found(req).await);
    };
    let cfg = req.app.config.social().driver(driver);
    if !cfg.active {
        return Err(driver_not_configured(req, driver).await);
    }
    Ok(driver)
}

fn clear_social_session(session: &mut Session) {
    session.social_callback = None;
    session.social_driver = None;
    session.social_oauth2_state = None;
    session.social_pkce_verifier = None;
    session.social_oauth1_token = None;
    session.social_oauth1_token_secret = None;
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let get = matches!(req.method, Method::GET | Method::HEAD);
    let post = req.method == Method::POST;

    match path {
        ["login", "service", raw_driver] if get => start_auth(req, raw_driver, ACTION_LOGIN).await,
        ["register", "service", raw_driver] if get => {
            if signed_in_member(req).is_some() {
                return Ok(req.redirect("/"));
            }
            if !ensure_registration_allowed(req) {
                let msg = translate(req, "auth.registrations_disabled", &[]);
                req.flash("error", &msg);
                return Ok(req.redirect("/login"));
            }
            start_auth(req, raw_driver, ACTION_REGISTER).await
        }
        ["login", "service", raw_driver, "callback"] if get => callback(req, raw_driver).await,
        ["login", "service", raw_driver, "detach"] if post => detach(req, raw_driver).await,
        ["login", "service", _]
        | ["login", "service", _, "callback" | "detach"]
        | ["register", "service", _] => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}

async fn start_auth(req: &mut WebRequest<'_>, raw_driver: &str, action: &str) -> Result<Response> {
    let driver = match resolve_active_driver(req, raw_driver).await {
        Ok(found) => found,
        Err(resp) => return resp,
    };

    let manager = build_socialite_manager(&req.app.config, req.app.social_transport.clone())
        .map_err(|_| Failure::Internal)?;
    let resolved = match manager.driver(driver.as_str()) {
        Ok(d) => d,
        Err(
            laravel_rust_socialite_providers_core::Error::DriverNotConfigured(_)
            | laravel_rust_socialite_providers_core::Error::InvalidConfig { .. },
        ) => {
            return driver_not_configured(req, driver).await;
        }
        Err(err) => {
            log::warn!("Social driver `{}` initialization failed: {err}", driver.as_str());
            return driver_not_configured(req, driver).await;
        }
    };

    clear_social_session(&mut req.session);
    match resolved {
        ResolvedSocialDriver::OAuth2(provider) => {
            let auth = match provider.authorization_request() {
                Ok(auth) => auth,
                Err(err) => {
                    log::warn!(
                        "Social OAuth2 redirect build failed for `{}`: {err}",
                        driver.as_str()
                    );
                    let msg = translate(
                        req,
                        "errors.social_login_bad_response",
                        &[
                            ("socialAccount", driver.as_str()),
                            ("error", "Authorization request failed"),
                        ],
                    );
                    req.flash("error", &msg);
                    return Ok(req.redirect("/login"));
                }
            };
            req.session.social_callback = Some(action.to_owned());
            req.session.social_driver = Some(driver.as_str().to_owned());
            req.session.social_oauth2_state = auth.state.map(|s| s.expose().to_owned());
            req.session.social_pkce_verifier = auth.pkce_verifier.map(|s| s.expose().to_owned());
            Ok(req.external_redirect(&auth.url))
        }
        ResolvedSocialDriver::OAuth1(provider) => {
            let auth = match provider.request_token().await {
                Ok(auth) => auth,
                Err(err) => {
                    log::warn!(
                        "Social OAuth1 request_token failed for `{}`: {err}",
                        driver.as_str()
                    );
                    let msg = translate(
                        req,
                        "errors.social_login_bad_response",
                        &[
                            ("socialAccount", driver.as_str()),
                            ("error", "Temporary credential request failed"),
                        ],
                    );
                    req.flash("error", &msg);
                    return Ok(req.redirect("/login"));
                }
            };
            req.session.social_callback = Some(action.to_owned());
            req.session.social_driver = Some(driver.as_str().to_owned());
            req.session.social_oauth1_token = Some(auth.request_token.token);
            req.session.social_oauth1_token_secret =
                Some(auth.request_token.token_secret.expose().to_owned());
            Ok(req.external_redirect(&auth.url))
        }
    }
}

async fn callback(req: &mut WebRequest<'_>, raw_driver: &str) -> Result<Response> {
    // Always pull one-time social callback state immediately so replays fail closed.
    let action = req.session.social_callback.take();
    let expected_driver = req.session.social_driver.take();
    let stored_state = req.session.social_oauth2_state.take();
    let stored_pkce = req.session.social_pkce_verifier.take();
    let stored_oauth1_token = req.session.social_oauth1_token.take();
    let stored_oauth1_secret = req.session.social_oauth1_token_secret.take();

    let Some(action) = action else {
        let msg = translate(req, "errors.social_no_action_defined", &[]);
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    };

    if action == ACTION_REGISTER && req.app.config.social().github_login_only() {
        return Err(missing());
    }
    let normalized = normalize_driver(raw_driver);
    if req.query.get("error").is_some()
        && let Some(desc) = req.query.get("error_description")
    {
        let sanitized = sanitize_provider_error_description(desc);
        let msg = translate(
            req,
            "errors.social_login_bad_response",
            &[("socialAccount", &normalized), ("error", &sanitized)],
        );
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    }
    if let Some(error_code) = req.query.get("error").or_else(|| req.query.get("denied")) {
        let sanitized = sanitize_provider_error_description(error_code);
        let msg = translate(
            req,
            "errors.social_login_bad_response",
            &[("socialAccount", &normalized), ("error", &sanitized)],
        );
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    }

    let driver = match resolve_active_driver(req, raw_driver).await {
        Ok(found) => found,
        Err(resp) => return resp,
    };

    if expected_driver.as_deref() != Some(driver.as_str()) {
        let msg = translate(
            req,
            "errors.social_login_bad_response",
            &[
                ("socialAccount", driver.as_str()),
                ("error", "Invalid OAuth state"),
            ],
        );
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    }

    let manager = build_socialite_manager(&req.app.config, req.app.social_transport.clone())
        .map_err(|_| Failure::Internal)?;
    let resolved = match manager.driver(driver.as_str()) {
        Ok(d) => d,
        Err(_) => return driver_not_configured(req, driver).await,
    };

    let social_user = match resolved {
        ResolvedSocialDriver::OAuth2(provider) => {
            let code = req.query.text("code");
            let callback_state = req.query.get("state");
            match provider
                .exchange_code(
                    code,
                    callback_state,
                    stored_state.as_deref(),
                    stored_pkce.as_deref(),
                )
                .await
            {
                Ok(user) => user,
                Err(err) => {
                    if driver == SocialDriver::Github
                        && !req.app.config.social().github_allowed_orgs().is_empty()
                    {
                        log::warn!("GitHub OAuth2 callback failed");
                    } else {
                        log::warn!("Social OAuth2 callback failed for `{}`: {err}", driver.as_str());
                    }
                    let msg = translate(
                        req,
                        "errors.social_login_bad_response",
                        &[
                            ("socialAccount", driver.as_str()),
                            ("error", "Authentication with provider failed"),
                        ],
                    );
                    req.flash("error", &msg);
                    return Ok(req.redirect("/login"));
                }
            }
        }
        ResolvedSocialDriver::OAuth1(provider) => {
            let callback_token = req.query.text("oauth_token");
            let callback_verifier = req.query.text("oauth_verifier");
            let Some((token, secret)) = stored_oauth1_token.zip(stored_oauth1_secret) else {
                let msg = translate(
                    req,
                    "errors.social_login_bad_response",
                    &[
                        ("socialAccount", driver.as_str()),
                        ("error", "Missing OAuth session"),
                    ],
                );
                req.flash("error", &msg);
                return Ok(req.redirect("/login"));
            };
            let stored = OAuth1RequestToken {
                token,
                token_secret: SocialSecretString::new(secret),
            };
            match provider
                .user_from_callback(callback_token, callback_verifier, stored)
                .await
            {
                Ok(user) => user,
                Err(err) => {
                    log::warn!("Social OAuth1 callback failed for `{}`: {err}", driver.as_str());
                    let msg = translate(
                        req,
                        "errors.social_login_bad_response",
                        &[
                            ("socialAccount", driver.as_str()),
                            ("error", "Authentication with provider failed"),
                        ],
                    );
                    req.flash("error", &msg);
                    return Ok(req.redirect("/login"));
                }
            }
        }
    };

    let membership =
        if driver == SocialDriver::Github && !req.app.config.social().github_allowed_orgs().is_empty() {
            match github::membership(req.app, &social_user).await {
                Ok(membership) => Some(membership),
                Err(reason) => return refuse_github_login(req, &social_user, reason).await,
            }
        } else {
            None
        };

    match action.as_str() {
        ACTION_LOGIN => handle_login_callback(req, driver, &social_user, membership).await,
        ACTION_REGISTER => {
            if signed_in_member(req).is_some() {
                return Ok(req.redirect("/"));
            }
            if !ensure_registration_allowed(req) {
                let msg = translate(req, "auth.registrations_disabled", &[]);
                req.flash("error", &msg);
                return Ok(req.redirect("/login"));
            }
            social_register_callback(req, driver, &social_user, false, membership).await
        }
        _ => Ok(req.redirect("/")),
    }
}

async fn refuse_github_login(
    req: &mut WebRequest<'_>,
    user: &SocialUser,
    reason: oxshelf_core::access::github_org::Refusal,
) -> Result<Response> {
    use oxshelf_core::access::github_org::Refusal;

    let (reason, key) = match reason {
        Refusal::Pending => ("pending", "auth.github_org_pending"),
        Refusal::NotMember => ("not_member", "auth.github_org_not_member"),
        _ => ("unverified", "auth.github_org_unverified"),
    };
    let id = user.raw.get("id").and_then(Value::as_u64);
    let login: String = user
        .nickname
        .as_deref()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(39)
        .collect();
    let id_display = id.map_or_else(|| "unknown".to_owned(), |id| id.to_string());
    let detail = format!("github; ({id_display}) {login}; {reason}");
    log::warn!("{detail}");
    let account = if id.is_some() {
        SocialAccountRepo::new(&req.app.repo)
            .find_by_driver_id("github", &id_display)
            .await?
    } else {
        None
    };
    let actor_id = match account {
        Some(account) => account.user_id,
        None => req.app.repo.public_user().await?.id(),
    };
    req.app.repo.audit_github_login_refused(actor_id, &detail).await?;
    let message = translate(req, key, &[]);
    req.flash("error", &message);
    // A signed-in member was linking GitHub: `/login` would send them home and drop the message.
    if req.session.user_id.is_some() {
        return Ok(req.redirect("/my-account/auth#social_accounts"));
    }
    Ok(req.redirect("/login"))
}

async fn handle_login_callback(
    req: &mut WebRequest<'_>,
    driver: SocialDriver,
    social_user: &SocialUser,
    membership: Option<github::CheckedMembership>,
) -> Result<Response> {
    let social_repo = SocialAccountRepo::new(&req.app.repo);
    let existing = social_repo
        .find_by_driver_id(driver.as_str(), &social_user.id)
        .await?;
    let current_member = signed_in_member(req).cloned();
    let title = driver_title_name(driver);

    match (current_member, existing) {
        // Row 1: Not signed in + matching social_accounts row -> LoginService::login
        (None, Some(account)) => {
            let repo = &req.app.repo;
            let candidate = if driver == SocialDriver::Github
                && (membership.is_some() || req.app.config.social().github_login_only())
            {
                repo.external_session_candidate(account.user_id, None).await?
            } else {
                repo.session_candidate(account.user_id).await?
            }
            .ok_or_else(forbidden)?;
            let old_fp = candidate
                .session_fingerprint(req.session.csrf.as_bytes())
                .ok_or(Failure::Internal)?;
            let outcome = LoginService::new(&req.app.repo)
                .login_candidate(
                    candidate,
                    driver.as_str(),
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
            req.session.auth_evidence = membership.map(|checked| checked.evidence(account.user_id));
            mfa::finish_login_outcome(req, outcome, &old_fp, None)
        }
        // Row 2: Signed in + no matching social_accounts row -> attach & redirect #social_accounts
        (Some(member), None) => {
            social_repo
                .attach(&member, member.id(), driver.as_str(), &social_user.id)
                .await?;
            let msg = translate(
                req,
                "settings.users_social_connected",
                &[("socialAccount", title)],
            );
            req.flash("success", &msg);
            Ok(req.redirect("/my-account/auth#social_accounts"))
        }
        // Row 3: Signed in + matching row belongs to THIS user
        (Some(member), Some(account)) if account.user_id == member.id() => {
            let msg = translate(req, "errors.social_account_existing", &[("socialAccount", title)]);
            req.flash("error", &msg);
            Ok(req.redirect("/my-account/auth#social_accounts"))
        }
        // Row 4: Signed in + matching row belongs to ANOTHER user
        (Some(_), Some(_)) => {
            let msg = translate(
                req,
                "errors.social_account_already_used_existing",
                &[("socialAccount", title)],
            );
            req.flash("error", &msg);
            Ok(req.redirect("/my-account/auth#social_accounts"))
        }
        // Row 5: Not signed in + no matching row -> auto-register if enabled, else error
        (None, None) => {
            if req.app.config.social().driver(driver).auto_register {
                return social_register_callback(req, driver, social_user, true, membership).await;
            }
            let mut message = translate(req, "errors.social_account_not_used", &[("socialAccount", title)]);
            let reg_enabled = req
                .ctx
                .settings
                .get("registration-enabled")
                .and_then(Value::as_bool)
                == Some(true);
            let auth_method = req.app.config.auth_method();
            if reg_enabled
                && !req.app.config.social().github_login_only()
                && !matches!(auth_method, AuthMethod::Ldap | AuthMethod::Saml2)
            {
                message.push_str(&translate(
                    req,
                    "errors.social_account_register_instructions",
                    &[("socialAccount", title)],
                ));
            }
            req.flash("error", &message);
            Ok(req.redirect("/login"))
        }
    }
}

async fn social_register_callback(
    req: &mut WebRequest<'_>,
    driver: SocialDriver,
    social_user: &SocialUser,
    is_auto_register: bool,
    membership: Option<github::CheckedMembership>,
) -> Result<Response> {
    if SocialAccountRepo::new(&req.app.repo)
        .find_by_driver_id(driver.as_str(), &social_user.id)
        .await?
        .is_some()
    {
        let msg = translate(
            req,
            "errors.social_account_in_use",
            &[("socialAccount", driver.as_str())],
        );
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    }

    let github_email = if membership.is_some() {
        let Some(email) = github::email(req.app, social_user).await else {
            let message = translate(req, "auth.github_org_email_required", &[]);
            req.flash("error", &message);
            return Ok(req.redirect("/login"));
        };
        Some(email)
    } else {
        None
    };
    let Some(email) = github_email.as_deref().or_else(|| {
        social_user
            .email
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
    }) else {
        let msg = translate(
            req,
            "errors.social_login_bad_response",
            &[
                ("socialAccount", driver.as_str()),
                ("error", "No email address provided"),
            ],
        );
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    };

    let restriction = SettingsRepo::new(&req.app.repo)
        .get("registration-restrict")
        .await?;
    let restriction_active = restriction.as_str().is_some_and(|s| !s.is_empty());
    let provider_email_verified = github_email.is_some() || social_user.email_verified == Some(true);

    // Hardening (ADR 0009 §6 / T23): when `registration-restrict` is active, auto-registration
    // requires a verified provider email so an attacker cannot claim an allowlisted domain with
    // an unverified address.
    if is_auto_register && restriction_active && !provider_email_verified {
        let msg = translate(req, "auth.registration_email_domain_invalid", &[]);
        req.flash("error", &msg);
        return Ok(req.redirect("/login"));
    }

    // Hardening (ADR 0009 §6 / T23): `<P>_AUTO_CONFIRM_EMAIL` marks the email confirmed ONLY
    // when the driver explicitly reports `email_verified == Some(true)`.
    let email_confirmed =
        req.app.config.social().driver(driver).auto_confirm_email && provider_email_verified;
    let name = social_user.name.as_deref().unwrap_or("");

    let registration = match RegistrationService::new(&req.app.repo)
        .register_external(ExternalRegistrationInput {
            name,
            email,
            external_auth_id: None,
            social: Some((driver.as_str(), &social_user.id)),
            email_confirmed,
        })
        .await
    {
        Ok(reg) => reg,
        Err(AccessError::SocialAccountInUse) => {
            let msg = translate(
                req,
                "errors.social_account_in_use",
                &[("socialAccount", driver.as_str())],
            );
            req.flash("error", &msg);
            return Ok(req.redirect("/login"));
        }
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

    let candidate = req
        .app
        .repo
        .session_candidate(registration.user.id)
        .await?
        .ok_or_else(forbidden)?;
    let old_fp = candidate
        .session_fingerprint(req.session.csrf.as_bytes())
        .ok_or(Failure::Internal)?;
    let outcome = LoginService::new(&req.app.repo)
        .login(
            registration.user.id,
            driver.as_str(),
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

    req.session.auth_evidence = membership.map(|checked| checked.evidence(registration.user.id));
    let success_flash = ("success", translate(req, "auth.register_success", &[]));
    mfa::finish_login_outcome_with_confirmation(req, outcome, &old_fp, Some(success_flash), confirmation_sent)
}

async fn detach(req: &mut WebRequest<'_>, raw_driver: &str) -> Result<Response> {
    let Some(member) = signed_in_member(req).cloned() else {
        return Ok(req.redirect("/login"));
    };
    let normalized = normalize_driver(raw_driver);
    let Some(driver) = SocialDriver::parse(&normalized) else {
        return driver_not_found(req).await;
    };

    if driver == SocialDriver::Github && req.app.config.social().github_login_only() {
        let message = translate(req, "auth.github_detach_refused", &[]);
        req.flash("error", &message);
        return Ok(req.redirect("/my-account/auth#social-accounts"));
    }

    SocialAccountRepo::new(&req.app.repo)
        .detach(&member, member.id(), driver.as_str())
        .await?;

    let title = driver_title_name(driver);
    let msg = translate(
        req,
        "settings.users_social_disconnected",
        &[("socialAccount", title)],
    );
    req.flash("success", &msg);
    Ok(req.redirect("/my-account/auth#social-accounts"))
}
