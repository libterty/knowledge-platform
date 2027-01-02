# Contracts

The wire format between the knowledge platform service and its clients. The JSON Schemas in `v1/` are the source of truth. The Rust types in `crates/kb-contract` mirror them, and tests check that the examples and the main rules agree between the two.

All data in this directory is synthetic. Hosts end in `.invalid` or `.example` (a name without a dot, such as `acme-prod`, is not allowed either), and `tests/synthetic_only.rs` checks that. The one other host is `github.com`, only under `/example-org/` and without a `..` path segment.

## Layout

| Path | What it is |
|---|---|
| `v1/common.schema.json` | Definitions the other schemas share: scope, object, timestamp, locator and so on |
| `v1/<kind>.schema.json` | One schema per record or message, JSON Schema draft 2020-12 |
| `v1/examples/*.json` | Synthetic documents. Every one validates against its schema, except `*.v2.json`, which is a deliberate failure |
| `v1/evidence-id.vectors.json` | Fixed inputs with the expected preimage and evidence ID |

Records: `repository`, `source-binding`, `evidence`, `claim`, `relation`, `snapshot`, `policy`. Operations: `ingest`, `query`, `revoke`, `rebuild` and `checkpoint`, each with a `-request` and a `-response`. Failures use `error`.

## Versioning

Every document has `"schema": "<kind>/v<major>"`, for example `"evidence/v1"`. Only the major version is in the tag.

- **Major.** Remove or rename a field. Change a type. Make an optional field required. Narrow what a value may be. Change what a field means. A new major is a new tag and a new directory (`v2/`).
- **Minor.** Add an optional field. Add a value to an open set (see below). Loosen a limit. The tag does not change.
- Schemas do not set `additionalProperties: false` and the Rust types do not deny unknown fields. A reader ignores fields it does not know, so an old client keeps working after a minor change.
- A reader rejects a major version it does not support. It says which kind and which major (`UnsupportedMajor`); it does not guess.
- A missing `schema` is an error. It is never read as v1.
- Key order, whitespace and the order of an unordered list are not part of the contract.

## Unknown values

Two fields have open sets of values, so a new value is a minor change. A reader that meets a value it does not know must fail closed.

| Field | Known values | Unknown value |
|---|---|---|
| `sensitivity` | `public`, `internal`, `confidential`, `restricted` | Treat as `restricted`. In Rust, `Sensitivity::Unknown` and `effective()` |
| `claim.state` | `proposed`, `verified`, `approved`, `deprecated` | Do not apply the claim. In Rust, `ClaimState::Unknown`, and `applies()` is false |

Both fields are open strings with `minLength: 1`. An empty string is not a value: the schema and the Rust types both refuse it, so it is never read as `Unknown`. Writing an `Unknown` value back out writes the text `unknown`, not the original value. Gap names are plain strings, and a client that meets one it does not know treats the answer as incomplete. Other enums (`kind`, `resolution`, `status`, `target`, snapshot `state`, error `code`) are closed: a new value is a new major version.

## Field rules

