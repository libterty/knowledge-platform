# Platform design

[Architecture](../README.md) · [Roadmap](https://github.com/libterty/knowledge-platform/issues/1)

**Proposal for review**

These documents describe the intended implementation. The issues track acceptance. Merging the design leaves the implementation work open.

## First delivery

Start with [#2](https://github.com/libterty/knowledge-platform/issues/2) and [#4](https://github.com/libterty/knowledge-platform/issues/4) in parallel. Pass [#3](https://github.com/libterty/knowledge-platform/issues/3) with synthetic data before connecting a real repository. Use GitHub alone through [#10](https://github.com/libterty/knowledge-platform/issues/10). Begin measuring [#17](https://github.com/libterty/knowledge-platform/issues/17) during that pilot. Later connectors, cross-repo access and automated review are independently opt-in.

## Runtime

```mermaid
flowchart TD
    Owner[Owner] --> Policy[Scope and policy]
    Source[Approved source] --> Worker[Sync worker]
    Policy --> Worker
    Worker --> Store[Versioned evidence]
    Store --> Builder[Index builder]
    Builder --> Snapshot[Ready snapshot]
    Client[Client] --> Query[Query API]
    Policy --> Query
    Snapshot --> Query
    Query --> Check[Audience check]
    Policy --> Check
    Check --> Result[Evidence and gaps]
```

A source update builds a new snapshot before changing what readers see. A revocation blocks access immediately, even while indexes are rebuilding. The platform returns evidence. The client decides whether that evidence supports a finding.

## Implementation map

Each row links to one design section and its tracking issue. Follow the prerequisites when scheduling parallel work. An empty dependency column means work can start now.

| Phase | Issue | Design | Requires | Delivery |
|---|---|---|---|---|
| P0 | [#2](https://github.com/libterty/knowledge-platform/issues/2) | [Service boundary](01-foundations.md#service-boundary) | — | Define stable IDs and evidence versions; same-numbered tickets from two sources never overwrite each other |
| P0 | [#3](https://github.com/libterty/knowledge-platform/issues/3) | [Isolation](01-foundations.md#isolation) | [#2](https://github.com/libterty/knowledge-platform/issues/2) | Test access before and after revocation; revoked content stays unreadable after a backup restore |
| P0 | [#4](https://github.com/libterty/knowledge-platform/issues/4) | [Baseline](01-foundations.md#baseline) | — | Freeze paired cases and a historical cutoff; replay positive and negative cases on the same change, excluding future information |
| P1 | [#5](https://github.com/libterty/knowledge-platform/issues/5) | [Inventory](02-github.md#inventory) | [#2](https://github.com/libterty/knowledge-platform/issues/2) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Approve repositories individually; a rename keeps the ID, a transfer needs fresh approval |
| P1 | [#6](https://github.com/libterty/knowledge-platform/issues/6) | [Synchronization](02-github.md#synchronization) | [#2](https://github.com/libterty/knowledge-platform/issues/2) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Replay from a durable checkpoint; after missed, duplicate and interrupted deliveries the result matches a rebuild |
| P1 | [#7](https://github.com/libterty/knowledge-platform/issues/7) | [Code graph](02-github.md#code-graph) | [#5](https://github.com/libterty/knowledge-platform/issues/5) [#6](https://github.com/libterty/knowledge-platform/issues/6) | Compare incremental and clean builds; full and incremental indexes match for the same revision |
| P1 | [#8](https://github.com/libterty/knowledge-platform/issues/8) | [Decisions](02-github.md#decisions) | [#7](https://github.com/libterty/knowledge-platform/issues/7) [#6](https://github.com/libterty/knowledge-platform/issues/6) | Keep intent separate from observed behavior; after a revert, the decision and code behavior at that time are still recoverable |
| P1 | [#9](https://github.com/libterty/knowledge-platform/issues/9) | [Retrieval](03-query.md#retrieval) | [#7](https://github.com/libterty/knowledge-platform/issues/7) [#8](https://github.com/libterty/knowledge-platform/issues/8) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Return bounded, authorized evidence; every item traces to the requested revision, and empty results leak no permissions |
| P1 | [#10](https://github.com/libterty/knowledge-platform/issues/10) | [Review adapter](03-query.md#review-adapter) | [#9](https://github.com/libterty/knowledge-platform/issues/9) [#4](https://github.com/libterty/knowledge-platform/issues/4) | Compare offline and assisted review; review still completes with the service off, and outward drafts contain no restricted content |
| P2 | [#11](https://github.com/libterty/knowledge-platform/issues/11) | [Bindings](04-sources.md#bindings) | [#2](https://github.com/libterty/knowledge-platform/issues/2) [#3](https://github.com/libterty/knowledge-platform/issues/3) [#6](https://github.com/libterty/knowledge-platform/issues/6) [#8](https://github.com/libterty/knowledge-platform/issues/8) | Resolve ownership and disputed claims; content without clear ownership goes to the owner first |
| P2 | [#12](https://github.com/libterty/knowledge-platform/issues/12) | [Jira](04-sources.md#jira) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Reconstruct criteria at review time; requirements added later do not affect earlier PRs |
| P2 | [#13](https://github.com/libterty/knowledge-platform/issues/13) | [Azure DevOps](04-sources.md#azure-devops) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Keep restricted work items on site; when data must stay on site, central logs hold no customer data |
| P2 | [#14](https://github.com/libterty/knowledge-platform/issues/14) | [Confluence](04-sources.md#confluence) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Track sections and restrictions across moves; permissions are re-evaluated after a page moves and citations still resolve |
| P3 | [#15](https://github.com/libterty/knowledge-platform/issues/15) | [Slack](05-conversations.md#slack) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Require a complete thread and owner review; incomplete replies are kept as gaps, with no guessed decision |
| P3 | [#16](https://github.com/libterty/knowledge-platform/issues/16) | [LINE](05-conversations.md#line) | [#11](https://github.com/libterty/knowledge-platform/issues/11) | Honor unsend before and after delivery; once an unsend arrives, a later redelivery cannot restore the content |
| P4 | [#17](https://github.com/libterty/knowledge-platform/issues/17) | [Operations](06-rollout.md#operations) | [#5](https://github.com/libterty/knowledge-platform/issues/5) [#6](https://github.com/libterty/knowledge-platform/issues/6) [#10](https://github.com/libterty/knowledge-platform/issues/10) [#4](https://github.com/libterty/knowledge-platform/issues/4) | Gate rollout on measured limits; rehearse single-source failure, shutdown and recovery |
| P4 | [#18](https://github.com/libterty/knowledge-platform/issues/18) | [Sharing](06-rollout.md#sharing) | [#9](https://github.com/libterty/knowledge-platform/issues/9) [#10](https://github.com/libterty/knowledge-platform/issues/10) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Verify direction, audience and deployed version; what A shares with B never flows on to C automatically |
| P4 | [#19](https://github.com/libterty/knowledge-platform/issues/19) | [Pull requests](06-rollout.md#pull-requests) | [#10](https://github.com/libterty/knowledge-platform/issues/10) [#6](https://github.com/libterty/knowledge-platform/issues/6) [#4](https://github.com/libterty/knowledge-platform/issues/4) [#3](https://github.com/libterty/knowledge-platform/issues/3) | Discard stale jobs and prepare drafts; a new commit replaces the old job, and comments are not posted by default |
| P4 | [#20](https://github.com/libterty/knowledge-platform/issues/20) | [Feedback](06-rollout.md#feedback) | [#19](https://github.com/libterty/knowledge-platform/issues/19) [#8](https://github.com/libterty/knowledge-platform/issues/8) [#4](https://github.com/libterty/knowledge-platform/issues/4) | Replay and roll back scoped rules; after withdrawing a rule, old results can be reproduced |
| P4 | [#21](https://github.com/libterty/knowledge-platform/issues/21) | [Reuse](06-rollout.md#reuse) | [#10](https://github.com/libterty/knowledge-platform/issues/10) [#9](https://github.com/libterty/knowledge-platform/issues/9) [#17](https://github.com/libterty/knowledge-platform/issues/17) | Query without a pull request; architecture lookup still works with the review tool disabled |

## Decisions before the pilot

- **Repository owner** — Select the pilot, approved sources, history depth and expected answers.
- **Security owner** — Approve deployment region, identity mapping, retention, model access and revocation tests.
- **Platform owner** — Set latency, recovery and cost limits from the baseline.
