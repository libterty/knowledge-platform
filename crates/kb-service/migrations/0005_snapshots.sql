-- Snapshots: a numbered generation of a repository's relation graph, built from the claims that
-- were stored up to a cutoff. Runs as kb_owner. Forward only. Migrations 0001 to 0004 are not edited.
--
-- The pieces:
--   snapshots         one row per generation of a repository: building, then ready; an operator
--                     fences and later purges it. A reader pins a ready generation.
--   outbox            gains the `build_snapshot` job, which names a generation instead of evidence.
--   relations         the rows of a generation. Their identity becomes a hash, so an edge with a
--                     long end is no longer limited by a btree entry, and a location may be absent.
--   claim_sets        gains the time a set was recorded, so a snapshot takes the set that was newest
--                     at its cutoff.
--   api_clients       gains the `operator` kind, the only one that may ask for a rebuild.
--
-- Known limits, kept on purpose: a snapshot reads `evidence.recorded_at` and `claim_sets.recorded_at`,
-- which are the transaction's start (cut to the second) and not its commit. A long ingest that
-- commits after a snapshot was requested may or may not be in it, depending on when the build reads.

-- ---- generations ----

-- The number of snapshots of the repository so far. Only the trigger on `snapshots` changes it.
ALTER TABLE repositories ADD COLUMN last_generation bigint NOT NULL DEFAULT 0 CHECK (last_generation >= 0);
-- A repository that already has relations continues after their highest generation, so a build never
-- writes beside rows it did not make.
UPDATE repositories r SET last_generation = g.highest
FROM (SELECT repository_id, max(generation) AS highest FROM relations GROUP BY repository_id) g
WHERE g.repository_id = r.repository_id;

