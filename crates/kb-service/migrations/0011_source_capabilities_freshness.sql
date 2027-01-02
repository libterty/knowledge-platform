-- Source capabilities and the freshness limit of a binding (issue #147, slice 4 of #6). Runs as
-- kb_owner. Forward only. Migrations 0001 to 0010 are not edited.
--
-- Two things the owner says about a binding, as columns of `source_bindings`:
--
--   supports_backfill, supports_deletion_lookup, supports_permission_recheck
--       What the source can do for reconciliation: read history from before the cursor, say which
--       items were deleted, and check who may read an item again. They are set by the owner, not
--       reported by the connector (owner decision on #6, 2027-01-02): a connector that is wrong or
--       hostile can not switch on a reconciliation the source does not support. Nothing reads them
--       yet; later slices (deletion, reconciliation) do. The default is false for each.
--
--   freshness_limit_seconds
--       How long after its last successful sync a binding still counts as current. Past it, or with
--       no sync at all, a query that covers the binding says so in its `gaps` (design-docs/
--       operations.md, "Known limits"). The default is one day. NULL means the binding is not tracked:
--       it is fed by hand or by a push that has no schedule, so no age is a gap. Existing bindings
--       get the default, so one that never synced (or that has not for a day) is reported from the
--       first query after this migration; the owner sets NULL for one that should not be.
--
-- The time of the last successful sync is not a new column: `sync_cursors.updated_at` (0009) is
-- the database clock at the last advance of the cursor, which an ingest batch with a checkpoint
-- does in its own transaction, and its trigger refuses any other value. A binding with no row in
-- `sync_cursors` has never synced.
--
-- Grants: none are added. kb_api already reads `source_bindings` whole (0001), so it reads the new
-- columns, and it has no UPDATE on the table, so it can not write them. kb_worker reads neither
-- table. Only the owner changes these values.
--
-- Rollback note: an older kb-api does not read the columns and reports no sync gaps. The columns
-- can stay; dropping them needs DDL and loses the owner's settings.

ALTER TABLE source_bindings
    ADD COLUMN supports_backfill            boolean NOT NULL DEFAULT false,
    ADD COLUMN supports_deletion_lookup     boolean NOT NULL DEFAULT false,
    ADD COLUMN supports_permission_recheck  boolean NOT NULL DEFAULT false,
    -- The check keeps a zero or negative limit out.
    ADD COLUMN freshness_limit_seconds      integer DEFAULT 86400
        CONSTRAINT source_bindings_freshness_limit_check CHECK (freshness_limit_seconds > 0);
