-- Restore quarantine: one row that says whether kb-api may serve.
-- Runs as kb_owner. Forward only.
--
-- A restored database must not serve before the revocation ledger made since its backup is
-- replayed (decision C10, design-docs/operations.md "Backup and restore"). The row is in the
-- database on purpose: a restore carries it, and kb-api reads it on every request. A database has
-- no way to know it was restored, so the operator declares it with `kb-restore quarantine`, before
-- kb-api starts. `kb-restore replay` lifts it, and only when the ledger is complete.

CREATE TABLE service_state (
    -- One row only: the key can only be true, so a second row is a unique violation.
    singleton      boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    quarantined    boolean NOT NULL DEFAULT false,
    changed_at     timestamptz NOT NULL DEFAULT now()
);
INSERT INTO service_state DEFAULT VALUES;

-- The row is never deleted and never duplicated: deleting it would read as "not quarantined".
DO $migration$
BEGIN
    EXECUTE format(
        'CREATE TRIGGER keep_append_only BEFORE DELETE ON %I.service_state '
        'FOR EACH ROW EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
    EXECUTE format(
        'CREATE TRIGGER keep_append_only_truncate BEFORE TRUNCATE ON %I.service_state '
        'FOR EACH STATEMENT EXECUTE FUNCTION %I.keep_append_only()',
        current_schema(), current_schema());
END
$migration$;

-- kb_api can only read it. Only kb_owner (the operator's login) changes it.
GRANT SELECT (quarantined) ON service_state TO kb_api;
