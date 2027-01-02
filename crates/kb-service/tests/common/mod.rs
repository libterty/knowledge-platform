//! Shared setup for the database tests. Each test gets its own schema, so tests run in parallel
//! and leave nothing behind: `TestDb::finish` drops the schema.
#![allow(dead_code)] // every test file uses a different part
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod http;

use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use std::str::FromStr;

fn url(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        panic!("{name} is not set; run `make db-up` and source .env.example, or use `make db-test`")
    })
}

fn pool(url: &str, schema: &str) -> PgPool {
    let options = PgConnectOptions::from_str(url)
        .unwrap()
        .options([("search_path", schema)]);
    PgPoolOptions::new()
        .max_connections(4)
        .connect_lazy_with(options)
}

pub struct TestDb {
    pub schema: String,
    pub owner: PgPool,
    pub api: PgPool,
    pub worker: PgPool,
}

impl TestDb {
    /// A fresh schema with no tables: nothing is migrated yet.
    pub async fn empty() -> Self {
        let admin = PgPool::connect(&url("KB_OWNER_DATABASE_URL"))
            .await
            .unwrap();
        let schema: String =
            sqlx::query_scalar("SELECT 't_' || replace(gen_random_uuid()::text, '-', '')")
                .fetch_one(&admin)
                .await
                .unwrap();
        // The schema name is generated above from hex digits, so it is safe to place in DDL.
        for ddl in [
            format!("CREATE SCHEMA {schema}"),
            format!("GRANT USAGE ON SCHEMA {schema} TO kb_api, kb_worker"),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(ddl))
                .execute(&admin)
                .await
                .unwrap();
        }
        admin.close().await;
        Self {
            owner: pool(&url("KB_OWNER_DATABASE_URL"), &schema),
            api: pool(&url("KB_API_DATABASE_URL"), &schema),
            worker: pool(&url("KB_WORKER_DATABASE_URL"), &schema),
            schema,
        }
    }

    pub async fn migrated() -> Self {
        let db = Self::empty().await;
        kb_service::db::migrate(&db.owner).await.unwrap();
        db
    }

    /// Like [`Self::migrated`], with repository IDs that no other test schema is likely to use. The
    /// repository advisory lock is keyed by the ID alone, so tests in different schemas share it:
    /// a test that holds the lock on purpose would otherwise stall the repository 1 of every other.
    pub async fn migrated_with_own_repository_ids() -> Self {
        let db = Self::migrated().await;
        sqlx::query(
            "SELECT setval(pg_get_serial_sequence('repositories', 'repository_id'), \
             (1 + random() * 1e12)::bigint)",
        )
        .execute(&db.owner)
        .await
        .unwrap();
        db
    }

    /// A schema with only the migrations numbered below `version` applied, for a test of what a
    /// later migration does to data that already exists. `kb_service::db::migrate` applies the rest.
    pub async fn migrated_before(version: i64) -> Self {
        let db = Self::empty().await;
        let kept: Vec<_> = kb_service::db::MIGRATOR
            .iter()
            .filter(|m| m.version < version)
            .cloned()
            .collect();
        let migrator = sqlx::migrate::Migrator {
            migrations: std::borrow::Cow::Owned(kept),
            ..sqlx::migrate::Migrator::DEFAULT
        };
        migrator.run(&db.owner).await.unwrap();
        db
    }

    pub async fn finish(self) {
        // A test that still holds a transaction would make DROP SCHEMA wait forever. Fail instead.
        let mut conn = self.owner.acquire().await.unwrap();
        sqlx::query("SET lock_timeout = '10s'")
            .execute(&mut *conn)
            .await
            .unwrap();
        let ddl = format!("DROP SCHEMA {} CASCADE", self.schema);
        sqlx::query(sqlx::AssertSqlSafe(ddl))
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        self.owner.close().await;
        self.api.close().await;
        self.worker.close().await;
    }

    pub async fn repository(&self, tenant: &str, org: &str, instance: &str, repo: &str) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO repositories (tenant_key, org_key, provider_instance, provider_repo_id, display_name) \
             VALUES ($1, $2, $3, $4, $4) RETURNING repository_id",
        )
        .bind(tenant)
        .bind(org)
        .bind(instance)
        .bind(repo)
        .fetch_one(&self.owner)
        .await
        .unwrap()
    }

    /// A binding whose sync is not tracked (no freshness limit), so a query is not told about
    /// its sync: most tests write evidence by hand and have no cursor. The tests of sync gaps insert
    /// the binding themselves and keep the default limit. A schema migrated only before 0011 has no
    /// such column, and the binding is as it was.
    pub async fn binding(
        &self,
        repository_id: i64,
        key: &str,
        source: (&str, &str),
        max_permission_age_seconds: i32,
    ) -> i64 {
        let binding: i64 = sqlx::query_scalar(
            "INSERT INTO source_bindings (repository_id, binding_key, config_version, provider, source_instance, \
             owner, purposes, region, retention_policy, max_permission_age_seconds) \
             VALUES ($1, $2, 1, $3, $4, 'team-a', ARRAY['review'], 'region-a', 'standard', $5) RETURNING binding_id",
        )
        .bind(repository_id)
        .bind(key)
        .bind(source.0)
        .bind(source.1)
        .bind(max_permission_age_seconds)
        .fetch_one(&self.owner)
        .await
        .unwrap();
        let tracked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = current_schema() \
             AND table_name = 'source_bindings' AND column_name = 'freshness_limit_seconds')",
        )
        .fetch_one(&self.owner)
        .await
        .unwrap();
        if tracked {
            sqlx::query(
                "UPDATE source_bindings SET freshness_limit_seconds = NULL WHERE binding_id = $1",
            )
            .bind(binding)
            .execute(&self.owner)
            .await
            .unwrap();
        }
        binding
    }
}

