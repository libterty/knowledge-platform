//! Who is calling. A bearer token becomes a [`Principal`]: the tenant and what the client may do.
//!
//! The tenant comes from the client row that matches the token, never from the request. Only the
//! SHA-256 of a token is stored. The lookup hashes the presented token and asks the database for
//! the row with that hash, an equality search on a value the caller cannot predict, so there is no
//! token comparison here to time. A token that is missing, malformed, too long or unknown gives
//! the same `None`: the caller learns nothing about why. Tokens are never logged and never put in
//! an error.
//!
//! A client whose repository or binding belongs to another tenant than its own `tenant_key` is a
//! mistake in the data. It is not authenticated: a grant that crosses tenants is never honoured.

use crate::TenantScope;
use sha2::{Digest, Sha256};
use sqlx::PgExecutor;

/// A longer token is refused without a query: no token this service issues is that long.
pub const MAX_TOKEN_BYTES: usize = 512;

/// What a client may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// Writes evidence under one binding.
    Connector { binding_id: i64 },
    /// Reads one repository, for the listed purposes and audiences. An empty list allows none.
    Reader {
        repository_id: i64,
        purposes: Vec<String>,
        audiences: Vec<String>,
    },
    /// Revokes bindings and objects of one repository. Reads nothing and writes no evidence.
    Policy { repository_id: i64 },
    /// Asks for a rebuild of one repository's snapshot. Reads nothing and writes no evidence.
    Operator { repository_id: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub scope: TenantScope,
    pub role: Role,
}

/// The token of an `Authorization: Bearer <token>` header. The scheme is case-insensitive. A token
/// is 1 to [`MAX_TOKEN_BYTES`] bytes with no whitespace or control characters.
#[must_use]
pub fn bearer_token(header: &str) -> Option<&str> {
    let (scheme, token) = header.split_once(' ')?;
    let valid = scheme.eq_ignore_ascii_case("bearer")
        && (1..=MAX_TOKEN_BYTES).contains(&token.len())
        && !token.chars().any(|c| c.is_whitespace() || c.is_control());
    valid.then_some(token)
}

#[derive(sqlx::FromRow)]
struct ClientRow {
    tenant_key: String,
    kind: String,
    repository_id: Option<i64>,
    binding_id: Option<i64>,
    purposes: Vec<String>,
    audiences: Vec<String>,
}

const CLIENT_SQL: &str = "SELECT c.tenant_key, c.kind, c.repository_id, c.binding_id, c.purposes, c.audiences \
     FROM api_clients c WHERE c.token_sha256 = $1 AND ( \
        (c.kind IN ('reader', 'policy', 'operator') AND EXISTS (SELECT 1 FROM repositories r \
            WHERE r.repository_id = c.repository_id AND r.tenant_key = c.tenant_key)) \
        OR (c.kind = 'connector' AND EXISTS (SELECT 1 FROM source_bindings b \
            JOIN repositories r ON r.repository_id = b.repository_id \
            WHERE b.binding_id = c.binding_id AND r.tenant_key = c.tenant_key)))";

fn principal_of(row: ClientRow) -> Option<Principal> {
    let role = match (row.kind.as_str(), row.binding_id, row.repository_id) {
        ("connector", Some(binding_id), _) => Role::Connector { binding_id },
        ("reader", _, Some(repository_id)) => Role::Reader {
            repository_id,
            purposes: row.purposes,
            audiences: row.audiences,
        },
        ("policy", _, Some(repository_id)) => Role::Policy { repository_id },
        ("operator", _, Some(repository_id)) => Role::Operator { repository_id },
        _ => return None,
    };
    Some(Principal {
        scope: TenantScope::new(row.tenant_key),
        role,
    })
}

/// The principal behind an `Authorization` header, or `None` for anything that is not a known token.
///
/// # Errors
/// Fails when the database refuses the query. The error does not contain the token: only its hash
/// is sent.
pub async fn authenticate<'e, E: PgExecutor<'e>>(
    executor: E,
    authorization: Option<&str>,
) -> Result<Option<Principal>, sqlx::Error> {
    let Some(token) = authorization.and_then(bearer_token) else {
        return Ok(None);
    };
    let hash = Sha256::digest(token.as_bytes()).to_vec();
    let row: Option<ClientRow> = sqlx::query_as(CLIENT_SQL)
        .bind(hash)
        .fetch_optional(executor)
        .await?;
    Ok(row.and_then(principal_of))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_well_formed_bearer_header_has_a_token() {
        assert_eq!(bearer_token("Bearer abc"), Some("abc"));
        assert_eq!(bearer_token("BEARER abc"), Some("abc"));
        let longest = "a".repeat(MAX_TOKEN_BYTES);
        assert_eq!(
            bearer_token(&format!("Bearer {longest}")),
            Some(longest.as_str())
        );
        for bad in [
            "",
            "Bearer",
            "Bearer ",
            "abc",
            "Basic abc",
            "Bearer  abc",
            "Bearer a b",
            "Bearer a\tb",
            "Bearer a\u{0}b",
            "Bearer \u{3000}",
            &format!("Bearer {}x", "a".repeat(MAX_TOKEN_BYTES)),
        ] {
            assert_eq!(bearer_token(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_client_row_that_does_not_fit_its_kind_has_no_principal() {
        let row = |kind: &str, repository_id, binding_id| ClientRow {
            tenant_key: "tenant-a".into(),
            kind: kind.into(),
            repository_id,
            binding_id,
            purposes: vec![],
            audiences: vec![],
        };
        assert!(principal_of(row("reader", None, Some(1))).is_none());
        assert!(principal_of(row("connector", Some(1), None)).is_none());
        assert!(principal_of(row("admin", Some(1), Some(1))).is_none());
        assert!(principal_of(row("reader", Some(1), None)).is_some());
        assert!(principal_of(row("policy", None, Some(1))).is_none());
        assert_eq!(
            principal_of(row("policy", Some(1), None)).map(|p| p.role),
            Some(Role::Policy { repository_id: 1 })
        );
        assert!(principal_of(row("operator", None, Some(1))).is_none());
        assert_eq!(
            principal_of(row("operator", Some(1), None)).map(|p| p.role),
            Some(Role::Operator { repository_id: 1 })
        );
    }
}
