//! `POST /v1/ingest`: a connector appends evidence under the binding it is bound to.
//!
//! The batch is atomic: one transaction, so a conflict or an error on any item writes none of
//! them. The binding, repository and tenant come from the client row, never from the body.

use super::error::internal;
use super::{ApiError, AppState, INGEST_BODY_LIMIT, decode_request, principal, read_body};
use crate::auth::Role;
use crate::db::evidence::{BatchOutcome, WriteError, WriteOutcome, write_batch};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{EvidenceId, IngestRequest, IngestResponse, IngestResult, IngestStatus};

/// The policy epoch written with new evidence until revocation exists, which is what changes it.
const POLICY_EPOCH: u64 = 0;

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

async fn run(state: &AppState, headers: &HeaderMap, body: Body) -> Result<Vec<u8>, ApiError> {
    let principal = principal(state, headers).await?;
    let Role::Connector { binding_id } = principal.role else {
        return Err(ApiError::Forbidden);
    };
    let bytes = read_body(headers, body, INGEST_BODY_LIMIT, state.body_read_timeout).await?;
    let request: IngestRequest = decode_request(&bytes)?;
    let outcome = write_batch(
        &principal.scope,
        &state.pool,
        binding_id,
        &request.items,
        POLICY_EPOCH,
    )
    .await
    .map_err(write_error)?;
    let results = match outcome {
        BatchOutcome::Written(results) => results,
        BatchOutcome::Conflict { .. } => return Err(ApiError::Conflict),
    };
    let items = results
        .into_iter()
        .map(|result| {
            Ok(IngestResult {
                evidence_id: EvidenceId::parse(&result.evidence_id)
                    .map_err(|_| internal("evidence_id_error"))?,
                status: match result.outcome {
                    WriteOutcome::Created => IngestStatus::Created,
                    WriteOutcome::Unchanged => IngestStatus::Unchanged,
                    WriteOutcome::Conflict => return Err(ApiError::Conflict),
                },
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    serde_json::to_vec(&IngestResponse {
        schema: Tag::new(),
        items,
    })
    .map_err(|_| internal("encode_error"))
}

fn write_error(error: WriteError) -> ApiError {
    match error {
        WriteError::UnknownBinding | WriteError::BindingMismatch => ApiError::Forbidden,
        WriteError::Invalid(_) => ApiError::InvalidRequest,
        WriteError::Db(_) => internal("ingest_db_error"),
    }
}
