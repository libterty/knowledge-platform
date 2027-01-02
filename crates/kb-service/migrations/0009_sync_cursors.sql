-- Sync cursors: one per source binding, committed with the ingest batch (issue #6). Runs as
-- kb_owner. Forward only. Migrations 0001 to 0008 are not edited.
--
-- A connector reads a source in pages and sends each page as an ingest batch. The cursor says how
-- far it has read. The service stores it and advances it in the same transaction as the batch
-- (design-docs/02-github.md, Synchronization step 3), so a crash leaves either the batch and the
-- new cursor or neither. The position is an opaque string: the service never interprets it.
--
-- The cursor is optimistic. The connector sends the `seq` it last read; the service compares it
-- with the row under a row lock and refuses a mismatch without writing (see db/evidence.rs).
-- `seq` counts the advances, so it also tells a lost response from a lost write: a resend of an
-- advance that already happened fails the comparison instead of moving the cursor twice.
--
-- A binding with no row has never been advanced (seq 0). The first row has seq 1, and every update
-- moves seq by exactly one. The ids never change, a row is not deleted without DDL (restore and replay are
-- documented in design-docs/operations.md), and the time of a change is the database clock's.
-- A checkpoint records ingestion progress only: it says nothing about permissions.
--
-- Rollback note: an older kb-api does not know the table and ignores the request field, so it
-- ingests without the fence. Do not run it beside a connector that relies on the cursor.

CREATE TABLE sync_cursors (
    binding_id    bigint PRIMARY KEY,
    repository_id bigint NOT NULL,
    -- 2^53 - 1 is the largest integer the contract allows.
    seq           bigint NOT NULL CHECK (seq >= 1 AND seq <= 9007199254740991),
    position      text NOT NULL CHECK (position <> '' AND octet_length(position) <= 1024),
    updated_at    timestamptz NOT NULL DEFAULT date_trunc('second', now()),
    FOREIGN KEY (binding_id, repository_id) REFERENCES source_bindings (binding_id, repository_id)
);

-- The functions are created from a DO block because the schema is only known when the migration
-- runs (see 0001). Names are qualified and the search_path is pinned. Neither function runs with
-- its owner's rights: kb_api inserts and updates the table itself.
DO $migration$
BEGIN
    -- The first row has seq 1 and each change moves it by one, for every role: a skipped or
    -- repeated number would let a stale connector pass the fence. The ids of a row are fixed. The
    -- time is the database clock's, whatever the statement says.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.sync_cursors_keep_order() RETURNS trigger
        LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $body$
        BEGIN
            IF TG_OP = 'INSERT' THEN
                IF NEW.seq <> 1 THEN
                    RAISE EXCEPTION 'the first cursor of a binding has seq 1'
                        USING ERRCODE = 'check_violation';
                END IF;
            ELSIF NEW.binding_id IS DISTINCT FROM OLD.binding_id
               OR NEW.repository_id IS DISTINCT FROM OLD.repository_id THEN
                RAISE EXCEPTION 'the binding of a cursor can not change'
                    USING ERRCODE = 'check_violation';
            ELSIF NEW.seq <> OLD.seq + 1 THEN
                RAISE EXCEPTION 'a cursor moves by one'
                    USING ERRCODE = 'check_violation';
            END IF;
            NEW.updated_at := date_trunc('second', now());
            RETURN NEW;
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.sync_cursors_keep_order() FROM PUBLIC', current_schema());
    EXECUTE format(
        'CREATE TRIGGER sync_cursors_keep_order BEFORE INSERT OR UPDATE ON %I.sync_cursors '
        'FOR EACH ROW EXECUTE FUNCTION %I.sync_cursors_keep_order()',
        current_schema(), current_schema());

    -- DELETE and TRUNCATE are refused for every role, and only DDL (disabling the trigger) gets
    -- past it: deleting a cursor would make a connector start over and read the whole source again.
    -- (A break of the numbering above raises check_violation, not a privilege error: it is a bad
    -- value. The service never sends one, because its update is guarded by the row lock.)
    EXECUTE format(
        'CREATE TRIGGER keep_append_only BEFORE DELETE ON %I.sync_cursors '
        'FOR EACH ROW EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
    EXECUTE format(
        'CREATE TRIGGER keep_append_only_truncate BEFORE TRUNCATE ON %I.sync_cursors '
        'FOR EACH STATEMENT EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
END
$migration$;

-- kb_api reads the cursor and writes it with an ingest batch. It chooses the binding, the number
-- and the position, and nothing else: not the time, and after the insert not the ids. kb_worker
-- has nothing to do with it.
GRANT SELECT ON sync_cursors TO kb_api;
GRANT INSERT (binding_id, repository_id, seq, position) ON sync_cursors TO kb_api;
GRANT UPDATE (seq, position) ON sync_cursors TO kb_api;
