-- Revocation: withdraw access to a binding or to one object, and to everything derived from it.
-- Runs as kb_owner. Forward only.
--
-- The pieces:
--   revocations       an append-only ledger. Each row takes the next policy epoch of its repository.
--   revoked_evidence  the one filter every read uses: evidence in this table is never returned,
--                     whatever the time window, so a replay with `as_of` hides it too.
--   evidence_basis    the lineage, from derivation.basis: which evidence was built from which.
--   purge_evidence    deletes what a revoked piece of evidence left behind (body, search entry,
--                     relations). Only kb_worker runs it, and only on revoked evidence.
--
-- Known limit: a revocation lives in this database. Restoring an older backup brings back the
-- revoked evidence together with its content and drops the ledger entries made since. A deployment
-- must keep the ledger out of that restore (or replay it); see the operations notes of Phase 4.

-- A policy client revokes. Like a reader it is bound to one repository.
ALTER TABLE api_clients
    DROP CONSTRAINT api_clients_kind_check,
    DROP CONSTRAINT api_clients_check;
ALTER TABLE api_clients
    ADD CONSTRAINT api_clients_kind_check CHECK (kind IN ('connector', 'reader', 'policy')),
    ADD CONSTRAINT api_clients_check CHECK (
        (kind = 'connector' AND binding_id IS NOT NULL)
        OR (kind IN ('reader', 'policy') AND repository_id IS NOT NULL)
    );

-- The number of revocations of the repository so far. A query reads it twice and drops its answer
-- when it moved. Only the trigger on `revocations` changes it.
ALTER TABLE repositories ADD COLUMN policy_epoch bigint NOT NULL DEFAULT 0 CHECK (policy_epoch >= 0);

-- Never updated or deleted. The reason is data written by a person: it is stored as is, never
-- logged and never returned.
CREATE TABLE revocations (
    revocation_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    repository_id bigint NOT NULL REFERENCES repositories,
    binding_id    bigint NOT NULL,
    target        text NOT NULL CHECK (target IN ('binding', 'object')),
    -- Set for an object revocation, absent for a binding revocation. An object revocation covers
    -- every revision of the object in the binding, also the ones written later; `revision` is the
    -- one the caller named and has no effect. Without a fragment it covers every fragment of the
    -- object and the object itself (fragment NULL); with one it covers only that fragment.
    object_type   text,
    native_id     text,
    revision      text,
    fragment      text,
    reason        text NOT NULL CHECK (reason <> ''),
    -- When the caller says access ended. Recorded only: a revocation takes effect when it is stored.
    effective_at  timestamptz NOT NULL,
    recorded_at   timestamptz NOT NULL DEFAULT date_trunc('second', now()),
    -- Filled by the trigger below.
    policy_epoch  bigint NOT NULL CHECK (policy_epoch >= 1),
    CHECK (
        (target = 'binding' AND object_type IS NULL AND native_id IS NULL AND revision IS NULL
            AND fragment IS NULL)
        OR (target = 'object' AND object_type IS NOT NULL AND object_type <> ''
            AND native_id IS NOT NULL AND native_id <> '' AND revision IS NOT NULL AND revision <> ''
            AND (fragment IS NULL OR fragment <> ''))
    ),
    UNIQUE (repository_id, policy_epoch),
    -- Lets revoked_evidence point at a revocation and its repository together.
    UNIQUE (revocation_id, repository_id),
    FOREIGN KEY (binding_id, repository_id) REFERENCES source_bindings (binding_id, repository_id)
);
CREATE INDEX revocations_binding_idx ON revocations (binding_id, target);

-- Evidence that must never be returned. One row per piece of evidence, and the revocation that
-- caused it, of the same repository.
CREATE TABLE revoked_evidence (
    evidence_id   text PRIMARY KEY,
    repository_id bigint NOT NULL,
    revocation_id bigint NOT NULL,
    FOREIGN KEY (evidence_id, repository_id) REFERENCES evidence (evidence_id, repository_id),
    FOREIGN KEY (revocation_id, repository_id) REFERENCES revocations (revocation_id, repository_id)
);

