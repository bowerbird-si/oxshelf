use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use oxshelf_core::{
    access::{
        AccessError, LoginOutcome, LoginService, StoppedAuthReason,
        mfa::{
            AppKeyEncrypter, BackupCodeService, MfaError, MfaMethod, MfaRateLimitDecision, MfaSession,
            MfaValueRepo, SessionRotation, TotpService,
        },
        php_trim,
    },
    activity::ActivityType,
    config::AppKey,
};
use oxshelf_lang::Translator;
use std::time::{SystemTime, UNIX_EPOCH};

const BACKUP_CODE_MIN_LEN: usize = 8;
const BACKUP_CODE_MAX_LEN: usize = 12;

pub(super) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

pub(super) fn methods_map(methods: &[MfaMethod]) -> Value {
    let mut map = Map::new();
    for method in methods {
        map.insert(method.as_str().into(), json!(true));
    }
    Value::Object(map)
}

pub(super) fn disallowed_method(segments: &[&str], method: &Method) -> Option<&'static str> {
    let is_get = matches!(*method, Method::GET | Method::HEAD);
    match segments {
        ["mfa", "setup"]
        | ["mfa", "totp", "generate"]
        | ["mfa", "backup_codes", "generate"]
        | ["mfa", "verify"]
            if !is_get =>
        {
            Some("GET, HEAD")
        }
        ["mfa", "totp", "confirm" | "verify"] | ["mfa", "backup_codes", "confirm" | "verify"]
            if *method != Method::POST =>
        {
            Some("POST")
        }
        ["mfa", _, "remove"] if *method != Method::DELETE => Some("DELETE"),
        _ => None,
    }
}

fn translate(req: &WebRequest<'_>, key: &str, replace: &[(&str, &str)]) -> String {
    req.app
        .services
        .translations
        .translate(key, replace, Some(&req.ctx.locale))
}

fn require_app_key(app: &WebApp) -> Result<&AppKey> {
    app.config
        .app_key()
        .ok_or_else(|| Failure::from(MfaError::EncryptionUnavailable))
}

fn signed_in_member<'a>(req: &'a WebRequest<'_>) -> Option<&'a UserContext> {
    req.actor.as_ref().filter(|actor| !actor.is_guest())
}

async fn active_pending_user(req: &mut WebRequest<'_>) -> Result<Option<(UserContext, String)>> {
    let Some(pending) = req.session.mfa.active_pending_login(now_unix()).cloned() else {
        return Ok(None);
    };
    if !session_evidence_valid(req.app, &req.session, pending.user_id) {
        req.end_evidence_session();
        return Ok(None);
    }
    let candidate = if matches!(pending.method.as_str(), "github" | "sign_in_code") {
        req.app
            .repo
            .external_session_candidate(pending.user_id, None)
            .await?
    } else {
        req.app.repo.session_candidate(pending.user_id).await?
    };
    let current_fp = candidate
        .as_ref()
        .and_then(|user| user.session_fingerprint(req.session.csrf.as_bytes()));
    if let (Some(user), Some(fp)) = (candidate, current_fp)
        && pending.security_epoch == user.security_epoch()
        && pending.matches_user(user.id(), &fp)
    {
        return Ok(Some((user, fp)));
    }
    req.session = Session::default();
    req.sign_in(None);
    Ok(None)
}

async fn resolve_mfa_setup_actor(req: &mut WebRequest<'_>) -> Result<Option<(UserContext, bool, u64)>> {
    if let Some(member) = signed_in_member(req) {
        return Ok(Some((member.clone(), true, req.session.security_epoch)));
    }
    if let Some((pending_user, _)) = active_pending_user(req).await?
        && MfaSession::new(&req.app.repo)
            .is_pending_mfa_setup(pending_user.id())
            .await?
    {
        // The candidate was matched against the epoch captured in PendingLogin.
        let epoch = pending_user.security_epoch();
        return Ok(Some((pending_user, false, epoch)));
    }
    Ok(None)
}

