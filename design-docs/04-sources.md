# External sources

[Design index](README.md) · [Roadmap](https://github.com/libterty/knowledge-platform/issues/1)

## Bindings

[#11](https://github.com/libterty/knowledge-platform/issues/11) · Phase 4

A binding grants a connector a narrow read scope. It does not grant readers access. Start with one ticket system and one specification. Each connector declares its support for backfill, revisions, deletion, permission checks and reconciliation. Reuse the [synchronization protocol](02-github.md#synchronization).

```json
{
  "binding": "tracker-east",
  "scope": ["tenant-a", "org-a", "git-a", "repo-17"],
  "source": {"instance": "east", "project": "12", "component": "orders"},
  "paths": ["services/orders/"],
  "owner": "orders-maintainers",
  "purposes": ["review"],
  "retention_days": 30,
  "raw_storage": false,
  "external_model": false
}
```

This is a synthetic configuration. Resolve an explicit repo ID, verified PR link or approved component map. Quarantine ambiguous matches. A keyword only suggests candidates. A reviewer may split a record across approved scopes with independent grants. Keep revision-specific citations for each decision. Preserve disagreement until the owner resolves it.

## Jira

[#12](https://github.com/libterty/knowledge-platform/issues/12) · Phase 4

Use [Jira Cloud search](https://developer.atlassian.com/cloud/jira/platform/rest/v3/api-group-issue-search/) within the approved site, project and component. Map the acceptance field by ID. Persist site and immutable issue ID across key changes. Re-read after notifications, overlap update windows and reconcile access separately. Check restricted comments independently and skip attachment bodies.

Replay a requirement edited after the PR. Use only the earlier revision. Without reliable history, mark the field current-only and exclude it from historical answers.

## Azure DevOps

[#13](https://github.com/libterty/knowledge-platform/issues/13) · Phase 4

Separate each customer's connection, secrets and execution region. Confirm Services or Server capabilities before enabling a binding. Select approved project and Area Path through WIQL. Read [work item revisions](https://learn.microsoft.com/en-us/rest/api/azure/devops/wit/revisions/list?view=azure-devops-rest-7.1) by instance and ID. Reconcile revisions after service hooks or poll overlapping windows. Exclude Wiki, pipelines and repositories unless approved separately.

Test an item moving outside the approved area and a customer ending access. Block derived answers immediately. In local-only mode, verify that central telemetry, logs and models receive no names, links or payloads.

## Confluence

[#14](https://github.com/libterty/knowledge-platform/issues/14) · Phase 4

Scope [Confluence Cloud pages](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-page/) by site, space and approved parent. Key each citation by page ID, revision and section digest. Recheck permissions after moves, including inherited restrictions. Do not expand embedded pages, macros or attachments without separate approval.

Move a page to a restricted space, then rename a heading. Old citations must disappear for former readers. Authorized readers should still distinguish an approved specification from an implementation that has yet to change.

