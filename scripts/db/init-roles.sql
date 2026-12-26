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

-- Nothing on the database is left to PUBLIC: not CONNECT, and not the default TEMPORARY right
-- (and CREATE, which PostgreSQL does not give PUBLIC today but did not always).
-- Only these three roles may connect.
REVOKE ALL ON DATABASE kb FROM PUBLIC;
GRANT CONNECT ON DATABASE kb TO kb_owner, kb_api, kb_worker;

-- In the kb database, not in the one this script runs in. Only the owner of `public` can revoke
-- this, and on PostgreSQL 14 and older that is a superuser. The first migration refuses to run
-- while kb_api or kb_worker can still create objects there.
\connect kb
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
-- On PostgreSQL 14 and older kb_owner could create objects in `public` only through PUBLIC, so the
-- REVOKE above takes that from it too. The migrations create their tables there; give it back.
GRANT CREATE ON SCHEMA public TO kb_owner;