-- Which evidence was built from which. Both ends are in the same repository, and ingest accepts
-- only a basis of the connector's own binding. A piece of evidence
-- is written after everything in its basis, so the edges point back in time and cannot form a cycle.
CREATE TABLE evidence_basis (
    evidence_id   text NOT NULL,
    basis_id      text NOT NULL,
    repository_id bigint NOT NULL,
    PRIMARY KEY (evidence_id, basis_id),
    CHECK (evidence_id <> basis_id),
    FOREIGN KEY (evidence_id, repository_id) REFERENCES evidence (evidence_id, repository_id),
    FOREIGN KEY (basis_id, repository_id) REFERENCES evidence (evidence_id, repository_id)
);
-- The lineage walks from a basis to what was built from it.
CREATE INDEX evidence_basis_basis_idx ON evidence_basis (basis_id);

-- Evidence written before this migration has its lineage only in `derivation`. Copy it into
-- evidence_basis, so a revocation reaches it. A basis that can not be followed (unknown, in another
-- repository, or the evidence itself) would leave descendants outside every revocation, so the
-- migration stops instead and the operator fixes the data first. So does a basis in another binding
-- of the same repository: ingest accepts only a basis of the connector's own binding, and history
-- is held to the same rule instead of being let through because it is older. The message holds a
-- count only: no ID and no content.
DO $backfill$
DECLARE
    unusable bigint;
BEGIN
    SELECT count(*) INTO unusable FROM (
        SELECT e.evidence_id FROM evidence e
        WHERE e.derivation IS NOT NULL AND jsonb_typeof(e.derivation -> 'basis') IS DISTINCT FROM 'array'
        UNION ALL
        SELECT e.evidence_id FROM evidence e,
            LATERAL jsonb_array_elements_text(e.derivation -> 'basis') AS b(basis_id)
        WHERE jsonb_typeof(e.derivation -> 'basis') = 'array'
          AND (b.basis_id = e.evidence_id OR NOT EXISTS (
                SELECT 1 FROM evidence p
                WHERE p.evidence_id = b.basis_id AND p.repository_id = e.repository_id
                  AND p.binding_id = e.binding_id))
    ) bad;
    IF unusable > 0 THEN
        RAISE EXCEPTION 'migration 0003: % existing evidence derivation entries name a basis that is unknown, in another repository or binding, or the evidence itself; fix the data before migrating', unusable;
    END IF;
    INSERT INTO evidence_basis (evidence_id, basis_id, repository_id)
    SELECT DISTINCT e.evidence_id, b.basis_id, e.repository_id FROM evidence e,
        LATERAL jsonb_array_elements_text(e.derivation -> 'basis') AS b(basis_id)
    WHERE jsonb_typeof(e.derivation -> 'basis') = 'array';
END
$backfill$;

-- The functions are created from a DO block because the schema is only known when the migration
-- runs (see 0001). Names are qualified and the search_path is pinned.
DO $migration$
DECLARE
    tbl text;
