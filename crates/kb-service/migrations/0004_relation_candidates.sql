-- Relation candidates: the edges a connector sends together with an item, stored with the
-- evidence of that item. Runs as kb_owner. Forward only. Migrations 0001 to 0003 are not edited.
--
-- A candidate is not yet a relation: nothing reads `relation_candidates` for a query, and nothing
-- turns it into a row of `relations` in this migration (a later job does, per generation).
-- Candidates are written once, when the item is new, in the transaction of the evidence row, so a
-- candidate always cites evidence of its own repository (the foreign key pairs them) and, because
-- ingest accepts only a basis of the connector's own binding, never another binding's.
--
-- The target of an edge (`to_kind`, `to_id`) is text. It may name a node of another repository;
-- nothing looks it up outside the repository, and there is no key on it.

CREATE TABLE relation_candidates (
    candidate_pk  bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    repository_id bigint NOT NULL,
    from_kind     text NOT NULL,
    from_id       text NOT NULL,
    to_kind       text NOT NULL,
    to_id         text NOT NULL,
    rel_type      text NOT NULL,
    -- Where the edge was found. A claim about a code object always has it; a claim about any
    -- other object may not, and then all four are NULL.
    path          text,
    line_start    integer CHECK (line_start >= 1),
    line_end      integer,
    revision      text,
    resolution    text NOT NULL CHECK (resolution IN ('resolved', 'inferred', 'unknown')),
    confidence    double precision NOT NULL CHECK (confidence BETWEEN 0 AND 1),
    evidence_id   text NOT NULL,
    CHECK (line_end >= line_start),
    CHECK ((path IS NULL) = (line_start IS NULL) AND (path IS NULL) = (line_end IS NULL)
        AND (path IS NULL) = (revision IS NULL)),
    FOREIGN KEY (evidence_id, repository_id) REFERENCES evidence (evidence_id, repository_id)
);
-- Ingest reads the candidates of one piece of evidence, and the purge deletes them. No unique key
-- over the edge: it would index long text (a btree entry is limited to a third of a page) of
-- input a connector sends. Ingest writes each distinct claim of an item once instead.
CREATE INDEX relation_candidates_evidence_idx ON relation_candidates (evidence_id);

DO $migration$
BEGIN
    -- A candidate is never changed. It is deleted in one case only: its evidence is revoked
    -- (and `revoked_evidence` is append-only), which is what `purge_evidence` does. Checking the
    -- data instead of the caller means a hand-written DELETE by the owner can not remove a
    -- candidate of live evidence either, and nothing can fake the condition: no setting or role
    -- turns it on.
    EXECUTE format($fn$
        CREATE FUNCTION %1$I.candidates_keep_until_revoked() RETURNS trigger
        LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $body$
        BEGIN
            IF NOT EXISTS (
                SELECT 1 FROM %1$I.revoked_evidence WHERE evidence_id = OLD.evidence_id
            ) THEN
                RAISE EXCEPTION 'a relation candidate is deleted only after its evidence is revoked'
                    USING ERRCODE = 'insufficient_privilege';
            END IF;
            RETURN OLD;
        END
        $body$
    $fn$, current_schema());
    EXECUTE format(
        'REVOKE ALL ON FUNCTION %I.candidates_keep_until_revoked() FROM PUBLIC', current_schema());
    EXECUTE format(
        'CREATE TRIGGER keep_append_only BEFORE UPDATE ON %I.relation_candidates '
        'FOR EACH ROW EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
    EXECUTE format(
        'CREATE TRIGGER keep_append_only_truncate BEFORE TRUNCATE ON %I.relation_candidates '
        'FOR EACH STATEMENT EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
    EXECUTE format(
        'CREATE TRIGGER keep_until_revoked BEFORE DELETE ON %I.relation_candidates '
        'FOR EACH ROW EXECUTE FUNCTION %I.candidates_keep_until_revoked()',
        current_schema(), current_schema());

    -- As in 0003, plus the candidates of the evidence. Same rights and the same grant: only
    -- kb_worker runs it, only on revoked evidence.
    EXECUTE format($fn$
        CREATE OR REPLACE FUNCTION %1$I.purge_evidence(p_evidence_id text) RETURNS boolean
        LANGUAGE plpgsql SECURITY DEFINER SET search_path = %1$I, pg_temp AS $body$
        BEGIN
            IF NOT EXISTS (SELECT 1 FROM %1$I.revoked_evidence WHERE evidence_id = p_evidence_id) THEN
                RETURN false;
            END IF;
            DELETE FROM %1$I.evidence_search WHERE evidence_id = p_evidence_id;
            DELETE FROM %1$I.relations WHERE evidence_id = p_evidence_id;
            DELETE FROM %1$I.relation_candidates WHERE evidence_id = p_evidence_id;
            UPDATE %1$I.evidence SET body = NULL WHERE evidence_id = p_evidence_id AND body IS NOT NULL;
            RETURN true;
        END
        $body$
    $fn$, current_schema());
    EXECUTE format('REVOKE ALL ON FUNCTION %I.purge_evidence(text) FROM PUBLIC', current_schema());
    EXECUTE format('GRANT EXECUTE ON FUNCTION %I.purge_evidence(text) TO kb_worker', current_schema());
END
$migration$;

-- kb_api appends the candidates of an item it writes, and reads them back to compare a resend. It
-- cannot choose the key, change or delete a row. kb_worker only reads them: the job that turns
-- candidates into relations is a later change, and it writes `relations`, not this table.
GRANT SELECT ON relation_candidates TO kb_api, kb_worker;
GRANT INSERT (repository_id, from_kind, from_id, to_kind, to_id, rel_type, path, line_start,
        line_end, revision, resolution, confidence, evidence_id)
    ON relation_candidates TO kb_api;
