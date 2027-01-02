# GitHub ingestion

[Design index](README.md) · [Roadmap](https://github.com/libterty/knowledge-platform/issues/1)

## Inventory

[#5](https://github.com/libterty/knowledge-platform/issues/5) · Phase 2

Page through the [GitHub App installation inventory](https://docs.github.com/en/rest/apps/installations#list-repositories-accessible-to-the-app-installation) in metadata-only mode. Upsert by stable ID. Show the authorized subset and estimates for history depth, excluded paths and bytes. The owner approves the customer boundary, region, retention, cost cap and source list. Leave forks, archives and newly discovered repos pending. A rename updates display fields. A transfer suspends the binding and requires fresh approval.

```mermaid
flowchart TD
    P[Pending] -->|Approved| B[Backfill]
    B --> C[Catch up]
    C -->|Reconciled| R[Ready]
    C -->|Gap| H[Reconcile]
    H --> C
    R -->|Access lost| S[Suspended]
    S -->|Approved again| B
    S -->|Offboard| X[Purge]
```

Suspension can interrupt any active state. Give each repository a work queue and bounded concurrency. Resume failed pages from the last checkpoint. Test a stalled monorepo beside a small repository that must reach Ready independently.

## Synchronization

[#6](https://github.com/libterty/knowledge-platform/issues/6) · Phase 2

1. Verify notifications and durably enqueue the minimum allowed event before acknowledging. Capture a watermark **before** paging through history. Without a reliable cursor, overlap time windows and deduplicate by object and revision.
2. Backfill a staging generation. Replay later events per binding. Key operations by binding, object, revision and operation. Refetch the authoritative object if revisions cannot be ordered.
3. Commit the revision, derived-work outbox and checkpoint together. Retrying a page after a crash must produce the same state. A checkpoint records ingestion progress only.
4. Reconcile inventory, permissions and missing events on a schedule. Validate derived indexes against the same generation, then atomically publish its manifest. A query pins one manifest throughout.
   Publishing is the operator's: after a connector finishes a pass, the operator asks for a rebuild. The generation ends at the last batch committed by then, and the answer lists each binding's cursor at that point ([ADR 0005](adr/0005-exact-snapshot-cutoff.md)), so the operator can see whether every connector had finished.
5. Prioritize revocations. Fence the old generation immediately, counting from when the platform learns of the revocation through an event, reconciliation or a live check. If the notification is lost, exposure is bounded by the binding's maximum permission age. Retain a minimal deletion marker. Only a verified new grant and a fresh read can restore access.

[Failed GitHub deliveries](https://docs.github.com/en/webhooks/using-webhooks/handling-failed-webhook-deliveries) require active repair. Simulate a missed push, duplicate delivery and a worker crash. Compare the final manifest with a clean build. Mark unrecoverable intervals as gaps.

## Code graph

[#7](https://github.com/libterty/knowledge-platform/issues/7) · Phase 2

Pin a commit. Cache parsed files by scope, blob, language, parser version and build configuration. Each edge records the two symbols, relationship, path, lines, revision and resolution method. Classify links as resolved, inferred or unknown. Text matches are candidates. Start with the tree-sitter grammars that `repo-context-review` already uses (Go, JavaScript/TypeScript, Python, Rust) and textual references, without executing project code.

For a diff, remove obsolete edges, parse changed paths and revisit reverse references to changed exports. Rebuild the affected module or repository after ambiguous renames, configuration changes or missing history. PR overlays are private to the repo, base, head and PR. Discard on close. Only an authorized branch update can advance the published graph.

## Decisions

[#8](https://github.com/libterty/knowledge-platform/issues/8) · Phase 2

Build module summaries from code, tests, decisions, issues, merges and reverts. Record separate claims for observed behavior, approved intent and unresolved hypotheses. Link a claim to the exact evidence versions and superseding decision. Use both validity time and recording time. Rebuild only dependent sections after a change. A new claim starts as Proposed; [Feedback](06-rollout.md#feedback) describes how it becomes Verified and Approved. A claim's kind and its state are separate: an approved-intent claim imported from an ADR still starts as Proposed until the repository's knowledge owner approves it for agents.

A decision authorizes a new field, but the migration is reverted. Keep the decision and show the old field as the observed behavior at the reverted revision. Without a linked explanation, leave the reason unknown.

