use super::*;
use oxshelf_core::auth::AccountToken;
use oxshelf_mail::MailConfig;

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

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let get = matches!(req.method, Method::GET | Method::HEAD);
    let post = req.method == Method::POST;
    let repo = &req.app.repo;
    let standard = req.app.config.get("AUTH_METHOD").unwrap_or("standard") == "standard";
    match path {
        ["login"] if get => {
            if req.session.user_id.is_some() {
                return Ok(req.redirect("/"));
            }
            req.render(
                "auth.login",
                json!({"auth_method":"standard","social_drivers":{}}),
            )
        }
        ["login"] if post && standard => {
            let email = req.form.text("email");
            let password = req.form.text("password");
            if let Some(user) = repo.authenticate(email, password).await? {
                let target = req
                    .session
                    .intended
                    .take()
                    .and_then(|url| intended(req.app.mount(), &url));
                req.session = Session::default();
                req.sign_in(Some(user.id()));
                Ok(target.map_or_else(|| req.redirect("/"), |target| redirect(&target)))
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
            req.session = Session::default();
            req.sign_in(None);
            Ok(req.redirect("/login"))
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
                return req.render("auth.register", json!({"social_drivers": {}}));
            }
            if !req.form.text("username").is_empty() {
                return Err(forbidden());
            }
            let email = req.form.text("email").trim().to_owned();
            let password = req.form.text("password");
            match repo.register(req.form.text("name"), &email, password).await {
                Ok(registration) => {
                    let id = if registration.confirmation_token.is_none() {
                        repo.authenticate(&email, password).await?.map(|user| user.id())
                    } else {
                        None
                    };
                    req.session = Session::default();
                    req.sign_in(id);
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
        ["register", "confirm"] if get => req.render("auth.register-confirm", json!({})),
        ["register", "confirm", "awaiting"] if get => {
            if req.session.pending_email.is_none() {
                return Ok(req.redirect("/login"));
            }
            req.render("auth.register-confirm-awaiting", json!({}))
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
        ["register", "confirm", token] if get => {
            req.render("auth.register-confirm-accept", json!({"token":token}))
        }
        ["password", "email"] if get && standard => req.render("auth.passwords.email", json!({})),
        ["password", "email"] if post && standard => {
            let email = req.form.text("email").trim();
            if let Ok(Some(token)) = repo.create_password_reset(email).await
                && let Ok(mut url) = req.app.config.url(&["password", "reset", &token])
            {
                url.query_pairs_mut().append_pair("email", email);
                // The response must not disclose whether the account or delivery exists.
                let _ = send(req.app, email, "Reset your OxShelf password", url).await;
            }
            req.flash(
                "success",
                "If the address is registered, a password reset link will be sent.",
            );
            Ok(req.redirect("/password/email"))
        }
        ["password", "reset", token] if get && standard => req.render(
            "auth.passwords.reset",
            json!({"token": token, "email":req.query.text("email")}),
        ),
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
                    let id = repo.authenticate(email, password).await?.map(|user| user.id());
                    req.session = Session::default();
                    req.sign_in(id);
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
                return req.render("auth.invite-set-password", json!({"token":token}));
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
