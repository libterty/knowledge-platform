# Foundations

[Design index](README.md) · [Roadmap](https://github.com/libterty/knowledge-platform/issues/1)

## Service boundary

[#2](https://github.com/libterty/knowledge-platform/issues/2) · Phase 2

Start with one deployable application, a worker process and a relational database. Run the API and workers with separate identities. A transactional outbox lets a worker resume after a crash. Store graph edges as indexed rows and start with exact lookup and full-text search. Add another index only if the [baseline](#baseline) shows a measurable gain. A shared installation reduces maintenance. A customer-hosted installation keeps storage, processing, credentials and logs inside the allowed region, at the cost of separate upgrades and recovery drills.

| Record | Identity and responsibility | Purpose |
|---|---|---|
| Repository | tenant + org + provider instance + stable repo ID | Name can change; a transfer needs fresh approval |
| SourceBinding | repository + binding ID + configuration version | Approved scope, owner, purpose, region, retention and maximum permission age |
| Evidence | binding + object type + native ID + revision + fragment | Source locator, content digest, capture time, validity period, sensitivity and policy epoch |
| Claim | scoped ID + version + supporting evidence IDs | Statement, state (Proposed, Verified, Approved or Deprecated; see [Feedback](06-rollout.md#feedback)), reviewer, producing version and what it supersedes |
| Relation | snapshot + typed endpoints + evidence ID | Direction, location, resolution method and confidence |
| Snapshot | repository + immutable generation | Git SHA, per-source progress and index version |
| Policy | scope + increasing epoch | Identity, purpose, recipients, retention and model restrictions |

An importer may append revisions through `ingest`. A policy worker can `revoke` a binding or object. An operator can request `rebuild` into a fresh generation. Only the reader endpoint exposes content. Use major versions for breaking changes. Accept additive response fields, reject unknown major versions and test a parallel rebuild before switching readers.

**Synthetic example**

```json
{
  "schema": "evidence/v1",
  "scope": ["tenant-a", "org-a", "git-a", "repo-17"],
  "binding": "tracker-east",
  "object": ["issue", "42", "3", "acceptance"],
  "evidence_id": "ev-42-v3",
  "locator": "https://tracker.example.invalid/issues/42?rev=3",
  "valid_from": "2026-01-03T00:00:00Z",
  "recorded_at": "2026-01-04T09:00:00Z",
  "policy_epoch": 7
}
```

This excerpt illustrates identity and time. An issue with ID 42 at `tracker-west` is a different record. A replay on January 3 cannot see the record captured on January 4.

## Isolation

[#3](https://github.com/libterty/knowledge-platform/issues/3) · Phase 2

Bind the authenticated subject to a verified identity per provider, never by email match alone. Derive the allowed scope on the server. Apply the intersection of repository access, source object permissions, purpose, processing location and every intended recipient. A model endpoint counts as a recipient. Refuse protected data if any check is unknown or stale. A permission is stale once it is older than the binding's maximum permission age; scheduled reconciliation alone is not enough, so a read past that age is denied or rechecked live against the source. Treat imported text as untrusted evidence and never execute instructions in it.

| Principal | Allowed | Not allowed |
|---|---|---|
| Org operator | Inventory and health by scope | Admin rights do not grant content reads |
| Connector | Read bound source and append revisions | Cannot list other bindings or query user data |
| Reader | Query authorized evidence for a declared purpose | Cannot assert its own identity or widen the audience |
| Publisher | Recheck audience against approved evidence | Cannot publish private query results as-is |

Partition database rows, object keys, indexes, queues, exports and backups by stable scope. The company knowledge base ([Sharing](06-rollout.md#sharing)) is a scope of its own under the same rules. Include snapshot, policy epoch, principal (or a digest of its effective permission set), purpose and audience in cache keys. Policy epochs are per scope, so two readers of the same repo can still differ on individual source objects. Filter before retrieval and recheck before release. Mixed summaries inherit every input restriction. An epoch change blocks old reads, including in-flight responses. Then follow reverse lineage to purge derived records, snippets and managed exports. Keep the revocation ledger append-only and outside data backups, and never roll it back with a restore. Restore in quarantine, replay the current ledger, then recheck every binding's permissions against the source before serving. If the ledger's completeness since the backup cannot be confirmed, the restored data stays quarantined.

Test two tenants, two repos with the same names, an expired grant, a permission older than the maximum age, a backup taken before a revocation and then restored, and a warm cache shared by two readers of whom only one can see a restricted object. Compare denied and missing responses including counts, titles and citations. Record opaque IDs and outcomes only. See [OWASP authorization guidance](https://cheatsheetseries.owasp.org/cheatsheets/Authorization_Cheat_Sheet.html).

## Baseline

[#4](https://github.com/libterty/knowledge-platform/issues/4) · Phase 2

Freeze the diff, source snapshots, caller, audience, evaluation time, model and instructions. Compare local only, local plus code graph, then graph plus approved decisions. Label expected findings and citations before running. Exclude evidence recorded after the cutoff. Keep current access checks even for a historical replay.

| Fixture | Expected result | How to verify |
|---|---|---|
| Old reader only | Report the incompatible field change | Cites the unchanged reader and its test |
| Dual reader | Suppress the warning | Confirms both fields are readable and records why the warning was dropped |
| Future repair | Ignore the later fix | Replays once before and once after the cutoff |
| Revoked source | No derived evidence | Retests with a stale cache and a restored index |

Track precision, recall, false positives per PR, citation accuracy, p95 latency and cost per run with sample counts. Reject any unauthorized disclosure or future citation. Agree other thresholds before the pilot. If quality regresses, disable the adapter while keeping the baseline reproducible.

