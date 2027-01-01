-- How an edge was detected (issue #89): an optional `method` on relation candidates and relations.
-- Runs as kb_owner. Forward only. Migrations 0001 to 0005 are not edited.
--
-- The column is nullable: a connector that does not say how it found an edge sends none, and every
-- row written before this migration has none. The check repeats the pattern of the contract
-- (`relation_method` in common.schema.json); a connector's value is text the service does not
-- otherwise interpret, so the database refuses what the schema would.
--
-- `method` is not part of the identity of a relation (`identity_sha256` of 0005 is not changed), so
-- the same edge found by two methods is one relation. Building a snapshot keeps one of the
-- candidates: see MATERIALIZE_SQL in `db::snapshots` (highest confidence, then the resolution, then
-- the smallest method in byte order, a missing method last).

-- Both checks are NOT VALID on purpose: the column is new, so every existing row has a NULL method
-- and there is nothing to validate; this skips the scan of both tables under the lock. NOT VALID
-- only skips the check of old rows: every INSERT and UPDATE after this migration is checked.
ALTER TABLE relation_candidates ADD COLUMN method text;
ALTER TABLE relation_candidates
    ADD CONSTRAINT relation_candidates_method_check CHECK (method ~ '^[a-z0-9][a-z0-9._:/@-]{0,127}$') NOT VALID;
ALTER TABLE relations ADD COLUMN method text;
ALTER TABLE relations
    ADD CONSTRAINT relations_method_check CHECK (method ~ '^[a-z0-9][a-z0-9._:/@-]{0,127}$') NOT VALID;

-- kb_api appends candidates column by column (0004): it may write the new column too. kb_worker
-- inserts relations with a table-wide grant, which covers it.
GRANT INSERT (method) ON relation_candidates TO kb_api;
