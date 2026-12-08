use super::wiki::{checked, number, preferred_list_options, preferred_sort};
use super::*;
use oxshelf_core::{
    access::{mfa::MfaValueRepo, social::SocialAccountRepo},
    api_admin::UserPatch,
    models::{Role, User},
    permissions::Permission,
    roles::RoleInput,
    trash::{Deletion, TrashCan},
    users::UserInput,
};

pub(super) fn user_view(user: &User, roles: &[Value]) -> Value {
    let slug = super::wiki::part(&user.slug);
    json!({"id":user.id,"name":user.name,"email":user.email,"slug":user.slug,
        "edit_url":format!("/settings/users/{}",user.id),"profile_url":format!("/user/{slug}"),
        "avatar_url":"/user_avatar.png","system_name":user.system_name,"external_auth_id":user.external_auth_id,
        "email_confirmed":user.email_confirmed,"created_at_relative":"","image_id":0,"locale":"","social_accounts":[],"roles":roles,"is_guest":user.system_name.as_deref()==Some("public")})
}

pub(super) fn profile_view(user: &User) -> Value {
    json!({"id":user.id, "name":user.name, "slug":user.slug,
           "profile_url":format!("/user/{}", super::wiki::part(&user.slug)),
           "avatar_url":"/user_avatar.png", "created_at_relative":""})
}

pub(super) fn role_view(role: &Role, grants: &[String]) -> Value {
    json!({"id":role.id,"display_name":role.display_name,"description":role.description,
        "system_name":role.system_name,"external_auth_id":role.external_auth_id,"mfa_enforced":role.mfa_enforced,
        "permissions":grants,"permission_names":grants,"permissions_count":grants.len(),"users_count":0,"users":[]})
}

fn get(req: &WebRequest<'_>) -> bool {
    matches!(req.method, Method::GET | Method::HEAD)
}

fn require<'a>(req: &'a WebRequest<'_>, permission: Permission) -> Result<&'a UserContext> {
    let member = req.member()?;
    if member.has(permission) {
        Ok(member)
    } else {
        Err(forbidden())
    }
}

pub(super) fn submitted_grants(form: &Fields) -> Vec<Permission> {
    let mut grants: Vec<Permission> = form
        .0
        .iter()
        .filter_map(|(key, value)| {
            checked(value)
                .then(|| key.strip_prefix("permissions[")?.strip_suffix(']')?.parse().ok())
                .flatten()
        })
        .collect();
    grants.sort_unstable_by_key(|permission| permission.as_str());
    grants.dedup();
    grants
}

pub(super) fn submitted_roles(form: &Fields) -> Vec<u32> {
    form.0
        .iter()
        .filter_map(|(key, value)| {
            (key == "roles" || (key.starts_with("roles[") && key.ends_with(']')))
                .then(|| value.parse().ok())
                .flatten()
                .filter(|id| *id != 0)
        })
        .collect()
}

async fn send_invite(req: &mut WebRequest<'_>, email: &str, token: &str) {
    if auth::notify(
        req.app,
        email,
        "Your OxShelf invitation",
        &["register", "invite", token],
    )
    .await
    .is_err()
    {
        req.flash(
            "warning",
            "Could not deliver the invitation. You can resend it from the account settings.",
        );
    } else {
        req.flash("success", "Invitation sent.");
    }
}

