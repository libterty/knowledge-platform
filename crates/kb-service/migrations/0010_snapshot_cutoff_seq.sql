-- The exact end of a generation and the cursors it was made with (issue #6). Runs as kb_owner.
-- Forward only. Migrations 0001 to 0009 are not edited.
--
-- Until now a generation took the evidence and claim sets with `recorded_at <= cutoff_at`. Both
-- times are the start of a transaction cut to the second (0001, 0005), so a batch that committed
-- after the rebuild was asked for could be in the generation (same second, or a long ingest that
-- started before and committed after), and a batch that was in the generation could not be tied to
-- the cursor the generation reports. This migration replaces the time by a position in the order of
-- writes:
--
--   ingest_seq        on `evidence` and `claim_sets`: the next value of the sequence of the same
--                     name, taken by the insert itself. Every writer takes the repository's shared
--                     advisory lock before its first insert (db/evidence.rs), so a row's number is
--                     taken while the lock is held and the row commits before the lock is released.
--   cutoff_seq        on `snapshots`: the next value of the same sequence, taken by the insert of
--                     the snapshot while the rebuild holds the repository's exclusive lock
--                     (db/snapshots.rs, `create_building`). The exclusive lock waits for every
--                     writer in flight and holds later ones back, so every row of the repository
--                     with a number below it is committed and every row written later has a number
--                     above it. A generation holds the rows with `ingest_seq <= cutoff_seq`.
--   snapshot_sources  the cursor of each binding of the repository at that moment, read under the
--                     same lock, so the cursors and the rows agree exactly.
--
-- `recorded_at` stays, for display and for the bitemporal `as_of` of a query.
--
-- Existing rows keep what they had: each distinct `recorded_at` second of the two tables gets the
-- next number in time order, so rows of one second share a number, and an existing snapshot gets the
-- number of the last second at or before its `cutoff_at`. `ingest_seq <= cutoff_seq` then holds for
-- exactly the rows that `recorded_at <= cutoff_at` held for. The rewrite touches every row of both
-- tables once. Existing generations have no `snapshot_sources`: the cursors were not recorded.
--
-- Rollback note: an older kb-api does not fill `ingest_seq` itself, but the column default does,
-- so it keeps working; it reads the cutoff by time and does not take the lock, so a generation it
-- asks for has neither the exact end nor its sources.

CREATE SEQUENCE ingest_seq AS bigint;

-- ---- the numbers of existing rows ----

ALTER TABLE evidence ADD COLUMN ingest_seq bigint;
ALTER TABLE claim_sets ADD COLUMN ingest_seq bigint;
ALTER TABLE snapshots ADD COLUMN cutoff_seq bigint;

-- `claim_sets` refuses UPDATE for every role (0004), so the trigger is off for the rewrite only.
ALTER TABLE claim_sets DISABLE TRIGGER keep_append_only;

WITH seconds AS (
    SELECT recorded_at, dense_rank() OVER (ORDER BY recorded_at) AS n
    FROM (SELECT recorded_at FROM evidence UNION SELECT recorded_at FROM claim_sets) t
)
UPDATE evidence e SET ingest_seq = seconds.n FROM seconds WHERE seconds.recorded_at = e.recorded_at;

WITH seconds AS (
    SELECT recorded_at, dense_rank() OVER (ORDER BY recorded_at) AS n
    FROM (SELECT recorded_at FROM evidence UNION SELECT recorded_at FROM claim_sets) t
)
UPDATE claim_sets c SET ingest_seq = seconds.n FROM seconds WHERE seconds.recorded_at = c.recorded_at;

ALTER TABLE claim_sets ENABLE TRIGGER keep_append_only;

-- The number of the last second at or before the cutoff; 0 when nothing was recorded by then. That
-- number is the count of distinct seconds up to the cutoff, so one ordered pass over the seconds and
-- the cutoffs together gives every snapshot its number: a second sorts before a cutoff of the same
-- time, and the running count of seconds is read at each cutoff. No ranking is repeated per snapshot,
-- and no temporary table is needed (kb_owner has no TEMPORARY right, scripts/db/init-roles.sql).
WITH marks AS (
    SELECT t, is_cutoff, repository_id, generation,
           count(*) FILTER (WHERE NOT is_cutoff)
               OVER (ORDER BY t, is_cutoff ROWS UNBOUNDED PRECEDING) AS n
    FROM (
        SELECT recorded_at AS t, false AS is_cutoff, NULL::bigint AS repository_id,
               NULL::bigint AS generation
        FROM (SELECT recorded_at FROM evidence UNION SELECT recorded_at FROM claim_sets) distinct_seconds
        UNION ALL
        SELECT cutoff_at, true, repository_id, generation FROM snapshots
    ) all_marks
)
UPDATE snapshots s SET cutoff_seq = marks.n
FROM marks
WHERE marks.is_cutoff AND marks.repository_id = s.repository_id AND marks.generation = s.generation;

-- New rows continue after the highest number given above.
SELECT setval('ingest_seq', 1 + greatest(
    (SELECT coalesce(max(ingest_seq), 0) FROM evidence),
    (SELECT coalesce(max(ingest_seq), 0) FROM claim_sets),
    (SELECT coalesce(max(cutoff_seq), 0) FROM snapshots)), false);

ALTER TABLE evidence
    ALTER COLUMN ingest_seq SET DEFAULT nextval('ingest_seq'),
    ALTER COLUMN ingest_seq SET NOT NULL;
ALTER TABLE claim_sets
    ALTER COLUMN ingest_seq SET DEFAULT nextval('ingest_seq'),
    ALTER COLUMN ingest_seq SET NOT NULL;
ALTER TABLE snapshots
    ALTER COLUMN cutoff_seq SET DEFAULT nextval('ingest_seq'),
    ALTER COLUMN cutoff_seq SET NOT NULL;
-- The time shown for a generation is taken when its row is written, under the exclusive lock, so it
-- is not before the commit of any row the generation holds (it was the start of the transaction).
ALTER TABLE snapshots ALTER COLUMN cutoff_at SET DEFAULT date_trunc('second', clock_timestamp());

-- The writers of these tables take their own number with the column default: kb_api needs the right
-- to use the sequence, and not to choose a number (its INSERT grants list columns, and leave these out).
GRANT USAGE ON SEQUENCE ingest_seq TO kb_api;

-- The lookups of a generation: the rows of one repository up to a number.
CREATE INDEX evidence_repository_seq_idx ON evidence (repository_id, ingest_seq);
CREATE INDEX claim_sets_repository_seq_idx ON claim_sets (repository_id, ingest_seq);

-- ---- what a snapshot is built from never changes ----

-- As in 0005, plus `cutoff_seq`. A fresh function body, same trigger.
DO $migration$
BEGIN
    EXECUTE format($fn$
        CREATE OR REPLACE FUNCTION %1$I.snapshots_keep_lifecycle() RETURNS trigger
        LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $body$
        BEGIN
            IF NEW.repository_id IS DISTINCT FROM OLD.repository_id
               OR NEW.generation IS DISTINCT FROM OLD.generation
               OR NEW.git_sha IS DISTINCT FROM OLD.git_sha
               OR NEW.index_version IS DISTINCT FROM OLD.index_version
               OR NEW.requested_binding IS DISTINCT FROM OLD.requested_binding
               OR NEW.cutoff_at IS DISTINCT FROM OLD.cutoff_at
               OR NEW.cutoff_seq IS DISTINCT FROM OLD.cutoff_seq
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
END
$migration$;

-- ---- the cursors of a generation ----

-- One row per binding that had a cursor when the generation was made. A binding with no row in
-- `sync_cursors` has none here, which reads as seq 0, the same convention. Append-only for every
-- role: the record of what a generation was made with is never edited. `kb_api` writes it in the
-- transaction of the rebuild request, from `sync_cursors`, like it writes the snapshot; it is
-- trusted with that as it is with the evidence it ingests.
CREATE TABLE snapshot_sources (
    repository_id bigint NOT NULL,
    generation    bigint NOT NULL,
    binding_id    bigint NOT NULL,
    -- As in `sync_cursors`: at least 1, and 2^53 - 1 is the largest integer the contract allows.
    seq           bigint NOT NULL CHECK (seq >= 1 AND seq <= 9007199254740991),
    position      text NOT NULL CHECK (position <> '' AND octet_length(position) <= 1024),
    PRIMARY KEY (repository_id, generation, binding_id),
    FOREIGN KEY (repository_id, generation) REFERENCES snapshots (repository_id, generation),
    FOREIGN KEY (binding_id, repository_id) REFERENCES source_bindings (binding_id, repository_id)
);

DO $migration$
BEGIN
    EXECUTE format(
        'CREATE TRIGGER keep_append_only BEFORE UPDATE OR DELETE ON %I.snapshot_sources '
        'FOR EACH ROW EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
    EXECUTE format(
        'CREATE TRIGGER keep_append_only_truncate BEFORE TRUNCATE ON %I.snapshot_sources '
        'FOR EACH STATEMENT EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
END
$migration$;

GRANT SELECT, INSERT ON snapshot_sources TO kb_api;
