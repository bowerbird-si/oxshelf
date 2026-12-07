use super::{
    ApiError, ApiRequest, ApiResult, Response, expand_users, input::Input, no_content, response, timestamp,
};
use axum::http::{Method, StatusCode};
use oxshelf_core::{
    DomainError,
    collaboration::{Comment, CommentChange, CommentRepo, CommentTree},
    models::Page,
    permissions::Permission,
};
use serde_json::{Value, json};

const USERS: &[&str] = &["created_by", "updated_by"];

pub(super) async fn route(req: &ApiRequest<'_>, id: Option<u32>) -> ApiResult<Response> {
    let repo = CommentRepo::new(&req.app.repo);
    let item = match (req.method.clone(), id) {
        (Method::GET, Some(id)) => {
            let (item, replies) = repo.api_read(&req.actor, id, true).await?;
            let mut data = comment(&item, true);
            expand_users(req, &mut data, USERS).await?;
            data["replies"] = json!(replies.iter().map(|item| comment(item, true)).collect::<Vec<_>>());
            return Ok(response(data));
        }
        (Method::DELETE, Some(id)) => {
            repo.change(&req.actor, id, CommentChange::Delete).await?;
            return Ok(no_content());
        }
        (Method::PUT, Some(id)) => {
            let (item, _) = repo.api_read(&req.actor, id, false).await?;
            if !req.actor.has(Permission::CommentUpdateAll)
                && !(item.author_id == Some(req.actor.id()) && req.actor.has(Permission::CommentUpdateOwn))
            {
                return Err(DomainError::Forbidden.into());
            }
            let mut input = Input::new(req);
            let html = input.string("html", 0, usize::MAX);
            let archived = input.boolean("archived");
            input.finish()?;
            if html.is_none() && archived.is_none() {
                item
            } else {
                repo.change(
                    &req.actor,
                    id,
                    CommentChange::ApiUpdate {
                        html: html.as_deref(),
                        archived,
                    },
                )
                .await
                .map_err(|error| match error {
                    DomainError::Invalid(message @ "Only top-level comments can be archived.") => ApiError {
                        status: StatusCode::BAD_REQUEST,
                        message,
                        validation: None,
                    },
                    other => super::domain_field(other, "html"),
                })?
                .into_iter()
                .next()
                .ok_or(DomainError::NotFound)?
            }
        }
        _ => {
            if !req.actor.has(Permission::CommentCreateAll) {
                return Err(DomainError::Forbidden.into());
            }
            let mut input = Input::new(req);
            input.required("page_id");
            input.required("html");
            let page = input.id("page_id", false, false);
            let html = input.string("html", 0, usize::MAX);
            let parent = input.integer("reply_to", true);
            let reference = input.string("content_ref", 0, usize::MAX);
            input.finish()?;
            repo.create(
                &req.actor,
                page.ok_or(DomainError::NotFound)?,
                html.as_deref().unwrap_or_default(),
                parent,
                reference.as_deref().unwrap_or_default(),
            )
            .await
            .map_err(|error| match error {
                DomainError::Invalid(message @ "Cannot add a comment to a draft page") => ApiError {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message,
                    validation: None,
                },
                other => super::domain_field(other, "html"),
            })?
        }
    };
    Ok(response(comment(&item, false)))
}

fn comment(row: &Comment, html: bool) -> Value {
    let mut data = json!({
        "id":row.id,"commentable_id":row.commentable_id,"commentable_type":"page",
        "local_id":row.local_id,"parent_id":row.parent_id,"content_ref":row.content_ref,"archived":row.archived,
        "created_at":timestamp(row.created_at),"updated_at":timestamp(row.updated_at),
        "created_by":row.author_id,"updated_by":row.updated_by,
    });
    if html {
        data["html"] = json!(row.safe_html);
    }
    data
}

pub(super) async fn for_page(req: &ApiRequest<'_>, page: &Page) -> ApiResult<Value> {
    use oxshelf_core::collaboration::CommentBranch;

    fn branch(node: &CommentBranch<'_>, depth: u8) -> Value {
        let mut item = comment(node.comment, true);
        item["created_by"] = match (&node.comment.author_name, &node.comment.author_slug) {
            (Some(name), Some(slug)) => json!({"id":node.comment.author_id,"name":name,"slug":slug}),
            _ => Value::Null,
        };
        // Keep serialized nesting bounded for imported or adversarial discussions.
        let children = if depth < 60 {
            node.children
                .iter()
                .map(|child| branch(child, depth + 1))
                .collect()
        } else {
            Vec::new()
        };
        json!({"depth":depth,"comment":item,"children":children})
    }

    let mut active = Vec::new();
    let mut archived = Vec::new();
    if !page.draft
        && let Some(rows) = CommentRepo::new(&req.app.repo)
            .list(&req.actor, page.entity.key.id)
            .await?
    {
        for root in &CommentTree::new(&rows).roots {
            if root.comment.archived {
                archived.push(branch(root, 0));
            } else {
                active.push(branch(root, 0));
            }
        }
    }
    Ok(json!({"active":active,"archived":archived}))
}
