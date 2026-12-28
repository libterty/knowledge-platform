#![cfg(feature = "db-tests")]
// Test code: a failed unwrap is the failure report. clippy.toml only relaxes this inside #[test] functions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::too_many_lines
)]
//! A bearer token becomes a principal: the tenant and what the client may do. Everything else is
//! "not authenticated", without saying why.

mod common;
use common::{TestDb, random_token_hash};
use kb_service::TenantScope;
use kb_service::auth::{MAX_TOKEN_BYTES, Principal, Role, authenticate};

struct World {
    db: TestDb,
    repository: i64,
    binding: i64,
    reader_token: String,
    connector_token: String,
}

async fn world() -> World {
    let db = TestDb::migrated().await;
    let repository = db
        .repository("tenant-a", "example-org", "scm.example.invalid", "repo-17")
        .await;
    let binding = db
        .binding(
            repository,
            "tracker-east",
            ("tracker", "tracker-east.example.invalid"),
            300,
        )
        .await;
    let (reader_token, hash) = random_token_hash(&db.owner).await;
    sqlx::query(
        "INSERT INTO api_clients (tenant_key, kind, repository_id, token_sha256, purposes, audiences) \
         VALUES ('tenant-a', 'reader', $1, $2, '{review,onboarding}', '{self}')",
    )
    .bind(repository)
    .bind(hash)
    .execute(&db.owner)
    .await
    .unwrap();
    let (connector_token, hash) = random_token_hash(&db.owner).await;
    sqlx::query("INSERT INTO api_clients (tenant_key, kind, binding_id, token_sha256) VALUES ('tenant-a', 'connector', $1, $2)")
        .bind(binding)
        .bind(hash)
        .execute(&db.owner)
        .await
        .unwrap();
    World {
        db,
        repository,
        binding,
        reader_token,
        connector_token,
    }
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

async fn auth(w: &World, header: Option<&str>) -> Option<Principal> {
    authenticate(&w.db.api, header).await.unwrap()
}

#[tokio::test]
async fn a_reader_token_gives_the_reader_principal_of_its_tenant() {
    let w = world().await;
    let principal = auth(&w, Some(&bearer(&w.reader_token))).await.unwrap();
    assert_eq!(principal.scope, TenantScope::for_tests("tenant-a"));
    assert_eq!(
        principal.role,
        Role::Reader {
            repository_id: w.repository,
            purposes: vec!["review".into(), "onboarding".into()],
            audiences: vec!["self".into()],
        }
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_connector_token_gives_the_connector_principal() {
    let w = world().await;
    let principal = auth(&w, Some(&bearer(&w.connector_token))).await.unwrap();
    assert_eq!(principal.scope.tenant_key(), "tenant-a");
    assert_eq!(
        principal.role,
        Role::Connector {
            binding_id: w.binding
        }
    );
    w.db.finish().await;
}

#[tokio::test]
async fn a_policy_token_gives_the_policy_principal_of_its_repository() {
    let w = world().await;
    let token = w.db.policy("tenant-a", w.repository).await;
    let principal = auth(&w, Some(&bearer(&token))).await.unwrap();
    assert_eq!(principal.scope, TenantScope::for_tests("tenant-a"));
    assert_eq!(
        principal.role,
        Role::Policy {
            repository_id: w.repository
        }
    );
    w.db.finish().await;
}

#[tokio::test]
async fn an_operator_token_gives_the_operator_principal_of_its_repository() {
    let w = world().await;
    let token = w.db.operator("tenant-a", w.repository).await;
    let principal = auth(&w, Some(&bearer(&token))).await.unwrap();
    assert_eq!(principal.scope, TenantScope::for_tests("tenant-a"));
    assert_eq!(
        principal.role,
        Role::Operator {
            repository_id: w.repository
        }
    );
    w.db.finish().await;
}

#[tokio::test]
async fn the_scheme_is_case_insensitive() {
    let w = world().await;
    let header = format!("bearer {}", w.reader_token);
    assert!(auth(&w, Some(&header)).await.is_some());
    w.db.finish().await;
}

#[tokio::test]
async fn anything_else_is_not_authenticated() {
    let w = world().await;
    let (other_token, _) = random_token_hash(&w.db.owner).await;
    let too_long = bearer(&"a".repeat(MAX_TOKEN_BYTES + 1));
    let cases = [
        None,
        Some(String::new()),
        Some("Bearer".to_owned()),
        Some("Bearer ".to_owned()),
        Some(bearer(&other_token)),
        Some(w.reader_token.clone()),
        Some(format!("Basic {}", w.reader_token)),
        Some(format!("Bearer  {}", w.reader_token)),
        Some(format!("Bearer {} extra", w.reader_token)),
        Some(bearer(&w.reader_token.to_uppercase())),
        Some(too_long),
    ];
    for header in &cases {
        assert!(auth(&w, header.as_deref()).await.is_none(), "{header:?}");
    }
    w.db.finish().await;
}

#[tokio::test]
async fn a_token_over_the_limit_never_reaches_the_database() {
    let w = world().await;
    w.db.api.close().await;
    // The pool is closed: a query would be an error. No query is the only way to get Ok(None).
    let header = bearer(&"a".repeat(MAX_TOKEN_BYTES + 1));
    assert!(
        authenticate(&w.db.api, Some(&header))
            .await
            .unwrap()
            .is_none()
    );
    let valid = authenticate(&w.db.api, Some(&bearer(&w.reader_token))).await;
    assert!(valid.is_err());
    w.db.finish().await;
}

#[tokio::test]
async fn an_error_never_contains_the_token() {
    let w = world().await;
    w.db.api.close().await;
    let error = authenticate(&w.db.api, Some(&bearer(&w.reader_token)))
        .await
        .unwrap_err();
    assert!(!format!("{error} {error:?}").contains(&w.reader_token));
    w.db.finish().await;
}

#[tokio::test]
async fn a_client_whose_target_is_in_another_tenant_is_not_authenticated() {
    let w = world().await;
    let (token, hash) = random_token_hash(&w.db.owner).await;
    // A client of tenant-b pointed at tenant-a's repository: a mistake in the data, never a grant.
    sqlx::query("INSERT INTO api_clients (tenant_key, kind, repository_id, token_sha256) VALUES ('tenant-b', 'reader', $1, $2)")
        .bind(w.repository)
        .bind(hash)
        .execute(&w.db.owner)
        .await
        .unwrap();
    assert!(auth(&w, Some(&bearer(&token))).await.is_none());
    let (token, hash) = random_token_hash(&w.db.owner).await;
    sqlx::query("INSERT INTO api_clients (tenant_key, kind, binding_id, token_sha256) VALUES ('tenant-b', 'connector', $1, $2)")
        .bind(w.binding)
        .bind(hash)
        .execute(&w.db.owner)
        .await
        .unwrap();
    assert!(auth(&w, Some(&bearer(&token))).await.is_none());
    // A policy client of tenant-b pointed at tenant-a's repository can not revoke there either.
    let token = w.db.policy("tenant-b", w.repository).await;
    assert!(auth(&w, Some(&bearer(&token))).await.is_none());
    // Nor can an operator of tenant-b ask for a rebuild there.
    let token = w.db.operator("tenant-b", w.repository).await;
    assert!(auth(&w, Some(&bearer(&token))).await.is_none());
    w.db.finish().await;
}
