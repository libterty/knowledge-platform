-- Access rules the HTTP API checks: which recipients a binding allows, and which purposes and
-- audiences a client may ask for. Runs as kb_owner. Forward only.
--
-- Every default is the strictest value. A new binding allows no external model and no region, and
-- a new client may use no purpose and no audience, so nothing is allowed until the owner says so.
-- An empty list means "nothing allowed", never "everything".
--
-- Grants: kb_api already reads both tables whole (0001), so it reads the new columns and cannot
-- write them. kb_worker reads neither table and still cannot. Only the owner changes these values.

ALTER TABLE source_bindings
    -- Whether a model outside the organisation may receive an excerpt of this binding's evidence.
    ADD COLUMN external_model boolean NOT NULL DEFAULT false,
    -- The regions such a model may run in. Only read when external_model is true.
    ADD COLUMN model_regions text[] NOT NULL DEFAULT '{}';

-- A binding serves a list of purposes, not one: the same evidence can answer a review and an
-- onboarding query. The single `purpose` of 0001 becomes the first entry of the list. A binding
-- always has at least one purpose, no empty entry and no value twice, as the contract says; a query for a purpose not in the list does
-- not see the binding's evidence.
-- A CHECK cannot hold a subquery, so "no value twice" is a function. It reads nothing but its argument.
CREATE FUNCTION array_has_no_duplicates(items text[]) RETURNS boolean
    LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog, pg_temp
    AS $$ SELECT cardinality(items) = (SELECT count(DISTINCT item) FROM unnest(items) AS item) $$;
REVOKE ALL ON FUNCTION array_has_no_duplicates(text[]) FROM PUBLIC;

ALTER TABLE source_bindings ADD COLUMN purposes text[];
UPDATE source_bindings SET purposes = ARRAY[purpose];
ALTER TABLE source_bindings
    ALTER COLUMN purposes SET NOT NULL,
    ADD CONSTRAINT source_bindings_purposes_check
        CHECK (cardinality(purposes) >= 1 AND array_position(purposes, NULL) IS NULL
               AND array_position(purposes, '') IS NULL AND array_has_no_duplicates(purposes)),
    DROP COLUMN purpose;

ALTER TABLE api_clients
    ADD COLUMN purposes text[] NOT NULL DEFAULT '{}',
    ADD COLUMN audiences text[] NOT NULL DEFAULT '{}';
