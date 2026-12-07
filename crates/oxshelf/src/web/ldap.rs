use super::*;
use laravel_rust_ldap_core::LdapError;
use oxshelf_core::{
    access::{
        AccessError, LoginService, RegistrationService,
        group_sync::GroupSyncService,
        ldap::{
            LDAP_MAX_THUMBNAIL_BYTES, LdapService, build_ldap_client, build_user_details_dump,
            extract_user_details, resolve_user_groups,
        },
        saml2::is_valid_email,
    },
    media::ImageService,
};
use oxshelf_lang::Translator;

fn translate(req: &WebRequest<'_>, key: &str, replace: &[(&str, &str)]) -> String {
    req.app
        .services
        .translations
        .translate(key, replace, Some(&req.ctx.locale))
}

fn flash_ldap_error(req: &mut WebRequest<'_>, err: &LdapError, anonymous: bool) -> Response {
    log::warn!("LDAP login failed: {err}");
    let key = match err {
        LdapError::Connection(_) | LdapError::Tls(_) | LdapError::Timeout => "errors.ldap_cannot_connect",
        LdapError::BindFailed { .. } if anonymous => "errors.ldap_fail_anonymous",
        _ => "errors.ldap_fail_authed",
    };
    let msg = translate(req, key, &[]);
    req.flash("error", &msg);
    req.redirect("/login")
}

