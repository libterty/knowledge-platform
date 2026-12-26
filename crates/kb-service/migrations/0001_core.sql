-- Core schema: repositories, bindings, API clients, evidence, outbox, search index and relations.
-- Runs as kb_owner (see scripts/db/init-roles.sql). Forward only: there is no down migration.
-- Claims, snapshots and policies have no table yet.
--
-- Isolation: every row belongs to a repository, and a repository belongs to one tenant. Queries
-- reach tenant_key through repositories. Never read a table here without that condition.

CREATE TABLE repositories (
    repository_id     bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_key        text NOT NULL CHECK (tenant_key <> ''),
    org_key           text NOT NULL CHECK (org_key <> ''),
    provider_instance text NOT NULL CHECK (provider_instance <> ''),
    provider_repo_id  text NOT NULL CHECK (provider_repo_id <> ''),
    display_name      text NOT NULL,
    created_at        timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_key, org_key, provider_instance, provider_repo_id)
);

CREATE TABLE source_bindings (
    binding_id                 bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    repository_id              bigint NOT NULL REFERENCES repositories,
    binding_key                text NOT NULL CHECK (binding_key <> ''),
    config_version             integer NOT NULL CHECK (config_version > 0),
    -- provider and source_instance are part of every evidence ID of this binding.
    provider                   text NOT NULL CHECK (provider <> ''),
    source_instance            text NOT NULL CHECK (source_instance <> ''),
    owner                      text NOT NULL,
    purpose                    text NOT NULL,
    region                     text NOT NULL,
    retention_policy           text NOT NULL,
    max_permission_age_seconds integer NOT NULL CHECK (max_permission_age_seconds > 0),
    UNIQUE (repository_id, binding_key),
    -- Lets evidence point at a binding and its repository together, so the two cannot disagree.
    UNIQUE (binding_id, repository_id)
);

CREATE TABLE api_clients (
    client_id     bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_key    text NOT NULL CHECK (tenant_key <> ''),
    kind          text NOT NULL CHECK (kind IN ('connector', 'reader')),
    repository_id bigint REFERENCES repositories,
    binding_id    bigint REFERENCES source_bindings,
    -- Only the SHA-256 of the token is stored.
    token_sha256  bytea NOT NULL UNIQUE CHECK (length(token_sha256) = 32),
    CHECK (
        (kind = 'connector' AND binding_id IS NOT NULL)
        OR (kind = 'reader' AND repository_id IS NOT NULL)
    )
);

CREATE TABLE evidence (
    evidence_id      text PRIMARY KEY CHECK (evidence_id ~ '^ev-[0-9a-f]{64}$'),
    repository_id    bigint NOT NULL,
    binding_id       bigint NOT NULL,
    object_type      text NOT NULL CHECK (object_type <> ''),
    native_id        text NOT NULL CHECK (native_id <> ''),
    revision         text NOT NULL CHECK (revision <> ''),
    fragment         text NOT NULL DEFAULT '',
    locator          text NOT NULL,
    content_digest   text NOT NULL CHECK (content_digest ~ '^sha256:[0-9a-f]{64}$'),
    body             text,
    retrieved_at     timestamptz NOT NULL,
    event_time       timestamptz,
    recorded_at      timestamptz NOT NULL DEFAULT now(),
    valid_from       timestamptz NOT NULL,
    valid_to         timestamptz CHECK (valid_to IS NULL OR valid_to >= valid_from),
    sensitivity      text NOT NULL CHECK (sensitivity <> ''),
    acl_version      text NOT NULL,
    acl_checked_at   timestamptz NOT NULL,
    policy_epoch     bigint NOT NULL CHECK (policy_epoch >= 0),
    retention_policy text NOT NULL,
    expires_at       timestamptz,
    derivation       jsonb,
    UNIQUE (binding_id, object_type, native_id, revision, fragment),
    FOREIGN KEY (binding_id, repository_id) REFERENCES source_bindings (binding_id, repository_id)
);
CREATE INDEX evidence_object_idx ON evidence (repository_id, object_type, native_id);

CREATE TABLE outbox (
    outbox_id       bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    repository_id   bigint NOT NULL REFERENCES repositories,
    kind            text NOT NULL CHECK (kind <> ''),
    evidence_id     text NOT NULL REFERENCES evidence,
    state           text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'done', 'failed')),
    attempts        integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    available_at    timestamptz NOT NULL DEFAULT now(),
    -- A short code, never text from a source: this column ends up in logs and dashboards.
    last_error_code text CHECK (last_error_code ~ '^[a-z0-9_]{1,64}$'),
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (kind, evidence_id)
);
CREATE INDEX outbox_pending_idx ON outbox (available_at, outbox_id) WHERE state = 'pending';

CREATE TABLE evidence_search (
    evidence_id   text PRIMARY KEY REFERENCES evidence,
    repository_id bigint NOT NULL REFERENCES repositories,
    tsv           tsvector NOT NULL,
    indexed_at    timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX evidence_search_tsv_idx ON evidence_search USING gin (tsv);
CREATE INDEX evidence_search_repository_idx ON evidence_search (repository_id);

CREATE TABLE relations (
    relation_pk   bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    repository_id bigint NOT NULL REFERENCES repositories,
    generation    bigint NOT NULL CHECK (generation >= 0),
    from_kind     text NOT NULL,
    from_id       text NOT NULL,
    to_kind       text NOT NULL,
    to_id         text NOT NULL,
    rel_type      text NOT NULL,
    path          text NOT NULL,
    line_start    integer NOT NULL CHECK (line_start >= 1),
    line_end      integer NOT NULL,
    revision      text NOT NULL,
    resolution    text NOT NULL CHECK (resolution IN ('resolved', 'inferred', 'unknown')),
    confidence    double precision NOT NULL CHECK (confidence BETWEEN 0 AND 1),
    evidence_id   text NOT NULL REFERENCES evidence,
    CHECK (line_end >= line_start)
);
CREATE INDEX relations_from_idx ON relations (repository_id, generation, from_kind, from_id);
CREATE INDEX relations_to_idx ON relations (repository_id, generation, to_kind, to_id);

-- Least privilege. Nothing is granted to PUBLIC.
--
-- kb_api reads, appends evidence and queues outbox rows. It cannot change or delete evidence,
-- write the search index, or touch an outbox row after it is queued.
GRANT SELECT ON repositories, source_bindings, api_clients, evidence, evidence_search, relations
    TO kb_api;
GRANT INSERT ON evidence, outbox TO kb_api;

-- kb_worker processes the outbox and derives the search index and relations. It cannot read
-- api_clients (token hashes) or write evidence. It reads repositories only to check the tenant
-- before it writes.
GRANT SELECT ON repositories, evidence, outbox, evidence_search, relations TO kb_worker;
GRANT UPDATE (state, attempts, available_at, last_error_code, updated_at) ON outbox TO kb_worker;
GRANT INSERT, UPDATE ON evidence_search, relations TO kb_worker;
