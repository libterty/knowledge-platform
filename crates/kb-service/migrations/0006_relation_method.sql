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

ALTER TABLE relation_candidates
    ADD COLUMN method text
    CONSTRAINT relation_candidates_method_check CHECK (method ~ '^[a-z0-9][a-z0-9._:/@-]{0,127}$');
ALTER TABLE relations
    ADD COLUMN method text
    CONSTRAINT relations_method_check CHECK (method ~ '^[a-z0-9][a-z0-9._:/@-]{0,127}$');

-- kb_api appends candidates column by column (0004): it may write the new column too. kb_worker
-- inserts relations with a table-wide grant, which covers it.
GRANT INSERT (method) ON relation_candidates TO kb_api;