- **Scope** is `{tenant, org, provider_instance, repository}`. It is how records are isolated. Records of different scopes never mix.
- **Object** is `{type, native_id, revision, fragment?}`. For `commit`, `file` and `symbol` the revision is 40 or 64 lowercase hex characters, and a `commit` object's revision must equal its `native_id` (compared exactly). JSON Schema cannot compare two fields, so only the Rust contract enforces this; a schema-only validator accepts a mismatch and the service refuses it as `invalid_request`. Other objects keep the provider's own revision. A fragment, when present, is not empty.
- **Strings** are at least one character (`minLength: 1`), except ingest `content` and query `excerpt`, which may be empty. In Rust, every such field is a `NonEmpty` or a type built on it.
- **Integers** are written without a fraction or exponent: `5`, never `5.0`, and stay within the range below. See [Known differences](#known-differences-between-the-schemas-and-the-rust-types).
- **Timestamps** are UTC to the second: `YYYY-MM-DDTHH:MM:SSZ`. Offsets, fractions and leap seconds (`:60`) are not accepted.
- **Locator** is an `http` or `https` URL of at most 2048 characters, with no credentials, whitespace or control characters. U+FEFF counts as whitespace. The scheme is lowercase.
- **`content_digest`** is `sha256:` and 64 lowercase hex characters.
- **Evidence** has `event_time` unless it is code, and `valid_to` is never earlier than `valid_from`. It has no pull request fields: a review query and an onboarding query return the same evidence for the same object, and only the query differs.
- **Binding** `max_permission_age_seconds` is required and at least 1. A permission check older than that is stale (`is_permission_stale`). A check exactly that old is fresh. A check dated in the future counts as stale.
- **Relation** lines start at 1, `line_end` is not before `line_start`, and `confidence` is from 0 to 1.
- **Query request** may pin a published generation with `snapshot` (`{"generation": N}`, the same shape the response returns) and may set `deadline_ms`, a positive number of milliseconds. `revision`, when present, is a commit-style revision in the request and in the response.
- **Ingest** takes 1 to 100 items. The server sets `scope`, `evidence_id`, `recorded_at` and `policy_epoch`; the binding decides the repository.
- **Ingest request** holds 1 to 100 items, each with at most 524288 bytes of `content`. The service also limits the whole request body to 8 MiB (8388608 bytes) and answers a larger one with `413 payload_too_large`, so a batch of items near the per-item limit holds fewer than 100.
- **Sync cursor (`checkpoint`, added in v1 as a minor change, #6).** Each binding has one cursor, held by the service: `seq`, how many times it has advanced (0 before the first time), and `position`, a string of 1 to 1024 bytes that the connector chose and the service stores and returns unchanged and never interprets.
  - An ingest request may carry `checkpoint: {after, advance_to?}`. `after` (0 to 9007199254740991) is the `seq` the connector last read, 0 if none. If it is not the `seq` the service holds, the answer is `409 conflict` **without** `error.item`, and nothing is written, not even items that would have been `unchanged`. Two requests with the same `after` give one `200` and one `409`. A revoked binding is answered `403` before the cursor is looked at.
  - With `advance_to` the service writes the items and then sets `seq = after + 1` and the position, in the same transaction. Without it the request is a fence check only, for the batches of one page that come before the last. A request with `advance_to` and an `after` of 9007199254740991 is refused with `400`, because `after + 1` would leave the integers the contract allows (JSON Schema cannot compare the two, so this is the service's rule).
  - The response carries `checkpoint: {seq, position?}`, the cursor as the service holds it after the request, exactly when the request carried one. **A connector must stop when the response to a request with a checkpoint has none.** A service older than this field ignores the request field, writes the items without the fence and answers without it, and the connector must not go on as if it were fenced.
  - `POST /v1/checkpoint` with `{"schema": "checkpoint-request/v1"}` returns `{schema, seq, position?}` of the caller's own binding (`seq` 0 and no position when it never advanced). Only a connector client may call it, a revoked binding is answered `403` as on ingest, and the binding comes from the client, never from the body. A connector takes this value as the truth after a restart, also when it is lower than what the connector remembers.
  - A cursor has a `position` exactly when its `seq` is above 0. The schema says it with `if`/`then`/`else` on `checkpoint` of an ingest response and on a checkpoint response, and Rust checks it too.
  - The error code is the existing `conflict`. Its message says that the checkpoint moved, not that an item conflicts. A `409` with `item` is a different digest, and one without it is a moved checkpoint.
- **Relation claims.** An ingest item may carry `relations`, at most 1000 edges it found in that item (`{from, to, type, location?, resolution, confidence, method?}`, the fields of a relation without the ones the server sets). They are candidates, not relations yet. The claims of an item are a *claim set* of its evidence, and sets are versioned, newest wins:
  - A new item stores its claims as set 1. An item without claims has no set, which reads as an empty one.
  - Sending a known item again (same digest) with claims that differ from its newest set appends them as the next set and is answered `unchanged`; with the same claims as the newest set (order and repeats do not matter) nothing is written. Older sets stay as history, and an empty list is a set too, so it retracts the claims before it. A different digest is still `409 conflict`, and the error names the item (`error.item`, its 0-based position in the request).
  - Revoked evidence stores no set, and the purge deletes all of them. A later job that builds relations from candidates uses only the newest set of each piece of evidence.
  - `location` is required when the item's object is code (`commit`, `file` or `symbol`, the same set that makes `event_time` optional) and optional for any other object, which may have no place in a file. For a code object `location.revision` is the object's revision; a claim of another object that has a location keeps its own code revision.
  - `method` (optional, added in v1 as a minor change, #89) says how the edge was detected, for example `tree-sitter/rust@0.24.2:use_alias`, `text` or `indexer:scip-rust`. It is 1 to 128 characters of `a-z`, `0-9` and `. _ : / @ -`, starting with a letter or digit (`^[a-z0-9][a-z0-9._:/@-]{0,127}$`), and `null` is refused. The service never interprets it: it is stored with the candidate and copied to the relation that the candidate wins, and no HTTP response returns it yet. It is not part of the relation's identity: the same edge found by two methods is one relation (see the next item). A relation (`relation/v1`) has the same optional `method`; a claim or relation without one was sent by a connector that did not say. Evidence that is sent again with the same edges but other methods is a changed claim set, so it appends a new set.
  - A `to` that names a node of another repository is only text: it is never looked up outside the repository. A claim is part of the item's size, so it counts against the 8 MiB request limit.
- **Rebuild request** asks for a new snapshot generation: `repo`, `revision` (a commit-style revision), an optional `binding`, an optional `default` and a `reason`. The schema leaves `revision` optional so a later version can default it; this service requires it and answers `400` without one. `binding` is recorded with the generation and does not narrow the build. `default` (optional, added in v1 as a minor change, #107) says the generation is of the repository's default branch; a query that names no snapshot reads the newest ready generation with `default: true`, not one built for a pull request head after the field exists. **Leaving `default` out means `false`**, so a caller that rebuilds the default branch must send `default: true` or its generations are not read by unpinned queries (a service older than this field ignores it). Generations that existed before the field count as default, including one built for a pull request head, so after upgrading send one `default: true` rebuild of the default branch. Only an operator client may call it, and the answer is `{generation, state: "building", sources}`; a worker then builds the generation. `sources` (added in v1 as a minor change, #6) is the cursor of each binding of the repository at the moment the generation was made, as `{binding, checkpoint, seq}`: `checkpoint` is the position the connector stored, unchanged, and `seq` how many times the cursor had advanced (1 or more). A binding with no cursor yet is not listed, which reads as `seq` 0, and an empty list means none had one. The generation holds exactly the batches up to those cursors. The list names bindings, so only the operator that asked for the rebuild gets it: a query response carries `snapshot: {generation}` and nothing about how the generation was made. A service that does not record them leaves `sources` out. `snapshot/v1` uses the same item in its `sources`; `seq` is optional there too, and a document without it is still valid.
- **Snapshots in a query.** A query that names a `snapshot`, a `revision`, or both is answered from one `ready` generation of the repository: with only a `revision`, the newest ready generation built for it; with both, they must agree. The answer carries `snapshot` and `revision`, never reads evidence written after the generation's cutoff, which is a position in the order of writes and not a time, so a batch that commits in the same second as the rebuild's request is still after it (`as_of` can only move the time earlier), and still checks current permissions and revocation. A generation that is missing (a number of another repository counts as missing), still building, or built for another revision gives the gap `snapshot_unavailable`; a fenced or purged one gives `snapshot_fenced`. Either way there are no items, so no locator or excerpt. A query that names neither reads the latest ready generation for its relations and reports it in `snapshot`; its `as_of` is the caller's value, or now, and is not capped. A pinned snapshot that is fenced or purged while the query runs gives `snapshot_fenced` with no items. A query that named no snapshot and whose generation is fenced while it runs keeps the evidence it found itself, loses the neighbors from that generation, and gets the gap `relations_unavailable` (only when it has objects) and no `snapshot`. A build that fails for good leaves its generation `building`; the owner clears it by fencing it, and it never becomes `failed`.
- **Related evidence.** A query with `objects` and a snapshot also returns the evidence one hop away in that generation (a node is `{kind: object type, id: native ID}`), marked with the reason `relation` and ordered by evidence ID after the direct hits: for an edge that starts at a requested object, the evidence of the node it points to (code evidence only at the generation's revision); for an edge that ends at one, the evidence that cites the edge. For an edge that starts at a requested object, the edge's own evidence must also pass the sharing rules for the recipients (sensitivity, at least one recipient, `external_model` and region for a model) both when read and again just before sharing, so a query without recipients never follows outgoing edges and reports no gap for it. At most 1,000 such edge-evidence rows are followed per query, counting only those that pass the sharing rules, so `relations_truncated` never depends on edges the recipients may not be told about. Each item passes the same checks as a direct hit (tenant, time window, permission age, revocation, purpose). The neighbors count against the request's `limit` (what the direct hits leave) and are at most 50; when that cap cuts some off, the gap is `relations_truncated`. The graph is what was known at the generation's cutoff, so there are no neighbors, and the gap is `relations_unavailable`, when `as_of` is earlier than the cutoff or when a requested code object names another revision than the generation's. Gaps are free strings in the schema, so these two are additive within v1.
- **Which claims a generation holds.** For each piece of evidence written by the cutoff and not revoked, the newest claim set written by the cutoff (an empty newest set retracts the older ones). A claim with a `location` counts only when its `location.revision` is the generation's revision, so a connector must send code evidence again at each revision it wants answered; a claim without a location always counts. Variants of one edge in a set become one, chosen by a fixed rule: the highest confidence, then the strongest resolution, then the smallest `method` in byte order (a claim without a method comes last). `method` is not part of the edge, so variants that differ only in it collapse, and the relation keeps the method of the claim that won.
- **Query response** embeds a complete evidence record in each item. `snapshot` is `null` when no snapshot answers. When a recipient may not see content, the item has no `excerpt` and `excerpt_withheld` says why.

JSON Schema cannot express two rules, because draft 2020-12 has no keyword that compares one field with another: `valid_to >= valid_from` on evidence and `line_end >= line_start` on a relation location. Rust checks both, in `kb_contract::schema_tag::decode`. A validator that only runs the schema accepts a relation whose `line_end` is before `line_start`, so a reader must also check it (see the table below). The revoke rule (`object` is present exactly when `target` is `object`) is in `revoke-request.schema.json` as `if`/`then`/`else`, and Rust checks it too.

### Validating with the schemas

Turn on **format assertions** when you validate. JSON Schema draft 2020-12 treats `format` as an annotation by default, and `timestamp` uses `format: date-time`. With assertions off, a validator accepts a date that does not exist. The patterns catch the cases a format check would also catch (such as the leap second), but do not rely on them alone.

### Known differences between the schemas and the Rust types

`tests/contract.rs` takes every string in every example, sets it to `""`, and requires the schema and the Rust type to give the same answer. It does the same kind of check for time and URL edge cases. These differences are kept on purpose, and they are the only ones:

| Input | Schema | Rust | Why it stays |
|---|---|---|---|
| An integer field written as `5.0` | accepts (`type: integer` accepts any number with no fractional part) | refuses | JSON Schema has no keyword that refuses `5.0` (`multipleOf: 1` accepts it too). The Rust types are the stricter side, so a document that passes both is unambiguous. Writers must emit integers without a fraction. |
| Ingest `content` of more than 524288 bytes but at most 524288 characters (any text with multi-byte characters) | accepts (`maxLength` counts characters) | refuses | JSON Schema counts characters, and the limit exists because of bytes: a longer text can not be indexed for search. The Rust side is the stricter one; the schema's `maxLength` is its loosest form. |
| A range that ends before it starts: `relation.location.line_end` before `line_start`, evidence `valid_to` before `valid_from` | accepts (each field is checked alone) | refuses | Draft 2020-12 cannot compare two fields. The Rust side is the stricter one, and the service reads documents through it. |
| An ingest relation claim of a code object whose `location.revision` is not the object's `revision` | accepts | refuses | Same reason: two fields of different objects. |
| A `commit` object whose `revision` is not its `native_id` | accepts | refuses | Same reason: two fields of one object. |
| A cursor position (`checkpoint.advance_to` of an ingest request, `position` of an ingest or checkpoint response) of more than 1024 bytes but at most 1024 characters (any text with multi-byte characters) | accepts (`maxLength` counts characters) | refuses | Same kind of difference as ingest `content`: the limit is in bytes, because the service stores the position in a column that holds 1024 bytes. The Rust side is the stricter one. |
| A line number (`line_start`, `line_end`) above 2147483647 | accepts (up to 4294967295) | accepts | The service stores lines as 32 bit signed integers and refuses a larger one with `400 invalid_request`, for every item, also one whose evidence is revoked. The limit is the service's, not the contract's. |

`an_integer_written_with_a_fraction_is_a_known_difference` runs that check on every integer in the examples, and `a_range_that_ends_before_it_starts_is_a_known_difference` pins the range rows, and `an_ingested_commit_object_must_be_its_own_revision` pins the commit row, so a change on either side shows up.

Every optional field is the same on both sides when it is present: it must hold a value, and `null` is refused. `an_optional_field_written_as_null_is_refused_by_the_schema_and_by_the_rust_types` reads the optional properties from the schemas and sets each one to `null`.

### Integer ranges

Every integer in a schema has a `maximum`, and Rust refuses the same value. Counts and sizes that Rust reads as `u32` (`version`, `config_version`, `line_start`, `line_end`, `limit`, `max_excerpt_chars`, `deadline_ms`, error `item`) stop at 4294967295. The service is narrower for lines: it stores them as 32 bit signed integers and answers `400` for a line above 2147483647 (see the table above). Fields that Rust reads as `u64` (`generation`, `epoch`, `policy_epoch`, `max_permission_age_seconds`, `after`, `seq`) stop at 9007199254740991 (2^53 - 1), not at 2^64 - 1: many JSON validators and parsers read numbers as doubles, which cannot hold a larger integer exactly, so the same document could pass in one and fail in another. `kb_contract::safe_int` makes Rust refuse what the schemas refuse. `every_integer_field_stops_at_the_same_limit_in_the_schema_and_in_rust` checks the limit and the limit plus one on every integer in the examples, and `every_integer_in_every_schema_has_a_maximum` catches a field the examples do not carry.

## Evidence ID

`ev-` plus the lowercase hex SHA-256 of a preimage. The preimage is a list of fields, each written as an 8-byte big-endian length and then its UTF-8 bytes. The fields, in order: the domain tag `kb-evidence-id/v1`, the four scope parts, `source.provider`, `source.instance`, the binding, the object type, native ID, revision, and the fragment (empty when absent).

Lengths keep the fields apart: `("a|b", "c")` and `("a", "b|c")` give different IDs, and so do the same issue number in two bindings.

The source is in the ID. The same binding name and object on two source instances (for example after a binding is pointed at another tracker) are two pieces of evidence, and a move of one character between `source.provider` and `source.instance` also changes the ID. `kb-contract` has no hash function. It builds the preimage (`evidence_id_preimage`) and validates the ID format. The service hashes the preimage, and `v1/evidence-id.vectors.json` lets both sides check themselves.

## Content is data

Evidence and ingest `content` can hold text that looks like an instruction. A reader treats it as a string. The ingest example contains such text on purpose.

## Reading these contracts from repo-context-review

The review tool keeps its own types and works offline. To use the knowledge platform it should:

1. Copy `v1/*.schema.json` and `v1/examples/` into its repository, and record the version it copied.
2. Read documents with its own serde types. `serde` and `serde_json`, which it already uses, are all it needs. Read by key name, ignore unknown fields, refuse empty strings where the schema has `minLength: 1`, and reject a missing `schema` or a major version it does not support.
3. Optional, recommended: run a test that validates every vendored example against the vendored schema and deserializes it with its own types. If it does, use the `jsonschema` crate with default features off (`default-features = false`), which keeps its HTTP client out of the build, and turn format assertions on.
4. Treat an unknown `sensitivity` as `restricted` and an unknown claim `state` as not applicable.

It does not need a network or a dependency on `kb-contract`.