async fn roles(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let actor = require(req, Permission::UserRolesManage)?;
    let repo = &req.app.repo;
    match path {
        [] if get(req) => {
            let mut list = Vec::new();
            let (field, descending) = preferred_sort(req, "roles", "display_name", false);
            for (role, users_count) in repo.list_roles_sorted(actor, field, descending).await? {
                let mut value = role_view(&role, &repo.role_grants(actor, role.id).await?);
                value["users_count"] = json!(users_count);
                list.push(value);
            }
            req.render(
                "settings.roles.index",
                json!({"roles":list,"list_options":preferred_list_options("roles", field, descending)}),
            )
        }
        ["new"] if get(req) => {
            let source = if let Some(id) = req.query.get("copy_from").and_then(|v| v.parse().ok()) {
                match repo.role(id).await? {
                    Some(role) => role_view(&role, &repo.role_grants(actor, id).await?),
                    None => Value::Null,
                }
            } else {
                Value::Null
            };
            req.render("settings.roles.create", json!({"role":source}))
        }
        ["delete", id] => {
            let id = number(id)?;
            let role = repo.role(id).await?.ok_or_else(missing)?;
            if req.method == Method::DELETE {
                let replacement = req
                    .form
                    .text("migrate_role_id")
                    .parse()
                    .ok()
                    .filter(|id| *id != 0);
                if let Err(error) = repo.delete_role_migrating(actor, id, replacement).await {
                    return match error {
                        DomainError::Invalid(message) => Ok(req.validation(
                            &format!("/settings/roles/delete/{id}"),
                            "migrate_role_id",
                            message,
                            &[],
                        )),
                        _ => Err(error.into()),
                    };
                }
                req.flash("success", "Role deleted.");
                return Ok(req.redirect("/settings/roles"));
            }
            if !get(req) {
                return Err(method_not_allowed());
            }
            let options: Vec<_> = repo
                .list_roles(actor)
                .await?
                .iter()
                .filter(|option| {
                    option.id != id
                        && option.system_name != "public"
                        && (option.system_name != "admin" || actor.is_admin())
                })
                .map(|role| role_view(role, &[]))
                .collect();
            req.render(
                "settings.roles.delete",
                json!({"role":role_view(&role,&[]),"roles":options}),
            )
        }
        ["new"] | [_] => {
            let id = if path[0] == "new" {
                None
            } else {
                Some(number(path[0])?)
            };
            if get(req)
                && let Some(id) = id
            {
                let role = repo.role(id).await?.ok_or_else(missing)?;
                return req.render(
                    "settings.roles.edit",
                    json!({"role":role_view(&role,&repo.role_grants(actor,id).await?)}),
                );
            }
            if !matches!((id, &req.method), (None, &Method::POST) | (Some(_), &Method::PUT)) {
                return Err(method_not_allowed());
            }
            let grants = submitted_grants(&req.form);
            let name = req.form.text("display_name").trim();
            let destination = id.map_or_else(
                || "/settings/roles/new".to_owned(),
                |id| format!("/settings/roles/{id}"),
            );
            if name.is_empty() || name.chars().count() > 191 {
                return Ok(req.validation(
                    &destination,
                    "display_name",
                    "Enter a role name of up to 191 characters.",
                    &["display_name", "description", "permissions"],
                ));
            }
            let input = RoleInput {
                name,
                description: req.form.text("description"),
                external_auth_id: req.form.text("external_auth_id"),
                mfa_enforced: checked(req.form.text("mfa_enforced")),
                permissions: &grants,
            };
            let result = if let Some(id) = id {
                repo.update_role(actor, id, &input).await
            } else {
                repo.create_role(actor, &input).await
            };
            match result {
                Ok(_) => {
                    req.flash("success", "Role saved.");
                    Ok(req.redirect("/settings/roles"))
                }
                Err(DomainError::Invalid(message)) => Ok(req.validation(
                    &destination,
                    "display_name",
                    message,
                    &["display_name", "description", "permissions"],
                )),
                Err(error) => Err(error.into()),
            }
        }
        _ => Err(missing()),
    }
}

