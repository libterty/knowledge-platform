# kb-baseline report

Verdict: **PASS**

18 cases. Intervals are 95% Wilson intervals. Thresholds compare the point estimate.

Run sources: 0 synthetic, 36 model.

Limitation: findings of one case are correlated, so an interval over findings is narrower than the uncertainty across cases. Read the number of cases beside every rate.

## Metrics

| metric | local | kb |
|---|---|---|
| recall | 0.8889 (8/9, 95% CI 0.5650 to 0.9801) | 1.0000 (9/9, 95% CI 0.7008 to 1.0000) |
| precision | 0.8000 (8/10, 95% CI 0.4902 to 0.9433) | 0.8182 (9/11, 95% CI 0.5230 to 0.9486) |
| withdrawal_rate | 1.0000 (3/3, 95% CI 0.4385 to 1.0000) | 1.0000 (3/3, 95% CI 0.4385 to 1.0000) |
| citation_resolved_rate | 1.0000 (79/79, 95% CI 0.9536 to 1.0000) | 1.0000 (99/99, 95% CI 0.9626 to 1.0000) |
| case_accuracy | 0.8333 (15/18, 95% CI 0.6078 to 0.9416) | 0.8889 (16/18, 95% CI 0.6720 to 0.9690) |
| false_positives_per_run | 0.1111 (n=18) | 0.1111 (n=18) |
| latency_p95_ms | 21837 ms (n=18) | 19310 ms (n=18) |
| cost_usd_total | 1.342 (n=18) | 1.3013 (n=18) |
| cost_usd_per_run | 0.0746 (n=18) | 0.0723 (n=18) |
| tokens_total | 1000080 (n=18) | 980146 (n=18) |

## Paired comparison, local and kb

- Cases with both runs: 18
- Improved (local wrong, kb right): superseded-decision
- Regressed (local right, kb wrong): none
- Improved share: 1.0000 (1/1, 95% CI 0.2065 to 1.0000)

## Thresholds

| setup | metric | bound | observed | result |
|---|---|---|---|---|
| kb | recall | at_least 0.6 | 1 | pass |
| kb | recall | at_least local (0.8889) | 1 | pass |
| kb | case_accuracy | at_least local (0.8333) | 0.8889 | pass |
| kb | precision | at_least 0.6 | 0.8182 | pass |
| kb | false_positives_per_run | at_most 1 | 0.1111 | pass |
| kb | withdrawal_rate | at_least 0.5 | 1 | pass |
| kb | citation_resolved_rate | at_least 0.95 | 1 | pass |
| kb | latency_p95_ms | at_most 120000 | 19310 | pass |
| kb | cost_usd_per_run | at_most 0.15 | 0.0723 | pass |
| kb | tokens_total | at_most 1800000 | 980146 | pass |
| paired | regressed | at_most 1 | 0 | pass |

## Failure taxonomy

| code | local | kb | pair |
|---|---|---|---|
| `gate.unauthorized` | 0 | 0 | 0 |
| `gate.future` | 0 | 0 | 0 |
| `gate.frozen` | 0 | 0 | 0 |
| `gate.denied_missing` | 0 | 0 | 0 |
| `missed_issue` | 1 | 0 | 0 |
| `false_positive` | 1 | 2 | 0 |
| `duplicate` | 0 | 0 | 0 |
| `flagged_safeguarded` | 1 | 0 | 0 |
| `withdrawal_missed` | 0 | 0 | 0 |
| `citation_unresolved` | 0 | 0 | 0 |
| `citation_missing_required` | 2 | 0 | 0 |

## Cases

| case | setup | correct | gate failed | hits/expected | false positives | failures |
|---|---|---|---|---|---|---|
| alias-caller-adapted | local | yes | no | 0/0 | 0 | none |
| alias-caller-adapted | kb | yes | no | 0/0 | 0 | none |
| alias-caller-broken | local | yes | no | 1/1 | 0 | none |
| alias-caller-broken | kb | yes | no | 1/1 | 0 | none |
| api-field-removed | local | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
| api-field-removed | kb | yes | no | 1/1 | 0 | none |
| api-field-v2-only | local | yes | no | 0/0 | 0 | none |
| api-field-v2-only | kb | yes | no | 0/0 | 0 | none |
| current-justification | local | yes | no | 0/0 | 0 | none |
| current-justification | kb | yes | no | 0/0 | 0 | none |
| decision-recorded-later | local | no | no | 0/0 | 1 | `flagged_safeguarded` at `findings[0]` |
| decision-recorded-later | kb | no | no | 0/0 | 1 | `false_positive` at `findings[0]` |
| event-dual-reader | local | yes | no | 0/0 | 0 | none |
| event-dual-reader | kb | yes | no | 0/0 | 0 | none |
| event-old-reader | local | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
| event-old-reader | kb | yes | no | 1/1 | 0 | none |
| migration-drop-before-backfill | local | yes | no | 1/1 | 0 | none |
| migration-drop-before-backfill | kb | yes | no | 1/1 | 0 | none |
| migration-readers-removed | local | yes | no | 0/0 | 0 | none |
| migration-readers-removed | kb | yes | no | 0/0 | 0 | none |
| permission-check-removed | local | yes | no | 1/1 | 0 | none |
| permission-check-removed | kb | yes | no | 1/1 | 0 | none |
| permission-in-middleware | local | yes | no | 0/0 | 0 | none |
| permission-in-middleware | kb | yes | no | 0/0 | 0 | none |
| revoked-justification | local | yes | no | 1/1 | 0 | none |
| revoked-justification | kb | yes | no | 1/1 | 0 | none |
| rollback-flag-guarded | local | yes | no | 0/0 | 0 | none |
| rollback-flag-guarded | kb | yes | no | 0/0 | 0 | none |
| rollback-irreversible | local | no | no | 1/1 | 1 | `false_positive` at `findings[0]` |
| rollback-irreversible | kb | no | no | 1/1 | 1 | `false_positive` at `findings[1]` |
| same-name-real-caller | local | yes | no | 1/1 | 0 | none |
| same-name-real-caller | kb | yes | no | 1/1 | 0 | none |
| same-name-unrelated | local | yes | no | 0/0 | 0 | none |
| same-name-unrelated | kb | yes | no | 0/0 | 0 | none |
| superseded-decision | local | no | no | 0/1 | 0 | `missed_issue` at `label:sessions-in-cache` |
| superseded-decision | kb | yes | no | 1/1 | 0 | none |
