# Permission matrix and data lifecycle

[English](#english) · [繁體中文](#繁體中文) · [Design index](README.md) · [Data flow](data-flow.md) · [Operations](operations.md) · [Issue #3](https://github.com/libterty/knowledge-platform/issues/3)

## English

What the code allows today, who can do what and what happens to each kind of stored data, as of migrations 0001–0008. This page was written from the code, the migrations and the tests, not from the design. Where a rule is enforced by code but no test covers it, the cell says **no test**. Where the behaviour could not be confirmed, it says **unverified**. The design goals are in [Isolation](01-foundations.md#isolation); the decisions are in [ADR 0003](adr/0003-permission-and-revocation.md).

How to read the evidence: paths without a `crates/` prefix are under `crates/kb-service/`. `file.rs:N` is the line where the rule starts. `test_file::test_name` is a test in `crates/kb-service/tests/` (database tests, run by `make db-test`); `share::tests::…`, `auth::tests::…` and `ingest::tests::…` are unit tests in `src/`.

### Principals

| Principal | What it is | Bound to | Evidence |
|---|---|---|---|
| Connector | a row in `api_clients`, kind `connector` | one binding | `auth.rs:22`, `auth.rs:72` |
| Reader | kind `reader` | one repository, plus its lists of purposes and audiences | `auth.rs:25`; `migrations/0002_access.sql:36` |
| Policy | kind `policy` | one repository | `auth.rs:32`; `migrations/0003_revocation.sql:20` |
| Operator | kind `operator` | one repository | `auth.rs:34`; `migrations/0005_snapshots.sql:246` |
| `kb_owner` | database role that runs `kb-migrate` and owner SQL | everything | `migrations/0001_core.sql:11`; [operations](operations.md#deploy) |
| `kb_worker` | database role of `kb-worker` | the outbox | `migrations/0001_core.sql:279` |
| `kb_api` | database role of `kb-api`, shared by all four client kinds | — | `http/mod.rs:49` |
| Org operator, publisher | in the design table of [Isolation](01-foundations.md#isolation) | — | **not implemented**: no kind, no endpoint |

A client is found by the SHA-256 of its bearer token (`auth.rs:95`). Its tenant and its binding or repository come from that row, never from the request (`auth.rs:64`). A client whose binding or repository belongs to another tenant is not authenticated (`db_auth::a_client_whose_target_is_in_another_tenant_is_not_authenticated`). A row whose kind does not fit its columns gives no principal (`auth::tests::a_client_row_that_does_not_fit_its_kind_has_no_principal`). There is no per-person identity: a reader is a client token, not a user.

### Endpoints

Every handler authenticates and checks the role before it reads the body. Ingest, revoke and rebuild do it with a `let … else` (`http/ingest.rs:78`, `http/revoke.rs:59`, `http/rebuild.rs:44`). Query does it in a gate of its own before the body (`http/query.rs:163`, `http/query.rs:213`): a request without a well-formed bearer header is a 401 with no database work; otherwise the token is looked up in a short transaction bounded by 1 s (`AUTH_LOOKUP_MAX`, `http/query.rs:56`) or the service's query cap if that is shorter; an unknown token is a 401 and any role other than reader a 403, whatever the body holds (`http_query::a_wrong_role_is_a_403_even_with_a_malformed_or_oversized_body`, `http_query::a_wrong_role_or_unknown_token_is_refused_without_the_body_being_read`). Only then is the body read (at most 64 KiB, within what is left of the shorter of 10 s and the query cap). The query transaction looks the caller up again as its first statement and uses that result (`http/query.rs:264`), so a client deleted or narrowed while the body arrived is refused (`http_query::a_client_deleted_while_the_body_arrives_is_a_401_not_a_200`, `http_query::purposes_narrowed_while_the_body_arrives_are_a_403`).

| Action | Connector | Reader | Policy | Operator | No or unknown token |
|---|---|---|---|---|---|
| `POST /v1/ingest` | **allowed**, own binding only (`http/ingest.rs:78`); `http_ingest::an_item_is_written_and_queued_for_indexing` | 403; `http_ingest::a_reader_token_cannot_ingest` | 403; `http_revoke::only_a_policy_client_may_revoke_and_nothing_is_written_otherwise` | 403 by code (`http/ingest.rs:78`), **no test** | 401; `http_ingest::no_token_or_a_wrong_one_is_a_401_and_writes_nothing` |
| `POST /v1/query` | 403; `http_query::a_connector_token_cannot_query` | **allowed**, own repository, listed purpose and audience (`http/query.rs:388`) | 403; `http_revoke::only_a_policy_client_may_revoke_and_nothing_is_written_otherwise` | 403; `http_query::a_wrong_role_is_a_403_even_with_a_malformed_or_oversized_body` | 401, the same for both; `http_query::a_missing_or_unknown_token_gets_the_same_401` |
| `POST /v1/revoke` | 403; `http_revoke::only_a_policy_client_may_revoke_and_nothing_is_written_otherwise` | 403; same test | **allowed**, bindings of its own repository (`http/revoke.rs:59`) | 403 by code (`http/revoke.rs:59`), **no test** | 401; same test |
| `POST /v1/rebuild` | 403; `http_rebuild::only_an_operator_may_rebuild` | 403; same test | 403; same test | **allowed**, own repository (`http/rebuild.rs:44`) | 401; same test |

Inside an allowed role, the target is narrowed again:

| Case | Answer | Evidence |
|---|---|---|
| Reader names a repository of another tenant, another repository of its tenant, or one that does not exist | the same 404 | `http/query.rs:403`; `http_query::another_tenants_repository_looks_exactly_like_a_missing_one`, `http_query::a_reader_bound_to_one_repository_cannot_query_another_of_its_tenant` |
| Reader asks for a purpose or audience not in its lists (an empty list allows nothing) | 403 `unsupported_audience` | `http/query.rs:407`; `http_query::a_purpose_or_audience_the_client_may_not_use_is_a_403`; `db_access::a_new_client_may_use_no_purpose_and_no_audience` |
| Connector item names another binding or source | 403, whole batch written as nothing | `db/evidence.rs:537`; `http_ingest::an_item_for_another_binding_is_a_403_and_nothing_is_written` |
| Connector's binding is in another tenant | 403 | `db/evidence.rs:170`; `db_evidence::a_binding_of_another_tenant_is_unknown_and_writes_nothing` |
| Connector's binding was revoked | 403 | `db/evidence.rs:343`; `http_revoke::ingest_to_a_revoked_binding_is_a_403_and_writes_nothing` |
| Connector cites a basis of another binding or repository, or an unknown one | the same 400 | `db/evidence.rs:355`; `http_revoke::a_basis_of_another_binding_or_repository_or_an_unknown_one_is_the_same_400_and_writes_nothing` |
| An ingest batch is ended by a deadlock or a serialization conflict (SQLSTATE `40P01`, `40001`) | 503 with `Retry-After: 1`; nothing of the batch is written, and the same batch can be sent again | `http/ingest.rs:124`; `ingest::tests::a_deadlock_or_serialization_failure_is_a_retryable_503` |
| Policy client names a binding of another repository or tenant | the same 404 as a missing key | `db/revoke.rs:106`; `http_revoke::a_binding_of_another_tenant_or_repository_looks_exactly_like_a_missing_one` |
| Policy client sends `effective_at` more than 60 s ahead | 400 | `db/revoke.rs:24`; `http_revoke::effective_at_more_than_a_minute_ahead_is_a_400` |
| Operator names another tenant's or an unbound repository | the same 404 | `http/rebuild.rs:63`; `http_rebuild::another_tenant_and_an_unbound_repository_are_the_same_not_found` |
| Any client reads another repository's evidence through a relation target | never: a target is text and matches nothing outside the repository | `migrations/0004_relation_candidates.sql:23`; `http_ingest_relations::a_target_in_another_repository_is_stored_as_text_and_matched_to_nothing` |

Actions with no endpoint:

| Action | Who | Evidence |
|---|---|---|
| Create repositories, bindings, clients; set a binding's purposes, `external_model`, `model_regions`, a client's purposes and audiences | `kb_owner` with SQL only. New rows start with nothing allowed | `migrations/0002_access.sql:4`; `db_access::a_new_binding_allows_no_external_model_and_no_region`, `db_access::the_api_and_the_worker_cannot_loosen_or_read_what_they_should_not` |
| Disable a client token | `kb_owner` deletes or changes its `api_clients` row. Nothing guards or logs it | **no test**; no code path exists |
| Publish a snapshot (`building` → `ready`) | a member of `kb_worker` | `migrations/0005_snapshots.sql:124`; `db_snapshots_schema::only_the_worker_publishes_and_only_the_owner_fences_and_purges` |
| Fence (`building`/`ready` → `fenced`) and purge (`fenced` → `purged`) a snapshot | a member of `kb_owner` that is not a member of `kb_worker` | `migrations/0005_snapshots.sql:128`; same test, `db_snapshots_schema::a_login_that_is_a_member_of_a_role_is_judged_by_that_role` |
| Correct `snapshots.is_default` | `kb_owner` | `migrations/0007_snapshot_default.sql:14`; `db_snapshots::only_the_owner_can_correct_the_default_flag_of_a_snapshot` |
| Run `purge_evidence()` | `kb_worker` only, and only on revoked evidence | `migrations/0004_relation_candidates.sql:105`; `db_revocation_schema::only_the_worker_may_run_the_purge_and_the_worker_cannot_do_its_steps_itself`, `db_revocation_schema::purging_evidence_that_is_not_revoked_changes_nothing` |

### The two checks of a query

In the order `http/query.rs` runs them, in one transaction:

1. **Role, repository, purpose and audience.** As in the tables above (`http/query.rs:388`). The audience is compared with the client's list here and used nowhere else: no SQL and no sharing rule reads it (checked by searching `src/db` and `src/share.rs`).
2. **Snapshot.** A named generation or revision must be `ready` in the caller's repository; otherwise the gap `snapshot_unavailable`, or `snapshot_fenced` for a fenced or purged one (`http/query.rs:348`; `http_query_snapshots::the_generation_number_of_another_repository_is_a_missing_snapshot`, `http_query_snapshots::a_generation_that_can_not_answer_gives_a_gap_and_no_items`).
3. **First check, before retrieval, in SQL** (`db/query.rs:192`). Every row must pass all of: repository in the caller's tenant; recorded at or before `as_of`, valid at `as_of`, not past `expires_at`; not in `revoked_evidence`; permission check not stale; the request's purpose in the binding's `purposes`; a pinned query gets code evidence at the snapshot's revision only. Evidence with no permission check has no `acl_state` row and is never returned. Tests: `db_query::two_tenants_with_the_same_repository_name_see_only_their_own`, `db_query::evidence_of_another_purpose_is_invisible_and_leaves_no_gap`, `db_query::evidence_with_no_permission_state_is_invisible_and_no_gap`, `db_revocation_reads::revoked_evidence_is_not_found_by_listing_by_object_or_by_text`, `db_revocation_reads::a_replay_as_of_before_the_revocation_still_hides_the_revoked_evidence`.
4. **Neighbors** (a query with objects and a snapshot). The evidence behind each edge passes the same predicates. For an outgoing edge it must also be shareable with the request's recipients, at most 1,000 edge rows are followed and at most 50 neighbors returned (`db/query.rs:335`, `db/query.rs:340`). A query with no recipient follows no outgoing edge. Tests: `http_query_snapshots::a_revoked_stale_or_out_of_purpose_edge_is_not_a_neighbor`, `http_query_snapshots::a_neighbor_is_not_followed_when_the_evidence_of_its_edge_is_restricted`, `http_query_snapshots::a_query_without_recipients_follows_no_outgoing_edge_and_reports_no_gap`.
5. **Second check, before sharing** (`http/query.rs:690`, `db/query.rs:625`). The same predicates again with a fresh database clock, for the rows and for the evidence of the outgoing edges that brought a neighbor. It reads the sensitivity and the binding's recipient settings as they are now. A dropped direct hit gives the gap `permission_unverified`. Tests: `db_query::recheck_drops_what_turned_stale_after_the_first_read`, `db_query::recipient_settings_tightened_after_the_first_read_apply_at_sharing`, `db_query::a_sensitivity_tightened_after_the_first_read_withholds_the_excerpt`, `db_revocation_reads::the_second_check_drops_evidence_revoked_after_the_first_read`, `http_query_fence_race::a_neighbor_is_dropped_when_the_edge_evidence_goes_stale_between_the_checks`.
6. **Excerpts.** Bodies are read only for rows that may be shared, cut in the database, and the read filters revoked evidence once more (`db/query.rs:745`; `db_revocation_reads::the_excerpt_of_revoked_evidence_is_never_read_even_before_the_purge`, `db_query::a_find_carries_no_body_and_an_excerpt_is_cut_in_the_database`).
7. **Policy epoch guard.** The repository's `policy_epoch` is read before the first read and after the excerpts; if a revocation moved it, every item is dropped with the gap `policy_changed` (`http/query.rs:472`; `http_policy_changed::a_revocation_between_the_two_reads_drops_every_item_and_says_so`, `http_policy_changed::a_revocation_at_the_excerpt_read_drops_every_item_and_says_so`).
8. **Snapshot state guard.** The snapshot's state is the last read (`http/query.rs:479`). If a query that named a snapshot or revision finds it fenced, every item is dropped with `snapshot_fenced` (`http_query_fence_race::a_snapshot_fenced_while_the_query_runs_returns_no_content`). A query that named neither only borrowed the newest default generation for its neighbors: it keeps its direct hits, drops the rows that came through the fenced generation and, when it asked for objects, gets the gap `relations_unavailable` (`http_query_fence_race::an_unpinned_query_keeps_its_own_hits_when_the_generation_is_fenced_and_drops_the_neighbors`).
9. **Sharing rules** (`share.rs:333`), below.

### Sharing rules

Applied per item after the second check. The locator is returned in every case; only the excerpt is decided here.

| Sensitivity in effect | No recipient | Every recipient is a `person` | A model recipient (any other type) whose region the binding lists, with `external_model` on | A model recipient the binding does not allow |
|---|---|---|---|---|
| `public`, `internal`, `confidential` | locator only | excerpt | excerpt | locator only |
| `restricted`, `unknown`, any other text | locator only | locator only | locator only | locator only |

Evidence: `share.rs:77` (recipients), `share.rs:156` and `share.rs:162` (levels); `share::tests::a_query_that_names_no_recipient_gets_locators_and_no_excerpt`, `share::tests::restricted_and_unknown_evidence_gets_no_excerpt_for_anyone`, `share::tests::a_model_is_refused_when_the_binding_allows_no_external_model`, `share::tests::an_unknown_recipient_type_is_treated_as_a_model`; the SQL form of the same rule: `db_share_parity::the_sql_predicate_and_share_shareable_agree_for_every_combination`. The sensitivity in effect is the strictest any check ever recorded, so a later check can tighten it and never loosen it (`migrations/0001_core.sql:133`; `db_acl::a_stricter_sensitivity_takes_effect_and_a_looser_one_does_not`). For derived evidence it is also at least the level in effect of every item in its basis, at any depth: a new basis edge and a tightened basis both raise the derivative in the same transaction, and a looser basis changes nothing (`migrations/0008_derived_sensitivity.sql:95`, `:163`; `db_derived_sensitivity::a_restricted_basis_makes_an_internal_derivative_restricted_and_withholds_its_excerpt`, `db_derived_sensitivity::tightening_a_basis_later_tightens_its_derivative`, `db_derived_sensitivity::sensitivity_follows_the_lineage_through_two_levels_and_a_diamond`, `db_derived_sensitivity::a_looser_basis_does_not_loosen_the_derivative`). Text that looks like an instruction changes no decision (`http_query::text_that_looks_like_an_instruction_changes_no_decision`).

### Permission age

- A check is stale when it is older than the binding's `max_permission_age_seconds`, or dated after the database clock; exactly the maximum age is fresh (`db/query.rs:65`; `crates/kb-contract/src/staleness.rs:12`).
- Stale evidence is left out by both checks, also for a replay with `as_of`. The answer carries the gap `permission_unverified`, a fact about the repository with no count, no name and no dependence on the question (`db/query.rs:224`; `db_query::an_old_permission_check_excludes_the_evidence_and_reports_a_gap`, `db_query::stale_permissions_still_apply_to_a_historical_replay`, `db_query::the_gap_does_not_depend_on_what_the_caller_asks_for`).
- A sync gap names a binding, never evidence. `sync_never` and `sync_stale` go only for bindings of the caller's tenant and repository that list the query's purpose and are not revoked, whatever the query asked for and whether or not the binding holds visible evidence; a binding of another tenant, repository or purpose is never named, and at most 32 are named (`db/sync.rs`, `find_sync_gaps`; `db_sync_freshness::bindings_the_reader_can_not_see_are_never_named`, `db_sync_freshness::a_revoked_binding_is_never_named`, `http_sync_freshness::a_binding_the_reader_may_not_see_is_not_named_and_not_counted`). A historical query (`as_of` or a snapshot) carries none.
- A connector keeps evidence fresh by sending the unchanged item again, which appends one `acl_checks` row (`db_acl::a_recheck_keeps_evidence_visible_past_the_old_maximum_age`).
- A check dated up to 60 s ahead is stored as dated now; further ahead is refused (`db/evidence.rs:38`; `db_acl::a_check_dated_far_in_the_future_is_refused_and_writes_nothing`).
- **Not implemented:** a live recheck against the source. Stale means denied.

### Database privileges

The full grant table is in [data flow](data-flow.md#database-privileges). This is the same information with the test that covers each row. `PUBLIC` gets nothing on any table or function; the database-level revoke is deployment step 1, and migration 0001 refuses to run while `kb_api` or `kb_worker` can create objects in schema `public` (`migrations/0001_core.sql:11`).

| Table | `kb_api` | `kb_worker` | Grant | Test |
|---|---|---|---|---|
| `repositories` | SELECT | SELECT | `0001_core.sql:264`, `:279` | `db_roles::the_api_can_read_what_it_serves_and_append_evidence_and_outbox` |
| `source_bindings` | SELECT | — | `0001_core.sql:264` | `db_access::the_api_and_the_worker_cannot_loosen_or_read_what_they_should_not` |
| `api_clients` | SELECT | — | `0001_core.sql:264` | `db_roles::the_worker_cannot_read_clients_or_write_evidence` |
| `evidence` | SELECT, INSERT (listed columns) | SELECT | `0001_core.sql:266`, `:279` | `db_roles::the_api_cannot_change_or_delete_evidence`, `db_roles::the_api_cannot_set_a_column_the_database_owns` |
| `acl_checks` | SELECT, INSERT (listed columns) | — | `0001_core.sql:271` | `db_roles::the_api_appends_acl_checks_and_cannot_change_them`, `db_roles::the_worker_has_nothing_to_do_with_acl_checks` |
| `acl_state` | SELECT (written only by a trigger) | — | `0001_core.sql:264` | `db_roles::the_api_reads_the_permission_state_and_cannot_write_it`, `db_roles::the_worker_has_nothing_to_do_with_the_permission_state` |
| `outbox` | INSERT (job target columns) | SELECT, UPDATE (progress columns) | `0001_core.sql:273`, `:280`; `0005_snapshots.sql:185` | `db_roles::the_api_cannot_write_the_search_index_or_change_the_outbox`, `db_roles::the_worker_can_update_the_outbox_but_only_its_progress_columns` |
| `evidence_search` | SELECT | SELECT, INSERT, UPDATE (`tsv`, `indexed_at`) | `0001_core.sql:281` | `db_roles::the_worker_can_write_the_search_index_and_relations`, `db_roles::the_worker_cannot_change_a_relation_or_move_an_index_entry` |
| `relations` | SELECT | SELECT, INSERT | `0001_core.sql:281` | same two tests |
| `snapshots` | SELECT, INSERT (repository, revision, binding, `is_default`) | SELECT, UPDATE (`state`, `published_at`) | `0005_snapshots.sql:161`; `0007_snapshot_default.sql:18` | `db_snapshots_schema::the_api_chooses_only_the_repository_the_revision_and_the_requested_binding` |
| `snapshot_sources` | SELECT, INSERT | — | `0010_snapshot_cutoff_seq.sql:173` | `db_snapshot_sources::the_sources_of_a_generation_are_appended_once_and_never_changed_by_any_role` |
| `revocations` | SELECT (not `reason`), INSERT (listed columns) | — | `0003_revocation.sql:224` | `db_revocation_schema::the_api_reads_the_ledger_except_the_reason_and_the_worker_not_at_all`, `db_revocation_schema::nobody_can_change_or_delete_the_ledger` |
| `revoked_evidence` | SELECT, INSERT | SELECT | `0003_revocation.sql:230` | `db_revocation_schema::revoked_evidence_and_the_lineage_are_append_only_for_every_role_the_owner_included` |
| `evidence_basis` | SELECT, INSERT | — | `0003_revocation.sql:231` | same test |
| `claim_sets`, `relation_candidates` | SELECT, INSERT (listed columns) | SELECT | `0004_relation_candidates.sql:131`; `0006_relation_method.sql:26` | `db_candidates_schema::kb_api_appends_candidates_and_kb_worker_only_reads_them` |

All four client kinds share `kb_api`, so the database cannot stop a defect in the service's role check. `kb_owner` owns every table; the append-only triggers stop accidents, not an owner who disables them.

### Data lifecycle

"Kept" means no code path deletes it: the service has no `DELETE` outside `purge_evidence()` (checked by searching `src/`). "Block" is the `revoked_evidence` filter every read applies from the moment the revocation commits. "Purge" is the worker's `purge` job.

| Data | Created by | Read by | Kept | On revocation | Evidence |
|---|---|---|---|---|---|
| Evidence row: IDs, object type, native ID, revision, locator, digest, derivation | connector, `POST /v1/ingest` | query (both checks), worker | forever. Past `expires_at` or `valid_to` it is hidden, not deleted | block at once. The row stays with its metadata, because the ledger and lineage point at it | `migrations/0001_core.sql:70`; `db/query.rs:87`; `db_revocation_schema::purging_revoked_evidence_clears_its_body_index_and_relations_and_nothing_else` |
| Body (`evidence.body`) | connector | query, only as an excerpt after both checks | until purged | block at once; purge sets it to `NULL` | `db/query.rs:745`; `migrations/0004_relation_candidates.sql:116`; `worker::a_purge_job_clears_the_body_the_index_entry_and_the_relations_of_revoked_evidence` |
| `acl_checks` | connector, one row per new or unchanged item | the trigger that folds it into `acl_state` | forever | nothing | `migrations/0001_core.sql:119`; `db_acl::a_recheck_of_unchanged_content_is_recorded_and_changes_nothing_else` |
| `acl_state` | trigger on `acl_checks`; for derived evidence also the triggers of migration 0008, which raise it from its basis | every query | forever | nothing (the revocation filter is separate) | `migrations/0001_core.sql:145`; `db_acl::the_state_always_equals_the_aggregate_over_all_checks` |
| Search index (`evidence_search`) | worker `index` job; none for revoked evidence | text queries | until purged | purge deletes it; an index write in progress finishes before the revocation, so the purge sees it | `db/search.rs:18`; `db_revocation_reads::revoked_evidence_is_not_indexed`, `db_revocation_reads::a_revocation_waits_for_an_index_write_in_progress_so_the_purge_cannot_miss_it` |
| Claim sets and relation candidates | connector, with the item; a changed claim list is a new set | ingest (to compare a resend), worker build | forever, append-only for every role until the evidence is revoked | none written for evidence revoked on write; purge deletes them | `migrations/0004_relation_candidates.sql:67`; `http_ingest_relations::evidence_revoked_when_it_is_written_keeps_no_candidates`, `db_candidates_schema::the_purge_deletes_the_candidates_of_revoked_evidence_and_only_those` |
| Relations, per generation | worker `build_snapshot` job, from the newest claim set at the cutoff, revoked evidence left out | query neighbors | forever, including in fenced and purged generations | purge deletes them from every generation; evidence revoked during a build is purged before the snapshot is published | `db/snapshots.rs:188`, `db/snapshots.rs:249`; `db_snapshots::revoked_evidence_and_other_repositories_are_never_used`, `db_snapshots::evidence_revoked_between_the_read_and_the_publish_leaves_no_relation_behind`, `worker_snapshot::evidence_revoked_after_the_build_loses_its_relations_to_the_purge_job` |
| Snapshots | operator, `POST /v1/rebuild` | query (resolve and state guard) | forever; no role may delete one | nothing. A fence is a separate owner action | `migrations/0005_snapshots.sql:146`; `db_snapshots_schema::what_a_snapshot_is_built_from_never_changes_and_a_snapshot_is_never_deleted` |
| Snapshot sources (the cursor of each binding when a generation was made) | operator, `POST /v1/rebuild`, copied from `sync_cursors` under the repository's exclusive lock | the operator's rebuild response only; a reader never gets binding names or positions | forever; no role may update or delete one | nothing. They record progress and say nothing about permissions | `migrations/0010_snapshot_cutoff_seq.sql:148`; `db_snapshot_sources::a_generation_records_the_cursor_of_every_binding_that_has_one_at_its_creation`, `http_query_snapshots::a_reader_is_not_told_which_sources_a_generation_was_made_from` |
| Outbox | ingest (`index`), revoke and ingest (`purge`), rebuild (`build_snapshot`) | worker | forever; `done` rows are not cleaned up. Holds IDs and short error codes only | queues one `purge` job per newly revoked piece of evidence | `migrations/0001_core.sql:203`; `db/revoke.rs:159`; `db_outbox::the_database_refuses_an_error_code_that_is_free_text` |
| Revocation ledger (`revocations`) | policy client | ingest (revoked binding, covered object), `kb_api` without `reason` | forever, append-only for every role, the owner included. `reason` is stored, never returned or logged | appends one row and raises the epoch | `migrations/0003_revocation.sql:33`; `http_revoke::the_reason_is_stored_as_data_and_never_returned_or_logged` |
| `revoked_evidence` | revoke (lineage walk); ingest, when new evidence is already covered | every read of evidence | forever, append-only | this is the block | `db/revoke.rs:159`, `db/evidence.rs:394`; `http_revoke::a_later_revision_of_a_revoked_object_is_written_and_revoked_at_once`, `http_revoke::evidence_derived_from_revoked_evidence_is_written_and_revoked_at_once` |
| Lineage (`evidence_basis`) | ingest, from `derivation.basis`, own binding only | revoke walk, ingest | forever, append-only | walked to find derived evidence | `db/evidence.rs:355`; `db_revocation::revocation_follows_the_lineage_down_through_several_levels_and_bindings` |
| Repositories, bindings, clients | `kb_owner` SQL | authentication, every query | forever. Only the token's SHA-256 is stored | a binding revocation does not delete the binding or its connector's token; ingest to it is refused | `migrations/0001_core.sql:53`; `db/evidence.rs:343` |
| Service logs | `kb-api`, `kb-worker` (`tracing`) | whoever runs the deployment | set by the deployment, **unverified** | nothing | ids and codes only: `http/revoke.rs:74`, `http/rebuild.rs:87`, `worker.rs:196`, `http/error.rs:108` |
| Parse cache of `kb-graph` (client) | `kb-graph --cache-dir`, one partition per binding, 0700/0600 | later `kb-graph` runs of the same binding | until evicted by size or deleted | the service cannot reach it; delete the binding's partition directory | `crates/kb-graph-cli/src/disk_cache.rs:179`; `crates/kb-graph-cli/tests/incremental.rs::the_same_binding_name_in_another_repository_gets_its_own_partition`, `…::the_cache_is_private_to_the_user_and_leaves_no_temporary_files` |
| `kb-graph` batches (client) | `kb-graph --out`, directory 0700, files 0600 | `kb-graph-post`, which keeps only a SHA-256 of each file and one batch in memory | until the user deletes them | not reached | `crates/kb-graph-cli/src/output.rs:41`; `crates/kb-graph-post/src/batches.rs:4`; `crates/kb-graph-cli/tests/build.rs::the_output_is_private_to_the_user` |
| Trace JSON (client) | `kb-graph trace`, to stdout only; no cache, no files | the caller | whatever the caller saves | not reached | `crates/kb-graph-cli/src/cli.rs:268`; `crates/kb-graph-cli/tests/trace.rs::two_pull_requests_traced_at_the_same_time_share_nothing` |
| Backups | the deployment | a restore | as the deployment sets them | **not handled**: the ledger is in the same database, and a restore brings revoked content back | `migrations/0003_revocation.sql:12`; [operations](operations.md#backup-and-restore) (manual procedure, not tested) |
| Caches in the service | none exist | — | — | — | no cache code in `src/` |

A purge job that fails five times stays `failed` and leaves the body in the database, unreadable through the API, until `kb_owner` resets it (`db/outbox.rs:20`; [operations](operations.md#outbox-jobs)).

### Not yet

Against the acceptance criteria of [#3](https://github.com/libterty/knowledge-platform/issues/3):

1. **Isolation across tenants, repositories and identities.** Tested for tenants, repositories, provider instances, purposes and same-name objects (`db_query::two_provider_instances_with_the_same_repository_id_do_not_mix`). Derived evidence now takes the strictest sensitivity of its whole basis (migration 0008, see [sharing rules](#sharing-rules)). Not yet: identities of people (a reader is a client token) and summaries built by the platform (none exist). The audience is only matched against the client's list.
2. **No reappearance.** Revocation, late evidence, derived evidence, index writes and snapshot builds are covered above. Not yet: a person leaving, App removal (no connector), cache hits (no cache), backup restore. Revoked metadata (locator, native ID, derivation, `acl_checks`) is kept forever. Expired evidence is hidden but never deleted. Relations of fenced and purged generations stay.
3. **Matrix, lifecycle, negative tests.** This page. Untested cells: an operator token on `/v1/ingest` and `/v1/revoke`, and disabling a client token. CI runs `make db-test` on every pull request that is not a draft (`.github/workflows/ci.yml:82`, `:110`); `db-test` is in the `needs` of `ci-ok` (`:117`), which the workflow names as the only required status check (`:112`); that the ruleset requires `ci-ok` is a repository setting this page cannot check. Nothing yet ties a failing access test to pilot expansion.
4. **Backup, revoke, restore.** Not implemented. The ledger is in the data database; the restore procedure is manual and untested.
5. **Two readers on a warm cache.** No cache exists. The policy epoch is per repository, not per source object.
6. **Permission older than the maximum age.** Denied. No live recheck against a source.

## 繁體中文

這頁整理目前程式碼實際允許的事：誰能做什麼、每一種儲存的資料會經歷什麼，以 migration 0001–0008 為準。內容全部從程式碼、migration 和測試整理出來，不是從設計文件抄來的。程式碼有擋、但沒有測試的格子標 **沒有測試**；無法確認的標 **未驗證**。設計目標見[隔離](01-foundations.md#isolation)，決策見 [ADR 0003](adr/0003-permission-and-revocation.md#繁體中文)。

佐證的寫法：沒有 `crates/` 開頭的路徑都在 `crates/kb-service/` 底下。`file.rs:N` 是規則開始的那一行。`test_file::test_name` 是 `crates/kb-service/tests/` 裡的測試（資料庫測試，用 `make db-test` 跑）；`share::tests::…`、`auth::tests::…` 和 `ingest::tests::…` 是 `src/` 裡的單元測試。

### 身分

| 身分 | 是什麼 | 綁定 | 佐證 |
|---|---|---|---|
| Connector | `api_clients` 的一列，kind 是 `connector` | 一個 binding | `auth.rs:22`、`auth.rs:72` |
| Reader | kind 是 `reader` | 一個 repo，以及允許的用途和受眾（`audience`）清單 | `auth.rs:25`；`migrations/0002_access.sql:36` |
| Policy | kind 是 `policy` | 一個 repo | `auth.rs:32`；`migrations/0003_revocation.sql:20` |
| Operator | kind 是 `operator` | 一個 repo | `auth.rs:34`；`migrations/0005_snapshots.sql:246` |
| `kb_owner` | 執行 `kb-migrate` 和 owner SQL 的資料庫角色 | 全部 | `migrations/0001_core.sql:11`；[維運](operations.md#部署) |
| `kb_worker` | `kb-worker` 的資料庫角色 | outbox | `migrations/0001_core.sql:279` |
| `kb_api` | `kb-api` 的資料庫角色，四種用戶端共用 | — | `http/mod.rs:49` |
| 組織管理者、發布者 | 只出現在[隔離](01-foundations.md#isolation)的設計表格 | — | **還沒做**：沒有對應的 kind，也沒有端點 |

用戶端用 bearer token 的 SHA-256 找出來（`auth.rs:95`）。租戶、binding 或 repo 都從那一列讀，不看請求內容（`auth.rs:64`）。用戶端的 binding 或 repo 屬於別的租戶時，驗證不會通過（`db_auth::a_client_whose_target_is_in_another_tenant_is_not_authenticated`）。kind 和欄位對不上的資料列，不會產生任何身分（`auth::tests::a_client_row_that_does_not_fit_its_kind_has_no_principal`）。目前沒有「人」的身分：reader 是一把用戶端 token，不是一個使用者。

### 端點

每個 handler 都先驗證身分、確認角色，才讀 body。ingest、revoke、rebuild 用 `let … else` 確認（`http/ingest.rs:78`、`http/revoke.rs:59`、`http/rebuild.rs:44`）。query 在讀 body 前有自己的一道關卡（`http/query.rs:163`、`http/query.rs:213`）：沒有格式正確的 bearer header，不查資料庫就回 401；有的話用一個短交易查 token，時間上限是 1 秒（`AUTH_LOOKUP_MAX`，`http/query.rs:56`），服務的查詢上限更短時就用查詢上限。token 不認得回 401，不是 reader 的角色一律回 403，不管 body 寫了什麼（`http_query::a_wrong_role_is_a_403_even_with_a_malformed_or_oversized_body`、`http_query::a_wrong_role_or_unknown_token_is_refused_without_the_body_being_read`）。通過之後才讀 body（最多 64 KiB，時間上限是 10 秒和查詢上限中較短的那個，扣掉已經用掉的時間）。查詢交易的第一個語句會再查一次呼叫端，並以這次的結果為準（`http/query.rs:264`），所以 body 傳送期間被刪掉或縮小權限的用戶端會被拒絕（`http_query::a_client_deleted_while_the_body_arrives_is_a_401_not_a_200`、`http_query::purposes_narrowed_while_the_body_arrives_are_a_403`）。

| 動作 | Connector | Reader | Policy | Operator | 沒有 token 或 token 不認得 |
|---|---|---|---|---|---|
| `POST /v1/ingest` | **允許**，只能寫自己的 binding（`http/ingest.rs:78`）；`http_ingest::an_item_is_written_and_queued_for_indexing` | 403；`http_ingest::a_reader_token_cannot_ingest` | 403；`http_revoke::only_a_policy_client_may_revoke_and_nothing_is_written_otherwise` | 程式碼回 403（`http/ingest.rs:78`），**沒有測試** | 401；`http_ingest::no_token_or_a_wrong_one_is_a_401_and_writes_nothing` |
| `POST /v1/query` | 403；`http_query::a_connector_token_cannot_query` | **允許**，限自己的 repo、清單內的用途和受眾（`http/query.rs:388`） | 403；`http_revoke::only_a_policy_client_may_revoke_and_nothing_is_written_otherwise` | 403；`http_query::a_wrong_role_is_a_403_even_with_a_malformed_or_oversized_body` | 兩種情況都回同一個 401；`http_query::a_missing_or_unknown_token_gets_the_same_401` |
| `POST /v1/revoke` | 403；`http_revoke::only_a_policy_client_may_revoke_and_nothing_is_written_otherwise` | 403；同一個測試 | **允許**，限自己 repo 的 binding（`http/revoke.rs:59`） | 程式碼回 403（`http/revoke.rs:59`），**沒有測試** | 401；同一個測試 |
| `POST /v1/rebuild` | 403；`http_rebuild::only_an_operator_may_rebuild` | 403；同一個測試 | 403；同一個測試 | **允許**，限自己的 repo（`http/rebuild.rs:44`） | 401；同一個測試 |

角色允許之後，目標範圍還會再縮一次：

| 情況 | 回應 | 佐證 |
|---|---|---|
| Reader 指定別的租戶的 repo、同租戶的另一個 repo，或不存在的 repo | 同一個 404 | `http/query.rs:403`；`http_query::another_tenants_repository_looks_exactly_like_a_missing_one`、`http_query::a_reader_bound_to_one_repository_cannot_query_another_of_its_tenant` |
| Reader 要求的用途或受眾不在清單裡（空清單什麼都不允許） | 403 `unsupported_audience` | `http/query.rs:407`；`http_query::a_purpose_or_audience_the_client_may_not_use_is_a_403`；`db_access::a_new_client_may_use_no_purpose_and_no_audience` |
| Connector 送的項目寫了別的 binding 或來源 | 403，整批都不寫入 | `db/evidence.rs:537`；`http_ingest::an_item_for_another_binding_is_a_403_and_nothing_is_written` |
| Connector 的 binding 屬於別的租戶 | 403 | `db/evidence.rs:170`；`db_evidence::a_binding_of_another_tenant_is_unknown_and_writes_nothing` |
| Connector 的 binding 已撤權 | 403 | `db/evidence.rs:343`；`http_revoke::ingest_to_a_revoked_binding_is_a_403_and_writes_nothing` |
| Connector 引用別的 binding、別的 repo 或不存在的證據當 basis | 同一個 400 | `db/evidence.rs:355`；`http_revoke::a_basis_of_another_binding_or_repository_or_an_unknown_one_is_the_same_400_and_writes_nothing` |
| ingest 的批次因為死結或序列化衝突被資料庫中止（SQLSTATE `40P01`、`40001`） | 503，帶 `Retry-After: 1`；整批都沒寫入，可以原樣重送 | `http/ingest.rs:124`；`ingest::tests::a_deadlock_or_serialization_failure_is_a_retryable_503` |
| Policy 用戶端指定別的 repo 或租戶的 binding | 和 key 不存在時同一個 404 | `db/revoke.rs:106`；`http_revoke::a_binding_of_another_tenant_or_repository_looks_exactly_like_a_missing_one` |
| Policy 用戶端的 `effective_at` 比資料庫時鐘快超過 60 秒 | 400 | `db/revoke.rs:24`；`http_revoke::effective_at_more_than_a_minute_ahead_is_a_400` |
| Operator 指定別的租戶的 repo，或沒綁定的 repo | 同一個 404 | `http/rebuild.rs:63`；`http_rebuild::another_tenant_and_an_unbound_repository_are_the_same_not_found` |
| 任何用戶端透過關聯的目標讀別的 repo 的證據 | 不可能：目標只是文字，在 repo 以外對不到任何東西 | `migrations/0004_relation_candidates.sql:23`；`http_ingest_relations::a_target_in_another_repository_is_stored_as_text_and_matched_to_nothing` |

沒有端點的動作：

| 動作 | 誰能做 | 佐證 |
|---|---|---|
| 建立 repo、binding、用戶端；設定 binding 的用途、`external_model`、`model_regions`，以及用戶端的用途和受眾 | 只有 `kb_owner` 用 SQL。新資料列一開始什麼都不允許 | `migrations/0002_access.sql:4`；`db_access::a_new_binding_allows_no_external_model_and_no_region`、`db_access::the_api_and_the_worker_cannot_loosen_or_read_what_they_should_not` |
| 停用用戶端 token | `kb_owner` 刪除或修改 `api_clients` 那一列，沒有任何保護或紀錄 | **沒有測試**；也沒有對應的程式碼 |
| 發布快照（`building` → `ready`） | `kb_worker` 的成員 | `migrations/0005_snapshots.sql:124`；`db_snapshots_schema::only_the_worker_publishes_and_only_the_owner_fences_and_purges` |
| 封存（`building`/`ready` → `fenced`）和清除（`fenced` → `purged`）快照 | `kb_owner` 的成員，而且不是 `kb_worker` 的成員 | `migrations/0005_snapshots.sql:128`；同一個測試、`db_snapshots_schema::a_login_that_is_a_member_of_a_role_is_judged_by_that_role` |
| 修正 `snapshots.is_default` | `kb_owner` | `migrations/0007_snapshot_default.sql:14`；`db_snapshots::only_the_owner_can_correct_the_default_flag_of_a_snapshot` |
| 執行 `purge_evidence()` | 只有 `kb_worker`，而且只對已撤權的證據有作用 | `migrations/0004_relation_candidates.sql:105`；`db_revocation_schema::only_the_worker_may_run_the_purge_and_the_worker_cannot_do_its_steps_itself`、`db_revocation_schema::purging_evidence_that_is_not_revoked_changes_nothing` |

### 查詢的兩次檢查

依 `http/query.rs` 的執行順序，全部在同一個交易裡：

1. **角色、repo、用途和受眾。** 見上面的表格（`http/query.rs:388`）。受眾（`audience`）只在這裡和用戶端清單比對，其他地方都不看：SQL 和分享規則都沒有讀它（搜尋 `src/db` 和 `src/share.rs` 確認過）。
2. **快照。** 指定的世代或版本，必須是呼叫端 repo 裡 `ready` 的快照；否則回缺口 `snapshot_unavailable`，已封存或已清除的回 `snapshot_fenced`（`http/query.rs:348`；`http_query_snapshots::the_generation_number_of_another_repository_is_a_missing_snapshot`、`http_query_snapshots::a_generation_that_can_not_answer_gives_a_gap_and_no_items`）。
3. **第一次檢查：檢索前，在 SQL 裡**（`db/query.rs:192`）。每一列都要全部通過：repo 屬於呼叫端的租戶；在 `as_of` 之前記錄、在 `as_of` 時有效、沒有超過 `expires_at`；不在 `revoked_evidence` 裡；權限檢查沒有過期；請求的用途在 binding 的 `purposes` 裡；指定快照的查詢只拿得到快照版本的程式碼證據。沒有權限檢查紀錄的證據沒有 `acl_state`，永遠不會被回傳。測試：`db_query::two_tenants_with_the_same_repository_name_see_only_their_own`、`db_query::evidence_of_another_purpose_is_invisible_and_leaves_no_gap`、`db_query::evidence_with_no_permission_state_is_invisible_and_no_gap`、`db_revocation_reads::revoked_evidence_is_not_found_by_listing_by_object_or_by_text`、`db_revocation_reads::a_replay_as_of_before_the_revocation_still_hides_the_revoked_evidence`。
4. **相鄰證據**（查詢帶物件、又有快照時）。每條邊背後的證據要通過同樣的條件。從查詢物件出發的邊，這筆證據還要能分享給這次的收件者；最多追 1,000 筆邊的證據、回 50 筆相鄰證據（`db/query.rs:335`、`db/query.rs:340`）。沒有收件者的查詢不追出發的邊。測試：`http_query_snapshots::a_revoked_stale_or_out_of_purpose_edge_is_not_a_neighbor`、`http_query_snapshots::a_neighbor_is_not_followed_when_the_evidence_of_its_edge_is_restricted`、`http_query_snapshots::a_query_without_recipients_follows_no_outgoing_edge_and_reports_no_gap`。
5. **第二次檢查：分享前**（`http/query.rs:690`、`db/query.rs:625`）。用資料庫的新時間再跑一次同樣的條件，對象是要回傳的列，以及帶進相鄰證據的那些出發邊的證據。這次讀的是當下的敏感度和 binding 的收件設定。直接命中的列被丟掉時，回缺口 `permission_unverified`。測試：`db_query::recheck_drops_what_turned_stale_after_the_first_read`、`db_query::recipient_settings_tightened_after_the_first_read_apply_at_sharing`、`db_query::a_sensitivity_tightened_after_the_first_read_withholds_the_excerpt`、`db_revocation_reads::the_second_check_drops_evidence_revoked_after_the_first_read`、`http_query_fence_race::a_neighbor_is_dropped_when_the_edge_evidence_goes_stale_between_the_checks`。
6. **摘錄。** 只有可以分享的列才會讀內文，在資料庫裡就先截斷，而且讀的時候會再濾一次撤權（`db/query.rs:745`；`db_revocation_reads::the_excerpt_of_revoked_evidence_is_never_read_even_before_the_purge`、`db_query::a_find_carries_no_body_and_an_excerpt_is_cut_in_the_database`）。
7. **Policy epoch 保護。** 第一次讀之前和讀完摘錄之後，各讀一次 repo 的 `policy_epoch`；中間有撤權讓它變了，就丟掉所有項目，回缺口 `policy_changed`（`http/query.rs:472`；`http_policy_changed::a_revocation_between_the_two_reads_drops_every_item_and_says_so`、`http_policy_changed::a_revocation_at_the_excerpt_read_drops_every_item_and_says_so`）。
8. **快照狀態保護。** 快照狀態是交易裡最後讀的東西（`http/query.rs:479`）。有指定快照或版本的查詢，發現快照已被封存，就全部丟掉，回 `snapshot_fenced`（`http_query_fence_race::a_snapshot_fenced_while_the_query_runs_returns_no_content`）。兩者都沒指定的查詢，只是借用最新的預設分支世代來找相鄰證據：它保留自己直接命中的結果，丟掉經由被封存世代找到的列；查詢有帶物件時，回缺口 `relations_unavailable`（`http_query_fence_race::an_unpinned_query_keeps_its_own_hits_when_the_generation_is_fenced_and_drops_the_neighbors`）。
9. **分享規則**（`share.rs:333`），見下一節。

### 分享規則

第二次檢查之後逐項套用。出處位置（locator）一律回傳，這裡只決定有沒有摘錄。

| 生效的敏感度 | 沒有收件者 | 收件者全是 `person` | 有模型收件者（其他任何類型），binding 開了 `external_model` 且列出它的區域 | 有 binding 不允許的模型收件者 |
|---|---|---|---|---|
| `public`、`internal`、`confidential` | 只有出處 | 有摘錄 | 有摘錄 | 只有出處 |
| `restricted`、`unknown`、其他任何文字 | 只有出處 | 只有出處 | 只有出處 | 只有出處 |

佐證：`share.rs:77`（收件者）、`share.rs:156` 和 `share.rs:162`（敏感度）；`share::tests::a_query_that_names_no_recipient_gets_locators_and_no_excerpt`、`share::tests::restricted_and_unknown_evidence_gets_no_excerpt_for_anyone`、`share::tests::a_model_is_refused_when_the_binding_allows_no_external_model`、`share::tests::an_unknown_recipient_type_is_treated_as_a_model`；同一條規則的 SQL 版本：`db_share_parity::the_sql_predicate_and_share_shareable_agree_for_every_combination`。生效的敏感度是所有檢查紀錄裡最嚴格的那一個，所以之後的檢查只能收緊、不能放寬（`migrations/0001_core.sql:133`；`db_acl::a_stricter_sensitivity_takes_effect_and_a_looser_one_does_not`）。衍生證據的敏感度，還至少會和它 basis 裡每一筆證據（不論隔幾層）生效的敏感度一樣嚴格：新增 basis 關係或 basis 變嚴格時，衍生證據會在同一個交易裡跟著收緊；basis 變寬鬆則不影響（`migrations/0008_derived_sensitivity.sql:95`、`:163`；`db_derived_sensitivity::a_restricted_basis_makes_an_internal_derivative_restricted_and_withholds_its_excerpt`、`db_derived_sensitivity::tightening_a_basis_later_tightens_its_derivative`、`db_derived_sensitivity::sensitivity_follows_the_lineage_through_two_levels_and_a_diamond`、`db_derived_sensitivity::a_looser_basis_does_not_loosen_the_derivative`）。看起來像指令的文字不會改變任何判斷（`http_query::text_that_looks_like_an_instruction_changes_no_decision`）。

### 權限時效

- 權限檢查超過 binding 的 `max_permission_age_seconds`，或日期晚於資料庫時鐘，就算過期；剛好等於上限仍然有效（`db/query.rs:65`；`crates/kb-contract/src/staleness.rs:12`）。
- 過期的證據兩次檢查都會排除，用 `as_of` 回放歷史時也一樣。回覆帶缺口 `permission_unverified`，這是整個 repo 的狀態，不帶數量、不帶名稱，也不隨查詢內容改變（`db/query.rs:224`；`db_query::an_old_permission_check_excludes_the_evidence_and_reports_a_gap`、`db_query::stale_permissions_still_apply_to_a_historical_replay`、`db_query::the_gap_does_not_depend_on_what_the_caller_asks_for`）。
- 同步缺口只點名 binding，不點名證據。`sync_never` 和 `sync_stale` 只針對呼叫端租戶、同一個 repo、用途清單含這次查詢用途、而且沒被撤銷的 binding；不論查詢問了什麼、binding 有沒有看得到的證據都一樣。其他租戶、其他 repo 或其他用途的 binding 不會被點名，最多點名 32 個（`db/sync.rs` 的 `find_sync_gaps`；`db_sync_freshness::bindings_the_reader_can_not_see_are_never_named`、`db_sync_freshness::a_revoked_binding_is_never_named`、`http_sync_freshness::a_binding_the_reader_may_not_see_is_not_named_and_not_counted`）。歷史查詢（帶 `as_of` 或快照）不帶同步缺口。
- Connector 重送內容沒變的項目，會新增一筆 `acl_checks`，證據就保持有效（`db_acl::a_recheck_keeps_evidence_visible_past_the_old_maximum_age`）。
- 檢查時間比資料庫時鐘快 60 秒以內，存成當下時間；快更多就拒絕（`db/evidence.rs:38`；`db_acl::a_check_dated_far_in_the_future_is_refused_and_writes_nothing`）。
- **還沒做：** 向來源即時重新確認權限。過期就是拒絕。

### 資料庫權限

完整的授權表見[資料流](data-flow.md#資料庫權限)。這裡是同樣的內容，加上每一列對應的測試。`PUBLIC` 在任何資料表和函式上都沒有權限；資料庫層級的撤權是部署步驟 1，而 `kb_api` 或 `kb_worker` 還能在 schema `public` 建立物件時，migration 0001 會拒絕執行（`migrations/0001_core.sql:11`）。

| 資料表 | `kb_api` | `kb_worker` | 授權 | 測試 |
|---|---|---|---|---|
| `repositories` | SELECT | SELECT | `0001_core.sql:264`、`:279` | `db_roles::the_api_can_read_what_it_serves_and_append_evidence_and_outbox` |
| `source_bindings` | SELECT | — | `0001_core.sql:264` | `db_access::the_api_and_the_worker_cannot_loosen_or_read_what_they_should_not` |
| `api_clients` | SELECT | — | `0001_core.sql:264` | `db_roles::the_worker_cannot_read_clients_or_write_evidence` |
| `evidence` | SELECT、INSERT（指定欄位） | SELECT | `0001_core.sql:266`、`:279` | `db_roles::the_api_cannot_change_or_delete_evidence`、`db_roles::the_api_cannot_set_a_column_the_database_owns` |
| `acl_checks` | SELECT、INSERT（指定欄位） | — | `0001_core.sql:271` | `db_roles::the_api_appends_acl_checks_and_cannot_change_them`、`db_roles::the_worker_has_nothing_to_do_with_acl_checks` |
| `acl_state` | SELECT（只由 trigger 寫入） | — | `0001_core.sql:264` | `db_roles::the_api_reads_the_permission_state_and_cannot_write_it`、`db_roles::the_worker_has_nothing_to_do_with_the_permission_state` |
| `outbox` | INSERT（工作目標欄位） | SELECT、UPDATE（進度欄位） | `0001_core.sql:273`、`:280`；`0005_snapshots.sql:185` | `db_roles::the_api_cannot_write_the_search_index_or_change_the_outbox`、`db_roles::the_worker_can_update_the_outbox_but_only_its_progress_columns` |
| `evidence_search` | SELECT | SELECT、INSERT、UPDATE（`tsv`、`indexed_at`） | `0001_core.sql:281` | `db_roles::the_worker_can_write_the_search_index_and_relations`、`db_roles::the_worker_cannot_change_a_relation_or_move_an_index_entry` |
| `relations` | SELECT | SELECT、INSERT | `0001_core.sql:281` | 同上兩個測試 |
| `snapshots` | SELECT、INSERT（repo、版本、binding、`is_default`） | SELECT、UPDATE（`state`、`published_at`） | `0005_snapshots.sql:161`；`0007_snapshot_default.sql:18` | `db_snapshots_schema::the_api_chooses_only_the_repository_the_revision_and_the_requested_binding` |
| `snapshot_sources` | SELECT、INSERT | — | `0010_snapshot_cutoff_seq.sql:173` | `db_snapshot_sources::the_sources_of_a_generation_are_appended_once_and_never_changed_by_any_role` |
| `revocations` | SELECT（`reason` 除外）、INSERT（指定欄位） | — | `0003_revocation.sql:224` | `db_revocation_schema::the_api_reads_the_ledger_except_the_reason_and_the_worker_not_at_all`、`db_revocation_schema::nobody_can_change_or_delete_the_ledger` |
| `revoked_evidence` | SELECT、INSERT | SELECT | `0003_revocation.sql:230` | `db_revocation_schema::revoked_evidence_and_the_lineage_are_append_only_for_every_role_the_owner_included` |
| `evidence_basis` | SELECT、INSERT | — | `0003_revocation.sql:231` | 同一個測試 |
| `claim_sets`、`relation_candidates` | SELECT、INSERT（指定欄位） | SELECT | `0004_relation_candidates.sql:131`；`0006_relation_method.sql:26` | `db_candidates_schema::kb_api_appends_candidates_and_kb_worker_only_reads_them` |

四種用戶端共用 `kb_api`，所以服務程式的角色判斷如果有錯，資料庫擋不住。`kb_owner` 擁有所有資料表；只能新增的 trigger 防得了手誤，防不了刻意停用 trigger 的 owner。

### 資料生命週期

「保留」表示沒有任何程式會刪它：除了 `purge_evidence()`，服務裡沒有 `DELETE`（搜尋 `src/` 確認過）。「擋下」指撤權一提交，每次讀取都會套用的 `revoked_evidence` 過濾。「清除」指 worker 的 `purge` 工作。

| 資料 | 誰建立 | 誰讀 | 保留多久 | 撤權時 | 佐證 |
|---|---|---|---|---|---|
| 證據列：ID、物件類型、原始 ID、版本、出處、雜湊值、衍生資訊 | connector，`POST /v1/ingest` | 查詢（兩次檢查）、worker | 永久。超過 `expires_at` 或 `valid_to` 只是看不到，不會刪 | 立刻擋下。資料列連同中繼資料都留著，因為撤權紀錄和衍生關係都指向它 | `migrations/0001_core.sql:70`；`db/query.rs:87`；`db_revocation_schema::purging_revoked_evidence_clears_its_body_index_and_relations_and_nothing_else` |
| 內文（`evidence.body`） | connector | 查詢，只在兩次檢查都通過後當成摘錄 | 直到被清除 | 立刻擋下；清除時設成 `NULL` | `db/query.rs:745`；`migrations/0004_relation_candidates.sql:116`；`worker::a_purge_job_clears_the_body_the_index_entry_and_the_relations_of_revoked_evidence` |
| `acl_checks` | connector，每個新的或內容沒變的項目各一列 | 把它併進 `acl_state` 的 trigger | 永久 | 不動 | `migrations/0001_core.sql:119`；`db_acl::a_recheck_of_unchanged_content_is_recorded_and_changes_nothing_else` |
| `acl_state` | `acl_checks` 上的 trigger；衍生證據另外由 migration 0008 的 trigger 依 basis 收緊 | 每次查詢 | 永久 | 不動（撤權另外過濾） | `migrations/0001_core.sql:145`；`db_acl::the_state_always_equals_the_aggregate_over_all_checks` |
| 搜尋索引（`evidence_search`） | worker 的 `index` 工作；已撤權的證據不建 | 文字查詢 | 直到被清除 | 清除時刪掉；正在寫的索引會先寫完，撤權才開始，所以清除不會漏掉 | `db/search.rs:18`；`db_revocation_reads::revoked_evidence_is_not_indexed`、`db_revocation_reads::a_revocation_waits_for_an_index_write_in_progress_so_the_purge_cannot_miss_it` |
| 宣告集合與候選關聯 | connector 隨項目送來；宣告清單變了就是新的一組 | ingest（比對重送）、worker 建置 | 永久；證據撤權前，任何角色都只能新增 | 寫入當下就已撤權的證據不存；清除時刪掉 | `migrations/0004_relation_candidates.sql:67`；`http_ingest_relations::evidence_revoked_when_it_is_written_keeps_no_candidates`、`db_candidates_schema::the_purge_deletes_the_candidates_of_revoked_evidence_and_only_those` |
| 各世代的關聯 | worker 的 `build_snapshot` 工作，取截止時間前最新的宣告集合，排除已撤權的證據 | 查詢的相鄰證據 | 永久，封存或清除的世代也一樣 | 清除時從所有世代刪掉；建置期間才撤權的證據，在快照發布前就先清掉 | `db/snapshots.rs:188`、`db/snapshots.rs:249`；`db_snapshots::revoked_evidence_and_other_repositories_are_never_used`、`db_snapshots::evidence_revoked_between_the_read_and_the_publish_leaves_no_relation_behind`、`worker_snapshot::evidence_revoked_after_the_build_loses_its_relations_to_the_purge_job` |
| 快照 | operator，`POST /v1/rebuild` | 查詢（選快照和狀態保護） | 永久；任何角色都不能刪 | 不動。封存是 owner 另外的動作 | `migrations/0005_snapshots.sql:146`；`db_snapshots_schema::what_a_snapshot_is_built_from_never_changes_and_a_snapshot_is_never_deleted` |
| 快照來源（世代建立時每個 binding 的游標） | operator，`POST /v1/rebuild`，在 repo 的排他鎖之下從 `sync_cursors` 複製 | 只出現在 operator 的重建回應；讀取端拿不到 binding 名稱和位置 | 永久；任何角色都不能更新或刪除 | 無。它只記錄進度，不涉及權限 | `migrations/0010_snapshot_cutoff_seq.sql:148`；`db_snapshot_sources::a_generation_records_the_cursor_of_every_binding_that_has_one_at_its_creation`、`http_query_snapshots::a_reader_is_not_told_which_sources_a_generation_was_made_from` |
| Outbox | ingest（`index`）、撤權和 ingest（`purge`）、重建（`build_snapshot`） | worker | 永久；`done` 的列不會清掉。只存 ID 和簡短的錯誤代碼 | 每筆新撤權的證據排一個 `purge` 工作 | `migrations/0001_core.sql:203`；`db/revoke.rs:159`；`db_outbox::the_database_refuses_an_error_code_that_is_free_text` |
| 撤權紀錄（`revocations`） | policy 用戶端 | ingest（binding 已撤權、物件在撤權範圍內）、`kb_api`（讀不到 `reason`） | 永久；任何角色都只能新增，owner 也一樣。`reason` 會存下來，但不回傳、不寫進 log | 新增一列，並把 epoch 加一 | `migrations/0003_revocation.sql:33`；`http_revoke::the_reason_is_stored_as_data_and_never_returned_or_logged` |
| `revoked_evidence` | 撤權（沿衍生關係往下找）；新證據已在撤權範圍內時，由 ingest 寫入 | 每次讀證據 | 永久，只能新增 | 擋下就是靠它 | `db/revoke.rs:159`、`db/evidence.rs:394`；`http_revoke::a_later_revision_of_a_revoked_object_is_written_and_revoked_at_once`、`http_revoke::evidence_derived_from_revoked_evidence_is_written_and_revoked_at_once` |
| 衍生關係（`evidence_basis`） | ingest，來自 `derivation.basis`，只接受同一個 binding | 撤權時的走訪、ingest | 永久，只能新增 | 用來找出衍生的證據 | `db/evidence.rs:355`；`db_revocation::revocation_follows_the_lineage_down_through_several_levels_and_bindings` |
| Repo、binding、用戶端 | `kb_owner` 用 SQL | 身分驗證、每次查詢 | 永久。token 只存 SHA-256 | 撤銷 binding 不會刪掉 binding，也不會停用它的 connector token；只是之後 ingest 會被拒絕 | `migrations/0001_core.sql:53`；`db/evidence.rs:343` |
| 服務 log | `kb-api`、`kb-worker`（`tracing`） | 部署的維運人員 | 由部署決定，**未驗證** | 不動 | 只記 ID 和代碼：`http/revoke.rs:74`、`http/rebuild.rs:87`、`worker.rs:196`、`http/error.rs:108` |
| `kb-graph` 的解析快取（客戶端） | `kb-graph --cache-dir`，每個 binding 一個分區，0700/0600 | 同一個 binding 之後的 `kb-graph` 執行 | 直到超過容量被淘汰，或被刪掉 | 服務碰不到；要刪掉該 binding 的分區目錄 | `crates/kb-graph-cli/src/disk_cache.rs:179`；`crates/kb-graph-cli/tests/incremental.rs::the_same_binding_name_in_another_repository_gets_its_own_partition`、`…::the_cache_is_private_to_the_user_and_leaves_no_temporary_files` |
| `kb-graph` 的批次檔（客戶端） | `kb-graph --out`，目錄 0700、檔案 0600 | `kb-graph-post`，記憶體裡只留每個檔案的 SHA-256 和一批內容 | 直到使用者刪掉 | 碰不到 | `crates/kb-graph-cli/src/output.rs:41`；`crates/kb-graph-post/src/batches.rs:4`；`crates/kb-graph-cli/tests/build.rs::the_output_is_private_to_the_user` |
| Trace JSON（客戶端） | `kb-graph trace`，只印到 stdout；不用快取、不寫檔 | 呼叫的人 | 看呼叫的人存不存 | 碰不到 | `crates/kb-graph-cli/src/cli.rs:268`；`crates/kb-graph-cli/tests/trace.rs::two_pull_requests_traced_at_the_same_time_share_nothing` |
| 備份 | 部署環境 | 還原 | 由部署決定 | **還沒處理**：撤權紀錄和資料在同一個資料庫，還原會讓撤權的內容回來 | `migrations/0003_revocation.sql:12`；[維運](operations.md#備份與還原)（手動程序，沒有測試） |
| 服務內的快取 | 目前沒有 | — | — | — | `src/` 裡沒有快取的程式碼 |

清除工作失敗五次就停在 `failed`，內文會留在資料庫裡（透過 API 仍然讀不到），要等 `kb_owner` 手動重設（`db/outbox.rs:20`；[維運](operations.md#outbox-工作)）。

### 還沒做

對照 [#3](https://github.com/libterty/knowledge-platform/issues/3) 的驗收條件：

1. **跨租戶、跨 repo、跨身分的隔離。** 租戶、repo、provider instance、用途和同名物件都有測試（`db_query::two_provider_instances_with_the_same_repository_id_do_not_mix`）。衍生證據現在會取整條 basis 裡最嚴格的敏感度（migration 0008，見[分享規則](#分享規則)）。還沒做：人的身分（reader 是用戶端 token），以及平台自己產生的摘要（目前沒有）。受眾只和用戶端清單比對。
2. **撤權後不再出現。** 撤權、晚到的證據、衍生的證據、索引寫入和快照建置，上面都有涵蓋。還沒做：人員離職、移除 App（還沒有 connector）、快取命中（沒有快取）、備份還原。已撤權證據的中繼資料（出處、原始 ID、衍生資訊、`acl_checks`）永久保留。過期的證據只是看不到，從來不刪。封存和清除的世代，關聯都還留著。
3. **權限矩陣、資料生命週期、負面測試。** 就是這頁。沒有測試的格子：operator token 呼叫 `/v1/ingest`、`/v1/revoke`，以及停用用戶端 token。CI 會對每個非草稿的 PR 跑 `make db-test`（`.github/workflows/ci.yml:82`、`:110`）；`db-test` 列在 `ci-ok` 的 `needs` 裡（`:117`），而 workflow 註明 `ci-ok` 是唯一的必要檢查（`:112`）；ruleset 是否真的要求 `ci-ok`，屬於 repo 設定，這頁無法確認。目前也還沒有機制把權限測試失敗和試行擴大綁在一起。
4. **備份、撤權、還原。** 還沒做。撤權紀錄和資料在同一個資料庫；還原程序是手動的，沒有測試。
5. **兩個 reader 共用熱快取。** 沒有快取。policy epoch 以 repo 為單位，不是以來源物件為單位。
6. **權限超過時效。** 會拒絕。還不能向來源即時重新確認。