pub(super) async fn login(req: &mut WebRequest<'_>) -> Result<Response> {
    if req.session.user_id.is_some() {
        return Ok(req.redirect("/"));
    }

    let username = req.form.text("username").trim().to_owned();
    let password = req.form.text("password").to_owned();
    let form_email = req.form.text("email").trim().to_owned();

    if username.is_empty() {
        let msg = translate(req, "validation.required", &[("attribute", "username")]);
        return Ok(req.validation("/login", "username", &msg, &["username"]));
    }

    // Hardening (ADR 0009 §7 / T22): reject empty or whitespace-only passwords BEFORE any LDAP bind.
    if password.trim().is_empty() {
        let msg = translate(req, "validation.required", &[("attribute", "password")]);
        return Ok(req.validation("/login", "password", &msg, &["username"]));
    }

    if !form_email.is_empty() && !is_valid_email(&form_email) {
        let msg = translate(req, "validation.email", &[("attribute", "email")]);
        let response = req.validation("/login", "email", &msg, &["username", "email"]);
        req.session.flash.insert("request-email".into(), json!(true));
        return Ok(response);
    }

    let ldap_cfg = req.app.config.ldap();
    let anonymous = ldap_cfg.is_anonymous_bind();
    let client = match build_ldap_client(ldap_cfg, req.app.ldap_transport.clone()) {
        Ok(client) => client,
        Err(err) => return Ok(flash_ldap_error(req, &err, anonymous)),
    };

    let entry = match LdapService::authenticate(&client, ldap_cfg, &username, &password).await {
        Ok(Some(entry)) => entry,
        Ok(None) => {
            let msg = translate(req, "auth.failed", &[]);
            return Ok(req.validation("/login", "username", &msg, &["username"]));
        }
        Err(LdapError::PasswordRequired) => {
            let msg = translate(req, "validation.required", &[("attribute", "password")]);
            return Ok(req.validation("/login", "password", &msg, &["username"]));
        }
        Err(LdapError::UsernameRequired) => {
            let msg = translate(req, "validation.required", &[("attribute", "username")]);
            return Ok(req.validation("/login", "username", &msg, &["username"]));
        }
        Err(err) => return Ok(flash_ldap_error(req, &err, anonymous)),
    };

    let details = extract_user_details(&entry, ldap_cfg);

    if ldap_cfg.dump_user_details {
        return Ok((
            StatusCode::OK,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(build_user_details_dump(&entry, &details, ldap_cfg)),
        )
            .into_response());
    }

    let group_trace = if ldap_cfg.user_to_groups || ldap_cfg.dump_user_groups {
        match resolve_user_groups(&client, &entry, ldap_cfg).await {
            Ok(trace) => Some(trace),
            Err(err) => return Ok(flash_ldap_error(req, &err, anonymous)),
        }
    } else {
        None
    };

    if ldap_cfg.dump_user_groups
        && let Some(ref trace) = group_trace
    {
        return Ok((
            StatusCode::OK,
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(trace.to_dump_json(&entry, ldap_cfg)),
        )
            .into_response());
    }

    // Match strictly on exact-byte `external_auth_id = uid`; never auto-link by email.
    let reg_service = RegistrationService::new(&req.app.repo);
    let existing = match reg_service.find_by_external_auth_id(&details.uid).await {
        Ok(existing) => existing,
        Err(AccessError::AmbiguousExternalAuthId | AccessError::ExternalAuthIdInUse) => {
            log::warn!("LDAP login rejected due to ambiguous or conflicting external_auth_id");
            return Ok(flash_ldap_error(
                req,
                &LdapError::Configuration("ambiguous external_auth_id".to_owned()),
                anonymous,
            ));
        }
        Err(AccessError::GuestLoginNotAllowed) => return Err(forbidden()),
        Err(AccessError::Domain(DomainError::Invalid(message))) => {
            req.flash("error", message);
            return Ok(req.redirect("/login"));
        }
        Err(AccessError::Domain(domain)) => return Err(domain.into()),
        Err(_) => return Err(Failure::Internal),
    };
    let (user, confirmation_sent) = if let Some(existing) = existing {
        (existing, false)
    } else {
        let email = details
            .email
            .as_deref()
            .filter(|e| !e.is_empty())
            .or_else(|| (!form_email.is_empty()).then_some(form_email.as_str()));

        let Some(email) = email else {
            // BookStack LoginAttemptEmailNeededException: preserve username (never password!)
            // and flash `request-email = true` so `login-form-ldap.blade.html` prompts for email.
            req.session.old.clear();
            if username.len() <= 2048 {
                req.session.old.insert("username".into(), json!(username));
            }
            req.session.flash.insert("request-email".into(), json!(true));
            return Ok(req.redirect("/login"));
        };

        if !is_valid_email(email) {
            let msg = translate(req, "validation.email", &[("attribute", "email")]);
            let response = req.validation("/login", "email", &msg, &["username", "email"]);
            req.session.flash.insert("request-email".into(), json!(true));
            return Ok(response);
        }

        // Use `find_or_register` so concurrent first LDAP sign-ins for the same `uid` serialize
        // under `lock_domain` and converge on one account instead of duplicating or racing.
        let registration = match reg_service
            .find_or_register(&details.name, email, &details.uid)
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
                log::warn!("LDAP login rejected due to ambiguous or conflicting external_auth_id");
                return Ok(flash_ldap_error(
                    req,
                    &LdapError::Configuration("ambiguous external_auth_id".to_owned()),
                    anonymous,
                ));
            }
            Err(AccessError::GuestLoginNotAllowed) => return Err(forbidden()),
            Err(AccessError::Domain(DomainError::Invalid(message))) => {
                req.flash("error", message);
                return Ok(req.redirect("/login"));
            }
            Err(AccessError::Domain(domain)) => return Err(domain.into()),
            Err(_) => return Err(Failure::Internal),
        };

        let sent = if let Some(token) = registration.confirmation_token.as_deref() {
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
        (registration.user, sent)
    };

    if ldap_cfg.user_to_groups
        && let Some(ref trace) = group_trace
    {
        GroupSyncService::new(&req.app.repo)
            .sync_user_with_found_groups(user.id, &trace.resulting_group_names, ldap_cfg.remove_from_groups)
            .await?;
    }

    if ldap_cfg.thumbnail_attribute.is_some()
        && let Some(avatar_bytes) = details.avatar
    {
        let images = ImageService::new(&req.app.repo, &req.app.media_storage);
        let has_avatar = images.user_has_avatar(user.id).await.unwrap_or(true);
        if !has_avatar {
            if avatar_bytes.len() > LDAP_MAX_THUMBNAIL_BYTES {
                log::warn!(
                    "LDAP thumbnail avatar for user_id={} exceeded {} bytes limit; ignoring",
                    user.id,
                    LDAP_MAX_THUMBNAIL_BYTES
                );
            } else if let Err(err) = images.assign_user_avatar(user.id, avatar_bytes).await {
                log::warn!(
                    "Failed to store LDAP thumbnail avatar for user_id={}: {err}",
                    user.id
                );
            }
        }
    }

    let candidate = req
        .app
        .repo
        .session_candidate(user.id)
        .await?
        .ok_or_else(forbidden)?;
    let old_fp = candidate
        .session_fingerprint(req.session.csrf.as_bytes())
        .ok_or(Failure::Internal)?;

    let outcome = LoginService::new(&req.app.repo)
        .login(
            user.id,
            "ldap",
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
