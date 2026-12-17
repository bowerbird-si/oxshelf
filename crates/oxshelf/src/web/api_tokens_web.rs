use super::{Member, Response, Result, WebRequest, forbidden, method_not_allowed, missing};
use axum::http::Method;
use oxshelf_core::{
    DomainError,
    api_tokens::{ApiToken, ApiTokenRepo},
    permissions::Permission,
};
use serde_json::{Value, json};

pub(super) const SECRET_PREFIX: &str = "api-token-secret:";

pub(super) fn disallowed_method(path: &[&str], method: &Method) -> Option<&'static str> {
    let allowed = match path {
        [_, "create"] => matches!(*method, Method::GET | Method::HEAD | Method::POST)
            .then_some(())
            .ok_or("GET, HEAD, POST"),
        [_, _] => matches!(*method, Method::GET | Method::HEAD | Method::PUT | Method::DELETE)
            .then_some(())
            .ok_or("GET, HEAD, PUT, DELETE"),
        [_, _, "delete"] => matches!(*method, Method::GET | Method::HEAD)
            .then_some(())
            .ok_or("GET, HEAD"),
        _ => return None,
    };
    allowed.err()
}

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Result<Response> {
    let (user_id, token_id, deleting) = match path {
        [user, "create"] => (parse(user)?, None, false),
        [user, token] => (parse(user)?, Some(parse(token)?), false),
        [user, token, "delete"] => (parse(user)?, Some(parse(token)?), true),
        _ => return Err(missing()),
    };
    let actor = req.actor.as_ref().ok_or_else(forbidden)?.filter_member()?;
    let repo = ApiTokenRepo::new(&req.app.repo);
    let read = matches!(req.method, Method::GET | Method::HEAD);
    // The repo rechecks the caller and target against current roles under its domain lock.
    let api_token = if let Some(token_id) = token_id {
        Some(repo.find_for_user(actor, user_id, token_id).await?)
    } else {
        if !actor.has(Permission::AccessApi) {
            return Err(forbidden());
        }
        repo.list_for_user(actor, user_id).await?;
        None
    };
    let user = json!({"id":user_id});
    if read && let Some(context @ ("settings" | "my-account")) = req.query.get("context") {
        req.session.api_token_context = Some(context.to_owned());
    }
    let back = if req.session.api_token_context.as_deref() == Some("settings") || actor.id() != user_id {
        format!("/settings/users/{user_id}/#api_tokens")
    } else {
        "/my-account/auth#api_tokens".to_owned()
    };
    let back_url = req.app.location(&back);
    let url = token_id.map_or_else(
        || format!("/api-tokens/{user_id}/create"),
        |id| format!("/api-tokens/{user_id}/{id}"),
    );
    match (api_token, deleting, &req.method) {
        (None, false, _) if read => {
            req.render(
                "users.api-tokens.create",
                json!({"user":user,"back":back_url,"page_title":"Create API Token"}),
            )
            .await
        }
        (Some(token), true, _) if read => {
            req.render(
                "users.api-tokens.delete",
                json!({"user":user,"token":token_view(&token),"page_title":"Delete API Token"}),
            )
            .await
        }
        (Some(token), false, _) if read => {
            let token_url = token_view(&token);
            let secret = if req.method == Method::GET {
                req.api_token_secret.take()
            } else {
                None
            };
            req.render(
                "users.api-tokens.edit",
                json!({"user":user,"token":token_url,"model":token_url,"secret":secret,"back":back_url,"page_title":"Edit API Token"}),
            ).await
        }
        (None, false, &Method::POST) => {
            match repo
                .create(actor, user_id, req.form.text("name"), req.form.get("expires_at"))
                .await
            {
                Ok(created) => {
                    let id = created.token.id;
                    req.flash(&format!("{SECRET_PREFIX}{id}"), &created.secret);
                    Ok(req.redirect(&format!("/api-tokens/{user_id}/{id}")))
                }
                Err(DomainError::Invalid(message)) => Ok(validation(req, &url, message)),
                Err(error) => Err(error.into()),
            }
        }
        (Some(token), false, &Method::PUT) => {
            match repo
                .update(
                    actor,
                    user_id,
                    token.id,
                    req.form.text("name"),
                    req.form.get("expires_at"),
                )
                .await
            {
                Ok(_) => Ok(req.redirect(&url)),
                Err(DomainError::Invalid(message)) => Ok(validation(req, &url, message)),
                Err(error) => Err(error.into()),
            }
        }
        (Some(token), false, &Method::DELETE) => {
            repo.delete(actor, user_id, token.id).await?;
            req.session.flash.remove(&format!("{SECRET_PREFIX}{}", token.id));
            Ok(req.redirect(&back))
        }
        _ => Err(method_not_allowed()),
    }
}

fn parse(id: &str) -> Result<u32> {
    id.parse().map_err(|_| missing())
}

// Move the secret out of the flash map before building any template context.
pub(super) fn pull_secret(session: &mut super::Session, request_path: &str) -> Option<Value> {
    let parts: Vec<_> = request_path.trim_matches('/').split('/').collect();
    let ["api-tokens", user, token] = parts.as_slice() else {
        return None;
    };
    parse(user).ok()?;
    let token = parse(token).ok()?;
    session.flash.remove(&format!("{SECRET_PREFIX}{token}"))
}

fn validation(req: &mut WebRequest<'_>, url: &str, message: &'static str) -> Response {
    let field = if message.contains("date") || message.contains("expiry") {
        "expires_at"
    } else {
        "name"
    };
    req.validation(url, field, message, &["name", "expires_at"])
}

fn token_view(token: &ApiToken) -> Value {
    let created = token.created_at.map(|time| time.to_string()).unwrap_or_default();
    let updated = token.updated_at.map(|time| time.to_string()).unwrap_or_default();
    json!({
        "id":token.id,"name":token.name,"token_id":token.token_id,
        "expires_at":token.expires_at.to_string(),"url":format!("/api-tokens/{}/{}",token.user_id,token.id),
        "created_at_absolute":created,"updated_at_absolute":updated,
        "created_at_relative":created,"updated_at_relative":updated,
    })
}

pub(super) async fn listing(req: &WebRequest<'_>, user: u32) -> Result<Option<Vec<Value>>> {
    match ApiTokenRepo::new(&req.app.repo)
        .list_for_user(req.actor()?, user)
        .await
    {
        Ok(tokens) => Ok(Some(tokens.iter().map(token_view).collect())),
        Err(DomainError::Forbidden) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
