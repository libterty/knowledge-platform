//! What the API answers when it refuses or fails.
//!
//! Every message is a fixed text chosen here. Nothing from the request, the database or a source
//! goes into one: a serde or sqlx message can repeat input, a token or a SQL fragment. The same
//! failure gives the same bytes, so two refusals that must look alike (an unknown token and a
//! missing one, a repository of another tenant and one that does not exist) cannot be told apart.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use kb_contract::ErrorCode;
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiError {
    Unauthorized,
    Forbidden,
    NotFound,
    InvalidRequest,
    UnsupportedSchemaVersion,
    /// A conflict. For an ingest request, the 0-based index of the item that conflicts.
    Conflict(Option<u32>),
    /// The `after` of an ingest request's checkpoint is not the seq the binding's cursor holds.
    /// The same `conflict` code, without an item and with a text that does not blame one.
    CheckpointMoved,
    PayloadTooLarge,
    UnsupportedAudience,
    /// The body did not arrive in time. The contract has no code for it; the body says `invalid_request`.
    RequestTimeout,
    /// The service could not get to the point of knowing who is asking, or whether they may, before
    /// the deadline: busy, not refused. The body is not an error/v1 record, and `Retry-After: 1` is set.
    Unavailable,
    /// The database was restored and its revocation ledger is not confirmed complete yet: every
    /// request is refused, whoever asks. The body is not an error/v1 record.
    Quarantined,
    /// A failure on our side. The contract has no code for it, so the body is not an error/v1 record.
    Internal,
}

impl ApiError {
    #[must_use]
    pub const fn status(self) -> StatusCode {
        match self {
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden | Self::UnsupportedAudience => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::InvalidRequest | Self::UnsupportedSchemaVersion => StatusCode::BAD_REQUEST,
            Self::Conflict(_) | Self::CheckpointMoved => StatusCode::CONFLICT,
            Self::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::RequestTimeout => StatusCode::REQUEST_TIMEOUT,
            Self::Unavailable | Self::Quarantined => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    const fn contract(self) -> Option<(ErrorCode, &'static str)> {
        Some(match self {
            Self::Unauthorized => (ErrorCode::Unauthorized, "authentication is required"),
            Self::Forbidden => (ErrorCode::Forbidden, "this client may not do that"),
            Self::NotFound => (ErrorCode::NotFound, "not found"),
            Self::InvalidRequest => (ErrorCode::InvalidRequest, "the request is not valid"),
            Self::UnsupportedSchemaVersion => (
                ErrorCode::UnsupportedSchemaVersion,
                "this schema version is not supported",
            ),
            Self::Conflict(_) => (
                ErrorCode::Conflict,
                "an item conflicts with stored evidence; nothing was written",
            ),
            Self::CheckpointMoved => (
                ErrorCode::Conflict,
                "the checkpoint moved; nothing was written",
            ),
            Self::PayloadTooLarge => (ErrorCode::PayloadTooLarge, "the request body is too large"),
            Self::UnsupportedAudience => (
                ErrorCode::UnsupportedAudience,
                "this client may not use that purpose or audience",
            ),
            Self::RequestTimeout => (
                ErrorCode::InvalidRequest,
                "the request body was not received in time",
            ),
            Self::Unavailable | Self::Quarantined | Self::Internal => return None,
        })
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = match self.contract() {
            Some((code, message)) => {
                let mut error = json!({"code": code, "message": message});
                if let (Self::Conflict(Some(item)), Some(map)) = (self, error.as_object_mut()) {
                    map.insert("item".to_owned(), json!(item));
                }
                json!({"schema": "error/v1", "error": error})
            }
            None if self == Self::Unavailable => json!({"error": "unavailable"}),
            None if self == Self::Quarantined => json!({"error": "quarantined"}),
            None => json!({"error": "internal_error"}),
        };
        let mut response = (
            self.status(),
            [(header::CONTENT_TYPE, "application/json")],
            body.to_string(),
        )
            .into_response();
        if self == Self::Unavailable {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }
}

/// Logs a database failure by code only and answers 500. The error itself is dropped: its text can
/// carry SQL, a host name or values.
pub(crate) fn internal(code: &'static str) -> ApiError {
    tracing::error!(code, status = 500, "request failed");
    ApiError::Internal
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_contract::ErrorResponse;
    use kb_contract::schema_tag::decode_str;

    const ALL: [ApiError; 14] = [
        ApiError::Unauthorized,
        ApiError::Forbidden,
        ApiError::NotFound,
        ApiError::InvalidRequest,
        ApiError::UnsupportedSchemaVersion,
        ApiError::Conflict(None),
        ApiError::Conflict(Some(3)),
        ApiError::CheckpointMoved,
        ApiError::PayloadTooLarge,
        ApiError::UnsupportedAudience,
        ApiError::RequestTimeout,
        ApiError::Unavailable,
        ApiError::Quarantined,
        ApiError::Internal,
    ];

    #[tokio::test]
    async fn every_contract_error_is_a_valid_error_record_with_its_status() {
        for error in ALL {
            let response = error.into_response();
            assert_eq!(response.status(), error.status());
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let text = String::from_utf8(bytes.to_vec()).unwrap();
            if error == ApiError::Internal {
                assert_eq!(text, r#"{"error":"internal_error"}"#);
            } else if error == ApiError::Unavailable {
                assert_eq!(text, r#"{"error":"unavailable"}"#);
            } else if error == ApiError::Quarantined {
                assert_eq!(text, r#"{"error":"quarantined"}"#);
            } else {
                assert!(decode_str::<ErrorResponse>(&text).is_ok(), "{text}");
            }
        }
    }

    #[test]
    fn the_statuses_follow_the_contract() {
        assert_eq!(ApiError::Unauthorized.status(), 401);
        assert_eq!(ApiError::Forbidden.status(), 403);
        assert_eq!(ApiError::UnsupportedAudience.status(), 403);
        assert_eq!(ApiError::NotFound.status(), 404);
        assert_eq!(ApiError::InvalidRequest.status(), 400);
        assert_eq!(ApiError::UnsupportedSchemaVersion.status(), 400);
        assert_eq!(ApiError::Conflict(None).status(), 409);
        assert_eq!(ApiError::CheckpointMoved.status(), 409);
        assert_eq!(ApiError::PayloadTooLarge.status(), 413);
        assert_eq!(ApiError::RequestTimeout.status(), 408);
        assert_eq!(ApiError::Unavailable.status(), 503);
        assert_eq!(ApiError::Quarantined.status(), 503);
        assert_eq!(ApiError::Internal.status(), 500);
    }
}