impl TestDb {
    /// Records the ACL fields of an evidence row inserted by hand as its first `acl_checks` row, which
    /// is what ingest does. The database derives `acl_state` from it; a query only sees evidence
    /// that has one.
    pub async fn first_acl_check(&self, evidence_id: &str) {
        let done = sqlx::query(
            "INSERT INTO acl_checks (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity, \
             valid_to, expires_at) \
             SELECT evidence_id, repository_id, acl_version, acl_checked_at, sensitivity, valid_to, expires_at \
             FROM evidence WHERE evidence_id = $1",
        )
        .bind(evidence_id)
        .execute(&self.owner)
        .await
        .unwrap();
        assert_eq!(done.rows_affected(), 1);
    }
}

/// A random token and its SHA-256, as `(token, hash)`. Only the hash is ever stored.
pub async fn random_token_hash(pool: &PgPool) -> (String, Vec<u8>) {
    let token: String =
        sqlx::query_scalar("SELECT gen_random_uuid()::text || gen_random_uuid()::text")
            .fetch_one(pool)
            .await
            .unwrap();
    let hash = Sha256::digest(token.as_bytes()).to_vec();
    (token, hash)
}

/// The SQLSTATE of a database error, if the error is one.
pub fn sqlstate(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .map(|code| code.into_owned())
}

impl TestDb {
    /// A second `kb_api` pool on this schema with at most `max` connections.
    pub fn api_pool(&self, max: u32) -> PgPool {
        let options = PgConnectOptions::from_str(&url("KB_API_DATABASE_URL"))
            .unwrap()
            .options([("search_path", self.schema.as_str())]);
        PgPoolOptions::new()
            .max_connections(max)
            .connect_lazy_with(options)
    }

