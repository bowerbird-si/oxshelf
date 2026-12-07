//! Content, media and collaboration REST routes (reserved for M3a).

use super::{ApiRequest, ApiResult, Response};

pub(super) async fn dispatch(_request: &mut ApiRequest<'_>) -> ApiResult<Option<Response>> {
    Ok(None)
}
