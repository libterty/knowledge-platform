-- Core schema: repositories, bindings, API clients, evidence, permission checks, outbox, search index
-- and relations.
-- Runs as kb_owner (see scripts/db/init-roles.sql). Forward only: there is no down migration.
-- Claims, snapshots and policies have no table yet.
--
-- Isolation: every row belongs to a repository, and a repository belongs to one tenant. Queries
-- reach tenant_key through repositories. Never read a table here without that condition.
--
-- PostgreSQL 15 stopped letting every role create objects in `public`. Older versions did, so do
-- not rely on the default.
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
-- Only the owner of `public` can revoke. On PostgreSQL 14 and older, or when a superuser owns the
-- schema, the statement above is a WARNING and changes nothing. Fail here instead of leaving the
-- application roles able to create objects.
DO $$
BEGIN
    IF has_schema_privilege('kb_api', 'public', 'CREATE')
       OR has_schema_privilege('kb_worker', 'public', 'CREATE') THEN
        RAISE EXCEPTION 'kb_api or kb_worker can still create objects in schema public: a superuser must run REVOKE CREATE ON SCHEMA public FROM PUBLIC and GRANT CREATE ON SCHEMA public TO kb_owner in this database first (scripts/db/init-roles.sql does both)';
    END IF;
END
$$;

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

-- Evidence is insert-only: a row is never changed. What a later permission check says goes in
-- acl_checks. The sensitivity, acl_version, acl_checked_at, valid_to and expires_at here are the
-- first check; a query reads the checks, not these columns.
CREATE TABLE evidence (
    evidence_id      text PRIMARY KEY CHECK (evidence_id ~ '^ev-[0-9a-f]{64}$'),
    repository_id    bigint NOT NULL,
    binding_id       bigint NOT NULL,
    -- The source of the binding when the row was written. They are part of evidence_id, and a
    -- binding may later point at another source, so the row keeps its own copy.
    source_provider  text NOT NULL CHECK (source_provider <> ''),
    source_instance  text NOT NULL CHECK (source_instance <> ''),
    object_type      text NOT NULL CHECK (object_type <> ''),
    native_id        text NOT NULL CHECK (native_id <> ''),
    revision         text NOT NULL CHECK (revision <> ''),
    fragment         text NOT NULL DEFAULT '',
    locator          text NOT NULL,
    content_digest   text NOT NULL CHECK (content_digest ~ '^sha256:[0-9a-f]{64}$'),
    body             text,
    retrieved_at     timestamptz NOT NULL,
    event_time       timestamptz,
    -- The database clock cut to the second, like every time in the contract. A query that asks
    -- "as of" a whole second then finds a row written during that second. The application clock
    -- is not used: two servers would disagree.
    recorded_at      timestamptz NOT NULL DEFAULT date_trunc('second', now()),
    valid_from       timestamptz NOT NULL,
    valid_to         timestamptz CHECK (valid_to IS NULL OR valid_to >= valid_from),
    sensitivity      text NOT NULL CHECK (sensitivity <> ''),
    acl_version      text NOT NULL,
    acl_checked_at   timestamptz NOT NULL,
    policy_epoch     bigint NOT NULL CHECK (policy_epoch >= 0),
    retention_policy text NOT NULL,
    expires_at       timestamptz,
    derivation       jsonb,
    -- The same key as the inputs of evidence_id: one row per identity.
    UNIQUE (binding_id, source_provider, source_instance, object_type, native_id, revision, fragment),
    -- Lets the tables below point at evidence and its repository together.
    UNIQUE (evidence_id, repository_id),
    FOREIGN KEY (binding_id, repository_id) REFERENCES source_bindings (binding_id, repository_id)
);
CREATE INDEX evidence_object_idx ON evidence (repository_id, object_type, native_id);

