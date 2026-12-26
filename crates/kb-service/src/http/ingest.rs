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
use kb_contract::{
    EvidenceId, IngestItem, IngestRequest, IngestResponse, IngestResult, IngestStatus,
};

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

/// Every string of the item that reaches the database. PostgreSQL text can not hold a NUL
/// character, and the database would answer with an error that is the caller's to fix, not ours.
fn has_nul(item: &IngestItem) -> bool {
    let object = &item.object;
    let own = [
        item.binding.as_str(),
        item.source.provider.as_str(),
        item.source.instance.as_str(),
        object.object_type.as_str(),
        object.native_id.as_str(),
        object.revision.as_str(),
        object.fragment.as_ref().map_or("", |f| f.as_str()),
        item.acl_version.as_str(),
        item.retention.policy.as_str(),
        item.content.as_str(),
    ];
    let derivation = item
        .derivation
        .iter()
        .flat_map(|d| [d.generator.name.as_str(), d.generator.version.as_str()]);
    let claims = item.relations.iter().flatten().flat_map(|c| {
        [
            c.from.kind.as_str(),
            c.from.id.as_str(),
            c.to.kind.as_str(),
            c.to.id.as_str(),
            c.relation_type.as_str(),
        ]
    });
    let paths = item
        .relations
        .iter()
        .flatten()
        .filter_map(|c| c.location.as_ref().map(|l| l.path.as_str()));
    own.into_iter()
        .chain(derivation)
        .chain(claims)
        .chain(paths)
        .any(|text| text.contains('\0'))
}

async fn run(state: &AppState, headers: &HeaderMap, body: Body) -> Result<Vec<u8>, ApiError> {
    let principal = principal(state, headers).await?;
    let Role::Connector { binding_id } = principal.role else {
        return Err(ApiError::Forbidden);
    };
    let bytes = read_body(headers, body, INGEST_BODY_LIMIT, state.body_read_timeout).await?;
    let request: IngestRequest = decode_request(&bytes)?;
    if request.items.iter().any(has_nul) {
        return Err(ApiError::InvalidRequest);
    }
    let outcome = write_batch(&principal.scope, &state.pool, binding_id, &request.items)
        .await
        .map_err(write_error)?;
    let results = match outcome {
        BatchOutcome::Written(results) => results,
        BatchOutcome::Conflict { index, .. } => {
            return Err(ApiError::Conflict(u32::try_from(index).ok()));
        }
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
                    WriteOutcome::Conflict => return Err(ApiError::Conflict(None)),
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
        WriteError::UnknownBinding | WriteError::BindingMismatch | WriteError::BindingRevoked => {
            ApiError::Forbidden
        }
        WriteError::Invalid(_) | WriteError::UnknownBasis => ApiError::InvalidRequest,
        WriteError::Db(_) => internal("ingest_db_error"),
    }
}