fn validate_code_bounds(req: &WebRequest<'_>, code: &str, min: usize, max: usize) -> Option<String> {
    let len = code.chars().count();
    if len == 0 {
        return Some(translate(req, "validation.required", &[("attribute", "code")]));
    }
    if len < min {
        let min_s = min.to_string();
        return Some(translate(
            req,
            "validation.min.string",
            &[("attribute", "code"), ("min", &min_s)],
        ));
    }
    if len > max {
        let max_s = max.to_string();
        return Some(translate(
            req,
            "validation.max.string",
            &[("attribute", "code"), ("max", &max_s)],
        ));
    }
    None
}

fn check_verification_rate_limit(req: &mut WebRequest<'_>, user_id: u32) -> Result<Option<Response>> {
    let decision = req
        .app
        .mfa_limits
        .lock()
        .map_err(|_| Failure::Internal)?
        .record_and_check(user_id, req.client_ip, Instant::now());
    let MfaRateLimitDecision::LockedOut {
        retry_after_secs,
        clear_partial_login,
    } = decision
    else {
        return Ok(None);
    };
    if clear_partial_login {
        req.session.mfa.clear_pending_login();
        req.session.mfa_setup_totp_secret = None;
        req.session.mfa_setup_backup_codes = None;
    }
    let secs = retry_after_secs.to_string();
    let message = translate(req, "auth.mfa_throttle", &[("seconds", &secs)]);
    req.flash("error", &message);
    let location = HeaderValue::from_str(&req.app.location("/login")).map_err(|_| Failure::Internal)?;
    let retry_after = HeaderValue::from_str(&secs).map_err(|_| Failure::Internal)?;
    Ok(Some(
        (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::LOCATION, location), (header::RETRY_AFTER, retry_after)],
            message,
        )
            .into_response(),
    ))
}

fn generate_totp_qr_svg(url: &str) -> Result<String> {
    let symbol = laravel_rust_qrcode_core::Encoder::new()
        .encoding(laravel_rust_qrcode_core::Encoding::Utf8)
        .encode(url)
        .map_err(|_| Failure::Internal)?;
    let rendered = laravel_rust_qrcode_core::Renderer::new()
        .format(laravel_rust_qrcode_core::Format::Svg)
        .size(192)
        .margin(4)
        .background_color(laravel_rust_qrcode_core::Color::WHITE)
        .color(laravel_rust_qrcode_core::Color::rgb(32, 110, 167))
        .render(&symbol)
        .map_err(|_| Failure::Internal)?;
    rendered.as_svg().map(str::to_owned).ok_or(Failure::Internal)
}

pub(super) fn finish_login_outcome(
    req: &mut WebRequest<'_>,
    outcome: LoginOutcome,
    old_fp: &str,
    extra_flash: Option<(&str, String)>,
) -> Result<Response> {
    finish_login_outcome_with_confirmation(req, outcome, old_fp, extra_flash, false)
}

