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

-- kb_api appends snapshots column by column (0005): it may write the new column too. The state of a
-- snapshot changes, its kind does not: kb_worker gets no UPDATE on it.
GRANT INSERT (is_default) ON snapshots TO kb_api;
