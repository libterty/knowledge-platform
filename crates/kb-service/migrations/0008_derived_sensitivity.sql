-- Derived evidence takes the strictest sensitivity of its basis (issue #123). Runs as kb_owner.
-- Forward only. Migrations 0001 to 0007 are not edited.
--
-- "Summaries built from multiple sources inherit the restrictions of all their inputs." A summary
-- whose connector says `internal` must not get an excerpt shared when something it was built from
-- is `restricted`. The sensitivity in effect of a piece of evidence stays what `acl_state` holds
-- (see 0001), and it is now the strictest of
--   - every level recorded for the evidence itself (as before), and
--   - the level in effect of each item in its basis, at any depth of the lineage (evidence_basis).
-- It is kept on write, not computed on read, so no query, SQL predicate or sharing function needs a
-- lineage walk and the two must-agree copies of the sharing rule (share.rs and its SQL predicate)
-- are untouched. Three moments can raise a level, and each raises it in the same transaction:
--   1. a permission check of the evidence itself (the fold into acl_state, as before), which also
--      pushes the result down to everything built from the evidence, at any depth;
--   2. a new basis edge (ingest of a derived item): the derived item takes the basis's level, and
--      pushes it on to its own descendants (the edge can be added by the owner to old data);
--   3. this migration, for lineage that exists now.
-- A level only ever goes up. A looser check of a basis or of the derived item changes nothing, and
-- nothing built from an item raises the item itself. The ranks are those of 0001: public 0,
-- internal 1, confidential 2, anything else 3; at rank 3 the smaller text wins, so `restricted`
-- beats `unknown`.
--
-- After this, acl_state.sensitivity of derived evidence can be stricter than what its own
-- acl_checks add up to. Nothing is written to acl_checks for the push: it records what a source
-- said, and the source said nothing about the derivative.
--
-- Concurrency. Ingest holds only the SHARED per-repository lock (see revoke.rs), so writers run
-- together, and a writer can add an edge to a basis while another one tightens that basis's
-- ancestor. What makes the result correct in every interleaving:
--   - a writer that reads a basis's level locks that acl_state row (FOR SHARE), and the fold
--     updates its own row, so a new edge and a tightening of its basis wait for each other:
--     whichever goes second sees the other's committed result;
--   - the push walks the lineage ONE LEVEL PER STATEMENT (a plpgsql loop). In READ COMMITTED every
--     statement takes a new snapshot, and a row lock is waited for inside the statement that
--     updates the row. So the statement that lists the children of a node runs after the statement
--     that updated (and locked, or waited for) that node: an edge whose transaction held the lock
--     and committed is visible to it, and an edge added later has to read the node after our lock,
--     so it takes the level we pushed. A push that listed the whole lineage in one statement would
--     fix its descendant set before it waited for such a lock, and miss a derivative added in
--     between.
--   - a node whose level does not change stops the walk there. That is safe: it already holds at
--     least the pushed level, every derivative committed before is at least as strict as it, and a
--     derivative being added reads it FOR SHARE and takes a level that is at least as strict.
-- This relies on READ COMMITTED, the default: a REPEATABLE READ or SERIALIZABLE writer keeps one
-- snapshot for all its statements and could miss an edge, so the push raises an error under them.
-- "A row is updated at most four times" below assumes the levels the contract allows (public,
-- internal, confidential, restricted, unknown); the table only requires a non-empty text.
--
-- Two writers can wait for each other's row locks (a batch that folds a derivative share-locks its
-- bases before its own row, a push locks descendants it did not name): PostgreSQL then ends one of
-- them with SQLSTATE 40P01 and the whole batch is rolled back. The ingest endpoint answers that as
-- a retryable 503 (see design-docs/operations.md).
--

-- No table or column changes, so no NOT VALID constraint is needed and the migration rewrites no
-- table; the backfill only updates acl_state rows whose level rises.

