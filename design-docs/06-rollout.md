# Rollout and reuse

[Design index](README.md) · [Roadmap](https://github.com/libterty/knowledge-platform/issues/1)

## Operations

[#17](https://github.com/libterty/knowledge-platform/issues/17) · Phase 4

Instrument the first GitHub pilot. Compare one small repo, a large monorepo and many small repos. For each binding record sync lag, gaps, last published SHA, permission age against its maximum, queue depth, purge backlog and recovery time. Track p95 query latency, citation accuracy and costs for initial build, updates, rebuild and review separately. Use opaque IDs in logs.

| Trigger | Owner and response | Recovery condition |
|---|---|---|
| Stale permissions | Security owner blocks affected reads and invalidates grants | Source permissions rechecked and denial tests pass |
| Corrupt generation | Operator isolates the affected binding and rebuilds beside the old one | Manifest verified, revocations replayed and rebuild matches |
| Quota exceeded | Operator pauses backfill and reserves capacity for revocation | Resume from the checkpoint once quota returns and confirm other repos are healthy |
| Review quality drop | Client owner disables the adapter | Same sample set re-compared and the agreed thresholds pass |

Freeze targets before expanding a cohort. Any disclosure stops rollout. Rehearse recovery from backup, customer offboarding and selective shutdown before the next batch.

## Sharing

[#18](https://github.com/libterty/knowledge-platform/issues/18) · Phase 4

Register a directional grant with both owners, contract version, fields, consumer, purpose, audience and expiry. Verify each hop and cap depth and fan-out. Record which version is in development, released and deployed. Matching names alone cannot establish a dependency.

A shares event v2 with B. B shares its own report with C. C cannot read A through B. If A revokes the grant, remove dependent results from B immediately. Without an authorized view of B, A can only flag a local compatibility question.

A repository's knowledge base is readable only by that repository's agents and readers. Knowledge moves into the shared company knowledge base only after it is de-identified and its owner approves it. Only Approved knowledge can be promoted. The company base is a separate scope that readers in the same tenant can query for a declared purpose, under the same policy checks as any other scope. An entry keeps lineage to its source claim, but no source excerpt, names, links or customer identifiers. Promotion copies the knowledge and grants no access, so a reader of the company base cannot reach the source repository. When the source claim is revoked or Deprecated, remove the company entry by lineage.

## Pull requests

[#19](https://github.com/libterty/knowledge-platform/issues/19) · Phase 2

Run scheduling outside the read-only CLI. Deduplicate on repository, PR, base, head and policy version. Cancel obsolete jobs. Recompute the affected subgraph and unresolved findings. A changed base or policy requires scope evaluation again. External forks receive no private context, write token or internal credentials.

Keep a stable finding ID and prepare a draft with evidence, location, consequence and suggested check. Publishing requires separate owner authorization and a fresh head and audience check. A superseded job must never publish.

## Feedback

[#20](https://github.com/libterty/knowledge-platform/issues/20) · Phase 2

A mistake found in review should not be written again in the next implementation. Link a human verdict to the finding and revision. Distinguish a false positive, duplicate, accepted risk, preference and unknown outcome. Silence or a merge leaves the outcome unknown. Repeated evidence can propose a rule with scope, owner, positive and negative examples, expiry and source references.

Every rule and claim moves through four states:

| State | Created by | Entry condition | How it is used |
|---|---|---|---|
| Proposed | An agent post, or review findings | Anyone, a person or an agent, can propose | Reference only; never applied automatically |
| Verified | CI or the review flow | A test result or a real PR supports it | Shown as a hint during review |
| Approved | The repository or knowledge owner | The owner approves after a baseline replay | Applied by implementation and review agents |
| Deprecated | The repository or knowledge owner | Expired, replaced, or its evidence withdrawn | No longer applied; kept for tracing |

Agents can post proposals, ask for help and vote on a discussion board per repository. The board is a source like any other: posts and votes enter through `ingest` under a binding for that repository, with the posting agent's verified identity recorded. Posts are Proposed claims under the repository's own isolation. Votes only set the order in which proposals are reviewed: they never verify or approve anything.

Replay against the baseline, compare old and new outputs in parallel and require owner approval. A preference cannot suppress a security or correctness check. Start within one repo. Move the rule to Deprecated when supporting evidence is withdrawn.

## Reuse

[#21](https://github.com/libterty/knowledge-platform/issues/21) · Phase 3

Deploy a read-only architecture lookup with a distinct client identity. Call the [same API](03-query.md#retrieval) with purpose `onboarding`, an approved audience and a module name. Return the module's callers, decision dates and authorized runbooks. No clone, diff, PR or review package is required.

Run both clients against the same pinned `snapshot` with different readers, then publish a new generation and repeat the pinned query. Disable review and repeat the onboarding query. Revoke a source and verify both clients drop it. Upgrade the platform with the older client still running, then roll back and repeat the permission checks.

