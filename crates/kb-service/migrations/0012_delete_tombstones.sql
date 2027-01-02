-- Delete tombstones (issue #148, slice 5 of #6). Runs as kb_owner. Forward only. Migrations 0001
-- to 0010 are not edited.
--
-- A connector tells the service that an object is gone from its source. The service marks it
-- deleted and purges its body, search entry, relations and derived content through the same path as
-- a revocation (`revoked_evidence`, the lineage, the `purge` outbox job, `purge_evidence`), and
-- records it in the same append-only ledger, as a row with target 'delete' and the reason 'deleted'.
--
-- What differs from a revocation is what the row covers:
--
--   * A revocation of an object covers every revision of it, also the ones written later, and is
--     never undone. A delete covers the revisions the connector retrieved at or before the time it
--     saw the object gone (`effective_at` of the row, the connector's `observed_at`), written now or
--     later. A revision retrieved after that time is a recreate: it is not covered and reads again.
--     The rule compares the connector's own timestamps, not the order of arrival, so a delete, a
--     late older write and a recreate leave the same state in any order.
--   * A delete names an object without a revision: `revision` is NULL.
--
-- Nothing is ever taken out of `revoked_evidence`, and the ledger stays append-only. A recreate is
-- new evidence (another revision, so another evidence ID) that no row of the ledger covers.
--
-- The epoch: the trigger of 0003 gives a delete the next policy epoch of its repository like any
-- ledger row, so a query that was running while the delete committed drops its answer.

ALTER TABLE revocations
    DROP CONSTRAINT revocations_target_check,
    DROP CONSTRAINT revocations_check;
ALTER TABLE revocations
    ADD CONSTRAINT revocations_target_check CHECK (target IN ('binding', 'object', 'delete')),
    ADD CONSTRAINT revocations_check CHECK (
        (target = 'binding' AND object_type IS NULL AND native_id IS NULL AND revision IS NULL
            AND fragment IS NULL)
        OR (target = 'object' AND object_type IS NOT NULL AND object_type <> ''
            AND native_id IS NOT NULL AND native_id <> '' AND revision IS NOT NULL AND revision <> ''
            AND (fragment IS NULL OR fragment <> ''))
        -- No revision, and the reason is fixed: `effective_at` is the time the connector saw the
        -- object gone, and it is what orders the delete against writes.
        OR (target = 'delete' AND object_type IS NOT NULL AND object_type <> ''
            AND native_id IS NOT NULL AND native_id <> '' AND revision IS NULL
            AND (fragment IS NULL OR fragment <> '') AND reason = 'deleted')
    );

-- A write looks up the deletes of its object; a delete looks up the newest one of its own.
CREATE INDEX revocations_delete_idx ON revocations (binding_id, object_type, native_id)
    WHERE target = 'delete';
