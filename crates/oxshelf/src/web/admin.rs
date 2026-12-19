use super::wiki::{checked, number, preferred_list_options, preferred_sort};
use super::*;
use oxshelf_core::{
    access::{mfa::MfaValueRepo, social::SocialAccountRepo},
    api_admin::UserPatch,
    entities::FieldUpdate,
    media::ImageService,
    models::{EntityKey, EntityType, Role, User},
    permissions::Permission,
    repository::UserProfileInfo,
    roles::RoleInput,
    trash::{Deletion, TrashCan},
    users::UserInput,
};
use oxshelf_lang::Translator;
use std::collections::{BTreeMap, BTreeSet};
use tokio::io::AsyncReadExt;

const DEFAULT_SHORTCUTS: &[(&str, &str)] = &[
    ("home_view", "1"),
    ("shelves_view", "2"),
    ("books_view", "3"),
    ("settings_view", "4"),
    ("favourites_view", "5"),
    ("profile_view", "6"),
    ("global_search", "/"),
    ("logout", "0"),
    ("edit", "e"),
    ("new", "n"),
    ("copy", "c"),
    ("delete", "d"),
    ("favourite", "f"),
    ("export", "x"),
    ("sort", "s"),
    ("permissions", "p"),
    ("move", "m"),
    ("revisions", "r"),
    ("next", "ArrowRight"),
    ("previous", "ArrowLeft"),
];

pub(super) fn shortcut_map_from_json(raw: &str) -> Value {
    let mut map = Map::new();
    for &(key, val) in DEFAULT_SHORTCUTS {
        map.insert(key.into(), json!(val));
    }
    if let Ok(Value::Object(overrides)) = serde_json::from_str::<Value>(raw) {
        for (key, value) in overrides {
            if map.contains_key(&key)
                && let Some(text) = value.as_str()
                && text.chars().count() <= 32
            {
                map.insert(key, json!(text));
            }
        }
    }
    Value::Object(map)
}

fn shortcut_map_from_form(form: &Fields) -> Value {
    let mut map = Map::new();
    for &(key, val) in DEFAULT_SHORTCUTS {
        map.insert(key.into(), json!(val));
    }
    for (field, value) in &form.0 {
        if let Some(key) = field.strip_prefix("shortcut[").and_then(|s| s.strip_suffix(']'))
            && map.contains_key(key)
            && value.chars().count() <= 32
        {
            map.insert(key.into(), json!(value));
        }
    }
    Value::Object(map)
}

pub(super) fn apply_profile_info(
    map: &mut Map<String, Value>,
    info: &UserProfileInfo,
    now: &jiff::ZonedDateTime,
    locale: &str,
) {
    let avatar = info.avatar_path.as_deref().unwrap_or("/user_avatar.png");
    map.insert("avatar_url".into(), json!(avatar));
    map.insert("image_id".into(), json!(info.image_id));
    if let Some(created) = info.created_at {
        let rel = super::wiki::relative_activity_time(created, now, locale).unwrap_or_default();
        map.insert("created_at_relative".into(), json!(rel));
    }
    if let Some(last) = info.last_activity_at {
        let rel = super::wiki::relative_activity_time(last, now, locale).unwrap_or_default();
        map.insert("last_activity_at".into(), json!(last.to_string()));
        map.insert("last_activity_at_absolute".into(), json!(last.to_string()));
        map.insert("last_activity_at_relative".into(), json!(rel));
    }
}

fn hex_to_light_rgba(hex: &str) -> Option<String> {
    let raw = hex.strip_prefix('#')?;
    if raw.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
    let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
    let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
    Some(format!("rgba({r},{g},{b},0.15)"))
}

fn footer_links_from_form(form: &Fields) -> Option<Value> {
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut positions = std::collections::HashMap::<&str, usize>::new();
    let mut submitted = false;
    for (field, value) in &form.0 {
        let Some((id, prop)) = field
            .strip_prefix("setting-app-footer-links[")
            .and_then(|s| s.split_once("]["))
        else {
            continue;
        };
        let Some(prop) = prop
            .strip_suffix(']')
            .filter(|prop| matches!(*prop, "label" | "url"))
        else {
            continue;
        };
        submitted = true;
        if id == "randrowid" {
            continue;
        }
        let idx = *positions.entry(id).or_insert_with(|| {
            let idx = rows.len();
            rows.push((String::new(), String::new()));
            idx
        });
        if prop == "label" {
            rows[idx].0 = value.trim().to_owned();
        } else {
            rows[idx].1 = value.trim().to_owned();
        }
    }
    if !submitted {
        return None;
    }
    let cleaned: Vec<Value> = rows
        .into_iter()
        .filter(|(label, url)| !label.is_empty() && !url.is_empty())
        .filter(|(_, url)| {
            url.starts_with('/')
                || url.starts_with("http://")
                || url.starts_with("https://")
                || url.starts_with("mailto:")
        })
        .map(|(label, url)| json!({"label": label, "url": url}))
        .collect();
    Some(json!(cleaned))
}