CREATE TABLE snapshots (
    repository_id     bigint NOT NULL REFERENCES repositories,
    -- Filled by the trigger below, whatever the insert says.
    generation        bigint NOT NULL CHECK (generation >= 1),
    git_sha           text NOT NULL CHECK (git_sha ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    state             text NOT NULL DEFAULT 'building'
                      CHECK (state IN ('building', 'ready', 'fenced', 'purged')),
    index_version     text NOT NULL DEFAULT 'pg-simple-v1' CHECK (index_version <> ''),
    -- The binding the operator named. Recorded only: the build covers the whole repository.
    requested_binding text CHECK (requested_binding <> ''),
    -- What the snapshot is built from: evidence and claim sets recorded at or before this time.
    cutoff_at         timestamptz NOT NULL DEFAULT date_trunc('second', now()),
    created_at        timestamptz NOT NULL DEFAULT date_trunc('second', now()),
    -- Set by the trigger when the worker makes the snapshot ready.
    published_at      timestamptz,
    PRIMARY KEY (repository_id, generation),
    -- A building snapshot has no publication time and a ready one has. A fenced or purged one has
    -- it when it was published, and has none when it was fenced while still building.
    CHECK ((state <> 'building' OR published_at IS NULL) AND (state <> 'ready' OR published_at IS NOT NULL))
);

-- The functions are created from a DO block because the schema is only known when the migration
-- runs (see 0001). Names are qualified and the search_path is pinned.
DO $migration$
BEGIN
    -- Takes the next generation of the repository for the new snapshot. Two snapshots of one
    -- repository wait for each other on the repository row, so the numbers are distinct, follow the
    -- commit order and leave no gap (a rollback gives the number back). It runs with its owner's
    -- rights: kb_api cannot update `repositories`.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.snapshots_take_generation() RETURNS trigger
        LANGUAGE plpgsql SECURITY DEFINER SET search_path = %1$I, pg_temp AS $body$
        BEGIN
            UPDATE %1$I.repositories SET last_generation = last_generation + 1
                WHERE repository_id = NEW.repository_id
                RETURNING last_generation INTO NEW.generation;
            RETURN NEW;
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.snapshots_take_generation() FROM PUBLIC', current_schema());
    EXECUTE format(
        'CREATE TRIGGER snapshots_take_generation BEFORE INSERT ON %I.snapshots '
        'FOR EACH ROW EXECUTE FUNCTION %I.snapshots_take_generation()',
        current_schema(), current_schema());

    -- The counter only changes by one, and only from inside the trigger above (trigger depth 2:
    -- this trigger fired by the UPDATE that one runs). A direct UPDATE, by any role, can not move it.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.repositories_keep_generation() RETURNS trigger
        LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $body$
        BEGIN
            IF NEW.last_generation IS DISTINCT FROM OLD.last_generation
               AND (NEW.last_generation <> OLD.last_generation + 1 OR pg_trigger_depth() < 2) THEN
                RAISE EXCEPTION 'the generation counter changes only with a new snapshot, by one'
                    USING ERRCODE = 'insufficient_privilege';
            END IF;
            RETURN NEW;
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.repositories_keep_generation() FROM PUBLIC', current_schema());
    EXECUTE format(
        'CREATE TRIGGER repositories_keep_generation BEFORE UPDATE ON %I.repositories '
        'FOR EACH ROW EXECUTE FUNCTION %I.repositories_keep_generation()',
        current_schema(), current_schema());

    -- The life of a snapshot: building, ready (published by the worker that built it), fenced and
    -- purged (by the owner, an operator at the database). Nothing goes back. A building snapshot
    -- can also be fenced by the owner: a build that fails for good never becomes ready, and fencing
    -- it is how an operator clears it. What a snapshot is built from never changes, and the
    -- publication time is the database's. The state is judged by the roles the one who changes it
    -- belongs to (current_user: the function does not run with its owner's rights), not by its
    -- name, so a login that is a member of kb_worker publishes and one that is a member of kb_owner
    -- fences and purges.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.snapshots_keep_lifecycle() RETURNS trigger
        LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $body$
        BEGIN
            IF NEW.repository_id IS DISTINCT FROM OLD.repository_id
               OR NEW.generation IS DISTINCT FROM OLD.generation
               OR NEW.git_sha IS DISTINCT FROM OLD.git_sha
               OR NEW.index_version IS DISTINCT FROM OLD.index_version
               OR NEW.requested_binding IS DISTINCT FROM OLD.requested_binding
               OR NEW.cutoff_at IS DISTINCT FROM OLD.cutoff_at
               OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
                RAISE EXCEPTION 'what a snapshot is built from can not change'
                    USING ERRCODE = 'insufficient_privilege';
            END IF;
            IF NEW.state = OLD.state THEN
                IF NEW.published_at IS DISTINCT FROM OLD.published_at THEN
                    RAISE EXCEPTION 'the publication time of a snapshot can not change'
                        USING ERRCODE = 'insufficient_privilege';
                END IF;
                RETURN NEW;
            END IF;
            IF OLD.state = 'building' AND NEW.state = 'ready' AND pg_has_role(current_user, 'kb_worker', 'MEMBER') THEN
                NEW.published_at := date_trunc('second', now());
                RETURN NEW;
            END IF;
            IF ((OLD.state IN ('building', 'ready') AND NEW.state = 'fenced')
                OR (OLD.state = 'fenced' AND NEW.state = 'purged'))
               AND pg_has_role(current_user, 'kb_owner', 'MEMBER')
               AND NOT pg_has_role(current_user, 'kb_worker', 'MEMBER')
               AND NEW.published_at IS NOT DISTINCT FROM OLD.published_at THEN
                RETURN NEW;
            END IF;
            RAISE EXCEPTION 'this change of the state of a snapshot is not allowed'
                USING ERRCODE = 'insufficient_privilege';
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.snapshots_keep_lifecycle() FROM PUBLIC', current_schema());
    EXECUTE format(
        'CREATE TRIGGER snapshots_keep_lifecycle BEFORE UPDATE ON %I.snapshots '
        'FOR EACH ROW EXECUTE FUNCTION %I.snapshots_keep_lifecycle()',
        current_schema(), current_schema());

    -- A snapshot is never deleted: a fenced or purged one is the record that it was there.
    EXECUTE format(
        'CREATE TRIGGER keep_append_only BEFORE DELETE ON %I.snapshots '
        'FOR EACH ROW EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
    EXECUTE format(
        'CREATE TRIGGER keep_append_only_truncate BEFORE TRUNCATE ON %I.snapshots '
        'FOR EACH STATEMENT EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
END
$migration$;

-- kb_api asks for a snapshot (the rebuild endpoint) and reads them. It chooses the repository, the
-- revision and the binding it names, nothing else: not the generation, the state, the cutoff or the
-- times. kb_worker reads them and publishes the ones it built.
GRANT SELECT ON snapshots TO kb_api, kb_worker;
GRANT INSERT (repository_id, git_sha, requested_binding) ON snapshots TO kb_api;
GRANT UPDATE (state, published_at) ON snapshots TO kb_worker;

-- ---- claim sets ----

-- When a set was stored, cut to the second like every time here. Existing sets get the time of this
-- migration. kb_api's INSERT grant (0004) lists its columns and leaves this one out.
ALTER TABLE claim_sets ADD COLUMN recorded_at timestamptz NOT NULL DEFAULT date_trunc('second', now());

-- ---- the build job ----

-- A `build_snapshot` job names the generation it builds and no evidence; every other kind names
-- evidence and no generation. A generation has one build job.
ALTER TABLE outbox
    ALTER COLUMN evidence_id DROP NOT NULL,
    ADD COLUMN generation bigint CHECK (generation >= 1),
    ADD CONSTRAINT outbox_job_target_check CHECK (
        (kind = 'build_snapshot' AND generation IS NOT NULL AND evidence_id IS NULL)
        OR (kind <> 'build_snapshot' AND generation IS NULL AND evidence_id IS NOT NULL)),
    ADD CONSTRAINT outbox_snapshot_fkey FOREIGN KEY (repository_id, generation)
        REFERENCES snapshots (repository_id, generation);
CREATE UNIQUE INDEX outbox_build_snapshot_key ON outbox (repository_id, generation)
    WHERE kind = 'build_snapshot';
GRANT INSERT (generation) ON outbox TO kb_api;

-- ---- relations ----

-- The identity of an edge is a hash of its columns, so a unique key does not index long text (a
-- btree entry is limited to a third of a page, and an end of an edge is text a connector sends).
-- Each column is written as a presence byte, an 8-byte length and its bytes, so that ("ab", "c")
-- and ("a", "bc") differ, and so do an absent value and an empty one.
-- `decode(.., 'escape')` turns text into its bytes and, unlike convert_to, is IMMUTABLE, which a
-- generated column needs. Doubling the backslashes makes the escape format take the text literally.
-- The function reads nothing but its argument.
CREATE FUNCTION relation_identity_part(value text) RETURNS bytea
    LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, pg_temp
    AS $$
        SELECT CASE WHEN value IS NULL THEN '\x00'::bytea
            ELSE '\x01'::bytea || int8send(octet_length(value)::bigint)
                 || decode(replace(value, E'\\', E'\\\\'), 'escape') END
    $$;
REVOKE ALL ON FUNCTION relation_identity_part(text) FROM PUBLIC;
-- The role that inserts relations evaluates the generated column.
GRANT EXECUTE ON FUNCTION relation_identity_part(text) TO kb_worker;

ALTER TABLE relations
    DROP CONSTRAINT relations_identity_key,
    -- A claim about a non-code object may have no place in a file, as in `relation_candidates`.
    ALTER COLUMN path DROP NOT NULL,
    ALTER COLUMN line_start DROP NOT NULL,
    ALTER COLUMN line_end DROP NOT NULL,
    ALTER COLUMN revision DROP NOT NULL,
    ADD CONSTRAINT relations_location_all_or_none CHECK (
        (path IS NULL) = (line_start IS NULL) AND (path IS NULL) = (line_end IS NULL)
        AND (path IS NULL) = (revision IS NULL));
ALTER TABLE relations ADD COLUMN identity_sha256 bytea GENERATED ALWAYS AS (sha256(
        relation_identity_part(from_kind) || relation_identity_part(from_id)
        || relation_identity_part(to_kind) || relation_identity_part(to_id)
        || relation_identity_part(rel_type) || relation_identity_part(path)
        || relation_identity_part(line_start::text) || relation_identity_part(line_end::text)
        || relation_identity_part(revision) || relation_identity_part(evidence_id)
    )) STORED;
-- The same edge written twice in a generation is one row.
ALTER TABLE relations ADD CONSTRAINT relations_identity_key
    UNIQUE (repository_id, generation, identity_sha256);

-- The two lookup indexes of 0001 hold the ends of an edge, which are text a connector sends: an end
-- longer than a btree entry (about 8 kB) fails the insert with SQLSTATE 54000. They index a 64-bit
-- hash of the kind and the id instead, and a lookup states the hash and the equality (see
-- `db::relations`), so a hash collision only costs a row that is read and dropped.
DROP INDEX relations_from_idx, relations_to_idx;
CREATE INDEX relations_from_idx ON relations
    (repository_id, generation, hashtextextended(from_kind, hashtextextended(from_id, 0)));
CREATE INDEX relations_to_idx ON relations
    (repository_id, generation, hashtextextended(to_kind, hashtextextended(to_id, 0)));
-- A purge and the end of a build look relations up by the evidence they cite.
CREATE INDEX relations_evidence_idx ON relations (evidence_id);

-- ---- operators ----

-- An operator client asks for a rebuild. Like a reader or a policy client it is bound to one repository.
ALTER TABLE api_clients
    DROP CONSTRAINT api_clients_kind_check,
    DROP CONSTRAINT api_clients_check;
ALTER TABLE api_clients
    ADD CONSTRAINT api_clients_kind_check CHECK (kind IN ('connector', 'reader', 'policy', 'operator')),
    ADD CONSTRAINT api_clients_check CHECK (
        (kind = 'connector' AND binding_id IS NOT NULL)
        OR (kind IN ('reader', 'policy', 'operator') AND repository_id IS NOT NULL)
    );
