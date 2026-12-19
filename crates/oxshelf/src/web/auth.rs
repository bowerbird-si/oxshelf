use super::*;
use oxshelf_core::{
    access::{AccessError, CheckGuard, LoginOutcome, LoginService, sign_in_code},
    auth::AccountToken,
    config::AuthMethod,
};
use oxshelf_lang::Translator;
use oxshelf_mail::MailConfig;

use std::collections::{HashMap, VecDeque};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

const SIGN_IN_CODE_SCOPE: &str = "sign-in-code";

type Bucket = (Option<IpAddr>, &'static str, String);

#[derive(Default)]
pub(super) struct Limits {
    attempts: HashMap<Bucket, VecDeque<Instant>>,
    next_prune: Option<Instant>,
}

impl Limits {
    fn allow(&mut self, client: Option<IpAddr>, scope: &'static str, email: &str, now: Instant) -> bool {
        const WINDOW: Duration = Duration::from_secs(60);
        const MAX_BUCKETS: usize = 4096;
        if self.next_prune.is_none_or(|next| now >= next) {
            self.attempts.retain(|_, times| {
                times
                    .back()
                    .is_some_and(|last| now.duration_since(*last) < WINDOW)
            });
            self.next_prune = Some(now + Duration::from_secs(5));
        }
        let account: String = email
            .trim()
            .nfkd()
            .filter(|c| !is_combining_mark(*c))
            .flat_map(char::to_lowercase)
            .take(191)
            .collect();
        // Keep a client-wide cap even when every attempt uses a new account name.
        let keys = [
            ((client, scope, String::new()), 30),
            ((client, scope, format!("account:{account}")), 8),
        ];
        let mut allowed = true;
        let buckets = if scope == SIGN_IN_CODE_SCOPE {
            1
        } else {
            keys.len()
        };
        for (key, max) in keys.into_iter().take(buckets) {
            if self.attempts.len() >= MAX_BUCKETS && !self.attempts.contains_key(&key) {
                allowed = false;
                break;
            }
            let times = self.attempts.entry(key).or_default();
            while times
                .front()
                .is_some_and(|time| now.duration_since(*time) >= WINDOW)
            {
                times.pop_front();
            }
            if times.len() >= max {
                allowed = false;
                break;
            }
            times.push_back(now);
        }
        allowed
    }
}

fn limited() -> Failure {
    Failure::Status(StatusCode::TOO_MANY_REQUESTS)
}

async fn deliver_reset(app: &WebApp, email: &str) -> Result<()> {
    if email.is_empty() || email.chars().count() > 191 {
        return Ok(());
    }
    if let Some((stored_email, token)) = app.repo.create_password_reset(email).await? {
        let mut url = app
            .config
            .url(&["password", "reset", &token])
            .map_err(|_| Failure::Internal)?;
        url.query_pairs_mut().append_pair("email", &stored_email);
        send(app, &stored_email, "Reset your OxShelf password", url).await?;
    }
    Ok(())
}

pub(super) async fn notify(app: &WebApp, email: &str, subject: &str, segments: &[&str]) -> Result<()> {
    let url = app.config.url(segments).map_err(|_| Failure::Internal)?;
    send(app, email, subject, url).await
}

async fn send(app: &WebApp, email: &str, subject: &str, url: url::Url) -> Result<()> {
    let config = MailConfig::from_env(|key| app.config.get(key)).map_err(|_| Failure::Internal)?;
    let message = config
        .message(email, subject, url.to_string())
        .map_err(|_| Failure::Internal)?;
    app.services
        .mail
        .send(message)
        .await
        .map_err(|_| Failure::Internal)
}

pub(super) fn closed_by_github_mode(config: &OxShelfConfig, path: &str, method: &Method) -> bool {
    let path = path.trim_end_matches('/');
    let github_only = config.social().github_login_only();
    match path {
        "/login/code" => !github_only,
        _ if !github_only => false,
        "/login" => !matches!(*method, Method::GET | Method::HEAD),
        "/register" | "/register/service" | "/register/invite" | "/password/email" | "/password/reset" => {
            true
        }
        _ => {
            path.starts_with("/register/service/")
                || path.starts_with("/register/invite/")
                || path.starts_with("/password/reset/")
        }
    }
}

fn auth_text(req: &WebRequest<'_>, key: &str) -> String {
    req.app
        .services
        .translations
        .translate(key, &[], Some(&req.ctx.locale))
}

fn refuse_sign_in_code(req: &mut WebRequest<'_>) -> Response {
    let message = auth_text(req, "auth.sign_in_code_invalid");
    req.flash("error", &message);
    req.redirect("/login/code")
}

async fn redeem_sign_in_code(req: &mut WebRequest<'_>) -> Result<Response> {
    let app = req.app;
    let key = app.config.app_key().ok_or(Failure::Internal)?;
    let Ok(claims) = sign_in_code::verify(key.as_bytes(), req.form.text("code"), (app.unix_clock)()) else {
        return Ok(refuse_sign_in_code(req));
    };
    let mut redeemed_at = 0;
    let committed_epoch = app
        .repo
        .redeem_sign_in_code(claims, || {
            redeemed_at = (app.unix_clock)();
            redeemed_at
        })
        .await?;
    let Some(committed_epoch) = committed_epoch else {
        return Ok(refuse_sign_in_code(req));
    };
    let mut state = Default::default();
    let outcome = LoginService::new(&app.repo)
        .login_with_sign_in_code(
            claims.user_id(),
            committed_epoch,
            &mut state,
            req.session.csrf.as_bytes(),
            mfa::now_unix(),
        )
        .await;
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(AccessError::Domain(error)) => return Err(error.into()),
        Err(_) => return Ok(refuse_sign_in_code(req)),
    };
    let user = match &outcome {
        LoginOutcome::Stopped { user, .. } | LoginOutcome::Authenticated { user, .. } => user,
    };
    let old_fp = user
        .session_fingerprint(req.session.csrf.as_bytes())
        .ok_or(Failure::Internal)?;
    req.session.mfa = state;
    req.session.auth_evidence = Some(AuthEvidence {
        user_id: user.id(),
        kind: AuthEvidenceKind::SignInCode,
        at: redeemed_at,
    });
    mfa::finish_login_outcome(req, outcome, &old_fp, None)
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let get = matches!(req.method, Method::GET | Method::HEAD);
    let post = req.method == Method::POST;
    let repo = &req.app.repo;
    let auth_method = req.app.config.auth_method();
    let standard = auth_method == AuthMethod::Standard;
    let throttle = match path {
        ["login"] if post => Some("login"),
        ["login", "code"] if post => Some(SIGN_IN_CODE_SCOPE),
        ["register"] if post => Some("register"),
        ["password", "email"] if post => Some("password-email"),
        ["password", "reset", ..] if post || get => Some("password-reset"),
        ["register", "invite", ..] if post || get => Some("invite"),
        ["register", "confirm", "accept" | "resend"] if post => Some("confirm"),
        _ => None,
    };
    if let Some(scope) = throttle {
        let account = if scope == SIGN_IN_CODE_SCOPE {
            ""
        } else if auth_method == AuthMethod::Ldap && scope == "login" {
            req.form.get("username").unwrap_or_default()
        } else {
            req.form
                .get("email")
                .or(req.session.pending_email.as_deref())
                .unwrap_or_default()
        };
        if !req.app.auth_limits.lock().map_err(|_| Failure::Internal)?.allow(
            req.client_ip,
            scope,
            account,
            Instant::now(),
        ) {
            return Err(limited());
        }
    }
    match path {
        ["login", "code"] if get => {
            req.render("auth.sign-in-code", json!({
                "page_title": auth_text(req, "auth.sign_in_code_title"),
                "label": auth_text(req, "auth.sign_in_code_label"),
                "help": auth_text(req, "auth.sign_in_code_help"),
                "submit_label": auth_text(req, "auth.sign_in_code_submit"),
            })).await
        }
        ["login", "code"] if post => redeem_sign_in_code(req).await,
        ["login", "code"] => Err(method_not_allowed()),
        ["login"] if get => {
            if req.session.user_id.is_some() {
                return Ok(req.redirect("/"));
            }
            // Hardening: a flashed error (for example a failed OIDC or SAML2 callback) suppresses
            // auto-initiation so a persistent IdP failure cannot loop `/login` -> IdP -> `/login`
            // forever and the user can read the error.
            let prevent_auto_init =
                req.query.get("prevent_auto_init") == Some("true") || req.ctx.session.contains_key("error");
            let github_only = req.app.config.social().github_login_only();
            if !prevent_auto_init && LoginService::should_auto_initiate(&req.app.config) {
                if github_only {
                    return Ok(req.redirect("/login/service/github"));
                }
                return req.render(
                    "auth.login-initiate",
                    json!({"auth_method": auth_method.as_str(), "page_title": "Log in"}),
                ).await;
            }
            req.render(
                "auth.login",
                json!({
                    "auth_method": auth_method.as_str(),
                    "github_only": github_only,
                    "social_drivers": social::active_drivers_map(req.app),
                    "page_title": "Log in",
                }),
            ).await
        }
        ["login"] if post && !CheckGuard::allows_password_login(auth_method) => {
            let msg =
                req.app
                    .services
                    .translations
                    .translate("errors.permission", &[], Some(&req.ctx.locale));
            req.flash("error", &msg);
            Ok(req.redirect("/"))
        }
        ["login"] if post && auth_method == AuthMethod::Ldap => ldap::login(req).await,
        ["login"] if post && standard => {
            if req.session.user_id.is_some() {
                return Ok(req.redirect("/"));
            }
            let email = req.form.text("email");
            let password = req.form.text("password");
            if let Some(candidate) = repo.verify_standard_credentials(email, password).await? {
                let old_fp = candidate
                    .session_fingerprint(req.session.csrf.as_bytes())
                    .ok_or(Failure::Internal)?;
                let outcome = LoginService::new(repo)
                    .login(
                        candidate.id(),
                        "standard",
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
                mfa::finish_login_outcome(req, outcome, &old_fp, None)
            } else {
                Ok(req.validation(
                    "/login",
                    "email",
                    "The provided credentials could not be verified.",
                    &["email"],
                ))
            }
        }
        ["logout"] if post => {
            if !CheckGuard::allows_standard_logout(auth_method) {
                let msg =
                    req.app
                        .services
                        .translations
                        .translate("errors.permission", &[], Some(&req.ctx.locale));
                req.flash("error", &msg);
                return Ok(req.redirect("/"));
            }
            req.session = Session::default();
            req.sign_in(None);
            if LoginService::should_auto_initiate(&req.app.config) {
                Ok(req.redirect("/login?prevent_auto_init=true"))
            } else if auth_method == AuthMethod::Standard {
                Ok(req.redirect("/login"))
            } else {
                Ok(req.redirect("/"))
            }
        }
        ["register"] if (get || post) && standard => {
            if req.session.user_id.is_some() {
                return Ok(req.redirect("/"));
            }
            if req
                .ctx
                .settings
                .get("registration-enabled")
                .and_then(Value::as_bool)
                != Some(true)
            {
                return Err(forbidden());
            }
            if get {
                return req.render(
                    "auth.register",
                    json!({"social_drivers": social::active_drivers_map(req.app), "page_title": "Sign up"}),
                ).await;
            }
            if !req.form.text("username").is_empty() {
                return Err(forbidden());
            }
            let email = req.form.text("email").trim().to_owned();
            let password = req.form.text("password");
            match repo.register(req.form.text("name"), &email, password).await {
                Ok(registration) => {
                    let user = if registration.confirmation_token.is_none() {
                        repo.authenticate(&email, password).await?
                    } else {
                        None
                    };
                    req.session = Session::default();
                    req.sign_in(user.as_ref());
                    if let Some(token) = registration.confirmation_token {
                        req.session.pending_email = Some(email.clone());
                        notify(
                            req.app,
                            &email,
                            "Confirm your OxShelf account",
                            &["register", "confirm", &token],
                        )
                        .await?;
                        Ok(req.redirect("/register/confirm"))
                    } else {
                        Ok(req.redirect("/"))
                    }
                }
                Err(DomainError::Invalid(message)) => {
                    Ok(req.validation("/register", "email", message, &["name", "email"]))
                }
                Err(error) => Err(error.into()),
            }
        }
        ["register", "confirm"] if get => {
            req.render("auth.register-confirm", json!({"page_title": "Confirm Email"})).await
        }
        ["register", "confirm", "awaiting"] if get => {
            if req.session.pending_email.is_none() {
                return Ok(req.redirect("/login"));
            }
            req.render(
                "auth.register-confirm-awaiting",
                json!({"page_title": "Awaiting Approval"}),
            ).await
        }
        ["register", "confirm", "resend"] if post => {
            let Some(email) = &req.session.pending_email else {
                return Ok(req.redirect("/login"));
            };
            if let Some(token) = repo.resend_confirmation(email).await? {
                notify(
                    req.app,
                    email,
                    "Confirm your OxShelf account",
                    &["register", "confirm", &token],
                )
                .await?;
            }
            Ok(req.redirect("/register/confirm"))
        }
        ["register", "confirm", "accept"] if post => {
            if repo.confirm_email(req.form.text("token")).await? {
                req.session.pending_email = None;
                req.flash("success", "Your email has been confirmed.");
                Ok(req.redirect("/login"))
            } else {
                req.flash("error", "That confirmation link is invalid or expired.");
                Ok(req.redirect("/register/confirm"))
            }
        }
        ["register", "confirm", token] if get => req.render(
            "auth.register-confirm-accept",
            json!({"token":token, "page_title": "Confirm Email"}),
        ).await,
        ["password", "email"] if get && standard => {
            req.render("auth.passwords.email", json!({"page_title": "Reset Password"})).await
        }
        ["password", "email"] if post && standard => {
            let email: String = req.form.text("email").trim().chars().take(192).collect();
            let permit = req
                .app
                .reset_jobs
                .clone()
                .try_acquire_owned()
                .map_err(|_| limited())?;
            let app = req.app.clone();
            let ip = req.client_ip;
            tokio::spawn(async move {
                let _permit = permit;
                if oxshelf_core::activity::with_request_ip(
                    ip,
                    app.config.ip_address_precision(),
                    deliver_reset(&app, &email),
                )
                .await
                .is_err()
                {
                    eprintln!("OxShelf password reset delivery failed");
                }
            });
            req.flash(
                "success",
                "If the address is registered, a password reset link will be sent.",
            );
            Ok(req.redirect("/password/email"))
        }
        ["password", "reset", token] if get && standard => req.render(
            "auth.passwords.reset",
            json!({"token": token, "model": {"email":req.query.text("email")}, "page_title": "Reset Password"}),
        ).await,
        ["password", "reset"] if post && standard => {
            let token = req.form.text("token");
            let password = req.form.text("password");
            let email = req.form.text("email").trim();
            let failure = if valid_token(token) {
                format!("/password/reset/{token}")
            } else {
                "/password/email".into()
            };
            if password != req.form.text("password_confirmation") {
                return Ok(req.validation(&failure, "password", "Passwords do not match.", &["email"]));
            }
            match repo.consume_password_reset(email, token, password).await {
                Ok(true) => {
                    let user = repo.authenticate(email, password).await?;
                    req.session = Session::default();
                    req.sign_in(user.as_ref());
                    Ok(req.redirect("/"))
                }
                Ok(false) => Ok(req.validation(
                    &failure,
                    "email",
                    "That reset link is invalid or expired.",
                    &["email"],
                )),
                Err(DomainError::Invalid(message)) => {
                    Ok(req.validation(&failure, "password", message, &["email"]))
                }
                Err(error) => Err(error.into()),
            }
        }
        ["register", "invite", token] if (get || post) && standard => {
            if req.session.user_id.is_some() {
                return Ok(req.redirect("/"));
            }
            if repo
                .verify_account_token(AccountToken::Invite, token)
                .await?
                .is_none()
            {
                req.flash("error", "That invitation is invalid or expired.");
                return Ok(req.redirect("/"));
            }
            if get {
                return req.render(
                    "auth.invite-set-password",
                    json!({"token":token, "page_title": "Set Password"}),
                ).await;
            }
            let password = req.form.text("password");
            match repo.consume_invite(token, password).await {
                Ok(true) => {
                    req.session = Session::default();
                    req.sign_in(None);
                    req.flash("success", "Your password was set. You can now log in.");
                    Ok(req.redirect("/login"))
                }
                Ok(false) => Err(missing()),
                Err(DomainError::Invalid(message)) => {
                    Ok(req.validation(&format!("/register/invite/{token}"), "password", message, &[]))
                }
                Err(error) => Err(error.into()),
            }
        }
        ["login" | "logout" | "register"] | ["register" | "password", ..] => Err(method_not_allowed()),
        _ => Err(missing()),
    }
}
