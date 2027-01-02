//! `POST /v1/revoke`: a policy client withdraws access to a binding or to one object of its
//! repository, and to everything derived from it.
//!
//! The repository comes from the client row, never from the body: the binding key is looked up in
//! that repository only, so a key of another repository or tenant is "not found", the same answer
//! as a key that does not exist. The reason is text a person wrote. It is stored and never logged,
//! returned or put in an error.

use super::error::internal;
use super::{ApiError, AppState, decode_request, principal, read_body};
use crate::auth::Role;
use crate::db::revoke::{RevokeError, revoke};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{RevokeRequest, RevokeResponse, RevokeTarget};

/// The largest revoke body. A revocation names a binding, at most one object and a reason.
const REVOKE_BODY_LIMIT: usize = 64 * 1024;

pub(super) async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match run(&state, &headers, body).await {
        Ok(response) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            response,
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

/// PostgreSQL text can not hold a NUL character, and the database would answer with an error that
/// is ours to explain: it is the caller's text that is wrong.
fn has_nul(request: &RevokeRequest) -> bool {
    let object = request.object.as_ref();
    let fragment = object.and_then(|o| o.fragment.as_ref().map(|f| f.as_str()));
    [
        Some(request.binding.as_str()),
        Some(request.reason.as_str()),
        object.map(|o| o.object_type.as_str()),
        object.map(|o| o.native_id.as_str()),
        object.map(|o| o.revision.as_str()),
        fragment,
    ]
    .into_iter()
    .flatten()
    .any(|text| text.contains('\0'))
}

async fn run(state: &AppState, headers: &HeaderMap, body: Body) -> Result<Vec<u8>, ApiError> {
    let principal = principal(state, headers).await?;
    let Role::Policy { repository_id } = principal.role else {
        return Err(ApiError::Forbidden);
    };
    let bytes = read_body(headers, body, REVOKE_BODY_LIMIT, state.body_read_timeout).await?;
    let request: RevokeRequest = decode_request(&bytes)?;
    if has_nul(&request) {
        return Err(ApiError::InvalidRequest);
    }
    let done = revoke(&principal.scope, &state.pool, repository_id, &request)
        .await
        .map_err(|error| match error {
            RevokeError::UnknownBinding => ApiError::NotFound,
            RevokeError::EffectiveAtInFuture => ApiError::InvalidRequest,
            RevokeError::Db(_) | RevokeError::EpochMoved => internal("revoke_db_error"),
        })?;
    // Ids and counts only: the reason and the names in the request are not logged.
    tracing::info!(
        repository_id,
        target = match request.target {
            RevokeTarget::Binding => "binding",
            RevokeTarget::Object => "object",
        },
        policy_epoch = done.policy_epoch,
        evidence = done.evidence,
        "revoked"
    );
    serde_json::to_vec(&RevokeResponse {
        schema: Tag::new(),
        policy_epoch: done.policy_epoch,
    })
    .map_err(|_| internal("encode_error"))
}
