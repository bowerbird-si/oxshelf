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
use serde_json::{Value, json, value::RawValue};

const USERS: &[&str] = &["created_by", "updated_by"];

pub(super) async fn route(req: &ApiRequest<'_>, id: Option<u32>) -> ApiResult<Response> {
    let repo = CommentRepo::new(&req.app.repo);
    let item = match (req.method.clone(), id) {
        (Method::GET | Method::HEAD, Some(id)) => {
            let (item, replies) = repo.api_read(&req.actor, id, true).await?;
            let mut data = comment(&item, true);
            expand_users(req, &mut data, USERS).await?;
            data["replies"] = json!(replies.iter().map(|item| comment(item, true)).collect::<Vec<_>>());
            return Ok(response(data));
        }
        (Method::DELETE, Some(id)) => {
            repo.change(&req.actor, id, CommentChange::ApiDelete).await?;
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
                    DomainError::Invalid(
                        message @ ("Only top-level comments can be archived."
                        | "Only top-level comments can be un-archived."),
                    ) => ApiError {
                        status: StatusCode::BAD_REQUEST,
                        message: message.into(),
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
            repo.api_create(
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
                    message: message.into(),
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

pub(super) async fn for_page(req: &ApiRequest<'_>, page: &Page) -> ApiResult<Box<RawValue>> {
    let rows = if page.draft {
        Vec::new()
    } else {
        // A direct share can expose the page without exposing its discussion.
        // Ancestor-hidden pages never pass the enclosing page route's lookup.
        match CommentRepo::new(&req.app.repo)
            .list(&req.actor, page.entity.key.id)
            .await
        {
            Ok(rows) => rows.unwrap_or_default(),
            Err(DomainError::NotFound) => Vec::new(),
            Err(error) => return Err(error.into()),
        }
    };
    thread_json(&rows).map_err(|_| ApiError::status(StatusCode::INTERNAL_SERVER_ERROR))
}

fn thread_json(rows: &[Comment]) -> serde_json::Result<Box<RawValue>> {
    use oxshelf_core::collaboration::CommentBranch;

    // Emit tree structure iteratively. Building a nested Value would still
    // recurse in serde_json's serializer and when dropping the Value.
    enum Frame<'a> {
        Node(&'a CommentBranch<'a>, usize),
        Comma,
        End,
    }
    let tree = CommentTree::new(rows);
    let mut out = String::from("{\"active\":[");
    for archived in [false, true] {
        if archived {
            out.push_str("],\"archived\":[");
        }
        let mut pending = Vec::new();
        for root in tree
            .roots
            .iter()
            .rev()
            .filter(|root| root.comment.archived == archived)
        {
            if !pending.is_empty() {
                pending.push(Frame::Comma);
            }
            pending.push(Frame::Node(root, 0));
        }
        while let Some(frame) = pending.pop() {
            match frame {
                Frame::Comma => out.push(','),
                Frame::End => out.push_str("]}"),
                Frame::Node(node, depth) => {
                    let mut item = comment(node.comment, true);
                    item["created_by"] = match (&node.comment.author_name, &node.comment.author_slug) {
                        (Some(name), Some(slug)) => {
                            json!({"id":node.comment.author_id,"name":name,"slug":slug})
                        }
                        _ => Value::Null,
                    };
                    out.push_str("{\"depth\":");
                    out.push_str(&depth.to_string());
                    out.push_str(",\"comment\":");
                    out.push_str(&serde_json::to_string(&item)?);
                    out.push_str(",\"children\":[");
                    pending.push(Frame::End);
                    for (index, child) in node.children.iter().enumerate().rev() {
                        pending.push(Frame::Node(child, depth + 1));
                        if index != 0 {
                            pending.push(Frame::Comma);
                        }
                    }
                }
            }
        }
    }
    out.push_str("]}");
    RawValue::from_string(out)
}