async fn users(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let actor = require(req, Permission::UsersManage)?;
    let repo = &req.app.repo;
    let standard = req.app.config.get("AUTH_METHOD").unwrap_or("standard");
    let roles = repo.roles_for_forms(actor).await?;
    let options: Vec<_> = roles.iter().map(|role| role_view(role, &[])).collect();
    match path {
        [] if get(req) => {
            let mut list = Vec::new();
            let search = req.query.text("search").to_lowercase();
            let (field, descending) = preferred_sort(req, "users", "name", false);
            for user in repo.list_users_sorted(actor, field, descending).await? {
                if !search.is_empty()
                    && !user.name.to_lowercase().contains(&search)
                    && !user.email.to_lowercase().contains(&search)
                {
                    continue;
                }
                let context = repo.user_context(user.id).await?;
                let roles: Vec<_> = roles
                    .iter()
                    .filter(|role| context.role_ids().contains(&role.id))
                    .map(|role| role_view(role, &[]))
                    .collect();
                let mut view = user_view(&user, &roles);
                let mfa_count = MfaValueRepo::new(repo)
                    .list_methods_for_user(user.id)
                    .await?
                    .len();
                view["mfa_values_count"] = json!(mfa_count);
                list.push(view);
            }
            let mut list_options = preferred_list_options("users", field, descending);
            list_options["search"] = json!(search);
            req.render(
                "settings.users.index",
                json!({"users":list,"list_options":list_options}),
            )
        }
        ["create"] if get(req) => req.render("users.create", json!({"roles":options,"auth_method":standard})),
        [id, "delete"] if get(req) => {
            let user = repo.user(number(id)?).await?.ok_or_else(missing)?;
            req.render("users.delete", json!({"user":user_view(&user,&[])}))
        }
        [id] if req.method == Method::DELETE && *id != "create" => {
            let id = number(id)?;
            repo.delete_user(actor, id, req.form.text("new_owner_id").parse().ok())
                .await?;
            if req.session.user_id == Some(id) {
                req.session = Session::default();
                req.sign_in(None);
                return Ok(req.redirect("/login"));
            }
            req.flash("success", "User deleted.");
            Ok(req.redirect("/settings/users"))
        }
        [id, "resend-invite"] if standard == "standard" && req.method == Method::POST => {
            let id = number(id)?;
            let (email, token) = repo.resend_invite(actor, id).await?;
            send_invite(req, &email, &token).await;
            Ok(req.redirect(&format!("/settings/users/{id}")))
        }
        [id, "mfa"] if *id != "create" => {
            if req.method != Method::DELETE {
                return Err(method_not_allowed());
            }
            let id = number(id)?;
            let actor_id = actor.id();
            repo.reset_user_mfa(actor, id).await?;
            req.invalidate_other_sessions_for_user(id).await?;
            if id == actor_id {
                req.session.mfa.clear_verified();
            }
            Ok(req.redirect(&format!("/settings/users/{id}")))
        }
        ["create"] | [_] => {
            let id = if path[0] == "create" {
                None
            } else {
                Some(number(path[0])?)
            };
            if get(req)
                && let Some(id) = id
            {
                let target = repo.user_context(id).await?;
                let assigned: Vec<_> = roles
                    .iter()
                    .filter(|role| target.role_ids().contains(&role.id))
                    .map(|role| role_view(role, &[]))
                    .collect();
                let mut user = user_view(target.user(), &assigned);
                user["role_ids"] = json!(target.role_ids());
                let connected_social: Vec<String> = SocialAccountRepo::new(repo)
                    .list_for_user(id)
                    .await?
                    .into_iter()
                    .map(|row| row.driver)
                    .collect();
                user["social_accounts"] = json!(connected_social);
                let resend_invite = standard == "standard"
                    && (!target.is_admin() || actor.is_admin())
                    && repo.invitation_pending(target.user()).await?;
                let tokens = super::api_tokens_web::listing(req, id).await?;
                user["api_tokens"] = json!(tokens);
                let mfa_methods = mfa::methods_map(&MfaValueRepo::new(repo).list_methods_for_user(id).await?);
                return req.render("users.edit",json!({"user":user,"model":user,"roles":options,"resend_invite":resend_invite,
                    "auth_method":if target.is_guest() {"system"} else {standard},"active_social_drivers":super::social::active_drivers_map(req.app),"mfa_methods":mfa_methods,"can_manage_api_tokens":tokens.is_some()}));
            }
            if !matches!((id, &req.method), (None, &Method::POST) | (Some(_), &Method::PUT)) {
                return Err(method_not_allowed());
            }
            let invite = id.is_none() && standard == "standard" && checked(req.form.text("send_invite"));
            let password = req
                .form
                .get("password")
                .filter(|p| !p.is_empty() && !invite && standard == "standard");
            let destination = id.map_or_else(
                || "/settings/users/create".to_owned(),
                |id| format!("/settings/users/{id}"),
            );
            let keep = &["name", "email", "external_auth_id", "send_invite", "roles"];
            if let Some(password) = password
                && Some(password)
                    != req
                        .form
                        .get("password-confirm")
                        .or(req.form.get("password_confirmation"))
            {
                return Ok(req.validation(&destination, "password", "Passwords do not match.", keep));
            }
            if id.is_none() && standard == "standard" && !invite && password.is_none() {
                return Ok(req.validation(&destination, "password", "A password is required.", keep));
            }
            let role_ids = submitted_roles(&req.form);
            let name = req.form.text("name");
            let email = req.form.text("email");
            let external_auth_id = req.form.get("external_auth_id");
            let result = if let Some(id) = id {
                let patch = UserPatch {
                    name: Some(name),
                    email: Some(email),
                    password,
                    roles: actor
                        .has(Permission::UserRolesManage)
                        .then_some(role_ids.as_slice()),
                    external_auth_id,
                    language: None,
                };
                repo.patch_user(actor, id, &patch).await.map(|user| (user, None))
            } else {
                let input = UserInput {
                    name,
                    email,
                    password,
                    role_ids: &role_ids,
                };
                repo.create_user_with_metadata(actor, &input, invite, external_auth_id, None)
                    .await
            };
            match result {
                Ok((user, token)) => {
                    if let Some(language) = req.form.get("language").filter(|lang| valid_language(lang)) {
                        SettingsRepo::new(repo)
                            .set_user(user.id, "language", language)
                            .await?;
                    }
                    if let Some(token) = token {
                        send_invite(req, &user.email, &token).await;
                        return Ok(req.redirect(&format!("/settings/users/{}", user.id)));
                    }
                    if req.session.user_id == Some(user.id) && password.is_some() {
                        let old_fp = req.session.fingerprint.clone();
                        let was_verified = old_fp
                            .as_deref()
                            .is_some_and(|fp| req.session.mfa.is_verified_for(user.id, fp));
                        let updated = repo.session_user_with_mfa(user.id, was_verified).await?;
                        req.sign_in(
                            updated
                                .as_ref()
                                .filter(|user| user.security_epoch() == req.session.security_epoch),
                        );
                        if let (Some(old), Some(new_fp)) =
                            (old_fp.as_deref(), req.session.fingerprint.as_deref())
                        {
                            req.session.mfa.rebind_fingerprint(user.id, old, new_fp);
                        }
                    }
                    req.flash("success", "User saved.");
                    Ok(req.redirect("/settings/users"))
                }
                Err(DomainError::Invalid(message)) => {
                    let field = if message.contains("external_auth_id") {
                        "external_auth_id"
                    } else if message.contains("name") {
                        "name"
                    } else {
                        "email"
                    };
                    Ok(req.validation(&destination, field, message, keep))
                }
                Err(error) => Err(error.into()),
            }
        }
        _ => Err(missing()),
    }
}

