# Operations, rollback and maintenance

[English](#english) · [繁體中文](#繁體中文) · [Design index](README.md) · [Data flow](data-flow.md) · [Issue #2](https://github.com/libterty/knowledge-platform/issues/2)

## English

For whoever deploys, upgrades or restores the service. It describes migrations 0001–0005 and the code in `crates/kb-service` as of #54. Steps marked **manual** are not automated and not covered by tests.

### Components

| Binary | Role | Environment | Notes |
|---|---|---|---|
| `kb-migrate` | `kb_owner` | `KB_OWNER_DATABASE_URL` | Applies the migrations embedded at build time, then exits |
| `kb-restore` | `kb_owner` | `KB_OWNER_DATABASE_URL` | Operator commands for a restore: `export <file>`, `quarantine`, `replay <file> [--confirm-current] [--sources-rechecked] [--reserve-generations <n>]`, `status` (see [Backup and restore](#backup-and-restore)) |
| `kb-worker` | `kb_worker` | `KB_WORKER_DATABASE_URL` | Processes `index`, `purge` and `build_snapshot` jobs from `outbox`. Several workers may run: a job is claimed with `FOR UPDATE SKIP LOCKED`, and a test runs two at once |
| `kb-api` | `kb_api` | `KB_API_DATABASE_URL`, `KB_API_LISTEN` (default `127.0.0.1:8080`), `KB_QUERY_MAX_MS` (default `5000`) | Serves `POST /v1/query`, `/v1/ingest`, `/v1/checkpoint`, `/v1/revoke`, `/v1/rebuild` |

`kb-api` and `kb-worker` stop gracefully on SIGTERM or ctrl-c. `kb-api` does not terminate TLS and sets no header read timeout, connection cap or rate limit. A reverse proxy in front of it MUST do all four.

### Deploy

1. **Create the roles and the database once.** Three login roles, `kb_owner`, `kb_api` and `kb_worker`, with the deployment's own authentication; a database owned by `kb_owner`; nothing on it for `PUBLIC` and `CONNECT` for the three roles only; `CREATE` on schema `public` for `kb_owner` only. `scripts/db/init-roles.sql` shows the statements, but it creates roles without passwords and is for local development and CI only.
2. **Migrate.** Run `kb-migrate`. A second run changes nothing. sqlx takes a lock on the database while it migrates, so two runs at once do not both apply a file. Each file runs in its own transaction: a failure rolls back that file and stops. Two migrations refuse to run on purpose:
   - 0001, when `kb_api` or `kb_worker` can still create objects in schema `public` (step 1 was skipped; on PostgreSQL 14 and older only a superuser can revoke that right).
   - 0003, when existing `evidence.derivation` names a basis that is unknown, in another repository or binding, or the evidence itself. The error gives a count only; fix the data and run again.
3. **Start `kb-worker`, then `kb-api`.** Neither checks the schema version at startup. Run the new `kb-migrate` before starting new binaries, or a query fails when it reaches a column that does not exist yet.
4. **Register repositories, bindings and clients as `kb_owner`.** There is no endpoint for these. A client row stores only the SHA-256 of its token. New rows start with the strictest defaults: a binding allows no external model and no model region, and a client may use no purpose and no audience until the owner lists them.

### Migrations are forward only

- There are no down migrations. `migrations/` holds only forward files, and every file says "Forward only".
- Never edit an applied file. sqlx refuses to run when an applied migration's checksum differs from its file (`VersionMismatch`). Add a new numbered file instead; 0004 and 0005 each say so for the files before them.
- An older `kb-migrate` refuses a database that has migrations it does not know (`VersionMissing`). Do not turn that check off.
- Some steps cannot be undone by running older code. For example, 0002 copies `source_bindings.purpose` into the new `purposes` list and drops the old column.
- 0008 raises the sensitivity of derived evidence to that of its basis for the lineage that exists. It updates only the `acl_state` rows whose level rises, at most four times each, with one indexed lookup per basis; it rewrites no table. Those rows stay locked until the migration commits, so a writer that touches one waits. Run it in the same window as the other migrations. Measured on about 10,000 synthetic items (issue #133, `db_lineage_push_perf`; Apple M2, local Docker PostgreSQL 17, median of 5 runs): 0.6 s for a tree of fan-out 100 and depth 2 with nothing to raise, 1.6 s when every item rises; 2.3 s and 3.5 s for 50 layers of 200 items where each item below the first layer has two bases. These times are of 0008 and 0009 together; on an empty database the two take 0.03 s.
- 0009 only adds the table `sync_cursors` ([ADR 0004](adr/0004-sync-cursors.md)), so it is safe for a binary rollback as far as the schema goes. **The fence hazard.** A `kb-api` older than 0009 ignores the unknown `checkpoint` field of an ingest request: it writes the items without the fence, moves no cursor and answers without `checkpoint`. Nothing fails. A connector must stop when the response to a request that carried a checkpoint has none (contract rule), so rolling back the binary while a connector runs stops it at its next batch; the items of that one batch are written, and they are safe to send again. Do not run an older `kb-api` beside a connector that relies on the cursor, and start the new `kb-api` before the connector that sends checkpoints.
- 0012 (#148, [ADR 0006](adr/0006-delete-tombstones.md)) widens the checks of `revocations` (a new target `delete`) and adds one index; it rewrites no row. **Rolling back only the binary below 0012 is unsafe.** The old `revoke_if_covered` ignores `delete` rows, so a late older write of a deleted object is stored live and readable. An older `kb-api` also ignores the `deletes` of an ingest request (see the fence hazard of 0009: it writes the items, advances the cursor and answers without `deletes`), so start the new `kb-api` before any connector sends deletes. After such a mixed period the connector sends the deletes of the affected pages again (the contract says how); until then the deleted objects are still served. A resend of a delete that is recorded already adds no row for the repeat but walks what the recorded row covers, so it purges such a write that the old binary stored live; it answers `deleted` when it marked something and `unchanged` when nothing was left to mark. Roll back 0012 together with a restore that drops the delete rows, never by itself.
- 0010 (#6) rewrites every row of `evidence` and `claim_sets` once, to give each an `ingest_seq`: the rows of one second share a number, so each snapshot that exists keeps exactly the rows it held. It also adds the sequence `ingest_seq`, the table `snapshot_sources` and an index on each of the two rewritten tables. `ALTER TABLE ... ADD COLUMN` holds an `ACCESS EXCLUSIVE` lock on `evidence`, `claim_sets` and `snapshots` until the migration commits, so reads (queries) and the worker wait as well as writers, and the index builds lock out writes; run it in a maintenance window, with `kb-api` and `kb-worker` stopped. It has not been timed on a large database. **Roll `kb-api` and `kb-worker` back together, or not at all.** An older `kb-api` still writes, because the column default fills `ingest_seq`, but it asks for a generation without the exclusive lock and without `snapshot_sources`, and a 0010 worker reads that generation by `cutoff_seq`: a batch that was in flight at that moment may or may not be in it (it depends on whether the batch commits before the worker materializes), and a pinned query still returns the evidence of that batch without its edges. The generation lists no sources. Do not ask for a rebuild while the two versions are mixed.
- 0013 (#149) only adds the one-row table `service_state`, the restore quarantine. **The quarantine hazard.** A `kb-api` older than 0013 does not read it and serves a quarantined database. Never roll `kb-api` back past 0013 on a database that is quarantined or about to be restored; restore first, replay, and only then change binaries.

To keep a rollback possible, split a breaking schema change over two releases: first add (new column, new table, both readable by old and new code), and remove the old part only after no running binary reads it.

### Rollback

1. **Fix forward by default.** Ship a new migration and a new binary.
2. **Roll back binaries only.** This works when every migration since the older release only added things the older code ignores. Check the migrations in between before you do it. 0007 only adds a column and an index, so it is safe for a binary rollback, with one effect: a default-branch rebuild that an older `kb-api` accepts is stored as non-default (the older service ignores `default`), so after you return to the new binary, rebuild the default branch once more with `"default": true` (or set the flag with the owner SQL in [snapshots](#snapshots)). 0005 is not one of them for `kb-worker`: a worker older than #54 reads `outbox.evidence_id` as never empty, so once a rebuild has queued a `build_snapshot` job, that worker fails on the row each time it claims it, and every job due after it, purge jobs included, waits.
3. **Roll back the schema by restoring a backup.** There is no other way. A restore is subject to the revocation rule below, so a schema rollback is also a revocation replay.

### Backup and restore

The database holds source content (`evidence.body`), token hashes, the lineage and the revocation ledger. Treat every backup as customer data: same region, retention and encryption as the database itself. Never put a backup, a dump or a connection string in this repository.

**Restore prerequisites.** The three roles must exist before the restore, because the grants name them. Restore into the same schema name the migrations ran in (`public` in a deployment). The trigger and purge functions were created with that schema name written into their body and `search_path`, so a restore under another name leaves them pointing at the old one.

**The revocation rule (decision C10).** A restore must never bring back revoked content or drop ledger entries made after the backup. The ledger is `revocations` plus `revoked_evidence`; the lineage (`evidence_basis`) is what a replay walks. The decided procedure is: restore in quarantine, replay the current ledger, recheck every binding's permissions against its source, then serve. If the ledger's completeness since the backup cannot be confirmed, the restored data stays quarantined.

**Current state.** The export, the quarantine and the replay are implemented as the `kb-restore` binary and the `service_state` table (migration 0013, #149). The ledger still lives in the same database as the data and is part of every full backup, so a plain restore of an older backup, without the procedure below, brings back evidence revoked since then (with its body, search entry, candidates and relations) and lowers each repository's `policy_epoch` and `last_generation`. A snapshot fenced or purged since the backup comes back in its older state, `ready` included. The steps marked **manual** below (snapshots, generation numbers, permission recheck) are not automated and not covered by tests.

**Sync cursors (owner sign-off of 2027-01-02 on #6).** `sync_cursors` is in the same database, so a restore rolls each cursor back to its state in the backup, as intended. A connector reads its cursor (`POST /v1/checkpoint`), finds it older than it remembers, takes the service's value as the truth and reads the source again from that position. Its resent items are safe: an item with the same identity and digest is `unchanged`, claims that equal the newest claim set write nothing, and a permission recheck only tightens. The ledger is replayed first (the procedure below), so evidence of an object revoked since the backup is written revoked at once when it is sent again, and its content never comes back. A connector whose `after` is higher than the restored `seq` gets `409` once and then resumes from the value it reads. The alternative, keeping cursors out of the restore so that they keep their live value, would skip the pages whose items the restore lost, so it was rejected. A restore also renumbers: the restored row may say `seq` 5 for one position while the live service had already issued `seq` 5 for another, so one `seq` can stand for two positions; a connector uses `seq` only as the fence of the row it reads now, never as the name of a position.

**How a restore is detected.** A database cannot tell that it was restored, and a backup cannot carry a "quarantined" mark without marking the live database too. So the operator declares it: `kb-restore quarantine` (as `kb_owner`) sets `service_state.quarantined`, and from then on `kb-api` answers every request, authenticated or not, with `503` and `{"error":"quarantined"}` before it reads a body. A state that cannot be read refuses as well. `kb-worker` does not read it, so purge jobs still run. The risk of this choice: the mark is only as reliable as the operator. Run the command as the first step after the restore, before `kb-api` can start on that database.

**The ledger copy.** `kb-restore export <file>` (as `kb_owner`, on the live database) writes `revocations` to a new file, mode 0600, and refuses to overwrite one. It lists each repository with its `policy_epoch` and each ledger row with the binding key, target (`binding`, `object` or `delete`), object (no revision for a `delete`), reason, `effective_at` (the `observed_at` of a `delete`) and epoch. It leaves out `revoked_evidence` on purpose: that table is what a revocation's walk of the lineage produces, and the replay walks the restored lineage again, which is the one that matters. Evidence written after the backup is not in the restored database and has no row to copy onto. Keep the file outside the data backups and treat it like a backup: the reasons are text a person wrote. Export on a schedule, and again right before a restore.

**Reviewed exception: `revoked_evidence` is not exported.** The rule of C10 names both tables. The copy carries `revocations` only, and the replay derives `revoked_evidence` again from the restored lineage with the code of the original revocation (the same lineage walk). For what matters that is the same guarantee: every piece of evidence the restored database holds that a ledger row covers is marked revoked and queued for purge, so no reader sees it. Copying the rows would add nothing. They name evidence IDs of the live database that the restored one may not hold, so they could not be inserted, and where the lineage differs they could mark the wrong thing. Evidence the backup lacks is not there to serve; when a connector sends it again, ingest checks it against the restored ledger. Test: `a_replay_derives_revoked_evidence_again_from_the_restored_lineage`.

**Restore detection: options considered.** (1) *Manual declaration* (chosen): the operator runs `kb-restore quarantine`. It works for every backup tool, PITR and volume snapshot, and needs nothing outside the database. Its weakness is the operator: a restore that is not declared serves. (2) *An external fingerprint*: a token or database identity kept outside the database (or the PostgreSQL `system_identifier`), compared at `kb-api` start, quarantining on a difference. It would catch an undeclared restore, but it needs a second durable store that must itself be backed up and stay consistent, a physical restore or volume snapshot keeps the same `system_identifier`, and it is a new component that can fail. (3) *A high-water mark in `kb-api`*: remember the highest epoch seen and quarantine when the database shows less. It catches an older backup restored under a running `kb-api`, not one restored before a restart or onto a new host. Decision: manual for now, for simplicity and because neither alternative closes the gap by itself. The risk is accepted and listed under known limits (#153); compensating: step 1 puts the declaration first, and `kb-restore status` shows the state.

**Procedure** (steps 1 to 3 and 8 are commands; steps 4 and 7 are manual, not automated and not tested; steps 5 and 6 are done by step 8 in their fail-closed form, with an optional precise manual version before it):

1. Restore into a database that no client can reach, then run `kb-restore quarantine`. Only then start `kb-api` there, if at all. A backup older than migration 0013 has no `service_state` table: run `kb-migrate` on the restored database first, then `kb-restore quarantine`, and do not start `kb-api` between the two (a `kb-api` that has the migration but no mark serves). Binaries older than 0013 cannot quarantine at all: do not restore under them (see the 0013 note in [Migrations are forward only](#migrations-are-forward-only)). `kb-worker` may run, so that purge jobs pending in the backup finish.
2. Get the ledger copy. If the live database is reachable, stop and drain every ledger writer on it first (step 8: stop the live API and anything else that writes revocations or deletes, not only the policy clients) and run `kb-restore export <file>` now. If it is not reachable, take the newest copy you kept, and do not pass `--confirm-current` unless you can state that it is the newest ledger. If you have neither, stop here: the data stays quarantined.
3. Run `kb-restore replay <file>`. For each repository it applies, in epoch order, every ledger row past the restored `policy_epoch`, each through the code that wrote it first: a `binding` or `object` row through the ordinary revoke path, a `delete` row (#148, [ADR 0006](adr/0006-delete-tombstones.md)) through the delete path (the same code as `POST /v1/ingest` with `deletes`, with the row's original `effective_at` as `observed_at`). Both do the same lineage walk and queue the same purge jobs; each takes a new `recorded_at` and the epoch it had. No manual `POST /v1/revoke` or `POST /v1/ingest` is needed, and owner SQL that only inserts a ledger row is never enough. A delete that would add no row (its time is covered by an earlier delete already in the restored ledger, and it marks nothing new) cannot take its epoch: it stops the replay as an epoch mismatch, and the database stays closed. Without `--confirm-current` it never lifts the quarantine; it prints what stands in the way. It exits `0` only when the quarantine is lifted, and `2` when it is not. Stays quarantined when: the repository is not in the copy, the copy ends below the restored epoch (older than the backup), the copy lacks an epoch in between, a revocation names a binding the backup does not have (a binding created after the backup; its later revocations wait, because epochs follow each other), a revocation the restored database already holds differs from the export's revocation at the same epoch (another history: counting epochs is not enough), or a replayed revocation would take another epoch (another writer got in first; it writes nothing). Only one replay runs at a time on a database; a second one is refused. A binding created and revoked after the backup always keeps the database closed: fail closed is the intended answer, because the restored database cannot hold that ledger row. A repository that exists in the copy with ledger history and not in the restored database (created after the backup) also blocks, until it and its bindings are created and the replay runs again; a new repository with no history does not. Replay refuses to run (and writes nothing) on a database that is not quarantined, and a `kb-restore quarantine` issued while a replay runs waits for it, so the database ends up quarantined. It is safe to run again: a repository resumes from its own epoch.
4. Wait until `SELECT count(*) FROM outbox WHERE kind = 'purge' AND state <> 'done'` is 0. Investigate any `failed` row (see [outbox jobs](#outbox-jobs)). A revocation is in force when step 3 commits (readers exclude revoked evidence), so this only confirms that the bodies are gone; it does not have to come before step 8.
5. Snapshot states (done by step 8 in the fail-closed form: it fences every restored `building` or `ready` snapshot; the precise version below needs the live database and is optional). The ledger copy holds only `revocations`, so it cannot say which snapshots were fenced or purged after the backup; only the live database can. With the live database, as `kb_owner` fence again every snapshot that is `fenced` or `purged` there and `building` or `ready` in the restored one, then purge it if it was purged ([snapshots](#snapshots)). Without it, or when its snapshot table cannot be confirmed to be complete, fail closed: fence every restored `building` or `ready` snapshot, and ask for new rebuilds after the service is open. A rebuild of the default branch needs `"default": true`, or unpinned queries will not read it ([snapshots](#snapshots)).
6. Generation numbers (done by step 8: it reserves `--reserve-generations <n>` numbers per repository, default 10,000, and fences them; the exact version below is optional). The restore rolled each repository's `last_generation` back, so a rebuild would reuse numbers the live database already issued, and a replay pinned to such a number would get a different generation with no gap. Before any rebuild is requested, as `kb_owner` (a login that is a member of `kb_owner` and not of `kb_worker`), reserve the numbers and fence them. With the live database, read each repository's `last_generation` there, after stopping rebuild requests on the live service if you can (revoke or disable the operator client that calls `POST /v1/rebuild`; the number is taken when the request commits, not when the worker builds): a request that commits after the read takes a number the restored database would give out again. If you cannot stop them, add a generous margin (for example 10,000) to the value you read. Insert placeholder snapshots (`git_sha` any valid 40-digit hex) until the restored counter reaches that number, then fence exactly the generations you inserted, by number and not by their `git_sha`, since a real build can have the same revision:

   ```sql
   INSERT INTO snapshots (repository_id, git_sha)
   SELECT <repository_id>, repeat('0', 40)
   FROM generate_series(1, <reserved last_generation> - <restored last_generation>);

   UPDATE snapshots SET state = 'fenced'
   WHERE repository_id = <repository_id> AND state = 'building'
     AND generation > <restored last_generation> AND generation <= <reserved last_generation>;
   ```

   Without the live database, do the same for a range larger than the number of rebuilds the live service can have accepted since the backup (rebuilds are operator requests, so for example 10,000 numbers per repository) and accept that the numbers jump. Each reserved number is one `snapshots` row that can never be deleted, and the insert updates the repository row once per number, so keep the range to what the rebuild rate needs. A number inside the reserved range answers `snapshot_fenced`; the next real rebuild gets the number after it. The insert takes the next number by itself, and the fence is the ordinary one of step 5, so no trigger needs to be bypassed.
7. Recheck each binding's permissions against its source. No connector exists yet to do it (#153), so the repository owner confirms this with the source owner. Only then pass `--sources-rechecked` in step 8; without it the replay never lifts the quarantine and names this blocker.
8. Only then run `kb-restore replay <file> --confirm-current --sources-rechecked`. Before the final export, stop and drain every ledger writer of the live service: the API itself (revocations through `POST /v1/revoke`, and deletes through `POST /v1/ingest` with `deletes`, which a connector sends, so disabling policy clients is not enough) and anything else that writes the ledger; wait for requests already admitted to finish; and keep them stopped through cutover. Whatever commits after the export is missing from the file, and the restored database would serve it. Export again if anything was written since step 2; the replay applies the difference. `--confirm-current` is the operator's statement that this was done and that the copy is the newest ledger: a file cannot prove that by itself. If the latest ledger cannot be confirmed, do not pass it. Without both flags the replay never lifts. When nothing is left in the way, one transaction under the exclusive lock of every repository checks the final epochs and the exact ledger rows against the copy, fences the snapshots, reserves the generation numbers and clears the quarantine, and clients can reach `kb-api`. If it is not lifted, the database stays closed; fix what it printed and run it again. `kb-restore status` prints `quarantined` or `open`.

A policy epoch a client saw before the restore can come back with different contents after it. A generation number does too unless step 6 was done; after step 6 a reserved number is fenced and is never given to a new build. Clients must not cache by epoch across a restore.

### Outbox jobs

A failed job is retried after 5, 10, 20 and 40 seconds; the fifth failure is final. (The code caps the delay at one hour, which only matters if `MAX_ATTEMPTS` is raised.) A body too long to index fails at once with `body_too_large`, and an edge too long to store fails a build at once with `relation_too_large`. `last_error_code` holds a fixed word or `db_` plus a SQLSTATE, never source text, so it is safe to put on a dashboard:

```sql
SELECT kind, state, last_error_code, count(*) FROM outbox GROUP BY 1, 2, 3;
```

A `failed` purge job leaves the body of revoked evidence in the database (still unreadable through the API). The service cannot queue a second job of the same kind for the same evidence (`UNIQUE (kind, evidence_id)`), so after fixing the cause, `kb_owner` sets that row back to `pending` with `attempts = 0` (**manual**).

A `build_snapshot` job builds one generation in the job's own transaction. It writes the generation's relations, then takes the repository's shared lock (a revocation takes the exclusive one), purges the evidence of the generation that was revoked while it built, and sets the snapshot `ready`. A failure rolls the whole build back, so a retry starts over and leaves no partial generation. A job whose snapshot is no longer `building` is marked done without building. There is one build job per generation (a unique index on `repository_id` and `generation`).

**A build that failed for good** leaves its snapshot `building`. It never answers: a query pinned to it gets `snapshot_unavailable`, and an unpinned query keeps reading the newest `ready` default-branch generation. Either fix the cause and set the job back to `pending` with `attempts = 0` (**manual**), or fence the snapshot ([snapshots](#snapshots)) and ask for a new rebuild, which takes the next generation. If the old job runs again after the fence, it finds the snapshot no longer building and is marked done.

### Snapshots

An operator client asks for a generation with `POST /v1/rebuild`; the worker builds and publishes it. **A rebuild of the default branch must send `"default": true`.** A query that names no snapshot reads the newest ready generation with that flag; a request that leaves `default` out (or sends `false`) makes a generation that only a pinned query reads, as a pull request head should. Fencing and purging have no endpoint: `kb_owner` runs them as SQL (**manual**). The lifecycle trigger judges the role of whoever runs the statement, so use a login that is a member of `kb_owner` and not of `kb_worker`.

```sql
-- Stop a generation from answering. Works on a building or a ready snapshot.
UPDATE snapshots SET state = 'fenced'
WHERE repository_id = <repository_id> AND generation = <generation> AND state IN ('building', 'ready');

-- Mark a fenced generation purged.
UPDATE snapshots SET state = 'purged'
WHERE repository_id = <repository_id> AND generation = <generation> AND state = 'fenced';
```

- A fence does not change the policy epoch. A query pinned to the snapshot checks its state again as the last read of its transaction, so a fence that commits while the query runs drops every item with the gap `snapshot_fenced`. A query that names neither `snapshot` nor `revision` reads the newest default-branch generation (`is_default`) that is still `ready`; if that generation is fenced while the query runs, the query keeps the evidence it found itself, drops the neighbors and adds the gap `relations_unavailable`.
- Nothing goes back: a fenced snapshot cannot become ready again, and no snapshot row can be deleted. To serve again, ask for a new rebuild.
- Purging changes only the state. The relations of a purged generation stay in `relations` (see known limits).
- The relations of revoked evidence leave every generation, fenced and purged ones included, through the revocation's purge job.
- The answer of `/v1/rebuild` lists `sources`: the cursor (`seq` and position) of each binding that had one when the generation was made. Compare it with what the connector says it has sent before you trust the generation: a binding that is missing or behind has not finished its pass. Later, as `kb_owner` (**manual**): `SELECT b.binding_key, ss.seq, ss.position FROM snapshot_sources ss JOIN source_bindings b ON b.binding_id = ss.binding_id WHERE ss.repository_id = <repository_id> AND ss.generation = <generation>;`. Only an operator gets this list; a reader never sees binding names or positions.

### Maintainer rights

- **Code.** `.github/CODEOWNERS` makes the lead maintainer in [MAINTAINERS.md](../MAINTAINERS.md) the owner of every path, `migrations/` and `contracts/` included. Changes go through a pull request to `main` and are squash merged ([CONTRIBUTING.md](../CONTRIBUTING.md)).
- **Contract.** A minor change needs schema, Rust types, an example and parity tests in one PR. A major change needs a new `v2/` directory and a coordinated client update ([ADR 0002](adr/0002-versioned-contract.md)).
- **Runtime.** Only `kb_owner` creates repositories, bindings and clients, sets a binding's recipient rules, source capabilities (`supports_backfill`, `supports_deletion_lookup`, `supports_permission_recheck`) and freshness limit, sets a client's purposes and audiences, and runs migrations. Day-to-day operation does not need its credentials; keep them apart from those of `kb_api` and `kb_worker`.

### Known limits

- The revocation ledger is in the same database as the data (C10, above).
- A restore is declared by the operator and not detected: an undeclared restore serves, and the source recheck before a restore is lifted is a statement by the operator (`--sources-rechecked`) until a connector can do it (#153). See [Restore detection: options considered](#backup-and-restore).
- The policy epoch is per repository, not per source object or scope.
- Two ingest batches can wait for each other's row locks in `acl_state` (a derived item locks its bases' rows; a tightening locks the items built from them). PostgreSQL then ends one with a deadlock (SQLSTATE `40P01`) and rolls back the whole batch. `POST /v1/ingest` answers that, and a serialization failure (`40001`), with `503` and `Retry-After: 1`, and nothing of the batch is written. A connector must send the same batch again on `503`; a repeat is safe because an item with the same identity and digest is `unchanged`.
- A permission check that tightens an item pushes the new level to every item built from it, in the same transaction, and the rows it raises stay locked until the batch commits. Measured (same setup as the 0008 numbers above): about 15 ms for a chain of depth 50 or an item with 100 derivatives, about 1.2 s when 10,000 derivatives rise (either 10,000-item shape), and 3 to 15 ms when the level does not rise. Nothing is optimised yet, because no connector exists to show how large real lineages get; measure again with real lineage sizes once one does. If the large case matters, the first suspect is `acl_stricter`: 0008 pins it with `SET search_path`, so PostgreSQL cannot inline it. That is not measured here.
- There is no endpoint to register repositories, bindings or clients, and no org operator endpoint for inventory or health.
- All client kinds share the `kb_api` role. A defect in the service's role check is not stopped by the database.
- A code edge counts only in a generation built for its revision. Connectors must send code evidence and its claims again at every SHA that a snapshot should cover.
- A generation ends at an exact number (`cutoff_seq`), and its rebuild pays for it: the request takes the repository's exclusive lock, which waits for the batches in flight and holds every ingest batch of that repository behind it until the rebuild commits (a revocation does the same). The wait is as long as the slowest batch in flight. Measured with 4 writers that send 50-item batches without pause, in a debug build on a laptop with PostgreSQL in Docker (`db_snapshot_sources::the_wait_of_a_rebuild_for_the_batches_in_flight`, ignored by default): a rebuild took 4 ms at the median with no writer, and 720 ms at the median and 1.0 s at most with them; a batch took 270 ms at the median before the rebuilds and 620 ms at the median while one came every 250 ms. There was no worker contention (no `index` or publish job holding the shared lock) and no checkpoint lock (the writers sent no checkpoint), so a real mix waits at least as long. It is not measured in production. The wait is bounded: a rebuild that does not get the lock in 5 seconds (`lock_timeout`) writes nothing and answers `503` with `Retry-After: 1`; send it again.
- `ingest_seq` is an order of writing, not a count: a rolled-back write leaves a gap, and rows of other repositories take numbers too. The sequence is in the database, so a restore brings it back to its value at the backup. The rows written after the backup are lost with their numbers, and new rows take those numbers again; no generation that survives the restore can hold one of them, because its `cutoff_seq` is at most the value at the backup.
- A generation made before migration 0010 has no `snapshot_sources`: its cursors were not recorded. Its cutoff number was derived from its time, so one second counts as one step and it holds exactly the rows it held before. Only a generation from a rebuild after 0010 has an exact end.
- The cursors of a generation say that the batches up to them are in it. They do not say that a connector has finished reading its source: a rebuild asked for while a connector is in the middle of a pass gives a generation that ends at the last committed batch.
- The exact end holds only if every insert into `evidence` and `claim_sets` happens while the repository's shared lock is held, as `write_batch` does. The database does not enforce it (comments mark the two insert points in `db/evidence.rs` and `db/candidates.rs`), so a new writer that skips the lock can commit a row below a generation's cutoff after that generation was made.
- `kb_api` writes `snapshot_sources` itself, copying `sync_cursors`, and is trusted with that as it is with the evidence it ingests. The database keeps the rows from changing afterwards (no role may update or delete one); it does not check them when they are written.
- A build is one transaction, and its end takes the repository's shared lock, so a revocation waits for the tail of a build in progress.
- The binding a rebuild names is recorded only; every build covers the whole repository.
- Fence and purge are owner SQL only, and purging a snapshot does not delete its relations yet.
- A rebuild without `"default": true` is never read by a query that names no snapshot. Until the first `default: true` rebuild after an upgrade or a restore, those queries read an older default generation, or none.
- **Upgrading to migration 0007.** The migration marks every existing snapshot default, including one that was built for a pull request head before the upgrade, so an unpinned query may still read such a snapshot. After upgrading, send one rebuild of the default branch with `"default": true`: it is the newest default generation, so unpinned queries move to it. Switch rebuild automation to send `default: true` before the deploy (a service older than 0007 ignores the unknown field).
- **Correcting the flag.** `snapshots.is_default` is the one column of a ready snapshot that `kb_owner` may still change; the lifecycle trigger does not guard it, and `kb_api` and `kb_worker` cannot update it. To take a pull request snapshot out of the unpinned read, or to put a default one back: `UPDATE snapshots SET is_default = false WHERE repository_id = <id> AND generation = <n>;` (or `true`). It changes what unpinned queries read on the next query, with no rebuild.
- A binding is behind in its sync when its cursor never advanced or last advanced more than `freshness_limit_seconds` (default 86,400, one day) ago; the clock is the database's and the time is the `updated_at` of its `sync_cursors` row (migration 0011). A query that covers the repository names each such binding the reader may see in `gaps` (`sync_never binding=<key>` or `sync_stale last_sync=<time> binding=<key>`, see [contracts/README.md](../contracts/README.md)); at most 32 are named and the rest are counted in `sync_more count=<n>`. A revoked binding is not named (its cursor never moves again). A query with `as_of` or pinned to a snapshot or revision is historical and carries no sync gaps. The owner sets `freshness_limit_seconds` to NULL for a binding that should not be tracked. Source capabilities are owner-set and default to false; nothing reads them yet.
- **A quiet source.** The time of the last sync moves only when a cursor advances. A connector that polled and found nothing sends an advance-only batch (no items, no deletes, a checkpoint with `advance_to`), which writes nothing and moves the cursor and its time, so the binding stays fresh. Without it a source with no changes looks stale once its limit passes.
- **Upgrading to migration 0011.** Every existing binding gets the default limit, so a binding whose connector does not send checkpoints yet (its cursor never advances) shows `sync_never` in every answer, which is then never `complete`. Run `kb-migrate` first (the column exists only after 0011), then, as `kb_owner` and before starting the new `kb-api`, set `freshness_limit_seconds` to NULL for each binding where that is not wanted; set it again once its connector sends checkpoints.
- A query returns at most 50 neighbor items, one hop away; when that cap cuts some off, the answer has the gap `relations_truncated`.
- At most 1,000 outgoing-edge evidence rows per query are followed; beyond that the rest are not followed and the answer has the gap `relations_truncated`. The cut is by evidence ID, and only edge evidence that passes the sharing rules for the request's recipients counts toward the 1,000, so the gap never reveals edges the recipients may not be told about.
- Not measured: the cost of the newest-claim-set query of a build and of the neighbor query.
- No connector exists, so a stale permission is denied but never rechecked live against a source.
- There is no cache.
- Every request that carries a checkpoint, a fence check too, takes a per-binding advisory lock (after the repository's shared lock, before the cursor row), so two such requests of one binding run one after the other for the length of a batch. Requests of other bindings, and requests without a checkpoint, do not wait for it. The insert of a first cursor row is a second line of defence behind it.
- A revoked binding is refused `403` by `POST /v1/checkpoint` as by ingest: the position is written by the connector and may carry source information, and a revocation covers what is derived from the binding. Its cursor row stays.
- `sync_cursors.updated_at` is the start of the transaction cut to the second, like the other times.
- The append-only triggers stop accidents, not a table owner who disables them.
- The lineage walk holds an exclusive lock per repository; its production cost is unmeasured.
- A customer-hosted installation repeats every upgrade, migration, backup and recovery drill ([ADR 0001](adr/0001-standalone-kb-service.md)).

## 繁體中文

給負責部署、升級或還原服務的人。內容以 migration 0001–0005 和 #54 時的 `crates/kb-service` 程式為準。標成**手動**的步驟沒有自動化，也沒有測試。

### 元件

| 執行檔 | 角色 | 環境變數 | 說明 |
|---|---|---|---|
| `kb-migrate` | `kb_owner` | `KB_OWNER_DATABASE_URL` | 套用建置時內嵌的 migration，完成後結束 |
| `kb-restore` | `kb_owner` | `KB_OWNER_DATABASE_URL` | 還原時維運人員用的指令：`export <檔案>`、`quarantine`、`replay <檔案> [--confirm-current] [--sources-rechecked] [--reserve-generations <n>]`、`status`（見[備份與還原](#備份與還原)） |
| `kb-worker` | `kb_worker` | `KB_WORKER_DATABASE_URL` | 處理 `outbox` 裡的 `index`、`purge` 和 `build_snapshot` 工作。可以同時跑多個：工作用 `FOR UPDATE SKIP LOCKED` 認領，有測試同時跑兩個 |
| `kb-api` | `kb_api` | `KB_API_DATABASE_URL`、`KB_API_LISTEN`（預設 `127.0.0.1:8080`）、`KB_QUERY_MAX_MS`（預設 `5000`） | 提供 `POST /v1/query`、`/v1/ingest`、`/v1/checkpoint`、`/v1/revoke`、`/v1/rebuild` |

`kb-api` 和 `kb-worker` 收到 SIGTERM 或 ctrl-c 會正常結束。`kb-api` 不處理 TLS，也沒有標頭讀取逾時、連線數上限和流量限制。前面的反向代理一定要做這四件事。

### 部署

1. **建立角色和資料庫，只做一次。** 三個可登入的角色 `kb_owner`、`kb_api`、`kb_worker`，用部署環境自己的認證方式；資料庫的擁有者是 `kb_owner`；`PUBLIC` 在資料庫上什麼權限都沒有，只有這三個角色有 `CONNECT`；schema `public` 的 `CREATE` 只給 `kb_owner`。`scripts/db/init-roles.sql` 列出了這些語句，但它建的角色沒有密碼，只能用在本機開發和 CI。
2. **跑 migration。** 執行 `kb-migrate`。再跑一次什麼都不會改。sqlx 跑 migration 時會鎖住資料庫，兩個同時跑也不會重複套用。每個檔案各自在一個交易裡執行，失敗就回復那個檔案並停下。有兩個 migration 會刻意拒絕執行：
   - 0001：`kb_api` 或 `kb_worker` 還能在 schema `public` 建立物件（跳過了步驟 1；PostgreSQL 14 以前的版本只有 superuser 能撤掉這項權限）。
   - 0003：既有的 `evidence.derivation` 指向不存在的證據、別的 repo 或 binding 的證據，或指向自己。錯誤訊息只有筆數；修好資料再跑一次。
3. **先啟動 `kb-worker`，再啟動 `kb-api`。** 兩者啟動時都不檢查 schema 版本。啟動新版執行檔前，要先跑新版的 `kb-migrate`，否則查詢碰到還不存在的欄位就會失敗。
4. **用 `kb_owner` 登記 repo、binding 和用戶端。** 這些沒有端點可用。用戶端那一列只存 token 的 SHA-256。新資料一律從最嚴格的預設值開始：binding 不允許外部模型、沒有模型區域；用戶端在 owner 列出之前，用途和收件對象一個都不能用。

### Migration 只能往前

- 沒有 down migration。`migrations/` 只有往前的檔案，每個檔案都寫明「Forward only」。
- 已經套用的檔案不要改。已套用 migration 的 checksum 和檔案不同時，sqlx 會拒絕執行（`VersionMismatch`）。要改就新增一個編號的檔案；0004 和 0005 開頭都註明不修改之前的檔案。
- 舊版 `kb-migrate` 遇到資料庫裡有它不認得的 migration 會拒絕執行（`VersionMissing`）。不要關掉這個檢查。
- 有些步驟跑回舊程式也還原不了。例如 0002 把 `source_bindings.purpose` 複製到新的 `purposes` 清單後，就刪掉了舊欄位。
- 0008 會把現有衍生關係中，衍生證據的敏感度提高到基礎證據的級別。它只更新級別會升高的 `acl_state` 資料列，每列最多四次，每個基礎證據只查一次索引，不會重寫任何資料表。這些資料列在 migration 提交前一直被鎖住，碰到它們的寫入會等待，所以跟其他 migration 一起在維護時段執行。用大約一萬筆合成資料量過（issue #133，`db_lineage_push_perf`；Apple M2、本機 Docker 的 PostgreSQL 17，取 5 次的中位數）：扇出 100、深度 2 的樹，沒有資料要提高時 0.6 秒，每一筆都要提高時 1.6 秒；50 層、每層 200 筆、第一層以下每筆有兩個基礎證據的情況，分別是 2.3 秒和 3.5 秒。這些時間包含 0008 和 0009；空資料庫跑這兩個要 0.03 秒。
- 0009 只新增 `sync_cursors` 這個資料表（[ADR 0004](adr/0004-sync-cursors.md#繁體中文)），就 schema 而言，只回退執行檔是安全的。**柵欄的風險。** 比 0009 舊的 `kb-api` 會忽略匯入請求裡不認得的 `checkpoint` 欄位：不加柵欄就寫入項目、不移動游標，回應也沒有 `checkpoint`。不會有任何錯誤。connector 送出帶 checkpoint 的請求後，如果回應沒有它，就必須停下來（契約規定），所以 connector 執行中回退執行檔，它在下一個批次就會停下來；那一個批次的項目已經寫入，重送也是安全的。不要讓舊的 `kb-api` 和依賴游標的 connector 一起跑，並且先啟動新的 `kb-api`，再啟動會送 checkpoint 的 connector。
- 0012（#148，[ADR 0006](adr/0006-delete-tombstones.md#繁體中文)）放寬 `revocations` 的檢查（新增 target `delete`）並加一個索引，不會重寫任何資料列。**只把執行檔退回比 0012 舊的版本是不安全的。** 舊版的 `revoke_if_covered` 不認得 `delete` 那些列，所以已刪除物件的遲到舊寫入會以有效狀態存下來、讀得到。舊版 `kb-api` 也會忽略匯入請求的 `deletes`（和 0009 的柵欄風險一樣：它寫入項目、推進游標，回應卻沒有 `deletes`），所以要先啟動新的 `kb-api`，connector 才能送刪除。混用期間過後，connector 要把受影響那幾頁的刪除再送一次（做法見契約）；在那之前，已刪除的物件仍然查得到。重送一個已經記錄過的刪除，不會為這次重複新增紀錄列，但會走訪已記錄那一列涵蓋的範圍，所以舊版存成有效狀態的那種寫入會被清除；有標記到東西時回應 `deleted`，沒有東西可標記時回應 `unchanged`。退回 0012 只能連同捨棄 delete 那些列的還原一起做，不能單獨退。
- 0010（#6）會把 `evidence` 和 `claim_sets` 的每一列重寫一次，替每一列補上 `ingest_seq`：同一秒的資料列共用一個編號，所以現有的每個快照包含的資料列和以前完全相同。它還新增 sequence `ingest_seq`、資料表 `snapshot_sources`，以及在這兩張被重寫的表上各加一個索引。`ALTER TABLE ... ADD COLUMN` 在 migration 提交前，對 `evidence`、`claim_sets` 和 `snapshots` 持有 `ACCESS EXCLUSIVE` 鎖，所以不只寫入，查詢的讀取和 worker 也都會等待，建立索引時也會擋住寫入；請在維護時段執行，並先停掉 `kb-api` 和 `kb-worker`。還沒有在大型資料庫上量過時間。**`kb-api` 和 `kb-worker` 要一起回退，或都不回退。** 比較舊的 `kb-api` 仍然能寫入（欄位預設值會補上 `ingest_seq`），但它要求的世代沒有取排他鎖、也沒有 `snapshot_sources`；而 0010 的 worker 是用 `cutoff_seq` 讀這個世代，所以當時進行中的批次可能在裡面，也可能不在（取決於批次是在 worker 建置之前還是之後提交），指定世代的查詢仍會回傳該批次的證據，但沒有它的關係邊。世代也不會列出任何來源。兩個版本並存期間不要要求重建。
- 0013（#149）只新增一列資料的 `service_state` 資料表，也就是還原隔離。**隔離的風險。** 比 0013 舊的 `kb-api` 不會讀它，會對外提供隔離中的資料庫。資料庫處於隔離中、或即將還原時，不要把 `kb-api` 退到 0013 之前；先還原、重播，之後才換執行檔。

為了保留回退的可能，會破壞相容性的 schema 變更要分兩個版本做：先新增（新欄位、新資料表，新舊程式都讀得懂），等到執行中的程式都不再讀舊的部分，再移除。

### 回退

1. **預設往前修。** 出一個新的 migration 和新的執行檔。
2. **只回退執行檔。** 前提是舊版之後的每個 migration 都只有新增，而且舊程式會略過這些新增的部分。回退前先逐一檢查中間的 migration。0007 只新增一個欄位和一個索引，可以安全地只回退執行檔，但有一個影響：舊版 `kb-api` 接受的預設分支重建會被存成非預設（舊版忽略 `default`），所以換回新版執行檔後，要再對預設分支送一次帶 `"default": true` 的重建（或用[快照](#快照)裡的 owner SQL 修正旗標）。對 `kb-worker` 來說，0005 不符合這個前提：#54 以前的 worker 認定 `outbox.evidence_id` 一定有值，所以只要有重建排進 `build_snapshot` 工作，舊 worker 每次認領到那一列都會失敗，排在它後面到期的工作（包括 purge）全部卡住。
3. **schema 要回退，只能還原備份。** 沒有別的方法。還原要遵守下面的撤權規則，所以 schema 回退同時也是一次撤權重播。

### 備份與還原

資料庫裡有來源內容（`evidence.body`）、token 雜湊、衍生關係和撤權紀錄。每份備份都要當成客戶資料處理：區域、保存期限和加密都和資料庫本身一樣。備份、dump 和連線字串都不能放進這個 repo。

**還原前的條件。** 三個角色要先建好，因為權限設定裡寫著它們的名字。要還原到跑 migration 時的同一個 schema 名稱（部署環境是 `public`）。trigger 和 purge 函式建立時，把 schema 名稱直接寫進了函式內容和 `search_path`，換成別的名稱還原，它們仍會指向原本的 schema。

**撤權規則（決策 C10）。** 還原絕對不能讓已撤銷的內容回來，也不能丟掉備份之後新增的撤權紀錄。撤權紀錄指的是 `revocations` 和 `revoked_evidence`；重播時沿著走的是衍生關係（`evidence_basis`）。已決定的程序是：先在隔離狀態下還原，重播目前的撤權紀錄，逐一向來源重新確認每個 binding 的權限，之後才開放查詢。如果無法確認備份之後的撤權紀錄是完整的，還原的資料就一直保持隔離。

**目前狀況。** 匯出、隔離和重播已經實作，就是 `kb-restore` 執行檔和 `service_state` 資料表（migration 0013，#149）。撤權紀錄仍和資料在同一個資料庫，每次完整備份都會包含它，所以不照下面的程序、直接還原舊備份，會讓之後撤銷的證據連同內文、搜尋索引、候選邊和關係邊一起回來，各 repo 的 `policy_epoch` 和 `last_generation` 也會變小。備份之後才封存或清除的快照，會回到備份當時的狀態，可能又是 `ready`。下面標為**手動**的步驟（快照、世代編號、權限重新確認）沒有自動化，也沒有測試。

**同步游標（owner 於 2027-01-02 在 #6 簽核）。** `sync_cursors` 在同一個資料庫裡，還原會讓每個游標回到備份當時的狀態，這是刻意的。connector 讀游標（`POST /v1/checkpoint`），發現比自己記得的舊，就以服務的值為準，從那個位置重新讀來源。它重送的項目是安全的：身分和摘要相同的項目是 `unchanged`，宣告和最新宣告集合相同就不寫，權限重新檢查只會收緊。撤權紀錄會先重播（見下面的程序），所以備份之後才撤銷的物件，再送來的證據一寫入就是已撤銷，內容不會回來。connector 的 `after` 比還原後的 `seq` 大時，會收到一次 `409`，之後從它讀到的值接續。另一種做法是讓游標不跟著還原、保留正式環境的值，但這會跳過還原時遺失項目的那幾頁，所以不採用。還原也會讓編號對不上：還原後的那一列可能把 `seq` 5 對到某個位置，而正式環境早已把 `seq` 5 發給另一個位置，所以同一個 `seq` 可能代表兩個位置；connector 只能把 `seq` 當成它當下讀到的那一列的柵欄，不能拿它當位置的名字。

**怎麼知道這是還原。** 資料庫自己無從得知它被還原過；備份也不能帶著「隔離中」的標記，否則正式資料庫也會被標上。所以由維運人員宣告：用 `kb_owner` 執行 `kb-restore quarantine`，把 `service_state.quarantined` 設為真，之後 `kb-api` 對每個請求（不論有沒有通過驗證）都在讀取內容之前回 `503` 和 `{"error":"quarantined"}`。讀不到這個狀態時也一樣拒絕。`kb-worker` 不讀它，purge 工作照常執行。這個做法的風險是：標記靠維運人員執行。還原完成後，要在 `kb-api` 有機會連上這個資料庫之前，先做這一步。

**撤權紀錄副本。** 在正式資料庫上用 `kb_owner` 執行 `kb-restore export <檔案>`，會把 `revocations` 寫進一個新檔案（權限 0600，已存在的檔案不會被覆蓋）。檔案列出每個 repo 和它的 `policy_epoch`，以及每一列紀錄的 binding key、target（`binding`、`object` 或 `delete`）、物件（`delete` 沒有 revision）、原因、`effective_at`（`delete` 的是 `observed_at`）和 epoch。`revoked_evidence` 刻意不匯出：那是撤權時沿衍生關係走出來的結果，而重播會在還原後的衍生關係上重新走一次，那才是有用的結果；備份之後才寫入的證據不在還原後的資料庫裡，也沒有可以對應的列。檔案要放在資料備份之外，並當成備份處理，因為原因欄位是人寫的文字。請定期匯出，還原前也再匯出一次。

**經過審查的例外：不匯出 `revoked_evidence`。** C10 的規則提到兩個資料表。副本只有 `revocations`，重播會用和當初撤權相同的程式（同一套衍生關係走訪），在還原後的衍生關係上重新推導 `revoked_evidence`。就重要的部分而言，保證是一樣的：還原後的資料庫裡，凡是被某一列撤權紀錄涵蓋的證據，都會標成已撤銷並排入 purge，讀取端看不到它。把那些列直接複製過來沒有額外好處：它們指向正式資料庫的證據 ID，還原後的資料庫未必有，插不進去；衍生關係不同時，還可能標錯對象。備份裡沒有的證據不存在，也就不會被提供出去；connector 再送來時，匯入會拿還原後的撤權紀錄檢查它。測試：`a_replay_derives_revoked_evidence_again_from_the_restored_lineage`。

**還原偵測：考慮過的做法。** (1) *人工宣告*（採用）：維運人員執行 `kb-restore quarantine`。任何備份工具、PITR 和磁碟快照都適用，也不需要資料庫以外的東西。缺點在維運人員：沒宣告的還原會直接對外服務。(2) *外部指紋*：把 token 或資料庫身分存在資料庫以外（或用 PostgreSQL 的 `system_identifier`），`kb-api` 啟動時比對，不同就隔離。它抓得到沒宣告的還原，但需要第二個持久的儲存，那個儲存自己也要備份、要保持一致；實體還原或磁碟快照的 `system_identifier` 不會變；而且多了一個會出問題的元件。(3) *`kb-api` 裡的高水位*：記住看過的最高 epoch，資料庫顯示的比它低就隔離。它抓得到在執行中的 `kb-api` 底下還原舊備份，抓不到重啟之前或還原到新主機的情況。決定：目前維持人工宣告，因為簡單，而且兩個替代做法單獨都補不上這個缺口。風險已接受，列在已知限制（#153）；補償做法：步驟 1 把宣告放在最前面，`kb-restore status` 可以看狀態。

**程序**（步驟 1 到 3 和 8 是指令；步驟 4 和 7 為手動，沒有自動化，也沒有測試；步驟 5 和 6 由步驟 8 以從嚴的做法代為完成，前面可以先手動做比較精確的版本）：

1. 還原到用戶端連不到的資料庫，然後執行 `kb-restore quarantine`。之後才（需要的話）在那裡啟動 `kb-api`。早於 migration 0013 的備份沒有 `service_state` 資料表：先在還原後的資料庫跑 `kb-migrate`，再執行 `kb-restore quarantine`，兩者之間不要啟動 `kb-api`（已有這個 migration 但還沒標記的 `kb-api` 會對外提供服務）。比 0013 舊的執行檔完全無法隔離：不要在它們之下還原（見[Migration 只能往前](#migration-只能往前)裡 0013 的說明）。`kb-worker` 可以跑，讓備份裡還沒做完的 purge 工作做完。
2. 取得撤權紀錄副本。連得到正式資料庫時，先停止並排空它上面所有會寫入撤權紀錄的來源（見步驟 8：要停掉正式的 API，以及其他會寫入撤權或刪除的東西，不能只停用 policy 用戶端），再執行 `kb-restore export <檔案>`。連不到，就用你保存的最新副本；除非你能說明它就是最新的撤權紀錄，否則不要帶 `--confirm-current`。兩者都沒有，就停在這裡，資料保持隔離。
3. 執行 `kb-restore replay <檔案>`。它逐一處理每個 repo，依 epoch 順序，重播所有 epoch 大於還原後 `policy_epoch` 的紀錄列，每一列都走當初寫入它的那段程式：target 是 `binding` 或 `object` 的走一般的撤權流程；target 是 `delete` 的（#148，[ADR 0006](adr/0006-delete-tombstones.md#繁體中文)）走刪除流程（和帶 `deletes` 的 `POST /v1/ingest` 是同一段程式，`observed_at` 用那一列原本的 `effective_at`）。兩者都會沿衍生關係找出衍生證據、排入相同的 purge 工作；每筆會取得新的 `recorded_at`，epoch 和原本相同。不需要手動送 `POST /v1/revoke` 或 `POST /v1/ingest`，只用 owner SQL 插入紀錄列也永遠不夠。如果某個刪除不會新增紀錄列（它的時間已被還原後紀錄裡較早的刪除涵蓋，也沒有標到新的內容），它就拿不到原本的 epoch：重播會以 epoch 不符停下來，資料庫維持關閉。不帶 `--confirm-current` 時它絕不解除隔離，只會列出卡住的原因。解除隔離時結束碼是 `0`，沒解除時是 `2`。下列情況會維持隔離：副本沒有這個 repo、副本的 epoch 比還原後的還低（比備份還舊）、副本中間缺了某個 epoch、某筆撤權指向備份裡沒有的 binding（備份之後才建立的 binding；它之後的撤權要等，因為 epoch 是接續的）、備份裡已有的某筆撤權和副本同一個 epoch 的那筆不同（歷史不同：只數 epoch 不夠）、或重播的撤權會取得不同的 epoch（有別的寫入者先一步；它什麼都不寫）。同一個資料庫同一時間只能跑一個重播，第二個會被拒絕。備份之後才建立又被撤銷的 binding，一律讓資料庫維持關閉：照設計就是從嚴處理，因為還原後的資料庫放不下那一列撤權紀錄。副本裡有撤權歷史、但還原後的資料庫沒有的 repo（備份之後才建立）也會卡住，要先建立它和它的 binding，再重跑；沒有歷史的新 repo 不會卡住。資料庫沒有處於隔離時，重播會拒絕執行，也不寫入任何東西；重播進行中收到 `kb-restore quarantine`，它會等重播結束，所以最後資料庫是隔離的。可以重複執行：每個 repo 從自己目前的 epoch 接著做。
4. 等到 `SELECT count(*) FROM outbox WHERE kind = 'purge' AND state <> 'done'` 變成 0。有 `failed` 的列就查原因（見 [outbox 工作](#outbox-工作)）。步驟 3 提交時撤權就已經生效（讀取時會排除已撤銷的證據），所以這一步只是確認內文都已刪除，不必等它做完才做步驟 8。
5. 快照狀態（步驟 8 會以從嚴的做法代為完成：把還原後所有 `building` 或 `ready` 的快照都封存；下面比較精確的做法需要正式資料庫，是選擇性的）。撤權紀錄副本只有 `revocations`，看不出備份之後哪些快照被封存或清除，只有正式資料庫看得出來。拿得到正式資料庫時，用 `kb_owner` 找出在正式資料庫是 `fenced` 或 `purged`、在還原資料庫卻是 `building` 或 `ready` 的快照，重新封存；原本已清除的，再標成清除（見[快照](#快照)）。拿不到，或無法確認它的快照資料表是完整的，就一律從嚴處理：把還原後所有 `building` 或 `ready` 的快照都封存，開放服務後再重新要求重建。重建預設分支要帶 `"default": true`，否則沒指定快照的查詢讀不到它（見[快照](#快照)）。
6. 世代編號（步驟 8 會代為完成：每個 repo 保留 `--reserve-generations <n>` 個編號，預設 10,000，並立刻封存；下面精確的做法是選擇性的）。還原讓每個 repo 的 `last_generation` 倒退，重建會重用正式資料庫已經發過的編號，釘在那個編號的重播會拿到另一個世代，而且沒有缺口。要求任何重建之前，用 `kb_owner`（屬於 `kb_owner`、不屬於 `kb_worker` 的登入）把編號保留下來並封存。拿得到正式資料庫時，先讀出各 repo 在那裡的 `last_generation`；能的話，先停掉正式服務上的重建要求（撤銷或停用呼叫 `POST /v1/rebuild` 的維運用戶端；編號是在要求提交時取得，不是 worker 建置時）再讀，因為讀完才提交的要求，會拿走還原後的資料庫之後又會發出的編號。停不下來，就在讀到的值上加一段足夠的餘裕（例如 10,000）。再插入佔位快照（`git_sha` 用任一個合法的 40 位十六進位字串），直到還原後的計數追上這個編號，然後只封存剛插入的那些世代，用編號範圍選，不用 `git_sha`，因為真正的建置也可能是同一個版本：

   ```sql
   INSERT INTO snapshots (repository_id, git_sha)
   SELECT <repository_id>, repeat('0', 40)
   FROM generate_series(1, <保留到的 last_generation> - <還原後的 last_generation>);

   UPDATE snapshots SET state = 'fenced'
   WHERE repository_id = <repository_id> AND state = 'building'
     AND generation > <還原後的 last_generation> AND generation <= <保留到的 last_generation>;
   ```

   拿不到正式資料庫時，改成保留一段比備份之後正式服務可能接受的重建次數更大的範圍（重建是維運人員發起的，例如每個 repo 保留 10,000 個編號），編號會跳號，這是預期的結果。每個保留的編號都是 `snapshots` 裡一列永遠刪不掉的資料，插入時每個編號也會更新一次 repo 那一列，所以範圍只要夠應付重建的頻率就好。保留範圍內的編號會回 `snapshot_fenced`，下一次真正的重建拿到範圍之後的編號。插入時編號由資料庫自己取，封存用的就是步驟 5 的一般封存，不需要繞過任何 trigger。
7. 逐一向來源重新確認每個 binding 的權限。目前還沒有 connector 能做這件事（#153），由 repo 負責人向來源負責人確認。確認後才在步驟 8 帶上 `--sources-rechecked`；沒帶的話，重播絕不解除隔離，並且會列出這個原因。
8. 最後才執行 `kb-restore replay <檔案> --confirm-current --sources-rechecked`。最後一次匯出之前，先停止並排空正式服務上所有會寫入撤權紀錄的來源：API 本身（`POST /v1/revoke` 的撤權，以及 connector 送來的帶 `deletes` 的 `POST /v1/ingest` 刪除，所以只停用 policy 用戶端並不夠）和其他會寫入撤權紀錄的東西；等已經受理的請求做完；並且在切換完成之前一直保持停止。匯出之後才提交的內容不在檔案裡，還原後的資料庫會把它當成可讀的內容提供出去。步驟 2 之後如果又有寫入，就再匯出一次；重播只會套用差異。`--confirm-current` 是維運人員聲明上述都做了、這份副本就是最新的撤權紀錄：檔案本身證明不了這件事。無法確認最新的撤權紀錄時，不要帶它。兩個旗標缺一個，重播都不會解除隔離。沒有任何卡住的原因時，會在一個交易裡、持有每個 repo 的排他鎖的情況下，把最後的 epoch 和撤權紀錄逐列與副本核對，封存快照、保留世代編號並解除隔離，之後用戶端才連得到 `kb-api`。沒解除，資料庫就維持關閉；照它列出的原因處理後再跑一次。`kb-restore status` 會印出 `quarantined` 或 `open`。

用戶端在還原前看過的 policy epoch，還原後可能再次出現，但內容不同。世代編號如果沒做步驟 6，也會這樣；做了之後，保留的編號都已封存，不會再給新的建置。用戶端不能跨還原用 epoch 當快取依據。

### Outbox 工作

工作失敗後依序等 5、10、20、40 秒重試，第 5 次失敗就不再重試。（程式裡等待時間上限是一小時，要把 `MAX_ATTEMPTS` 調高才會用到。）內文太長、無法建索引的，會直接以 `body_too_large` 失敗；關係邊太長、存不進去的，建置會直接以 `relation_too_large` 失敗。`last_error_code` 只會是固定的代碼，或 `db_` 加上 SQLSTATE，不會有來源文字，可以直接放上監控面板：

```sql
SELECT kind, state, last_error_code, count(*) FROM outbox GROUP BY 1, 2, 3;
```

purge 工作 `failed` 時，已撤銷證據的內文會留在資料庫裡（透過 API 仍然讀不到）。同一筆證據、同一種工作，服務不能再排第二個（`UNIQUE (kind, evidence_id)`），所以排除原因之後，要由 `kb_owner` 把那一列改回 `pending`、`attempts = 0`（**手動**）。

`build_snapshot` 工作在工作本身的交易裡建出一個世代：先寫入這個世代的關係邊，再取得 repo 的共用鎖（撤權取的是獨占鎖），清掉這個世代裡、建置期間撤銷的證據，最後把快照改成 `ready`。中途失敗時整個建置一起回復，重試會從頭開始，不會留下建到一半的世代。快照已經不是 `building` 的工作，直接標成完成，不再建置。每個世代只有一個建置工作（`repository_id` 和 `generation` 上有唯一索引）。

**建置永久失敗時**，快照會停在 `building`，不會用來回答查詢：指定這個快照的查詢回 `snapshot_unavailable`，沒指定的查詢繼續讀最新的 `ready` 預設分支世代。處理方式有兩種：排除原因後把工作改回 `pending`、`attempts = 0`（**手動**）；或是封存這個快照（見[快照](#快照)），再要求一次重建，新的建置會用下一個世代編號。封存後舊工作如果又跑起來，會發現快照已經不是建置中，直接標成完成。

### 快照

operator 用戶端用 `POST /v1/rebuild` 要求新的世代，由 worker 建置並發布。**重建預設分支必須帶 `"default": true`。** 沒指定快照的查詢，讀的是帶這個旗標的最新已就緒世代；請求沒寫 `default`（或寫 `false`）建出來的世代，只有指定它的查詢讀得到，這正是 pull request head 該有的行為。封存和清除沒有端點，要由 `kb_owner` 執行 SQL（**手動**）。狀態變更的 trigger 依執行者所屬的角色判斷，所以要用屬於 `kb_owner`、但不屬於 `kb_worker` 的登入帳號。

```sql
-- 讓一個世代不再回答查詢。建置中或 ready 的快照都可以。
UPDATE snapshots SET state = 'fenced'
WHERE repository_id = <repository_id> AND generation = <generation> AND state IN ('building', 'ready');

-- 把已封存的世代標成清除。
UPDATE snapshots SET state = 'purged'
WHERE repository_id = <repository_id> AND generation = <generation> AND state = 'fenced';
```

- 封存不會改 policy epoch。指定快照的查詢，在交易的最後一次讀取會再確認一次快照狀態，所以查詢途中封存生效，就丟掉所有項目，回缺口 `snapshot_fenced`。沒指定 `snapshot` 也沒指定 `revision` 的查詢，讀的是仍然 `ready` 的最新預設分支世代（`is_default`）；查詢途中這個世代被封存，查詢保留自己找到的證據，丟掉相隔一步的項目，並加上缺口 `relations_unavailable`。
- 狀態不能倒回：封存的快照不能再變回 ready，快照的資料列也不能刪。要重新提供服務，就再要求一次重建。
- 清除只改狀態，已清除世代的關係邊仍留在 `relations`（見已知限制）。
- 已撤銷證據的關係邊，會由撤權的 purge 工作從所有世代刪掉，封存和清除的世代也一樣。
- `/v1/rebuild` 的回應會列出 `sources`：每個在世代建立時已有游標的 binding，以及它的游標（`seq` 和位置）。相信這個世代之前，先拿它和 connector 自己說已送出的進度比對：缺少或落後的 binding 表示它還沒跑完。事後可以用 `kb_owner`（**手動**）查：`SELECT b.binding_key, ss.seq, ss.position FROM snapshot_sources ss JOIN source_bindings b ON b.binding_id = ss.binding_id WHERE ss.repository_id = <repository_id> AND ss.generation = <generation>;`。只有維運人員拿得到這份清單，讀取端看不到 binding 名稱和位置。

### 維護者權限

- **程式碼。** `.github/CODEOWNERS` 把所有路徑（包括 `migrations/` 和 `contracts/`）都指給 [MAINTAINERS.md](../MAINTAINERS.md#繁體中文) 裡的主要維護者。變更一律開 PR 到 `main`，用 squash merge 合併（[CONTRIBUTING.md](../CONTRIBUTING.md#繁體中文)）。
- **契約。** 小版本變更要在同一個 PR 裡改 schema、Rust 型別、範例和一致性測試。大版本變更要開新的 `v2/` 目錄，並和使用端協調更新（[ADR 0002](adr/0002-versioned-contract.md#繁體中文)）。
- **執行環境。** 只有 `kb_owner` 能建立 repo、binding 和用戶端，設定 binding 的收件規則、來源能力（`supports_backfill`、`supports_deletion_lookup`、`supports_permission_recheck`）和新鮮度上限，設定用戶端的用途、收件對象，以及跑 migration。日常維運不需要它的憑證；要和 `kb_api`、`kb_worker` 的憑證分開保管。

### 已知限制

- 撤權紀錄和資料在同一個資料庫（C10，見上文）。
- 還原由維運人員宣告，不是自動偵測：沒宣告的還原會直接對外服務；在 connector 能做之前，解除隔離前向來源重新確認權限，是維運人員的聲明（`--sources-rechecked`）（#153）。見[還原偵測：考慮過的做法](#備份與還原)。
- policy epoch 以 repo 為單位，不是以來源物件或範圍為單位。
- 兩個匯入批次可能互相等對方在 `acl_state` 上的資料列鎖（衍生項目會鎖住基礎證據的資料列；收緊某個項目則會鎖住由它衍生的項目）。這時 PostgreSQL 會讓其中一個以 deadlock（SQLSTATE `40P01`）結束，整個批次回復。`POST /v1/ingest` 對這種情況，以及 serialization failure（`40001`），回 `503` 並帶 `Retry-After: 1`，批次完全沒有寫入。收到 `503` 時，連接器要重送同一個批次；重送是安全的，因為同一個識別值和摘要的項目會回 `unchanged`。
- 權限檢查收緊某個項目時，會在同一個交易裡把新的級別推給所有由它衍生的項目，被提高的資料列會鎖到批次提交為止。量測結果（環境同上面 0008 的數字）：深度 50 的鏈，或一個項目底下有 100 筆衍生項目，約 15 毫秒；一萬筆衍生項目都要提高時約 1.2 秒（兩種一萬筆的形狀都是）；級別沒有提高時 3 到 15 毫秒。目前還沒有做最佳化，因為還沒有連接器，看不出實際的衍生關係會有多大；有了之後要用實際的規模再量一次。如果大型的情況會發生，最先該查的是 `acl_stricter`：0008 用 `SET search_path` 固定了它的搜尋路徑，PostgreSQL 就無法把它展開內嵌。這一點這裡沒有量。
- 沒有登記 repo、binding 或用戶端的端點，也沒有給組織管理者看盤點和健康狀態的端點。
- 所有用戶端類型共用 `kb_api` 角色。服務的角色檢查如果有錯，資料庫擋不住。
- 程式碼的關係邊只在依它的版本建置的世代裡才算。快照要涵蓋哪些 SHA，connector 就要在每個 SHA 重送程式碼證據和它的宣告。
- 世代的截止點是一個確切的編號（`cutoff_seq`），代價由重建請求承擔：它會取得該 repo 的排他鎖，等所有進行中的批次提交，並把該 repo 之後的匯入批次都擋在後面，直到重建提交（撤權也是這樣）。等待的時間就是進行中最慢的那個批次。量測條件：4 個寫入者不間斷地送每批 50 個項目，debug 建置，筆電上用 Docker 跑 PostgreSQL（`db_snapshot_sources::the_wait_of_a_rebuild_for_the_batches_in_flight`，預設不執行）：沒有寫入者時，重建的中位數是 4 ms；有寫入者時，中位數 720 ms、最長 1.0 秒；一個批次在重建開始前的中位數是 270 ms，每 250 ms 重建一次的期間是 620 ms。當時沒有 worker 的競爭（沒有 `index` 或發布工作持有共用鎖），也沒有 checkpoint 鎖（寫入者沒有帶 checkpoint），所以實際的混合負載等得至少一樣久。還沒有在正式環境量過。等待有上限：重建在 5 秒（`lock_timeout`）內拿不到鎖，就什麼都不寫，回 `503` 和 `Retry-After: 1`，重送即可。
- `ingest_seq` 是寫入的先後順序，不是計數：回滾的寫入會留下空號，其他 repo 的資料列也會用掉編號。sequence 在資料庫裡，所以還原會讓它回到備份當時的值。備份之後寫入的資料列連同它們的編號一起遺失，新的資料列會再用到這些編號；但還原後留下的世代不可能包含其中任何一個，因為它的 `cutoff_seq` 不超過備份當時的值。
- migration 0010 之前建的世代沒有 `snapshot_sources`：當時沒有記錄游標。它的截止編號是從時間推算出來的，所以一秒算一格，包含的資料列和以前完全相同。只有 0010 之後重建出來的世代，截止點才是確切的。
- 世代的游標只表示游標以前的批次都在這個世代裡，不表示 connector 已經讀完來源：connector 跑到一半時要求重建，得到的世代會停在最後一個已提交的批次。
- 確切的截止點成立的前提是：每一次寫入 `evidence` 和 `claim_sets`，都在持有 repo 共用鎖時進行（`write_batch` 就是這樣做）。資料庫不會強制這一點（`db/evidence.rs` 和 `db/candidates.rs` 的兩個 insert 處有註解提醒），所以新增的寫入者如果略過這把鎖，可能在世代建立之後，才提交一筆編號低於該世代截止點的資料列。
- `snapshot_sources` 是 `kb_api` 自己從 `sync_cursors` 複製寫入的，對它的信任和對它匯入的證據一樣。資料庫保證這些資料列事後不會被改（任何角色都不能 UPDATE 或 DELETE），但不會在寫入時檢查內容。
- 一次建置是一個交易，最後還要取得 repo 的共用鎖，所以撤權要等進行中的建置跑完最後一段。
- 重建請求帶的 binding 只做紀錄；每次建置都涵蓋整個 repo。
- 封存和清除只能由 owner 執行 SQL，清除快照目前也還不會刪掉它的關係邊。
- 沒帶 `"default": true` 的重建，沒指定快照的查詢永遠讀不到。升級或還原後，在第一次帶 `default: true` 的重建完成之前，這類查詢讀的是較舊的預設世代，或什麼都沒有。
- **升級到 migration 0007。** 這個 migration 把所有現有快照都標成預設，包括升級前為 pull request head 建的快照，所以沒指定快照的查詢仍可能讀到它。升級後請對預設分支送一次帶 `"default": true` 的重建：它會成為最新的預設世代，沒指定快照的查詢就會移過去。請在部署前先讓重建自動化帶上 `default: true`（早於 0007 的服務會忽略這個未知欄位）。
- **修正旗標。** `snapshots.is_default` 是已就緒快照裡唯一還能由 `kb_owner` 修改的欄位；生命週期 trigger 不管它，`kb_api` 和 `kb_worker` 不能更新。要讓 pull request 的快照不再被沒指定快照的查詢讀到，或把預設世代標回去：`UPDATE snapshots SET is_default = false WHERE repository_id = <id> AND generation = <n>;`（或 `true`）。下一次查詢就生效，不需要重建。
- binding 的同步落後，是指它的游標從未前進，或上次前進已經超過 `freshness_limit_seconds`（預設 86,400 秒，也就是一天）；時鐘是資料庫的，時間取自它在 `sync_cursors` 那一列的 `updated_at`（migration 0011）。查詢涵蓋的 repo 裡，每個落後、而且讀取者本來就看得到的 binding，都會列在 `gaps`（`sync_never binding=<key>` 或 `sync_stale last_sync=<時間> binding=<key>`，見 [contracts/README.md](../contracts/README.md)）；最多點名 32 個，其餘用 `sync_more count=<n>` 算個數。已撤銷的 binding 不點名（它的游標不會再動）。帶 `as_of` 或指定快照、版本的查詢屬於歷史查詢，不帶同步缺口。不想被追蹤的 binding，由 owner 把 `freshness_limit_seconds` 設成 NULL。來源能力由 owner 設定，預設都是 false，目前沒有程式讀它們。
- **安靜的來源。** 最後同步時間只在游標前進時更新。連接器輪詢後發現沒有變動，就送一個只推進游標的批次（沒有 items、沒有 deletes，checkpoint 帶 `advance_to`）：它什麼都不寫，只移動游標和時間，binding 就維持新鮮。沒有這個批次，沒有任何變動的來源一過上限就會被當成過期。
- **升級到 migration 0011。** 所有現有的 binding 都拿到預設上限，所以連接器還沒送 checkpoint 的 binding（游標從不前進）會在每次回覆裡出現 `sync_never`，回覆也就永遠不是 `complete`。先跑 `kb-migrate`（這個欄位要跑完 0011 才有），再用 `kb_owner` 在啟動新版 `kb-api` 之前，把不想被回報的 binding 的 `freshness_limit_seconds` 設成 NULL，等它的連接器開始送 checkpoint 再設回來。
- 一次查詢最多回 50 筆相隔一步的相鄰證據；上限截掉部分證據時，回覆會帶缺口 `relations_truncated`。
- 每次查詢最多追 1,000 筆出發邊證據；超過的邊不追，回覆帶缺口 `relations_truncated`。依證據 ID 截斷，只有通過這次請求收件對象分享規則的邊證據才計入這 1,000 筆，所以缺口不會透露收件對象不該知道的邊。
- 還沒量過：建置時找最新宣告集合的查詢，以及相鄰證據查詢的成本。
- 還沒有 connector，權限過期時只會拒絕，不會即時向來源重新確認。
- 沒有快取。
- 每個帶 checkpoint 的請求（只檢查柵欄的也一樣）都會取 binding 層級的 advisory lock（在 repo 的共用鎖之後、游標那一列之前），所以同一個 binding 的兩個這類請求會一個接一個執行，各等對方一個批次的時間。其他 binding 的請求，以及沒帶 checkpoint 的請求，都不用等它。第一列游標的 insert 是它後面的第二道防線。
- 已撤銷的 binding 呼叫 `POST /v1/checkpoint` 會和匯入一樣回 `403`：position 是 connector 寫的，可能帶著來源資訊，而撤權涵蓋從這個 binding 衍生的內容。它的游標那一列仍然保留。
- `sync_cursors.updated_at` 是交易開始的時間，取到秒，和其他時間一樣。
- 只能新增的 trigger 防的是失誤，擋不住會停用 trigger 的資料表擁有者。
- 尋找衍生證據時，每個 repo 會持有一個獨占鎖；正式環境的成本還沒量過。
- 客戶自架時，每次升級、migration、備份和復原演練都要每套各做一次（[ADR 0001](adr/0001-standalone-kb-service.md#繁體中文)）。
