use super::{
    ApiError, ApiRequest, ApiResult, IntoResponse, Json, Method, Permission, Response, StatusCode, denied,
    domain, id, input, listing, not_found, require,
};
use oxshelf_core::{
    DomainError,
    api_admin::{AdminListing, RolePatch, UserPatch},
    users::UserInput,
};
use oxshelf_lang::Translator;
use serde_json::json;

pub(super) async fn roles(request: &ApiRequest<'_>, value: Option<&str>, read: bool) -> ApiResult<Response> {
    require(request, Permission::UserRolesManage)?;
    let role_id = value.map(id).transpose()?;
    if read && role_id.is_none() {
        return listing(request, AdminListing::Roles).await;
    }
    let repo = &request.app.repo;
    let actor = &request.actor;
    if request.method == Method::DELETE {
        repo.delete_role(actor, role_id.ok_or_else(not_found)?)
            .await
            .map_err(|error| match error {
                DomainError::Invalid("cannot delete a system role") => {
                    business("This role is a system role and cannot be deleted")
                }
                DomainError::Invalid("cannot delete the registration role") => {
                    business("This role cannot be deleted while set as the default registration role")
                }
                other => domain(other),
            })?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let id = if read {
        role_id.ok_or_else(not_found)?
    } else {
        let data = input::body(request)?;
        let mut v = input::Validation::default();
        let name = v.string(
            data.get("display_name"),
            "display_name",
            role_id.is_none(),
            3,
            180,
        );
        let description = v.string(data.get("description"), "description", false, 0, 180);
        let external_auth_id = v.string(data.get("external_auth_id"), "external_auth_id", false, 0, 180);
        let mfa_enforced = v.boolean(data.get("mfa_enforced"), "mfa_enforced", false);
        let keys = v.array(data.get("permissions"), "permissions");
        let mut permissions = Vec::new();
        if let Some(keys) = &keys {
            for (index, key) in keys {
                if let Some(name) = v.string(Some(key), &format!("permissions.{index}"), false, 0, usize::MAX)
                {
                    permissions.push(name);
                }
            }
        }
        v.finish()?;
        let patch = RolePatch {
            name,
            description,
            external_auth_id,
            mfa_enforced,
            permissions: keys.as_ref().map(|_| permissions.as_slice()),
        };
        if let Some(id) = role_id {
            repo.patch_role(actor, id, &patch).await.map_err(domain)?.id
        } else {
            repo.create_api_role(actor, &patch).await.map_err(domain)?.id
        }
    };
    Ok(Json(repo.admin_api_role(actor, id).await.map_err(domain)?).into_response())
}

fn business(message: &'static str) -> ApiError {
    ApiError {
        message: message.into(),
        ..ApiError::status(StatusCode::INTERNAL_SERVER_ERROR)
    }
}

pub(super) async fn users(request: &ApiRequest<'_>, value: Option<&str>, read: bool) -> ApiResult<Response> {
    require(request, Permission::UsersManage)?;
    if request.app.config.get("APP_ENV") == Some("demo") {
        return Err(denied());
    }
    let target = value.map(id).transpose()?;
    if read && target.is_none() {
        return listing(request, AdminListing::Users).await;
    }
    let repo = &request.app.repo;
    let actor = &request.actor;
    if request.method == Method::DELETE {
        let id = target.ok_or_else(not_found)?;
        let data = input::body(request)?;
        let query = input::query_value(request, "migrate_ownership_id");
        let mut v = input::Validation::default();
        let field = "migrate_ownership_id";
        let owner = v.integer(
            data.get(field).or(query.as_ref()),
            field,
            false,
            i64::MIN,
            i64::MAX,
        );
        let mut new_owner = None;
        if let Some(owner) = owner {
            if let Ok(owner) = u32::try_from(owner)
                && repo.user(owner).await?.is_some()
            {
                new_owner = Some(owner);
            } else {
                v.error(field, "The selected migrate ownership id is invalid.");
            }
        }
        v.finish()?;
        let user = repo.user_context(id).await.map_err(domain)?;
        if user.is_guest() && actor.is_admin() {
            return Err(business("You cannot delete the guest user"));
        }
        repo.delete_user(actor, id, new_owner)
            .await
            .map_err(|error| match error {
                DomainError::Invalid("cannot remove the last admin") => {
                    business("You cannot delete the only admin")
                }
                other => domain(other),
            })?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let id = if read {
        target.ok_or_else(not_found)?
    } else {
        save_user(request, target).await?
    };
    Ok(Json(
        repo.admin_api_user(actor, &request.app.config, id)
            .await
            .map_err(domain)?,
    )
    .into_response())
}

async fn save_user(request: &ApiRequest<'_>, target: Option<u32>) -> ApiResult<u32> {
    let data = input::body(request)?;
    let mut v = input::Validation::default();
    let create = target.is_none();
    let name = v.string(data.get("name"), "name", create, 1, 100);
    let email = v.string(data.get("email"), "email", create, 2, 191);
    if let Some(email) = email
        && !valid_email(email)
    {
        v.error("email", "The email must be a valid email address.");
    }
    let password = v.raw_string(data.get("password"), "password", false, 8, usize::MAX);
    let external_auth_id = v.raw_string(data.get("external_auth_id"), "external_auth_id", false, 0, 191);
    let language = v.string(data.get("language"), "language", false, 0, 15);
    if let Some(language) = language
        && !language
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
    {
        v.error(
            "language",
            "The language may only contain letters, numbers, dashes and underscores.",
        );
    }
    let invite = create
        && v.boolean(data.get("send_invite"), "send_invite", false)
            .unwrap_or_default();
    if create && request.app.config.social().github_login_only() {
        if invite {
            let message =
                request
                    .app
                    .services
                    .translations
                    .translate("auth.github_invites_refused", &[], None);
            return Err(ApiError::validation(json!({"send_invite": [message]})));
        }
        return Err(ApiError::status(StatusCode::FORBIDDEN));
    }
    let assignments = v.array(data.get("roles"), "roles");
    let mut roles = Vec::new();
    if let Some(assignments) = &assignments {
        for (index, value) in assignments {
            let field = format!("roles.{index}");
            if let Some(role) = v.integer(Some(value), &field, true, i64::MIN, i64::MAX) {
                if let Ok(role) = u32::try_from(role) {
                    if role != 0 {
                        roles.push(role);
                    }
                } else {
                    v.error(
                        &field,
                        format!("The selected {} is invalid.", input::label(&field)),
                    );
                }
            }
        }
    }
    v.finish()?;
    let actor = &request.actor;
    if assignments.is_some() {
        require(request, Permission::UserRolesManage)?;
    }
    let repo = &request.app.repo;
    if let Some(id) = target {
        let input = UserPatch {
            name,
            email,
            password,
            roles: assignments.as_ref().map(|_| roles.as_slice()),
            external_auth_id,
            language: language.filter(|value| !value.is_empty()),
        };
        return Ok(repo
            .patch_user(actor, id, &input)
            .await
            .map_err(user_write_error)?
            .id);
    }
    let input = UserInput {
        name: name.unwrap_or_default(),
        email: email.unwrap_or_default(),
        password: (!invite).then_some(password).flatten(),
        role_ids: &roles,
    };
    let user = if invite {
        repo.create_user_with_invitation(actor, &input, external_auth_id, language, async |email, token| {
            crate::web::auth::notify(
                request.app,
                email,
                "Your OxShelf invitation",
                &["register", "invite", token],
            )
            .await
            .map_err(|_| DomainError::InviteDelivery)
        })
        .await
        .map_err(user_write_error)?
    } else {
        repo.create_user_with_metadata(actor, &input, false, external_auth_id, language)
            .await
            .map_err(user_write_error)?
            .0
    };
    Ok(user.id)
}

fn valid_email(email: &str) -> bool {
    !email.chars().any(|c| c.is_whitespace() || c.is_control())
        && email.rsplit_once('@').is_some_and(|(local, host)| {
            !local.is_empty()
                && !host.is_empty()
                && !local.contains('@')
                && host.split('.').all(|label| {
                    !label.is_empty()
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label.chars().all(|c| c.is_alphanumeric() || c == '-')
                })
        })
}

fn user_write_error(error: DomainError) -> ApiError {
    match error {
        DomainError::Database(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            ApiError::validation(json!({"email":["The email has already been taken."]}))
        }
        DomainError::Database(sqlx::Error::Database(error)) if error.is_foreign_key_violation() => {
            ApiError::validation(json!({"roles":["The selected roles are invalid."]}))
        }
        DomainError::Invalid("external_auth_id is already in use") => {
            ApiError::validation(json!({"external_auth_id":["The external auth id has already been taken."]}))
        }
        DomainError::Invalid("external_auth_id cannot be blank") => {
            ApiError::validation(json!({"external_auth_id":["The external auth id cannot be blank."]}))
        }
        DomainError::Invalid("external_auth_id is too long") => ApiError::validation(
            json!({"external_auth_id":["The external auth id may not be greater than 191 characters."]}),
        ),
        DomainError::Invalid("cannot remove the last admin") => {
            business("You cannot change the role of the only admin")
        }
        other => domain(other),
    }
}