fn valid_language(value: &str) -> bool {
    value.len() <= 15
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

async fn account(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let member = req.member()?;
    let id = member.id();
    let repo = &req.app.repo;
    let settings = SettingsRepo::new(repo);
    let auth_method = req.app.config.get("AUTH_METHOD").unwrap_or("standard");
    match path {
        [] if get(req) => Ok(req.redirect("/my-account/profile")),
        ["profile"] if get(req) => req.render(
            "users.account.profile",
            json!({"model":user_view(member.user(),&[]),"category":"profile"}),
        ),
        ["interface"] if get(req) => req.render(
            "users.account.interface",
            json!({"category":"interface","named_locations":super::m4c_themes::named_locations(req)}),
        ),
        ["auth"] if get(req) => {
            let mut user = user_view(member.user(), &[]);
            if member.has(Permission::AccessApi) {
                user["api_tokens"] = json!(super::api_tokens_web::listing(req, id).await?);
            }
            let mfa_methods = mfa::methods_map(&MfaValueRepo::new(repo).list_methods_for_user(id).await?);
            let mcp_connections = if req.app.config.mcp().enabled {
                let origin_name = req
                    .ctx
                    .settings
                    .get("app-name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                repo.mcp_oauth().connections(id).await?.into_iter().map(|connection| {
                    let display = super::mcp_oauth::attribution(
                        &req.app.config, origin_name, &connection.client, &connection.grant, connection.identity.as_ref(), connection.redirect_uri.as_deref(),
                    );
                    json!({
                        "client_host": display.client_host,
                        "label": display.format_actor_label(&member.user().name),
                        "scopes": connection.grant.scopes.join(" "),
                        "revoked": connection.grant.revoked_at.is_some(),
                        "revoke_url": req.app.location(&format!("/my-account/mcp-connections/{}/revoke", connection.grant.id)),
                    })
                }).collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            req.render(
                "users.account.auth",
                json!({
                    "category":"auth","mfa_methods":mfa_methods,"auth_method":auth_method,"active_social_drivers":super::social::active_drivers_map(req.app),
                    "token_user":user,"mcp_enabled":req.app.config.mcp().enabled,"mcp_connections":mcp_connections,
                }),
            )
        }
        ["mcp-connections", grant_id, "revoke"] if req.app.config.mcp().enabled => {
            if req.method != Method::POST {
                return Err(method_not_allowed());
            }
            if !repo
                .mcp_oauth()
                .revoke_grant(grant_id, id, time::OffsetDateTime::now_utc())
                .await?
            {
                return Err(missing());
            }
            Ok(req.redirect("/my-account/auth#mcp-connections"))
        }
        ["profile" | "interface"] if req.method == Method::PUT => {
            let destination = format!("/my-account/{}", path[0]);
            if let Some(language) = req.form.get("language") {
                if !valid_language(language) {
                    return Ok(req.validation(&destination, "language", "Invalid language.", &[]));
                }
                settings.set_user(id, "language", language).await?;
            }
            if path[0] == "profile" {
                let name = req.form.get("name").unwrap_or(&member.user().name);
                if let Err(error) = repo.update_profile(member, name, req.form.get("email")).await {
                    return match error {
                        DomainError::Invalid(message) => {
                            Ok(req.validation(&destination, "name", message, &["name", "email"]))
                        }
                        _ => Err(error.into()),
                    };
                }
            } else if let Some(mode @ ("light" | "dark")) = req.form.get("display_mode") {
                settings
                    .set_user(
                        id,
                        "dark-mode-enabled",
                        if mode == "dark" { "true" } else { "false" },
                    )
                    .await?;
            }
            Ok(req.redirect(&destination))
        }
        ["auth", "password"] if req.method == Method::PUT => {
            let password = req.form.text("password");
            if Some(password)
                != req
                    .form
                    .get("password-confirm")
                    .or(req.form.get("password_confirmation"))
            {
                return Ok(req.validation("/my-account/auth", "password", "Passwords do not match.", &[]));
            }
            let current = req
                .form
                .get("password-current")
                .or(req.form.get("current_password"))
                .unwrap_or_default();
            match repo.change_password(member, current, password).await {
                Ok(()) => {
                    let old_fp = req.session.fingerprint.clone();
                    let was_verified = old_fp
                        .as_deref()
                        .is_some_and(|fp| req.session.mfa.is_verified_for(id, fp));
                    let updated = repo.session_user_with_mfa(id, was_verified).await?;
                    req.sign_in(
                        updated
                            .as_ref()
                            .filter(|user| user.security_epoch() == req.session.security_epoch),
                    );
                    if let (Some(old), Some(new_fp)) = (old_fp.as_deref(), req.session.fingerprint.as_deref())
                    {
                        req.session.mfa.rebind_fingerprint(id, old, new_fp);
                    }
                    req.flash("success", "Password updated.");
                    Ok(req.redirect("/my-account/auth"))
                }
                Err(DomainError::Invalid(message)) => {
                    Ok(req.validation("/my-account/auth", "password", message, &[]))
                }
                Err(error) => Err(error.into()),
            }
        }
        _ => Err(method_not_allowed()),
    }
}

async fn settings(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    require(req, Permission::SettingsManage)?;
    if path.is_empty() && get(req) {
        return Ok(req.redirect("/settings/features"));
    }
    let [category] = path else {
        return Err(missing());
    };
    if category.is_empty()
        || !category
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(missing());
    }
    let allowed: &[&str] = match *category {
        "features" => &["app-public", "app-secure-images", "app-disable-comments"],
        "customization" => &[
            "app-name",
            "app-custom-head",
            "app-name-header",
            "app-editor",
            "app-homepage",
            "app-homepage-type",
            "app-logo",
            "app-icon",
            "app-color",
            "app-color-dark",
            "link-color",
            "link-color-dark",
            "bookshelf-color",
            "bookshelf-color-dark",
            "book-color",
            "book-color-dark",
            "chapter-color",
            "chapter-color-dark",
            "page-color",
            "page-color-dark",
            "page-draft-color",
            "page-draft-color-dark",
        ],
        "registration" => &[
            "registration-enabled",
            "registration-role",
            "registration-restrict",
            "registration-confirmation",
        ],
        _ if get(req) => &[],
        _ => return Err(missing()),
    };
    req.ctx.route_name = "settings.category".into();
    let repo = &req.app.repo;
    if get(req) {
        let view = format!("settings.categories.{category}");
        if !req.app.views.has_view(&view).map_err(|error| {
            eprintln!("OxShelf view {view}: {error}");
            Failure::Internal
        })? {
            return Err(missing());
        }
        let guest = repo.public_user().await?;
        let roles: Vec<_> = if *category == "registration" {
            let selected = SettingsRepo::new(repo)
                .effective_registration_role_id()
                .await?
                .unwrap_or_default();
            req.ctx
                .settings
                .insert("registration-role".into(), json!(selected));
            repo.roles_for_forms(req.actor()?)
                .await?
                .iter()
                .filter(|role| role.system_name != "admin" && role.system_name != "public")
                .map(|role| role_view(role, &[]))
                .collect()
        } else {
            Vec::new()
        };
        return req.render(&view,json!({"category":category,"version":crate::version(),"guest_user":user_view(guest.user(),&[]),"roles":roles}));
    }
    if req.method != Method::POST {
        return Err(method_not_allowed());
    }
    let settings = SettingsRepo::new(repo);
    let mut changes = Vec::new();
    for &key in allowed {
        let field = format!("setting-{key}");
        let Some(value) = req.form.get(&field).or_else(|| req.form.get(key)) else {
            continue;
        };
        let value = match key {
            "app-public"
            | "app-secure-images"
            | "app-disable-comments"
            | "app-name-header"
            | "registration-enabled"
            | "registration-confirmation" => json!(checked(value)),
            "app-editor" if oxshelf_core::editors::Editor::parse(value).is_none() => {
                return Err(Failure::Invalid("Invalid page editor."));
            }
            "app-homepage-type" if !matches!(value, "default" | "books" | "bookshelves" | "page") => {
                return Err(Failure::Invalid("Invalid homepage type."));
            }
            "app-homepage" => {
                let id = value
                    .split(':')
                    .next()
                    .and_then(|id| id.parse::<u64>().ok())
                    .unwrap_or_default();
                if id != 0
                    && !repo
                        .visible_page(req.actor()?, id)
                        .await?
                        .is_some_and(|page| !page.draft)
                {
                    return Err(Failure::Invalid("Choose a published, visible homepage."));
                }
                json!(id)
            }
            "registration-role" => {
                let id = number::<u32>(value)?;
                if id != 0 {
                    repo.role(id)
                        .await?
                        .filter(|role| !matches!(role.system_name.as_str(), "admin" | "public"))
                        .ok_or_else(forbidden)?;
                }
                json!(id)
            }
            "app-logo" | "app-icon" if !matches!(value, "" | "none") => {
                return Err(Failure::Invalid("Image uploads are not supported here."));
            }
            _ if key.ends_with("-color") || key.ends_with("-dark") => {
                if value.len() != 7
                    || !value.starts_with('#')
                    || !value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
                {
                    return Err(Failure::Invalid("Invalid theme color."));
                }
                json!(value)
            }
            "app-custom-head" => json!(value),
            _ if value.len() > 4096 => return Err(Failure::Invalid("Setting is too long.")),
            _ => json!(value),
        };
        changes.push((key, value));
    }
    settings
        .update_application_settings(req.actor()?, category, &changes)
        .await?;
    req.flash("success", "Settings saved.");
    Ok(req.redirect(&format!("/settings/{category}")))
}