pub(super) async fn take_uploaded_bytes(
    req: &mut WebRequest<'_>,
    field: &str,
) -> Result<Option<(String, Vec<u8>)>> {
    let Some(pos) = req.files.iter().position(|f| f.field_name == field) else {
        return Ok(None);
    };
    let upload = req.files.swap_remove(pos);
    if upload.len == 0 {
        return Ok(None);
    }
    if upload.len > req.app.config.file_upload_limit_bytes() {
        return Err(Failure::Status(StatusCode::PAYLOAD_TOO_LARGE));
    }
    let mut bytes = Vec::new();
    upload
        .file
        .take(upload.len)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| Failure::Internal)?;
    Ok(Some((upload.file_name, bytes)))
}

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

fn refuse_invite(req: &mut WebRequest<'_>, destination: &str) -> Response {
    let message =
        req.app
            .services
            .translations
            .translate("auth.github_invites_refused", &[], Some(&req.ctx.locale));
    req.flash("error", &message);
    req.redirect(destination)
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
                json!({"roles":list,"list_options":preferred_list_options("roles", field, descending),"page_title":"Roles"}),
            ).await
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
            req.render(
                "settings.roles.create",
                json!({"role":source,"page_title":"Create New Role"}),
            )
            .await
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
            let assigned_raw = repo.role_users(actor, id).await?;
            let assigned_ids: Vec<u32> = assigned_raw.iter().map(|u| u.id).collect();
            let profiles = repo.user_profiles_by_ids(&assigned_ids).await?;
            let now = jiff::ZonedDateTime::now();
            let assigned_users: Vec<_> = assigned_raw
                .iter()
                .map(|user| {
                    let mut view = user_view(user, &[]);
                    if let Some(info) = profiles.get(&user.id)
                        && let Some(map) = view.as_object_mut()
                    {
                        apply_profile_info(map, info, &now, &req.ctx.locale);
                    }
                    view
                })
                .collect();
            let mut role_data = role_view(&role, &[]);
            role_data["users_count"] = json!(assigned_users.len());
            role_data["users"] = json!(assigned_users);
            req.render(
                "settings.roles.delete",
                json!({"role":role_data,"roles":options,"page_title":"Delete Role"}),
            )
            .await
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
                let assigned_raw = repo.role_users(actor, id).await?;
                let assigned_ids: Vec<u32> = assigned_raw.iter().map(|u| u.id).collect();
                let profiles = repo.user_profiles_by_ids(&assigned_ids).await?;
                let now = jiff::ZonedDateTime::now();
                let assigned_users: Vec<_> = assigned_raw
                    .iter()
                    .map(|user| {
                        let mut view = user_view(user, &[]);
                        if let Some(info) = profiles.get(&user.id)
                            && let Some(map) = view.as_object_mut()
                        {
                            apply_profile_info(map, info, &now, &req.ctx.locale);
                        }
                        view
                    })
                    .collect();
                let mut role_data = role_view(&role, &repo.role_grants(actor, id).await?);
                role_data["users_count"] = json!(assigned_users.len());
                role_data["users"] = json!(assigned_users);
                return req
                    .render(
                        "settings.roles.edit",
                        json!({"role":role_data,"page_title":"Edit Role"}),
                    )
                    .await;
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
            let rows = repo.list_users_sorted(actor, field, descending).await?;
            let ids: Vec<u32> = rows.iter().map(|u| u.id).collect();
            let profiles = repo.user_profiles_by_ids(&ids).await?;
            let last_activities = repo.user_last_activities_by_ids(&ids).await?;
            let now = jiff::ZonedDateTime::now();
            for user in rows {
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
                if let Some(info) = profiles.get(&user.id)
                    && let Some(map) = view.as_object_mut()
                {
                    apply_profile_info(map, info, &now, &req.ctx.locale);
                }
                if let Some(&last) = last_activities.get(&user.id)
                    && let Some(map) = view.as_object_mut()
                {
                    let rel =
                        super::wiki::relative_activity_time(last, &now, &req.ctx.locale).unwrap_or_default();
                    map.insert("last_activity_at".into(), json!(last.to_string()));
                    map.insert("last_activity_at_absolute".into(), json!(last.to_string()));
                    map.insert("last_activity_at_relative".into(), json!(rel));
                }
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
                json!({"users":list,"list_options":list_options,"page_title":"Users"}),
            )
            .await
        }
        ["create"] if get(req) => {
            req.render(
                "users.create",
                json!({"roles":options,"auth_method":standard,"page_title":"Create User"}),
            )
            .await
        }
        [id, "delete"] if get(req) => {
            let user = repo.user(number(id)?).await?.ok_or_else(missing)?;
            req.render(
                "users.delete",
                json!({"user":user_view(&user,&[]),"page_title":"Delete User"}),
            )
            .await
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
            if req.app.config.social().github_login_only() {
                return Ok(refuse_invite(req, &format!("/settings/users/{id}")));
            }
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
                if let Some(info) = repo.user_profiles_by_ids(&[id]).await?.get(&id)
                    && let Some(map) = user.as_object_mut()
                {
                    apply_profile_info(map, info, &jiff::ZonedDateTime::now(), &req.ctx.locale);
                }
                if let Value::String(lang) = SettingsRepo::new(repo).get_user(id, "language").await? {
                    user["locale"] = json!(lang);
                }
                user["role_ids"] = json!(target.role_ids());
                let connected_social: Vec<String> = SocialAccountRepo::new(repo)
                    .list_for_user(id)
                    .await?
                    .into_iter()
                    .map(|row| row.driver)
                    .collect();
                user["social_accounts"] = json!(connected_social);
                let resend_invite = !req.app.config.social().github_login_only()
                    && standard == "standard"
                    && (!target.is_admin() || actor.is_admin())
                    && repo.invitation_pending(target.user()).await?;
                let tokens = super::api_tokens_web::listing(req, id).await?;
                user["api_tokens"] = json!(tokens);
                let mfa_methods = mfa::methods_map(&MfaValueRepo::new(repo).list_methods_for_user(id).await?);
                return req.render("users.edit",json!({"user":user,"model":user,"roles":options,"resend_invite":resend_invite,
                    "auth_method":if target.is_guest() {"system"} else {standard},"active_social_drivers":super::social::active_drivers_map(req.app),"mfa_methods":mfa_methods,"can_manage_api_tokens":tokens.is_some(),"page_title":"User Profile"})).await;
            }
            if !matches!((id, &req.method), (None, &Method::POST) | (Some(_), &Method::PUT)) {
                return Err(method_not_allowed());
            }
            let _ = require(req, Permission::UsersManage)?;
            let destination = id.map_or_else(
                || "/settings/users/create".to_owned(),
                |id| format!("/settings/users/{id}"),
            );
            let keep = &["name", "email", "external_auth_id", "send_invite", "roles"];
            let invite = id.is_none() && standard == "standard" && checked(req.form.text("send_invite"));
            if id.is_none() && req.app.config.social().github_login_only() {
                if invite {
                    return Ok(refuse_invite(req, &destination));
                }
                return Err(forbidden());
            }
            let avatar_upload = take_uploaded_bytes(req, "profile_image").await?;
            let prepared_avatar = if let Some((_, bytes)) = avatar_upload {
                let images = ImageService::new(&req.app.repo, &req.app.media_storage);
                match images.prepare_user_avatar(bytes).await {
                    Ok(prepared) => Some(prepared),
                    Err(DomainError::Invalid(message)) => {
                        return Ok(req.validation(&destination, "profile_image", message, keep));
                    }
                    Err(err) => return Err(err.into()),
                }
            } else {
                None
            };
            let actor = require(req, Permission::UsersManage)?;
            let avatar_reset = checked(req.form.text("profile_image_reset"));
            let password = req
                .form
                .get("password")
                .filter(|p| !p.is_empty() && !invite && standard == "standard");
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
            let language = req.form.get("language").filter(|lang| valid_language(lang));
            let result = if let Some(id) = id {
                let patch = UserPatch {
                    name: Some(name),
                    email: Some(email),
                    password,
                    roles: actor
                        .has(Permission::UserRolesManage)
                        .then_some(role_ids.as_slice()),
                    external_auth_id,
                    language,
                };
                let avatar_change = if let Some(prepared) = prepared_avatar {
                    FieldUpdate::Set(Some(prepared))
                } else if avatar_reset {
                    FieldUpdate::Set(None)
                } else {
                    FieldUpdate::Keep
                };
                repo.patch_user_with_avatar(actor, &req.app.media_storage, id, &patch, avatar_change)
                    .await
                    .map(|user| (user, None))
            } else {
                let input = UserInput {
                    name,
                    email,
                    password,
                    role_ids: &role_ids,
                };
                repo.create_user_with_avatar(
                    actor,
                    &req.app.media_storage,
                    &input,
                    invite,
                    external_auth_id,
                    language,
                    prepared_avatar,
                )
                .await
            };
            let password_changed = password.is_some();
            match result {
                Ok((user, token)) => {
                    if let Some(token) = token {
                        send_invite(req, &user.email, &token).await;
                        return Ok(req.redirect(&format!("/settings/users/{}", user.id)));
                    }
                    if req.session.user_id == Some(user.id) && password_changed {
                        let old_fp = req.session.fingerprint.clone();
                        let was_verified = old_fp
                            .as_deref()
                            .is_some_and(|fp| req.session.mfa.is_verified_for(user.id, fp));
                        let updated = repo.session_user_with_mfa(user.id, was_verified).await?;
                        // The password write advanced the epoch by exactly one; any other advance ends this session.
                        let expected_epoch = req.session.security_epoch.checked_add(1);
                        req.sign_in(
                            updated
                                .as_ref()
                                .filter(|user| Some(user.security_epoch()) == expected_epoch),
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
                    } else if message.contains("image") {
                        "profile_image"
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
        [] if req.method == Method::DELETE => {
            let new_owner = req.form.text("new_owner_id").parse::<u32>().ok().filter(|&v| v > 0);
            match repo.delete_own_account(member, new_owner).await {
                Ok(()) => {
                    req.session = Session::default();
                    req.sign_in(None);
                    req.flash("success", "Account deleted.");
                    Ok(req.redirect("/"))
                }
                Err(DomainError::Invalid(message)) => {
                    req.flash("error", message);
                    Ok(req.redirect("/my-account/delete"))
                }
                Err(error) => Err(error.into()),
            }
        }
        ["delete"] if get(req) => req.render(
            "users.account.delete",
            json!({"category":"profile","page_title":"Delete My Account"}),
        ).await,
        ["shortcuts"] if get(req) => {
            let enabled = settings
                .get_user(id, "ui-shortcuts-enabled")
                .await?
                .as_bool()
                .unwrap_or(false);
            let raw = settings
                .get_user(id, "ui-shortcuts")
                .await?
                .as_str()
                .unwrap_or("{}")
                .to_owned();
            let shortcuts = shortcut_map_from_json(&raw);
            req.render(
                "users.account.shortcuts",
                json!({
                    "category": "shortcuts",
                    "enabled": enabled,
                    "shortcuts": shortcuts,
                    "page_title": "UI Shortcut Preferences",
                }),
            ).await
        }
        ["shortcuts"] if req.method == Method::PUT => {
            let enabled = checked(req.form.text("enabled"));
            let shortcuts = shortcut_map_from_form(&req.form);
            settings
                .set_user(id, "ui-shortcuts-enabled", if enabled { "true" } else { "false" })
                .await?;
            settings
                .set_user(id, "ui-shortcuts", &shortcuts.to_string())
                .await?;
            req.flash("success", "UI shortcut preferences have been updated!");
            Ok(req.redirect("/my-account/shortcuts"))
        }
        ["profile"] if get(req) => {
            let mut model = user_view(member.user(), &[]);
            if let Some(info) = repo.user_profiles_by_ids(&[id]).await?.get(&id)
                && let Some(map) = model.as_object_mut()
            {
                apply_profile_info(map, info, &jiff::ZonedDateTime::now(), &req.ctx.locale);
            }
            if let Value::String(lang) = settings.get_user(id, "language").await? {
                model["locale"] = json!(lang);
            }
            req.render(
                "users.account.profile",
                json!({"model":model,"category":"profile","page_title":"Profile Details"}),
            ).await
        }
        ["interface"] if get(req) => req.render(
            "users.account.interface",
            json!({"category":"interface","named_locations":super::m4c_themes::named_locations(req),"page_title":"Interface Preferences"}),
        ).await,
        ["auth"] if get(req) => {
            let mut user = user_view(member.user(), &[]);
            if member.has(Permission::AccessApi) {
                user["api_tokens"] = json!(super::api_tokens_web::listing(req, id).await?);
            }
            let connected_social: Vec<String> = SocialAccountRepo::new(repo)
                .list_for_user(id)
                .await?
                .into_iter()
                .map(|row| row.driver)
                .collect();
            user["social_accounts"] = json!(connected_social);
            let mfa_methods = mfa::methods_map(&MfaValueRepo::new(repo).list_methods_for_user(id).await?);
            let mcp_cfg = req.app.config.mcp();
            let mcp_urls = oxshelf_core::mcp::urls(&req.app.config);
            let mcp_connections = if mcp_cfg.enabled {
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
                    "social_accounts":connected_social,
                    "token_user":user,
                    "mcp_enabled":mcp_cfg.enabled,
                    "mcp_can_access":member.has(Permission::AccessMcp),
                    "mcp_endpoint":mcp_urls.resource,
                    "mcp_discovery_url":mcp_urls.resource_metadata,
                    "mcp_dcr_enabled":mcp_cfg.dcr,
                    "mcp_cimd_enabled":mcp_cfg.cimd,
                    "mcp_connections":mcp_connections,
                    "page_title":"Access & Security",
                }),
            ).await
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
            let language = req.form.get("language").map(str::to_owned);
            if let Some(ref lang) = language
                && !valid_language(lang)
            {
                return Ok(req.validation(&destination, "language", "Invalid language.", &[]));
            }
            if path[0] == "profile" {
                let avatar_upload = take_uploaded_bytes(req, "profile_image").await?;
                let prepared_avatar = if let Some((_, bytes)) = avatar_upload {
                    let images = ImageService::new(&req.app.repo, &req.app.media_storage);
                    match images.prepare_user_avatar(bytes).await {
                        Ok(prepared) => Some(prepared),
                        Err(DomainError::Invalid(message)) => {
                            return Ok(req.validation(
                                &destination,
                                "profile_image",
                                message,
                                &["name", "email"],
                            ));
                        }
                        Err(err) => return Err(err.into()),
                    }
                } else {
                    None
                };
                let member = req.member()?;
                let avatar_reset = checked(req.form.text("profile_image_reset"));
                let avatar_change = if let Some(prepared) = prepared_avatar {
                    FieldUpdate::Set(Some(prepared))
                } else if avatar_reset {
                    FieldUpdate::Set(None)
                } else {
                    FieldUpdate::Keep
                };
                let name = req.form.get("name").unwrap_or(&member.user().name);
                if let Err(error) = repo
                    .update_profile_with_avatar(
                        member,
                        &req.app.media_storage,
                        name,
                        req.form.get("email"),
                        language.as_deref(),
                        avatar_change,
                    )
                    .await
                {
                    return match error {
                        DomainError::Invalid(message) => {
                            let field = if message.contains("image") {
                                "profile_image"
                            } else if message.contains("email") {
                                "email"
                            } else {
                                "name"
                            };
                            Ok(req.validation(&destination, field, message, &["name", "email"]))
                        }
                        _ => Err(error.into()),
                    };
                }
            } else {
                if let Some(ref lang) = language {
                    settings.set_user(id, "language", lang).await?;
                }
                if let Some(mode @ ("light" | "dark")) = req.form.get("display_mode") {
                    settings
                        .set_user(
                            id,
                            "dark-mode-enabled",
                            if mode == "dark" { "true" } else { "false" },
                        )
                        .await?;
                }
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
                    // The change advanced the epoch by exactly one; any other advance ends this session.
                    let expected_epoch = req.session.security_epoch.checked_add(1);
                    req.sign_in(
                        updated
                            .as_ref()
                            .filter(|user| Some(user.security_epoch()) == expected_epoch),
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
            "app-color-light",
            "app-color-dark",
            "app-color-light-dark",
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
        return req.render(&view,json!({"category":category,"version":crate::version(),"guest_user":user_view(guest.user(),&[]),"roles":roles,"page_title":"Settings"})).await;
    }
    if req.method != Method::POST {
        return Err(method_not_allowed());
    }
    let settings = SettingsRepo::new(repo);
    let mut changes: Vec<(&str, Value)> = Vec::new();
    let mut derived_light: Option<String> = None;
    let mut derived_light_dark: Option<String> = None;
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
            "app-logo" | "app-icon" => {
                if !matches!(value, "" | "none") {
                    return Err(Failure::Invalid("Invalid system image setting value."));
                }
                json!(value)
            }
            "app-color-light" | "app-color-light-dark" => {
                if value.len() > 64 || value.bytes().any(|b| b.is_ascii_control() || b == b';') {
                    return Err(Failure::Invalid("Invalid theme color."));
                }
                json!(value)
            }
            _ if key.ends_with("-color") || key.ends_with("-dark") => {
                if value.len() != 7
                    || !value.starts_with('#')
                    || !value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
                {
                    return Err(Failure::Invalid("Invalid theme color."));
                }
                if key == "app-color" {
                    derived_light = hex_to_light_rgba(value);
                } else if key == "app-color-dark" {
                    derived_light_dark = hex_to_light_rgba(value);
                }
                json!(value)
            }
            "app-custom-head" => json!(value),
            _ if value.len() > 4096 => return Err(Failure::Invalid("Setting is too long.")),
            _ => json!(value),
        };
        changes.push((key, value));
    }
    if *category == "customization" {
        if let Some(rgba) = derived_light
            && !changes.iter().any(|(k, _)| *k == "app-color-light")
        {
            changes.push(("app-color-light", json!(rgba)));
        }
        if let Some(rgba) = derived_light_dark
            && !changes.iter().any(|(k, _)| *k == "app-color-light-dark")
        {
            changes.push(("app-color-light-dark", json!(rgba)));
        }
        if let Some(links) = footer_links_from_form(&req.form) {
            changes.push(("app-footer-links", links));
        }
        let images = ImageService::new(&req.app.repo, &req.app.media_storage);
        let actor_owned = req.actor()?.clone();
        let base_parsed = req.app.config.url(&[]).ok();
        let stored_ref = |saved: &oxshelf_core::media::ImageRecord| -> String {
            let expected_rel = saved.path.trim_start_matches('/');
            let collapses_to_local_path = base_parsed
                .as_ref()
                .and_then(|base| super::meta::local_url_relative_path(&saved.url, base))
                .is_some_and(|rel| rel == expected_rel);
            if collapses_to_local_path {
                saved.path.clone()
            } else {
                saved.url.clone()
            }
        };
        // Stage and validate ALL uploads in memory before writing files or committing settings.
        let logo_upload = take_uploaded_bytes(req, "app_logo").await?;
        let icon_upload = take_uploaded_bytes(req, "app_icon").await?;
        let logo_reset = checked(req.form.text("app_logo_reset"));
        let icon_reset = checked(req.form.text("app_icon_reset"));
        let prepared_logo = if let Some((name, bytes)) = logo_upload {
            match images.prepare_system_image(&name, bytes, None, Some(86)).await {
                Ok(prepared) => Some(prepared),
                Err(DomainError::Invalid(message)) => {
                    return Ok(req.validation("/settings/customization", "app_logo", message, &[]));
                }
                Err(err) => return Err(err.into()),
            }
        } else {
            None
        };
        let prepared_icons = if let Some((name, bytes)) = icon_upload {
            let mut staged = Vec::with_capacity(5);
            for (k, size) in [
                ("app-icon", 256u32),
                ("app-icon-180", 180),
                ("app-icon-128", 128),
                ("app-icon-64", 64),
                ("app-icon-32", 32),
            ] {
                match images.prepare_system_icon(&name, bytes.clone(), size).await {
                    Ok(prepared) => staged.push((k, prepared)),
                    Err(DomainError::Invalid(message)) => {
                        return Ok(req.validation("/settings/customization", "app_icon", message, &[]));
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            Some(staged)
        } else {
            None
        };

        let mut newly_created: Vec<String> = Vec::new();
        let stage_result: Result<BTreeMap<String, Option<String>>> = async {
            if let Some(prepared) = prepared_logo {
                let saved = images.save_prepared_system_image(&actor_owned, prepared).await?;
                newly_created.push(saved.path.clone());
                changes.retain(|(k, _)| *k != "app-logo");
                changes.push(("app-logo", json!(stored_ref(&saved))));
            } else if logo_reset {
                changes.retain(|(k, _)| *k != "app-logo");
                changes.push(("app-logo", json!("")));
            }
            if let Some(staged_icons) = prepared_icons {
                for (k, prepared) in staged_icons {
                    let saved = images.save_prepared_system_image(&actor_owned, prepared).await?;
                    newly_created.push(saved.path.clone());
                    changes.retain(|(key, _)| *key != k);
                    changes.push((k, json!(stored_ref(&saved))));
                }
            } else if icon_reset {
                for k in [
                    "app-icon",
                    "app-icon-180",
                    "app-icon-128",
                    "app-icon-64",
                    "app-icon-32",
                ] {
                    changes.retain(|(key, _)| *key != k);
                    changes.push((k, json!("")));
                }
            }
            Ok(settings
                .update_application_settings_returning_previous(&actor_owned, category, &changes)
                .await?)
        }
        .await;

        let previous = match stage_result {
            Ok(previous) => previous,
            Err(err) => {
                for created in newly_created {
                    if let Err(cleanup_err) = images.delete_system_image_by_url(&actor_owned, &created).await
                    {
                        log::warn!("Failed to roll back staged system image {created}: {cleanup_err}");
                        if let Err(queue_err) = images
                            .record_pending_system_image_cleanup(&actor_owned, &created)
                            .await
                        {
                            log::warn!(
                                "Failed to queue staged system image {created} for retry cleanup: {queue_err}"
                            );
                        }
                    }
                }
                return Err(err);
            }
        };
        let mut superseded = BTreeSet::new();
        for key in [
            "app-logo",
            "app-icon",
            "app-icon-180",
            "app-icon-128",
            "app-icon-64",
            "app-icon-32",
        ] {
            if let Some(Some(old)) = previous.get(key)
                && !old.is_empty()
                && old != "none"
            {
                let current = changes
                    .iter()
                    .rev()
                    .find(|(k, _)| *k == key)
                    .and_then(|(_, v)| v.as_str());
                if current != Some(old.as_str()) {
                    superseded.insert(old.clone());
                }
            }
        }
        let mut cleanup_failed = false;
        for old in superseded {
            if let Err(cleanup_err) = images.delete_system_image_by_url(&actor_owned, &old).await {
                cleanup_failed = true;
                log::warn!("Failed to clean up superseded system image {old}: {cleanup_err}");
                if let Err(queue_err) = images
                    .record_pending_system_image_cleanup(&actor_owned, &old)
                    .await
                {
                    log::warn!(
                        "Failed to queue superseded system image {old} for retry cleanup: {queue_err}"
                    );
                }
            }
        }
        if cleanup_failed {
            req.flash(
                "warning",
                "Settings saved, but one or more replaced system images could not be removed from storage. Run image cleanup to retry.",
            );
        } else {
            req.flash("success", "Settings saved.");
        }
        return Ok(req.redirect(&format!("/settings/{category}")));
    }
    settings
        .update_application_settings(req.actor()?, category, &changes)
        .await?;
    req.flash("success", "Settings saved.");
    Ok(req.redirect(&format!("/settings/{category}")))
}

async fn deletion_view(
    req: &WebRequest<'_>,
    trash: &TrashCan<'_>,
    row: &Deletion,
    restore: bool,
) -> Result<(Value, Value)> {
    let repo = &req.app.repo;
    let summary = if restore {
        trash.restore_summary(req.actor()?, row).await?
    } else {
        trash.deletion_summary(req.actor()?, row).await?
    };
    let deleter = match row.deleted_by {
        Some(id) => {
            let mut u = repo.user(id).await?.map(|user| user_view(&user, &[]));
            if let Some(ref mut v) = u
                && let Some(info) = repo.user_profiles_by_ids(&[id]).await?.get(&id)
                && let Some(map) = v.as_object_mut()
            {
                apply_profile_info(map, info, &jiff::ZonedDateTime::now(), &req.ctx.locale);
            }
            u
        }
        None => None,
    };
    let chapters: Vec<Value> = summary
        .chapters
        .iter()
        .map(|c| json!({"id": c.key.id, "type": "chapter", "name": c.name, "draft": false}))
        .collect();
    let pages: Vec<Value> = summary
        .pages
        .iter()
        .map(|p| json!({"id": p.key.id, "type": "page", "name": p.name, "draft": false}))
        .collect();
    let parent = summary.parent.map(|p| {
        json!({
            "id": p.key.id,
            "type": p.key.kind.as_str(),
            "name": p.name,
            "trashed": p.deleted_at.is_some(),
            "draft": false,
        })
    });
    let parent_deletion = summary.parent_deletion.map(|pd| {
        json!({
            "id": pd.id,
            "url": format!("/settings/recycle-bin/{}", pd.id),
        })
    });
    let deletable = summary.entity.map(|entity| {
        json!({
            "id": entity.key.id,
            "type": entity.key.kind.as_str(),
            "name": entity.name,
            "children": [],
            "chapters": chapters,
            "pages": pages,
            "parent": parent,
            "draft": false,
        })
    });
    Ok((
        json!({
            "id": row.id,
            "url": format!("/settings/recycle-bin/{}", row.id),
            "deletable": deletable,
            "deleted_by": row.deleted_by,
            "deleter": deleter,
            "created_at": row.created_at.map(|time| time.to_string()),
        }),
        parent_deletion.unwrap_or(Value::Null),
    ))
}

async fn recycle(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let actor = require(req, Permission::SettingsManage)?;
    let trash = TrashCan::new(&req.app.repo);
    match path {
        [] if get(req) => {
            let records = trash.list_deletions(actor).await?;
            let mut deletions = Vec::new();
            for record in &records {
                let (view, _) = deletion_view(req, &trash, record, false).await?;
                deletions.push(view);
            }
            req.render(
                "settings.recycle-bin.index",
                json!({"deletions":deletions,"page_title":"Recycle Bin"}),
            )
            .await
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
            let (deletion, parent_deletion) =
                deletion_view(req, &trash, &record, *action == "restore").await?;
            req.render(
                &format!("settings.recycle-bin.{action}"),
                json!({"deletion":deletion,"parent_deletion":parent_deletion,"page_title":"Recycle Bin"}),
            )
            .await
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
            let repo = &req.app.repo;
            let actor = req.actor()?;
            let now = jiff::ZonedDateTime::now();
            let mut profile = profile_view(&user);
            if let Some(info) = repo.user_profiles_by_ids(&[user.id]).await?.get(&user.id)
                && let Some(map) = profile.as_object_mut()
            {
                apply_profile_info(map, info, &now, &req.ctx.locale);
            }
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
                let mut items = Vec::with_capacity(entities.len());
                let keys: Vec<EntityKey> = entities.iter().map(|e| e.entity.key).collect();
                let covers = repo.entity_cover_paths(&keys).await?;
                for row in &entities {
                    let mut v = super::wiki::meta_view_with_time(row, &now, &req.ctx.locale);
                    if let Some(cover) = covers.get(&row.entity.key) {
                        v["cover_url"] = json!(cover);
                    }
                    if let Some(book_id) = row.entity.book_id.filter(|&id| id != 0)
                        && let Some(book) = repo
                            .visible_entity(actor, EntityKey::new(book_id, EntityType::Book))
                            .await?
                    {
                        v["book"] = json!({"name": book.name});
                    }
                    if let Some(chap_id) = row.entity.chapter_id.filter(|&id| id != 0)
                        && let Some(chap) = repo
                            .visible_entity(actor, EntityKey::new(chap_id, EntityType::Chapter))
                            .await?
                    {
                        v["chapter"] = json!({"name": chap.name});
                    }
                    items.push(v);
                }
                recent.insert(bucket.into(), json!(items));
            }
            let activity = repo
                .visible_profile_activity(actor, user.id)
                .await?
                .iter()
                .map(|row| {
                    json!({"user":profile, "loggable":super::wiki::meta_view_with_time(&row.target, &now, &req.ctx.locale),
                    "event":row.event,"created_at_absolute":row.happened_at.map(|t|t.to_string()),
                    "created_at_relative":row.happened_at.and_then(|time| super::wiki::relative_activity_time(time, &now, &req.ctx.locale))})
                })
                .collect::<Vec<_>>();
            req.render(
                "users.profile",
                json!({"user":profile, "activity":activity,
                "asset_counts":counts,"recently_created":recent,"page_title":user.name}),
            )
            .await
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
    req.render("form.user-select-list", json!({"users":users})).await
}
