//! Route slots for M2. A module returns `None` if it does not own the path,
//! or `Some` (including method/permission errors) if it does. The shared web
//! middleware has already verified CSRF, applied any form override and loaded
//! the actor. Each handler still enforces the permissions for its operation.
//! Unclaimed routes continue to the M1 admin/wiki dispatchers.

mod attachments;
pub(super) mod collaboration;
mod editors;
mod media;
mod references;
mod search;
mod sorting;

use super::{Response, Result, WebRequest};

pub(super) async fn dispatch(req: &mut WebRequest<'_>, path: &[&str]) -> Option<Result<Response>> {
    if let Some(result) = search::dispatch(req, path).await {
        return Some(result);
    }
    if let Some(result) = references::dispatch(req, path).await {
        return Some(result);
    }
    if let Some(result) = collaboration::dispatch(req, path).await {
        return Some(result);
    }
    if let Some(result) = sorting::dispatch(req, path).await {
        return Some(result);
    }
    if let Some(result) = media::dispatch(req, path).await {
        return Some(result);
    }
    if let Some(result) = attachments::dispatch(req, path).await {
        return Some(result);
    }
    editors::dispatch(req, path).await
}
