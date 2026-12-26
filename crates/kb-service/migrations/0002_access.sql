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

ALTER TABLE api_clients
    ADD COLUMN purposes text[] NOT NULL DEFAULT '{}',
    ADD COLUMN audiences text[] NOT NULL DEFAULT '{}';