pub(super) fn finish_login_outcome_with_confirmation(
    req: &mut WebRequest<'_>,
    outcome: LoginOutcome,
    old_fp: &str,
    extra_flash: Option<(&str, String)>,
    confirmation_just_sent: bool,
) -> Result<Response> {
    let evidence = req.session.auth_evidence.take();
    let preserved_oidc_id_token = req.session.oidc_id_token.take();
    let preserved_saml2_session_index = req.session.saml2_session_index.take();
    let preserved_saml2_name_id = req.session.saml2_name_id.take();
    let preserved_saml2_name_id_format = req.session.saml2_name_id_format.take();
    match outcome {
        LoginOutcome::Authenticated {
            user,
            method,
            rotation,
        } => {
            let target = req
                .session
                .intended
                .take()
                .and_then(|url| intended(req.app.mount(), &url));
            let mut mfa = std::mem::take(&mut req.session.mfa);
            req.session = Session::default();
            if rotation == SessionRotation::RotateSessionAndCsrf {
                req.sign_in(Some(&user));
            } else {
                req.session.user_id = Some(user.id());
                req.session.security_epoch = user.security_epoch();
                req.session.fingerprint = user.session_fingerprint(req.session.csrf.as_bytes());
            }
            if let Some(new_fp) = req.session.fingerprint.as_deref() {
                mfa.rebind_fingerprint(user.id(), old_fp, new_fp);
            } else {
                mfa.clear_pending_login();
                mfa.clear_verified();
            }
            req.session.mfa = mfa;
            req.session.auth_evidence =
                evidence.filter(|evidence| evidence.user_id == user.id() && evidence.kind.method() == method);
            if method == "oidc" {
                req.session.oidc_id_token = preserved_oidc_id_token;
            }
            if method == "saml2" {
                req.session.saml2_session_index = preserved_saml2_session_index;
                req.session.saml2_name_id = preserved_saml2_name_id;
                req.session.saml2_name_id_format = preserved_saml2_name_id_format;
            }
            if let Some((kind, message)) = extra_flash {
                req.flash(kind, &message);
            }
            Ok(target.map_or_else(
                || req.redirect("/"),
                |target| super::inertia::redirect_response(req, &target),
            ))
        }
        LoginOutcome::Stopped {
            user,
            reason,
            pending,
            rotation,
        } => {
            let preserved_intended = req.session.intended.take();
            let mut mfa = std::mem::take(&mut req.session.mfa);
            req.session = Session::default();
            if rotation == SessionRotation::RotateSessionAndCsrf {
                req.rotate = true;
                req.session.csrf = token();
                req.ctx.csrf_token.clone_from(&req.session.csrf);
            }
            let new_fp = user
                .session_fingerprint(req.session.csrf.as_bytes())
                .ok_or(Failure::Internal)?;
            mfa.rebind_fingerprint(user.id(), old_fp, &new_fp);
            req.session.mfa = mfa;
            req.session.intended = preserved_intended;
            req.session.auth_evidence = evidence
                .filter(|evidence| evidence.user_id == user.id() && evidence.kind.method() == pending.method);
            if pending.method == "oidc" {
                req.session.oidc_id_token = preserved_oidc_id_token;
            }
            if pending.method == "saml2" {
                req.session.saml2_session_index = preserved_saml2_session_index;
                req.session.saml2_name_id = preserved_saml2_name_id;
                req.session.saml2_name_id_format = preserved_saml2_name_id_format;
            }
            match reason {
                StoppedAuthReason::AwaitingEmailConfirmation => {
                    req.session.pending_email = Some(user.user().email.clone());
                    let wants_json = req
                        .headers
                        .get(header::ACCEPT)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.contains("application/json"));
                    if wants_json {
                        let message = translate(req, "errors.email_confirmation_awaiting", &[]);
                        return Ok((
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": {"code": 401, "message": message}})),
                        )
                            .into_response());
                    }
                    if confirmation_just_sent {
                        Ok(req.redirect("/register/confirm"))
                    } else {
                        Ok(req.redirect("/register/confirm/awaiting"))
                    }
                }
                StoppedAuthReason::NeedsMfaSetup => Ok(req.redirect("/mfa/setup")),
                StoppedAuthReason::NeedsMfaVerification => Ok(req.redirect("/mfa/verify")),
            }
        }
    }
}

async fn finish_mfa_enrollment(
    req: &mut WebRequest<'_>,
    user: &UserContext,
    is_logged_in: bool,
    method: MfaMethod,
    result: std::result::Result<(), MfaError>,
) -> Result<Response> {
    if let Err(MfaError::StaleSession) = result {
        req.session = Session::default();
        req.sign_in(None);
        return Ok(req.redirect("/login"));
    }
    result?;
    req.app
        .repo
        .audit_mfa_method(
            user.id(),
            ActivityType::MFA_SETUP_METHOD,
            method.activity_detail(),
        )
        .await?;
    if is_logged_in {
        if let Some(fp) = req.session.fingerprint.clone() {
            let _ = req.session.mfa.mark_verified(user.id(), fp);
        }
        Ok(req.redirect("/mfa/setup"))
    } else {
        req.session.mfa.clear_pending_login();
        req.session.mfa.clear_verified();
        let msg = translate(req, "auth.mfa_setup_login_notification", &[]);
        req.flash("success", &msg);
        Ok(req.redirect("/login"))
    }
}