-- Every permission check of a piece of evidence, newest last. Append-only: kb_api can insert and
-- read, never update or delete.
--
-- The permission in effect is the fold of all checks of a piece of evidence (see acl_state, which
-- keeps it). The permission age is judged by the latest check (by acl_checked_at, then
-- acl_check_id). A check can only tighten what a reader sees. The sensitivity in effect is the
-- strictest one ever recorded, and valid_to and expires_at in effect are the earliest ever
-- recorded. A check that loosens them is stored and moves acl_checked_at, but the looser value has
-- no effect.
-- acl_checked_at is never after the database clock: a write dated up to 60 seconds ahead is stored as
-- dated now, because a reader treats a check dated after its own time as stale.
CREATE TABLE acl_checks (
    acl_check_id   bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    evidence_id    text NOT NULL,
    repository_id  bigint NOT NULL,
    acl_version    text NOT NULL,
    acl_checked_at timestamptz NOT NULL,
    sensitivity    text NOT NULL CHECK (sensitivity <> ''),
    valid_to       timestamptz,
    expires_at     timestamptz,
    recorded_at    timestamptz NOT NULL DEFAULT date_trunc('second', now()),
    FOREIGN KEY (evidence_id, repository_id) REFERENCES evidence (evidence_id, repository_id)
);
CREATE INDEX acl_checks_evidence_idx ON acl_checks (evidence_id);

-- The permission in effect, one row per piece of evidence, so a query reads one row and not the
-- whole history. It is derived, and only the database writes it: a trigger on acl_checks (below)
-- folds each new check in, in the same statement and transaction as the insert. No application
-- role can write this table. The result equals the fold over acl_checks:
--   acl_checked_at  the greatest ever recorded;
--   acl_version     the version of the latest check (by acl_checked_at, a later insert wins a tie);
--   sensitivity     the strictest ever recorded. The rank is public 0, internal 1, confidential 2 and
--                   anything else 3, `unknown` and `restricted` included. When two levels of rank 3
--                   meet, the smaller text is kept (restricted before unknown), which is what
--                   ordering all checks by rank and then by text gives;
--   valid_to, expires_at  the earliest ever recorded, NULL only if every check had NULL.
-- Evidence with no row here is not visible to a reader.
CREATE TABLE acl_state (
    evidence_id    text PRIMARY KEY,
    repository_id  bigint NOT NULL,
    acl_version    text NOT NULL,
    acl_checked_at timestamptz NOT NULL,
    sensitivity    text NOT NULL CHECK (sensitivity <> ''),
    valid_to       timestamptz,
    expires_at     timestamptz,
    FOREIGN KEY (evidence_id, repository_id) REFERENCES evidence (evidence_id, repository_id)
);

-- The trigger function runs as its owner (kb_owner, who runs this migration), so kb_api needs no
-- write access to acl_state. It is created from a DO block because the schema is only known when
-- the migration runs: `public` in a deployment, a test schema in the tests. Names are qualified
-- and the search_path is pinned, so a caller cannot redirect it to other objects. The upsert can
-- only tighten: the time and the version follow the latest check (a later insert wins a tie), the
-- sensitivity is the stricter one (the smaller text when the rank is equal), and valid_to and
-- expires_at the earlier one (LEAST skips NULL).
DO $migration$
BEGIN
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.acl_checks_fold_into_state() RETURNS trigger
        LANGUAGE plpgsql SECURITY DEFINER SET search_path = %1$I, pg_temp AS $body$
        BEGIN
            INSERT INTO %1$I.acl_state AS s (evidence_id, repository_id, acl_version, acl_checked_at,
                    sensitivity, valid_to, expires_at)
            VALUES (NEW.evidence_id, NEW.repository_id, NEW.acl_version, NEW.acl_checked_at,
                    NEW.sensitivity, NEW.valid_to, NEW.expires_at)
            ON CONFLICT (evidence_id) DO UPDATE SET
                acl_version = CASE WHEN EXCLUDED.acl_checked_at >= s.acl_checked_at
                                   THEN EXCLUDED.acl_version ELSE s.acl_version END,
                acl_checked_at = GREATEST(s.acl_checked_at, EXCLUDED.acl_checked_at),
                sensitivity = CASE
                    WHEN (CASE EXCLUDED.sensitivity WHEN 'public' THEN 0 WHEN 'internal' THEN 1
                               WHEN 'confidential' THEN 2 ELSE 3 END)
                       > (CASE s.sensitivity WHEN 'public' THEN 0 WHEN 'internal' THEN 1
                               WHEN 'confidential' THEN 2 ELSE 3 END)
                        THEN EXCLUDED.sensitivity
                    WHEN (CASE EXCLUDED.sensitivity WHEN 'public' THEN 0 WHEN 'internal' THEN 1
                               WHEN 'confidential' THEN 2 ELSE 3 END)
                       = (CASE s.sensitivity WHEN 'public' THEN 0 WHEN 'internal' THEN 1
                               WHEN 'confidential' THEN 2 ELSE 3 END)
                        THEN LEAST(s.sensitivity, EXCLUDED.sensitivity)
                    ELSE s.sensitivity END,
                valid_to = LEAST(s.valid_to, EXCLUDED.valid_to),
                expires_at = LEAST(s.expires_at, EXCLUDED.expires_at);
            RETURN NULL;
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.acl_checks_fold_into_state() FROM PUBLIC', current_schema());
    EXECUTE format(
        'CREATE TRIGGER acl_checks_fold_into_state AFTER INSERT ON %I.acl_checks '
        'FOR EACH ROW EXECUTE FUNCTION %I.acl_checks_fold_into_state()',
        current_schema(), current_schema());
