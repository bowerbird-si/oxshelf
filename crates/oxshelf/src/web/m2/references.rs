use super::{Response, Result, WebRequest};

pub(super) async fn dispatch(_req: &mut WebRequest<'_>, _path: &[&str]) -> Option<Result<Response>> {
    None
}