BEGIN
    -- Takes the next epoch of the repository for the new revocation. Two revocations of one
    -- repository wait for each other on the repository row, so their epochs differ and follow the
    -- order they commit in. It runs with its owner's rights: kb_api cannot update `repositories`.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.revocations_take_epoch() RETURNS trigger
        LANGUAGE plpgsql SECURITY DEFINER SET search_path = %1$I, pg_temp AS $body$
        BEGIN
            UPDATE %1$I.repositories SET policy_epoch = policy_epoch + 1
                WHERE repository_id = NEW.repository_id
                RETURNING policy_epoch INTO NEW.policy_epoch;
            RETURN NEW;
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.revocations_take_epoch() FROM PUBLIC', current_schema());
    EXECUTE format(
        'CREATE TRIGGER revocations_take_epoch BEFORE INSERT ON %I.revocations '
        'FOR EACH ROW EXECUTE FUNCTION %I.revocations_take_epoch()',
        current_schema(), current_schema());

    -- The ledger, the list of revoked evidence and the lineage are append-only. The application
    -- roles have no privilege to change them; this stops the owner too, which holds every
    -- privilege, from doing it by accident or in a hurry: undoing a revocation, or cutting a
    -- descendant out of its lineage, would bring revoked content back.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.keep_append_only() RETURNS trigger
        LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $body$
        BEGIN
            RAISE EXCEPTION 'this table is append-only' USING ERRCODE = 'insufficient_privilege';
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.keep_append_only() FROM PUBLIC', current_schema());
    FOREACH tbl IN ARRAY ARRAY['revocations', 'revoked_evidence', 'evidence_basis'] LOOP
        EXECUTE format(
            'CREATE TRIGGER keep_append_only BEFORE UPDATE OR DELETE ON %I.%I '
            'FOR EACH ROW EXECUTE FUNCTION %I.keep_append_only()',
            current_schema(), tbl, current_schema());
        EXECUTE format(
            'CREATE TRIGGER keep_append_only_truncate BEFORE TRUNCATE ON %I.%I '
            'FOR EACH STATEMENT EXECUTE FUNCTION %I.keep_append_only()',
            current_schema(), tbl, current_schema());
    END LOOP;

    -- The epoch of a repository only changes by one, and only from inside the trigger on
    -- `revocations` (trigger depth 2: this trigger fired by the UPDATE that one runs). A direct
    -- UPDATE, by any role, can not move it, so an epoch that a query has seen is never seen again
    -- with other contents.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.repositories_keep_epoch() RETURNS trigger
        LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $body$
        BEGIN
            IF NEW.policy_epoch IS DISTINCT FROM OLD.policy_epoch
               AND (NEW.policy_epoch <> OLD.policy_epoch + 1 OR pg_trigger_depth() < 2) THEN
                RAISE EXCEPTION 'the policy epoch changes only by a revocation, by one'
                    USING ERRCODE = 'insufficient_privilege';
            END IF;
            RETURN NEW;
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.repositories_keep_epoch() FROM PUBLIC', current_schema());
    EXECUTE format(
        'CREATE TRIGGER repositories_keep_epoch BEFORE UPDATE ON %I.repositories '
        'FOR EACH ROW EXECUTE FUNCTION %I.repositories_keep_epoch()',
        current_schema(), current_schema());

    -- Deletes what a revoked piece of evidence left behind: the search entry, the relations that
    -- cite it, and its body. The evidence row stays, because the ledger and the lineage point at
    -- it. It acts only on evidence in revoked_evidence and answers false for anything else, so
    -- calling it with another ID changes nothing. It runs with its owner's rights: kb_worker can
    -- neither update evidence nor delete from the other tables.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.purge_evidence(p_evidence_id text) RETURNS boolean
        LANGUAGE plpgsql SECURITY DEFINER SET search_path = %1$I, pg_temp AS $body$
        BEGIN
            IF NOT EXISTS (SELECT 1 FROM %1$I.revoked_evidence WHERE evidence_id = p_evidence_id) THEN
                RETURN false;
            END IF;
            DELETE FROM %1$I.evidence_search WHERE evidence_id = p_evidence_id;
            DELETE FROM %1$I.relations WHERE evidence_id = p_evidence_id;
            UPDATE %1$I.evidence SET body = NULL WHERE evidence_id = p_evidence_id AND body IS NOT NULL;
            RETURN true;
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.purge_evidence(text) FROM PUBLIC', current_schema());
    EXECUTE format('GRANT EXECUTE ON FUNCTION %I.purge_evidence(text) TO kb_worker', current_schema());
END
$migration$;

-- kb_api appends revocations, lineage and revoked evidence, and reads them. It cannot choose an
-- epoch, an ID or a time, change what it wrote, or read the reason of a revocation: nothing it does
-- needs it. kb_worker only reads revoked_evidence, to skip indexing what is revoked.
GRANT SELECT (revocation_id, repository_id, binding_id, target, object_type, native_id, revision,
        fragment, effective_at, recorded_at, policy_epoch)
    ON revocations TO kb_api;
GRANT INSERT (repository_id, binding_id, target, object_type, native_id, revision, fragment, reason,
        effective_at)
    ON revocations TO kb_api;
GRANT SELECT, INSERT (evidence_id, repository_id, revocation_id) ON revoked_evidence TO kb_api;
GRANT SELECT, INSERT (evidence_id, basis_id, repository_id) ON evidence_basis TO kb_api;
GRANT SELECT ON revoked_evidence TO kb_worker;