END
$migration$;

CREATE TABLE outbox (
    outbox_id       bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    repository_id   bigint NOT NULL,
    kind            text NOT NULL CHECK (kind <> ''),
    evidence_id     text NOT NULL,
    state           text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'done', 'failed')),
    attempts        integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    available_at    timestamptz NOT NULL DEFAULT now(),
    -- A short code, never text from a source: this column ends up in logs and dashboards.
    last_error_code text CHECK (last_error_code ~ '^[a-z0-9_]{1,64}$'),
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (kind, evidence_id),
    FOREIGN KEY (evidence_id, repository_id) REFERENCES evidence (evidence_id, repository_id)
);
CREATE INDEX outbox_pending_idx ON outbox (available_at, outbox_id) WHERE state = 'pending';

CREATE TABLE evidence_search (
    evidence_id   text PRIMARY KEY,
    repository_id bigint NOT NULL,
    tsv           tsvector NOT NULL,
    indexed_at    timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (evidence_id, repository_id) REFERENCES evidence (evidence_id, repository_id)
);
CREATE INDEX evidence_search_tsv_idx ON evidence_search USING gin (tsv);
CREATE INDEX evidence_search_repository_idx ON evidence_search (repository_id);

CREATE TABLE relations (
    relation_pk   bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    repository_id bigint NOT NULL,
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
    evidence_id   text NOT NULL,
    CHECK (line_end >= line_start),
    -- The same edge written twice is one row (insert_relation reads the existing one back).
    CONSTRAINT relations_identity_key UNIQUE (
        repository_id, generation, from_kind, from_id, to_kind, to_id, rel_type,
        path, line_start, line_end, revision, evidence_id
    ),
    FOREIGN KEY (evidence_id, repository_id) REFERENCES evidence (evidence_id, repository_id)
);
CREATE INDEX relations_from_idx ON relations (repository_id, generation, from_kind, from_id);
CREATE INDEX relations_to_idx ON relations (repository_id, generation, to_kind, to_id);

-- Least privilege. Nothing is granted to PUBLIC. Where a column is set by the database or by the
-- other role, it is left out of the INSERT grant, so a caller cannot choose its value.
--
-- kb_api reads, appends evidence and permission checks, and queues outbox rows. It reads the
-- permission state but cannot write it: the trigger on acl_checks does. It cannot change or delete
-- evidence or checks, write the search index or relations, or choose a recorded_at, an outbox
-- state or an ID.
GRANT SELECT ON repositories, source_bindings, api_clients, evidence, acl_checks, acl_state,
    evidence_search, relations TO kb_api;
GRANT INSERT (evidence_id, repository_id, binding_id, source_provider, source_instance, object_type,
        native_id, revision, fragment, locator, content_digest, body, retrieved_at, event_time,
        valid_from, valid_to, sensitivity, acl_version, acl_checked_at, policy_epoch,
        retention_policy, expires_at, derivation)
    ON evidence TO kb_api;
GRANT INSERT (evidence_id, repository_id, acl_version, acl_checked_at, sensitivity, valid_to, expires_at)
    ON acl_checks TO kb_api;
GRANT INSERT (repository_id, kind, evidence_id) ON outbox TO kb_api;

-- kb_worker processes the outbox and derives the search index and relations. It cannot read
-- api_clients (token hashes), acl_checks or acl_state, or write evidence. It reads repositories only to check
-- the tenant before it writes. A relation is written once and never changed; an index entry is
-- rebuilt in place, and only its content may change, never which evidence or repository it is for.
GRANT SELECT ON repositories, evidence, outbox, evidence_search, relations TO kb_worker;
GRANT UPDATE (state, attempts, available_at, last_error_code, updated_at) ON outbox TO kb_worker;
GRANT INSERT ON evidence_search, relations TO kb_worker;
GRANT UPDATE (tsv, indexed_at) ON evidence_search TO kb_worker;
