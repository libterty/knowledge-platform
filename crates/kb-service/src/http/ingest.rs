//! `POST /v1/ingest`: a connector appends evidence under the binding it is bound to.
//!
//! The batch is atomic: one transaction, so a conflict or an error on any item writes none of
//! them. The binding, repository and tenant come from the client row, never from the body.

use super::error::internal;
use super::{ApiError, AppState, INGEST_BODY_LIMIT, decode_request, principal, read_body};
use crate::auth::Role;
use crate::db::evidence::{
    BatchOutcome, WriteError, WriteOutcome, WriteResult, write_batch_with_deletes,
};
use crate::db::sync::{Checkpoint, Cursor};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::schema_tag::Tag;
use kb_contract::{
    DeleteResult, DeleteStatus, EvidenceId, IngestCheckpoint, IngestDelete, IngestItem,
    IngestRequest, IngestResponse, IngestResult, IngestStatus,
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

/// Every string of the delete that reaches the database.
fn delete_has_nul(delete: &IngestDelete) -> bool {
    let object = &delete.object;
    [
        delete.binding.as_str(),
        delete.source.provider.as_str(),
        delete.source.instance.as_str(),
        object.object_type.as_str(),
        object.native_id.as_str(),
        object.fragment.as_ref().map_or("", |f| f.as_str()),
    ]
    .into_iter()
    .any(|text| text.contains('\0'))
}

/// The position is the one string of a checkpoint that reaches the database.
fn checkpoint_has_nul(checkpoint: &IngestCheckpoint) -> bool {
    checkpoint
        .advance_to
        .as_ref()
        .is_some_and(|position| position.as_str().contains('\0'))
}

async fn run(state: &AppState, headers: &HeaderMap, body: Body) -> Result<Vec<u8>, ApiError> {
    let principal = principal(state, headers).await?;
    let Role::Connector { binding_id } = principal.role else {
        return Err(ApiError::Forbidden);
    };
    let bytes = read_body(headers, body, INGEST_BODY_LIMIT, state.body_read_timeout).await?;
    let request: IngestRequest = decode_request(&bytes)?;
    let deletes = request.deletes.as_deref().unwrap_or_default();
    if request.items.iter().any(has_nul)
        || deletes.iter().any(delete_has_nul)
        || request.checkpoint.as_ref().is_some_and(checkpoint_has_nul)
    {
        return Err(ApiError::InvalidRequest);
    }
    let checkpoint = request.checkpoint.as_ref().map(|c| Checkpoint {
        after: c.after,
        advance_to: c.advance_to.as_ref().map(|p| p.as_str().to_owned()),
    });
    let outcome = write_batch_with_deletes(
        &principal.scope,
        &state.pool,
        binding_id,
        &request.items,
        deletes,
        checkpoint.as_ref(),
    )
    .await
    .map_err(write_error)?;
    let (results, delete_results, cursor) = match outcome {
        BatchOutcome::Written {
            results,
            deletes,
            cursor,
        } => (results, deletes, cursor),
        BatchOutcome::Conflict { index, .. } => {
            return Err(ApiError::Conflict(u32::try_from(index).ok()));
        }
        BatchOutcome::CheckpointMoved => return Err(ApiError::CheckpointMoved),
    };
    encode(
        results,
        request.deletes.is_some().then_some(delete_results),
        cursor,
    )
}

/// The answer: one result per item, one per delete and the cursor exactly when the request
/// carried deletes and a checkpoint (a connector stops when the field it sent is missing).
fn encode(
    results: Vec<WriteResult>,
    deletes: Option<Vec<DeleteStatus>>,
    cursor: Option<Cursor>,
) -> Result<Vec<u8>, ApiError> {
    let checkpoint = cursor
        .map(|cursor| {
            Ok::<_, ApiError>(kb_contract::Cursor {
                seq: cursor.seq,
                position: super::checkpoint::position_of(&cursor)?,
            })
        })
        .transpose()?;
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
        deletes: deletes.map(|all| {
            all.into_iter()
                .map(|status| DeleteResult { status })
                .collect()
        }),
        checkpoint,
    })
    .map_err(|_| internal("encode_error"))
}

fn write_error(error: WriteError) -> ApiError {
    match error {
        WriteError::UnknownBinding | WriteError::BindingMismatch | WriteError::BindingRevoked => {
            ApiError::Forbidden
        }
        WriteError::Invalid(_) | WriteError::UnknownBasis => ApiError::InvalidRequest,
        // The database ended this batch to break a lock cycle with another one, or refused it for
        // a serialization conflict. Nothing was written; the same batch can be sent again.
        WriteError::Db(ref e) if is_retryable(e) => {
            tracing::warn!(code = "ingest_retryable", status = 503, "request failed");
            ApiError::Unavailable
        }
        WriteError::Db(_) => internal("ingest_db_error"),
    }
}

/// SQLSTATE 40P01 (deadlock detected) and 40001 (serialization failure): the transaction was
/// rolled back whole and is safe to retry.
fn is_retryable(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|code| code == "40P01" || code == "40001")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    #[derive(Debug)]
    struct Coded(&'static str);

    impl std::fmt::Display for Coded {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("coded")
        }
    }

    impl std::error::Error for Coded {}

    impl sqlx::error::DatabaseError for Coded {
        fn message(&self) -> &str {
            "coded"
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.0))
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    fn db(code: &'static str) -> WriteError {
        WriteError::Db(sqlx::Error::Database(Box::new(Coded(code))))
    }

    #[test]
    fn a_deadlock_or_serialization_failure_is_a_retryable_503() {
        assert_eq!(write_error(db("40P01")), ApiError::Unavailable);
        assert_eq!(write_error(db("40001")), ApiError::Unavailable);
    }

    #[test]
    fn any_other_database_error_is_still_a_500() {
        assert_eq!(write_error(db("23505")), ApiError::Internal);
        assert_eq!(
            write_error(WriteError::Db(sqlx::Error::PoolTimedOut)),
            ApiError::Internal
        );
    }
}