    /// A reader client of `repository`. Returns its token.
    pub async fn reader(
        &self,
        tenant: &str,
        repository: i64,
        purposes: &[&str],
        audiences: &[&str],
    ) -> String {
        let (token, hash) = random_token_hash(&self.owner).await;
        sqlx::query(
            "INSERT INTO api_clients (tenant_key, kind, repository_id, token_sha256, purposes, audiences) \
             VALUES ($1, 'reader', $2, $3, $4, $5)",
        )
        .bind(tenant)
        .bind(repository)
        .bind(hash)
        .bind(purposes)
        .bind(audiences)
        .execute(&self.owner)
        .await
        .unwrap();
        token
    }

    /// A connector client of `binding`. Returns its token.
    pub async fn connector(&self, tenant: &str, binding: i64) -> String {
        let (token, hash) = random_token_hash(&self.owner).await;
        sqlx::query(
            "INSERT INTO api_clients (tenant_key, kind, binding_id, token_sha256) VALUES ($1, 'connector', $2, $3)",
        )
        .bind(tenant)
        .bind(binding)
        .bind(hash)
        .execute(&self.owner)
        .await
        .unwrap();
        token
    }
}

impl TestDb {
    /// A policy client of `repository`. Returns its token.
    pub async fn policy(&self, tenant: &str, repository: i64) -> String {
        let (token, hash) = random_token_hash(&self.owner).await;
        sqlx::query(
            "INSERT INTO api_clients (tenant_key, kind, repository_id, token_sha256) \
             VALUES ($1, 'policy', $2, $3)",
        )
        .bind(tenant)
        .bind(repository)
        .bind(hash)
        .execute(&self.owner)
        .await
        .unwrap();
        token
    }

    /// An operator client of `repository`, who may ask for a rebuild. Returns its token.
    pub async fn operator(&self, tenant: &str, repository: i64) -> String {
        let (token, hash) = random_token_hash(&self.owner).await;
        sqlx::query(
            "INSERT INTO api_clients (tenant_key, kind, repository_id, token_sha256) \
             VALUES ($1, 'operator', $2, $3)",
        )
        .bind(tenant)
        .bind(repository)
        .bind(hash)
        .execute(&self.owner)
        .await
        .unwrap();
        token
    }

    /// Inserts a visible piece of evidence (`issue`, revision `1`, checked a minute ago, with a
    /// body and its first permission check) by hand, and returns its ID. `native_id` is unique per
    /// binding, which also makes the ID unique.
    pub async fn put_evidence(&self, binding: i64, native_id: &str, body: &str) -> String {
        let digest = Sha256::digest(format!("{binding}/{native_id}").as_bytes());
        let id = format!(
            "ev-{}",
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        sqlx::query(
            "INSERT INTO evidence (evidence_id, repository_id, binding_id, source_provider, \
                 source_instance, object_type, native_id, revision, locator, content_digest, body, \
                 retrieved_at, event_time, valid_from, sensitivity, acl_version, acl_checked_at, \
                 policy_epoch, retention_policy) \
             SELECT $2, b.repository_id, b.binding_id, b.provider, b.source_instance, 'issue', $3, '1', \
                 'https://tracker.example.invalid/' || $3, 'sha256:' || repeat('b', 64), $4, \
                 now() - interval '2 hours', now() - interval '3 hours', now() - interval '1 hour', 'internal', 'acl-1', \
                 now() - interval '1 minute', 0, 'standard' \
             FROM source_bindings b WHERE b.binding_id = $1",
        )
        .bind(binding)
        .bind(&id)
        .bind(native_id)
        .bind(body)
        .execute(&self.owner)
        .await
        .unwrap();
        self.first_acl_check(&id).await;
        id
    }

    /// Records `derived` as built from `basis`, as ingest does.
    pub async fn derive(&self, derived: &str, basis: &str) {
        sqlx::query(
            "INSERT INTO evidence_basis (evidence_id, basis_id, repository_id) \
             SELECT $1, $2, repository_id FROM evidence WHERE evidence_id = $1",
        )
        .bind(derived)
        .bind(basis)
        .execute(&self.owner)
        .await
        .unwrap();
    }
}
