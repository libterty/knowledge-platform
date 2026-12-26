-- Creates the three database identities and the `kb` database. Local development and CI only.
--
-- The roles have no password: compose.yaml and the CI job start PostgreSQL with trust
-- authentication on the loopback interface. A real deployment sets its own authentication and
-- creates these roles itself. Run as the PostgreSQL superuser, once, on an empty cluster.
--
--   kb_owner   owns the schema and runs migrations (`kb-migrate`).
--   kb_api     serves requests. Its grants are in crates/kb-service/migrations/0001_core.sql.
--   kb_worker  processes the outbox. Its grants are in the same file.

CREATE ROLE kb_owner LOGIN;
CREATE ROLE kb_api LOGIN;
CREATE ROLE kb_worker LOGIN;

CREATE DATABASE kb OWNER kb_owner;

-- Only these three roles may connect.
REVOKE CONNECT ON DATABASE kb FROM PUBLIC;
GRANT CONNECT ON DATABASE kb TO kb_owner, kb_api, kb_worker;
