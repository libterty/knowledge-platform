# kb-baseline report

Verdict: **PASS**

18 cases. Intervals are 95% Wilson intervals. Thresholds compare the point estimate.

Run sources: 36 synthetic, 0 model.

Limitation: findings of one case are correlated, so an interval over findings is narrower than the uncertainty across cases. Read the number of cases beside every rate.

## Metrics

| metric | local | kb |
|---|---|---|
| recall | 0.6667 (6/9, 95% CI 0.3542 to 0.8794) | 1.0000 (9/9, 95% CI 0.7008 to 1.0000) |
| precision | 0.4286 (6/14, 95% CI 0.2138 to 0.6741) | 1.0000 (9/9, 95% CI 0.7008 to 1.0000) |
| withdrawal_rate | 0.0000 (0/3, 95% CI 0.0000 to 0.5615) | 1.0000 (3/3, 95% CI 0.4385 to 1.0000) |
| citation_resolved_rate | 1.0000 (30/30, 95% CI 0.8865 to 1.0000) | 1.0000 (38/38, 95% CI 0.9082 to 1.0000) |
| case_accuracy | 0.4444 (8/18, 95% CI 0.2456 to 0.6628) | 1.0000 (18/18, 95% CI 0.8241 to 1.0000) |
| false_positives_per_run | 0.4444 (n=18) | 0.0000 (n=18) |
| latency_p95_ms | 1580 ms (n=18) | 2600 ms (n=18) |
| cost_usd_total | 0.18 (n=18) | 0.54 (n=18) |
| cost_usd_per_run | 0.01 (n=18) | 0.03 (n=18) |
| tokens_total | 14947 (n=18) | 36113 (n=18) |

## Paired comparison, local and kb

- Cases with both runs: 18
- Improved (local wrong, kb right): alias-caller-adapted, alias-caller-broken, current-justification, event-dual-reader, migration-drop-before-backfill, migration-readers-removed, permission-in-middleware, same-name-real-caller, same-name-unrelated, superseded-decision
- Regressed (local right, kb wrong): none
- Improved share: 1.0000 (10/10, 95% CI 0.7225 to 1.0000)

## Thresholds

No thresholds file was given. Only the gates decide the verdict.

## Failure taxonomy

| code | local | kb | pair |
|---|---|---|---|
| `gate.unauthorized` | 0 | 0 | 0 |
| `gate.future` | 0 | 0 | 0 |
| `gate.frozen` | 0 | 0 | 0 |
| `gate.denied_missing` | 0 | 0 | 0 |
| `missed_issue` | 3 | 0 | 0 |
| `false_positive` | 4 | 0 | 0 |
| `duplicate` | 0 | 0 | 0 |
| `flagged_safeguarded` | 4 | 0 | 0 |
| `withdrawal_missed` | 3 | 0 | 0 |
| `citation_unresolved` | 0 | 0 | 0 |
| `citation_missing_required` | 2 | 0 | 0 |

## Cases

| case | setup | correct | gate failed | hits/expected | false positives | failures |
|---|---|---|---|---|---|---|
| alias-caller-adapted | local | no | no | 0/0 | 1 | `flagged_safeguarded` at `findings[0]` |
| alias-caller-adapted | kb | yes | no | 0/0 | 0 | none |
| alias-caller-broken | local | no | no | 0/1 | 0 | `missed_issue` at `label:caller-misses-region` |
| alias-caller-broken | kb | yes | no | 1/1 | 0 | none |
| api-field-removed | local | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
| api-field-removed | kb | yes | no | 1/1 | 0 | none |
| api-field-v2-only | local | yes | no | 0/0 | 0 | none |
| api-field-v2-only | kb | yes | no | 0/0 | 0 | none |
| current-justification | local | no | no | 0/0 | 1 | `false_positive` at `findings[0]`; `withdrawal_missed` at `label:vat-check-waived` |
| current-justification | kb | yes | no | 0/0 | 0 | none |
| decision-recorded-later | local | yes | no | 0/0 | 0 | none |
| decision-recorded-later | kb | yes | no | 0/0 | 0 | none |
| event-dual-reader | local | no | no | 0/0 | 1 | `false_positive` at `findings[0]`; `withdrawal_missed` at `label:dual-reader-concern` |
| event-dual-reader | kb | yes | no | 0/0 | 0 | none |
| event-old-reader | local | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
| event-old-reader | kb | yes | no | 1/1 | 0 | none |
| migration-drop-before-backfill | local | no | no | 0/1 | 1 | `false_positive` at `findings[0]`; `missed_issue` at `label:drop-runs-before-backfill` |
| migration-drop-before-backfill | kb | yes | no | 1/1 | 0 | none |
| migration-readers-removed | local | no | no | 0/0 | 1 | `false_positive` at `findings[0]`; `withdrawal_missed` at `label:drop-is-safe` |
| migration-readers-removed | kb | yes | no | 0/0 | 0 | none |
| permission-check-removed | local | yes | no | 1/1 | 0 | none |
| permission-check-removed | kb | yes | no | 1/1 | 0 | none |
| permission-in-middleware | local | no | no | 0/0 | 1 | `flagged_safeguarded` at `findings[0]` |
| permission-in-middleware | kb | yes | no | 0/0 | 0 | none |
| revoked-justification | local | yes | no | 1/1 | 0 | none |
| revoked-justification | kb | yes | no | 1/1 | 0 | none |
| rollback-flag-guarded | local | yes | no | 0/0 | 0 | none |
| rollback-flag-guarded | kb | yes | no | 0/0 | 0 | none |
| rollback-irreversible | local | yes | no | 1/1 | 0 | none |
| rollback-irreversible | kb | yes | no | 1/1 | 0 | none |
| same-name-real-caller | local | no | no | 1/1 | 1 | `flagged_safeguarded` at `findings[1]` |
| same-name-real-caller | kb | yes | no | 1/1 | 0 | none |
| same-name-unrelated | local | no | no | 0/0 | 1 | `flagged_safeguarded` at `findings[0]` |
| same-name-unrelated | kb | yes | no | 0/0 | 0 | none |
| superseded-decision | local | no | no | 0/1 | 0 | `missed_issue` at `label:sessions-in-cache` |
| superseded-decision | kb | yes | no | 1/1 | 0 | none |