async fn complete_mfa_verification(
    req: &mut WebRequest<'_>,
    user: &UserContext,
    old_fp: &str,
    extra_flash: Option<(&str, String)>,
) -> Result<Response> {
    if !session_evidence_valid(req.app, &req.session, user.id()) {
        req.end_evidence_session();
        return Ok(req.redirect("/login"));
    }
    let _ = req.session.mfa.mark_verified(user.id(), old_fp.to_owned());
    let outcome = match LoginService::new(&req.app.repo)
        .reattempt_login_for(
            user.id(),
            &mut req.session.mfa,
            req.session.csrf.as_bytes(),
            now_unix(),
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(AccessError::PendingLoginMismatch) => {
            req.session = Session::default();
            req.sign_in(None);
            return Ok(req.redirect("/login"));
        }
        Err(AccessError::Domain(domain)) => return Err(Failure::from(domain)),
        Err(_) => return Err(Failure::Internal),
    };
    req.app
        .mfa_limits
        .lock()
        .map_err(|_| Failure::Internal)?
        .decrement_attempts(user.id(), req.client_ip, Instant::now());
    finish_login_outcome(req, outcome, old_fp, extra_flash)
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let get = matches!(req.method, Method::GET | Method::HEAD);
    let post = req.method == Method::POST;
    let delete = req.method == Method::DELETE;

    match path {
        ["mfa", "setup"] if get => {
            let Some((user, _, _)) = resolve_mfa_setup_actor(req).await? else {
                return Ok(req.redirect("/login"));
            };
            let _key = require_app_key(req.app)?;
            let methods = MfaValueRepo::new(&req.app.repo)
                .list_methods_for_user(user.id())
                .await?;
            req.render(
                "mfa.setup",
                json!({
                    "user_methods": methods_map(&methods),
                    "page_title": translate(req, "auth.mfa_setup", &[]),
                }),
            )
            .await
        }
        ["mfa", "totp", "generate"] if get => {
            let Some((user, _, _)) = resolve_mfa_setup_actor(req).await? else {
                return Ok(req.redirect("/login"));
            };
            let key = require_app_key(req.app)?;
            let encrypter = AppKeyEncrypter::new(key);
            let secret = match req
                .session
                .mfa_setup_totp_secret
                .as_deref()
                .and_then(|sealed| encrypter.decrypt_setup_totp_secret(user.id(), sealed).ok())
            {
                Some(existing) => existing,
                None => {
                    let generated = TotpService::generate_secret()?;
                    let sealed = encrypter.encrypt_setup_totp_secret(user.id(), &generated)?;
                    req.session.mfa_setup_totp_secret = Some(sealed);
                    generated
                }
            };
            let app_name = req
                .ctx
                .settings
                .get("app-name")
                .and_then(Value::as_str)
                .unwrap_or("OxShelf");
            let totp_url = TotpService::generate_url(app_name, &user.user().email, &secret)?;
            let svg = generate_totp_qr_svg(&totp_url)?;
            req.render(
                "mfa.totp-generate",
                json!({
                    "totp_url": totp_url,
                    "svg": svg,
                    "page_title": translate(req, "auth.mfa_gen_totp_title", &[]),
                }),
            )
            .await
        }
        ["mfa", "totp", "confirm"] if post => {
            let Some((user, is_logged_in, epoch)) = resolve_mfa_setup_actor(req).await? else {
                return Ok(req.redirect("/login"));
            };
            let key = require_app_key(req.app)?;
            let encrypter = AppKeyEncrypter::new(key);
            let Some(secret) = req
                .session
                .mfa_setup_totp_secret
                .as_deref()
                .and_then(|sealed| encrypter.decrypt_setup_totp_secret(user.id(), sealed).ok())
            else {
                let msg = translate(req, "validation.totp", &[]);
                return Ok(req.validation("/mfa/totp/generate", "code", &msg, &[]));
            };
            let code = php_trim(req.form.text("code"));
            if let Some(msg) =
                validate_code_bounds(req, code, TotpService::MIN_CODE_LEN, TotpService::MAX_CODE_LEN)
            {
                return Ok(req.validation("/mfa/totp/generate", "code", &msg, &[]));
            }
            let Some(matched_step) = TotpService::verify_code_newer(&secret, code, None)? else {
                let msg = translate(req, "validation.totp", &[]);
                return Ok(req.validation("/mfa/totp/generate", "code", &msg, &[]));
            };
            let result = MfaValueRepo::new(&req.app.repo)
                .upsert_totp_for_epoch(Some(key), user.id(), &secret, Some(matched_step), Some(epoch))
                .await;
            req.session.mfa_setup_totp_secret = None;
            finish_mfa_enrollment(req, &user, is_logged_in, MfaMethod::Totp, result).await
        }
        ["mfa", "backup_codes", "generate"] if get => {
            let Some((user, _, _)) = resolve_mfa_setup_actor(req).await? else {
                return Ok(req.redirect("/login"));
            };
            let key = require_app_key(req.app)?;
            let codes = BackupCodeService::generate_new_set();
            let sealed = AppKeyEncrypter::new(key).encrypt_setup_backup_codes(user.id(), &codes)?;
            req.session.mfa_setup_backup_codes = Some(sealed);
            let download_url = format!(
                "data:application/octet-stream;base64,{}",
                STANDARD.encode(codes.join("\n\n"))
            );
            req.render(
                "mfa.backup-codes-generate",
                json!({
                    "codes": codes,
                    "download_url": download_url,
                    "page_title": translate(req, "auth.mfa_gen_backup_codes_title", &[]),
                }),
            )
            .await
        }
        ["mfa", "backup_codes", "confirm"] if post => {
            let Some((user, is_logged_in, epoch)) = resolve_mfa_setup_actor(req).await? else {
                return Ok(req.redirect("/login"));
            };
            let key = require_app_key(req.app)?;
            let Some(sealed) = req.session.mfa_setup_backup_codes.take() else {
                return Ok((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                    "No generated codes found in the session",
                )
                    .into_response());
            };
            let record = AppKeyEncrypter::new(key)
                .decrypt_setup_backup_codes(user.id(), &sealed)
                .map_err(Failure::from)?;
            let result = MfaValueRepo::new(&req.app.repo)
                .upsert_backup_codes_for_epoch(Some(key), user.id(), record.codes(), Some(epoch))
                .await;
            finish_mfa_enrollment(req, &user, is_logged_in, MfaMethod::BackupCodes, result).await
        }
        ["mfa", "verify"] if get => {
            if signed_in_member(req).is_some() {
                return Ok(req.redirect("/"));
            }
            let Some((user, _)) = active_pending_user(req).await? else {
                return Ok(req.redirect("/login"));
            };
            let _key = require_app_key(req.app)?;
            let methods = MfaValueRepo::new(&req.app.repo)
                .list_methods_for_user(user.id())
                .await?;
            if methods.is_empty()
                && MfaSession::new(&req.app.repo)
                    .user_role_enforces_mfa(user.id())
                    .await?
            {
                return Ok(req.redirect("/mfa/setup"));
            }
            let desired = req.query.get("method").and_then(MfaMethod::parse);
            let selected = desired
                .filter(|method| methods.contains(method))
                .or_else(|| methods.first().copied());
            let other_methods: Vec<&str> = methods
                .iter()
                .copied()
                .filter(|method| Some(*method) != selected)
                .map(MfaMethod::as_str)
                .collect();
            req.render(
                "mfa.verify",
                json!({
                    "user_methods": methods_map(&methods),
                    "method": selected.map(MfaMethod::as_str),
                    "other_methods": other_methods,
                    "page_title": translate(req, "auth.mfa_verify_access", &[]),
                }),
            )
            .await
        }
        ["mfa", "totp", "verify"] if post => {
            if signed_in_member(req).is_some() {
                return Ok(req.redirect("/"));
            }
            let Some((user, old_fp)) = active_pending_user(req).await? else {
                return Ok(req.redirect("/login"));
            };
            let key = require_app_key(req.app)?;
            if let Some(locked) = check_verification_rate_limit(req, user.id())? {
                return Ok(locked);
            }
            let code = php_trim(req.form.text("code"));
            if let Some(msg) =
                validate_code_bounds(req, code, TotpService::MIN_CODE_LEN, TotpService::MAX_CODE_LEN)
            {
                return Ok(req.validation("/mfa/verify?method=totp", "code", &msg, &[]));
            }
            match MfaValueRepo::new(&req.app.repo)
                .verify_and_consume_totp(Some(key), user.id(), code)
                .await
            {
                Ok(true) => {}
                Ok(false) | Err(MfaError::ConcurrentModification) => {
                    let msg = translate(req, "validation.totp", &[]);
                    return Ok(req.validation("/mfa/verify?method=totp", "code", &msg, &[]));
                }
                Err(err) => return Err(err.into()),
            }
            complete_mfa_verification(req, &user, &old_fp, None).await
        }
        ["mfa", "backup_codes", "verify"] if post => {
            if signed_in_member(req).is_some() {
                return Ok(req.redirect("/"));
            }
            let Some((user, old_fp)) = active_pending_user(req).await? else {
                return Ok(req.redirect("/login"));
            };
            let key = require_app_key(req.app)?;
            if let Some(locked) = check_verification_rate_limit(req, user.id())? {
                return Ok(locked);
            }
            let code = php_trim(req.form.text("code"));
            if let Some(msg) = validate_code_bounds(req, code, BACKUP_CODE_MIN_LEN, BACKUP_CODE_MAX_LEN) {
                return Ok(req.validation("/mfa/verify?method=backup_codes", "code", &msg, &[]));
            }
            let remaining = match MfaValueRepo::new(&req.app.repo)
                .consume_backup_code(Some(key), user.id(), code)
                .await
            {
                Ok(Some(remaining)) => remaining,
                Ok(None) | Err(MfaError::ConcurrentModification) => {
                    let msg = translate(req, "validation.backup_codes", &[]);
                    return Ok(req.validation("/mfa/verify?method=backup_codes", "code", &msg, &[]));
                }
                Err(err) => return Err(err.into()),
            };
            let warning = BackupCodeService::should_warn_low_codes(remaining).then(|| {
                (
                    "warning",
                    translate(req, "auth.mfa_backup_codes_usage_limit_warning", &[]),
                )
            });
            complete_mfa_verification(req, &user, &old_fp, warning).await
        }
        ["mfa", method, "remove"] if delete => {
            let Some(member) = signed_in_member(req).cloned() else {
                return Ok(req.redirect("/login"));
            };
            if let Some(parsed) = MfaMethod::parse(method) {
                let repo = MfaValueRepo::new(&req.app.repo);
                if repo.delete_method(member.id(), parsed).await? > 0 {
                    req.app
                        .repo
                        .audit_mfa_method(member.id(), ActivityType::MFA_REMOVE_METHOD, parsed.as_str())
                        .await?;
                    if !repo.has_any_for_user(member.id()).await? {
                        req.session.mfa.clear_verified();
                    }
                }
            }
            Ok(req.redirect("/mfa/setup"))
        }
        ["mfa", "setup"]
        | ["mfa", "totp", "generate" | "confirm" | "verify"]
        | ["mfa", "backup_codes", "generate" | "confirm" | "verify"]
        | ["mfa", "verify"]
        | ["mfa", _, "remove"] => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}
