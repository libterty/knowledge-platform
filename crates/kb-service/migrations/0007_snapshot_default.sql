-- Which snapshots are of the repository's default branch (issue #107). Runs as kb_owner. Forward
-- only. Migrations 0001 to 0006 are not edited.
--
-- A query that names no snapshot reads the newest ready snapshot with `is_default`, so a rebuild for
-- a pull request head is never borrowed by it. A pinned query does not look at the flag.
--
-- Every snapshot that exists now was read by unpinned queries as "the newest", so it keeps doing so:
-- the column is added with default true, which fills the old rows, and the default for new rows is
-- then changed to false. A rebuild request that leaves `default` out therefore makes a snapshot that
-- unpinned queries do not read; the operator of the default branch sends `default: true`.
ALTER TABLE snapshots ADD COLUMN is_default boolean NOT NULL DEFAULT true;
ALTER TABLE snapshots ALTER COLUMN is_default SET DEFAULT false;

-- kb_api appends snapshots column by column (0005): it may write the new column too. kb_api and
-- kb_worker cannot change it afterwards. The owner can, on purpose, and `snapshots_keep_lifecycle`
-- does not guard it: an operator corrects a wrong flag with SQL (design-docs/operations.md), for
-- example a snapshot of a pull request head that this migration marked default.
GRANT INSERT (is_default) ON snapshots TO kb_api;

-- The read of a query that names no snapshot (`latest_ready`): the newest ready snapshot of one
-- repository with the flag set. The predicate is the one that query uses.
CREATE INDEX snapshots_default_ready_idx ON snapshots (repository_id, generation DESC)
    WHERE is_default AND state = 'ready';
