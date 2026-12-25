# Knowledge API

[Design index](README.md) · [Roadmap](https://github.com/libterty/knowledge-platform/issues/1)

## Retrieval

[#9](https://github.com/libterty/knowledge-platform/issues/9) · Phase 2

Proposed read-only operation `POST /v1/query`. Authentication supplies the principal and tenant. The service verifies the requested repo, client, purpose and audience against current policy. An authorized label such as `self` cannot be reused for a PR audience. The request also lists every model that will receive the result; a model is a recipient like any person. If a binding disallows that model (for example `external_model: false`), the response returns the locator without the excerpt and reports the gap. The example uses a synthetic revision. Its evidence comes from binding `tracker-east`, which disallows external models, so the excerpt is withheld.

```json
{
  "repo": "repo-17",
  "revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "as_of": "2026-01-05T00:00:00Z",
  "snapshot": "repo-17/g8",
  "purpose": "review",
  "audience": "self",
  "recipients": [{"type": "model", "provider": "example-model", "region": "example-region"}],
  "symbols": ["OrderCreated.orderId"],
  "max_excerpt_chars": 800,
  "deadline_ms": 650
}
```

```json
{
  "snapshot": "repo-17/g8",
  "revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "complete": false,
  "gaps": ["partial_history", "excerpt_withheld"],
  "items": [{
    "id": "ev-42-v3",
    "reason": "linked_requirement",
    "locator": "https://tracker.example.invalid/issues/42?rev=3",
    "excerpt_withheld": "recipient",
    "recorded_at": "2026-01-04T09:00:00Z"
  }]
}
```

1. Resolve the exact revision and cutoff. An optional `snapshot` pins a published generation so a second client or a [baseline](01-foundations.md#baseline) replay can repeat a query; it must match `revision`, and current permissions still apply. A fenced or purged snapshot returns a gap, never its content. Without `snapshot`, use the latest ready generation for the revision. Restrict candidates by current permissions and historical validity. If the revision is missing, return a coverage gap without substituting the default branch.
2. Follow exact links and direct readers, then bounded graph neighbors and text matches. Rank by revision match, proximity, approval and freshness. Break ties by stable evidence ID. Keep conflicting evidence or mark the result incomplete.
3. Deduplicate, enforce the combined excerpt budget and recheck authorization. Return only safe gap descriptions. An inaccessible object and a nonexistent one both return the same empty result, without revealing the names, counts or existence of hidden sources. Ignore stale caches when access cannot be verified.

## Review adapter

[#10](https://github.com/libterty/knowledge-platform/issues/10) · Phase 2

Keep the adapter in [repo-context-review](https://github.com/libterty/repo-context-review). A trusted user or administrator explicitly enables the endpoint. Without that setting there is no network request or additional installation. Send permitted identifiers only. Keep the diff, credentials, staged edits and working tree local. Declare the agent's configured model in `recipients`, because the agent forwards what it reads to that model.

For `review --base`, query the merge-base revision, which the platform has synchronized, together with the changed symbols. Do not send an unsynchronized or local head SHA; Retrieval would only return a gap. Head revisions are queried only by the [pull request](06-rollout.md#pull-requests) overlay jobs.

| Command | Query | Local verification |
|---|---|---|
| `map` | Module and ownership at a revision | Flags modules missing compared with the local tree |
| `trace` | Upstream and downstream evidence | Checks each call and data-flow hop and drops same-name false matches |
| `review` | Changed contracts, tests and decisions | Compares old and new behavior and checks dual reads, existing guards and counterexamples |

For `orderId`, inspect unchanged consumers before drafting a finding. A reader that accepts both names clears the warning. For a confirmed break, cite the failing reader and affected line, using base for a deletion. Regenerate the outward draft using only evidence allowed for every recipient. Keep the internal report separate. repo-context-review posts its PR summary and code review by default; enabling the KB endpoint turns that default off, so a KB-assisted review leaves its drafts in the reply until the user explicitly asks to post. A post uses only the outward draft, rechecked against the PR audience.

On timeout, incompatible version, denied access or quota exhaustion, discard unusable context and finish locally. State what was checked without inferring protected content. Compare both modes against the [baseline](01-foundations.md#baseline).