async fn deletion_view(req: &WebRequest<'_>, trash: &TrashCan<'_>, row: &Deletion) -> Result<Value> {
    let repo = &req.app.repo;
    let entity = trash.deleted_entity(req.actor()?, row).await?;
    let deleter = match row.deleted_by {
        Some(id) => repo.user(id).await?,
        None => None,
    };
    Ok(
        json!({"id":row.id,"url":format!("/settings/recycle-bin/{}",row.id),
        "deletable":entity.map(|entity| json!({"id":entity.key.id,"type":entity.key.kind.as_str(),"name":entity.name,"children":[],"chapters":[],"pages":[],"parent":null,"draft":false})),
        "deleted_by":row.deleted_by,"deleter":deleter.map(|user|user_view(&user,&[])),"created_at":row.created_at.map(|time|time.to_string())}),
    )
}

async fn recycle(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let actor = require(req, Permission::SettingsManage)?;
    let trash = TrashCan::new(&req.app.repo);
    match path {
        [] if get(req) => {
            let records = trash.list_deletions(actor).await?;
            let mut deletions = Vec::new();
            for record in &records {
                deletions.push(deletion_view(req, &trash, record).await?);
            }
            req.render("settings.recycle-bin.index", json!({"deletions":deletions}))
        }
        ["empty"] if req.method == Method::POST => {
            trash.empty_recycle_bin(actor).await?;
            req.flash("success", "Recycle bin emptied.");
            Ok(req.redirect("/settings/recycle-bin"))
        }
        [id, action @ ("restore" | "destroy")] if get(req) => {
            let id = number::<u32>(id)?;
            let record = trash
                .list_deletions(actor)
                .await?
                .into_iter()
                .find(|row| row.id == id)
                .ok_or_else(missing)?;
            req.render(
                &format!("settings.recycle-bin.{action}"),
                json!({"deletion":deletion_view(req,&trash,&record).await?,"parent_deletion":null}),
            )
        }
        [id, "restore"] if req.method == Method::POST => {
            trash.restore_from_deletion(actor, number(id)?).await?;
            req.flash("success", "Restored successfully.");
            Ok(req.redirect("/settings/recycle-bin"))
        }
        [id] if req.method == Method::DELETE => {
            trash.destroy_from_deletion(actor, number(id)?).await?;
            req.flash("success", "Permanently deleted.");
            Ok(req.redirect("/settings/recycle-bin"))
        }
        _ => Err(missing()),
    }
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    match path {
        ["settings", "roles", tail @ ..] => roles(req, tail).await,
        ["settings", "users", tail @ ..] => users(req, tail).await,
        ["settings", "recycle-bin", tail @ ..] => recycle(req, tail).await,
        ["settings", tail @ ..] => settings(req, tail).await,
        ["my-account", tail @ ..] => account(req, tail).await,
        ["user", slug] if get(req) => {
            let user = req.app.repo.user_by_slug(slug).await?.ok_or_else(missing)?;
            use oxshelf_core::models::EntityType;
            let repo = &req.app.repo;
            let actor = req.actor()?;
            let profile = profile_view(&user);
            let mut counts = Map::new();
            let mut recent = Map::new();
            for (bucket, kind) in [
                ("books", EntityType::Book),
                ("chapters", EntityType::Chapter),
                ("pages", EntityType::Page),
                ("shelves", EntityType::Shelf),
            ] {
                let (count, entities) = repo.visible_profile_content(actor, user.id, kind).await?;
                counts.insert(bucket.into(), json!(count));
                recent.insert(
                    bucket.into(),
                    json!(entities.iter().map(super::wiki::meta_view).collect::<Vec<_>>()),
                );
            }
            let now = jiff::ZonedDateTime::now();
            let activity = repo
                .visible_profile_activity(actor, user.id)
                .await?
                .iter()
                .map(|row| {
                    json!({"user":profile, "loggable":super::wiki::meta_view(&row.target),
                    "event":row.event,"created_at_absolute":row.happened_at.map(|t|t.to_string()),
                    "created_at_relative":row.happened_at.and_then(|time| super::wiki::relative_activity_time(time, &now, &req.ctx.locale))})
                })
                .collect::<Vec<_>>();
            req.render(
                "users.profile",
                json!({"user":profile, "activity":activity,
                "asset_counts":counts,"recently_created":recent}),
            )
        }
        _ => Err(missing()),
    }
}

pub(super) async fn select_users(req: &WebRequest<'_>) -> Result<Response> {
    let users: Vec<_> = req
        .app
        .repo
        .users_for_picker(req.member()?, req.query.text("search"))
        .await?
        .iter()
        .map(|user| user_view(user, &[]))
        .collect();
    req.render("form.user-select-list", json!({"users":users}))
}
