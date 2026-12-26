# Contracts

The wire format between the knowledge platform service and its clients. The JSON Schemas in `v1/` are the source of truth. The Rust types in `crates/kb-contract` mirror them, and tests check that the examples and the main rules agree between the two.

All data in this directory is synthetic. Hosts end in `.invalid` or `.example`, and `tests/synthetic_only.rs` checks that.

## Layout

| Path | What it is |
|---|---|
| `v1/common.schema.json` | Definitions the other schemas share: scope, object, timestamp, locator and so on |
| `v1/<kind>.schema.json` | One schema per record or message, JSON Schema draft 2020-12 |
| `v1/examples/*.json` | Synthetic documents. Every one validates against its schema, except `*.v2.json`, which is a deliberate failure |
| `v1/evidence-id.vectors.json` | Fixed inputs with the expected preimage and evidence ID |

Records: `repository`, `source-binding`, `evidence`, `claim`, `relation`, `snapshot`, `policy`. Operations: `ingest`, `query`, `revoke` and `rebuild`, each with a `-request` and a `-response`. Failures use `error`.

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

Writing an `Unknown` value back out writes the text `unknown`, not the original value. Other enums (`kind`, `resolution`, `status`, `target`, error `code`) are closed: a new value is a new major version.

## Field rules

- **Scope** is `{tenant, org, provider_instance, repository}`. It is how records are isolated. Records of different scopes never mix.
- **Object** is `{type, native_id, revision, fragment?}`. For `commit`, `file` and `symbol` the revision is 40 or 64 lowercase hex characters. Other objects keep the provider's own revision. A fragment, when present, is not empty.
- **Timestamps** are UTC to the second: `YYYY-MM-DDTHH:MM:SSZ`. Offsets and fractions are not accepted.
- **Locator** is an `http` or `https` URL of at most 2048 characters, with no credentials, whitespace or control characters.
- **`content_digest`** is `sha256:` and 64 lowercase hex characters.
- **Evidence** has `event_time` unless it is code, and `valid_to` is never earlier than `valid_from`. It has no pull request fields: a review query and an onboarding query return the same evidence for the same object, and only the query differs.
- **Binding** `max_permission_age_seconds` is required and at least 1. A permission check older than that is stale (`is_permission_stale`). A check exactly that old is fresh. A check dated in the future counts as stale.
- **Relation** lines start at 1, `line_end` is not before `line_start`, and `confidence` is from 0 to 1.
- **Ingest** takes 1 to 100 items. The server sets `scope`, `evidence_id`, `recorded_at` and `policy_epoch`; the binding decides the repository.
- **Query response** embeds a complete evidence record in each item. `snapshot` is `null` when no snapshot answers. When a recipient may not see content, the item has no `excerpt` and `excerpt_withheld` says why.

JSON Schema cannot express two rules: `valid_to >= valid_from`, and the revoke rule that `object` is present exactly when `target` is `object`. Those are checked in Rust. Validate a document with the schema and read it with `kb_contract::schema_tag::decode`, which runs those rules.

## Evidence ID

`ev-` plus the lowercase hex SHA-256 of a preimage. The preimage is a list of fields, each written as an 8-byte big-endian length and then its UTF-8 bytes. The fields, in order: the domain tag `kb-evidence-id/v1`, the four scope parts, the binding, the object type, native ID, revision, and the fragment (empty when absent).

Lengths keep the fields apart: `("a|b", "c")` and `("a", "b|c")` give different IDs, and so do the same issue number in two bindings. `kb-contract` has no hash function. It builds the preimage (`evidence_id_preimage`) and validates the ID format. The service hashes the preimage, and `v1/evidence-id.vectors.json` lets both sides check themselves.

## Content is data

Evidence and ingest `content` can hold text that looks like an instruction. A reader treats it as a string. The ingest example contains such text on purpose.

## Reading these contracts from repo-context-review

The review tool keeps its own types and works offline. To use the knowledge platform it should:

1. Copy `v1/*.schema.json` and `v1/examples/` into its repository, and record the version it copied.
2. Read documents with its own serde types. Read by key name, ignore unknown fields, and reject a missing `schema` or a major version it does not support.
3. Run a test that validates every vendored example against the vendored schema and deserializes it with its own types.
4. Treat an unknown `sensitivity` as `restricted` and an unknown claim `state` as not applicable.

It does not need a network or a dependency on `kb-contract`.