-- The functions are created from a DO block because the schema is only known when the migration
-- runs (see 0001). Names are qualified and the search_path is pinned. Trigger functions and the
-- push run with their owner's rights: kb_api cannot write acl_state.
DO $migration$
BEGIN
    -- A writer still running the old fold (no push) could raise a basis while the backfill below
    -- reads it, and its derivatives would keep the old level. Wait for writes in progress, and make
    -- later ones wait for this migration, whose fold pushes.
    EXECUTE format('LOCK TABLE %1$I.acl_checks, %1$I.evidence_basis IN SHARE ROW EXCLUSIVE MODE',
                   current_schema());

    EXECUTE format($fn$
        CREATE FUNCTION %1$I.acl_sensitivity_rank(p_level text) RETURNS integer
        LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, pg_temp AS $body$
            SELECT CASE p_level WHEN 'public' THEN 0 WHEN 'internal' THEN 1
                                WHEN 'confidential' THEN 2 ELSE 3 END
        $body$
    $fn$, current_schema());

    -- The stricter of two levels: the higher rank, and the smaller text when the rank is equal.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.acl_stricter(p_a text, p_b text) RETURNS text
        LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = %1$I, pg_temp AS $body$
            SELECT CASE
                WHEN %1$I.acl_sensitivity_rank(p_a) > %1$I.acl_sensitivity_rank(p_b) THEN p_a
                WHEN %1$I.acl_sensitivity_rank(p_a) < %1$I.acl_sensitivity_rank(p_b) THEN p_b
                ELSE LEAST(p_a, p_b) END
        $body$
    $fn$, current_schema());

    -- Raises every descendant of the evidence (its lineage at any depth) to at least the level in
    -- effect of the evidence, one level of the lineage per statement (see Concurrency above).
    -- Each round updates the children of the nodes raised in the previous round, and the next
    -- round's children are listed by a new statement. The lineage has no cycle (an item is written
    -- after its basis), so the walk ends; a diamond is visited again only if it is raised again.
    -- Not STRICT and not IMMUTABLE on purpose: it must be volatile to get a snapshot per statement.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.acl_push_sensitivity_down(p_evidence_id text) RETURNS void
        LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = %1$I, pg_temp AS $body$
        DECLARE
            v_level text;
            v_frontier text[] := ARRAY[p_evidence_id];
        BEGIN
            -- The walk needs a snapshot per statement (see Concurrency above). Refuse to run under
            -- another isolation level rather than miss an edge without a trace.
            IF current_setting('transaction_isolation') <> 'read committed' THEN
                RAISE EXCEPTION 'acl_push_sensitivity_down needs READ COMMITTED, not %%',
                    current_setting('transaction_isolation');
            END IF;
            SELECT s.sensitivity INTO v_level FROM %1$I.acl_state s WHERE s.evidence_id = p_evidence_id;
            IF NOT FOUND THEN
                RETURN;
            END IF;
            WHILE v_frontier IS NOT NULL LOOP
                WITH raised AS (
                    UPDATE %1$I.acl_state d
                    SET sensitivity = %1$I.acl_stricter(d.sensitivity, v_level)
                    WHERE d.evidence_id IN (
                            SELECT eb.evidence_id FROM %1$I.evidence_basis eb
                            WHERE eb.basis_id = ANY(v_frontier))
                      AND %1$I.acl_stricter(d.sensitivity, v_level) <> d.sensitivity
                    RETURNING d.evidence_id
                )
                SELECT array_agg(r.evidence_id) INTO v_frontier FROM raised r;
            END LOOP;
        END
        $body$
    $fn$, current_schema());

    -- 0001's fold, with the level of the basis folded in: the incoming level is the stricter of the
    -- check and every basis level, and the result is pushed down the lineage.
    EXECUTE format($fn$
        CREATE OR REPLACE FUNCTION %1$I.acl_checks_fold_into_state() RETURNS trigger
        LANGUAGE plpgsql SECURITY DEFINER SET search_path = %1$I, pg_temp AS $body$
        DECLARE
            v_level text := NEW.sensitivity;
            v_basis text;
        BEGIN
            FOR v_basis IN
                SELECT s.sensitivity FROM %1$I.evidence_basis eb
                JOIN %1$I.acl_state s ON s.evidence_id = eb.basis_id
                WHERE eb.evidence_id = NEW.evidence_id
                FOR SHARE OF s
            LOOP
                v_level := %1$I.acl_stricter(v_level, v_basis);
            END LOOP;
            INSERT INTO %1$I.acl_state AS s (evidence_id, repository_id, acl_version, acl_checked_at,
                    sensitivity, valid_to, expires_at)
            VALUES (NEW.evidence_id, NEW.repository_id, NEW.acl_version, NEW.acl_checked_at,
                    v_level, NEW.valid_to, NEW.expires_at)
            ON CONFLICT (evidence_id) DO UPDATE SET
                acl_version = CASE WHEN EXCLUDED.acl_checked_at >= s.acl_checked_at
                                   THEN EXCLUDED.acl_version ELSE s.acl_version END,
                acl_checked_at = GREATEST(s.acl_checked_at, EXCLUDED.acl_checked_at),
                sensitivity = %1$I.acl_stricter(s.sensitivity, EXCLUDED.sensitivity),
                valid_to = LEAST(s.valid_to, EXCLUDED.valid_to),
                expires_at = LEAST(s.expires_at, EXCLUDED.expires_at);
            PERFORM %1$I.acl_push_sensitivity_down(NEW.evidence_id);
            RETURN NULL;
        END
        $body$
    $fn$, current_schema());

    -- A new basis edge: the derived item takes the basis's level and passes it on.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.evidence_basis_inherit_sensitivity() RETURNS trigger
        LANGUAGE plpgsql SECURITY DEFINER SET search_path = %1$I, pg_temp AS $body$
        DECLARE
            v_basis text;
        BEGIN
            SELECT s.sensitivity INTO v_basis FROM %1$I.acl_state s
            WHERE s.evidence_id = NEW.basis_id FOR SHARE;
            IF FOUND THEN
                UPDATE %1$I.acl_state d SET sensitivity = %1$I.acl_stricter(d.sensitivity, v_basis)
                WHERE d.evidence_id = NEW.evidence_id
                  AND %1$I.acl_stricter(d.sensitivity, v_basis) <> d.sensitivity;
                PERFORM %1$I.acl_push_sensitivity_down(NEW.evidence_id);
            END IF;
            RETURN NULL;
        END
        $body$
    $fn$, current_schema());

    EXECUTE format('REVOKE ALL ON FUNCTION %I.acl_sensitivity_rank(text) FROM PUBLIC', current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.acl_stricter(text, text) FROM PUBLIC', current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.acl_push_sensitivity_down(text) FROM PUBLIC', current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.evidence_basis_inherit_sensitivity() FROM PUBLIC', current_schema());
    EXECUTE format(
        'CREATE TRIGGER evidence_basis_inherit_sensitivity AFTER INSERT ON %I.evidence_basis '
        'FOR EACH ROW EXECUTE FUNCTION %I.evidence_basis_inherit_sensitivity()',
        current_schema(), current_schema());

    -- Lineage that exists now: push the level of every basis down. Each push reaches all descendants
    -- at any depth, so the order does not matter. The work is bounded: a push stops at a node that
    -- is already strict enough and a level only rises (public, internal, confidential, then rank 3,
    -- where unknown can still become restricted), so a row is updated at most four times in all and
    -- the whole backfill is one lookup per basis plus at most four indexed updates per row. The
    -- rows it updates stay locked until the migration commits.
    EXECUTE format(
        'SELECT %1$I.acl_push_sensitivity_down(b.basis_id) FROM (SELECT DISTINCT basis_id FROM %1$I.evidence_basis) b',
        current_schema());
END
$migration$;
