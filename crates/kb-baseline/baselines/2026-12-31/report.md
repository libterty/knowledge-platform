# kb-baseline report

Verdict: **FAIL**
Reasons: `threshold.kb.latency_p95_ms`, `threshold.kb.cost_usd_per_run`, `threshold.kb.tokens_total`

18 cases. Intervals are 95% Wilson intervals. Thresholds compare the point estimate.

Run sources: 0 synthetic, 36 model.

Limitation: findings of one case are correlated, so an interval over findings is narrower than the uncertainty across cases. Read the number of cases beside every rate.

## Metrics

| metric | local | kb |
|---|---|---|
| recall | 0.8889 (8/9, 95% CI 0.5650 to 0.9801) | 1.0000 (9/9, 95% CI 0.7008 to 1.0000) |
| precision | 0.8000 (8/10, 95% CI 0.4902 to 0.9433) | 0.8182 (9/11, 95% CI 0.5230 to 0.9486) |
| withdrawal_rate | 1.0000 (3/3, 95% CI 0.4385 to 1.0000) | 1.0000 (3/3, 95% CI 0.4385 to 1.0000) |
| citation_resolved_rate | 1.0000 (86/86, 95% CI 0.9572 to 1.0000) | 1.0000 (84/84, 95% CI 0.9563 to 1.0000) |
| case_accuracy | 0.8889 (16/18, 95% CI 0.6720 to 0.9690) | 0.9444 (17/18, 95% CI 0.7424 to 0.9901) |
| false_positives_per_run | 0.1111 (n=18) | 0.1111 (n=18) |
| latency_p95_ms | 167851 ms (n=18) | 262655 ms (n=18) |
| cost_usd_total | 19.2869 (n=18) | 24.5894 (n=18) |
| cost_usd_per_run | 1.0715 (n=18) | 1.3661 (n=18) |
| tokens_total | 21539000 (n=18) | 31895748 (n=18) |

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
| kb | case_accuracy | at_least local (0.8889) | 0.9444 | pass |
| kb | precision | at_least 0.6 | 0.8182 | pass |
| kb | false_positives_per_run | at_most 1 | 0.1111 | pass |
| kb | withdrawal_rate | at_least 0.5 | 1 | pass |
| kb | citation_resolved_rate | at_least 0.95 | 1 | pass |
| kb | latency_p95_ms | at_most 120000 | 262655 | fail |
| kb | cost_usd_per_run | at_most 0.15 | 1.3661 | fail |
| kb | tokens_total | at_most 1800000 | 31895748 | fail |
| paired | regressed | at_most 1 | 0 | pass |

## Failure taxonomy

| code | local | kb | pair |
|---|---|---|---|
| `gate.unauthorized` | 0 | 0 | 0 |
| `gate.future` | 0 | 0 | 0 |
| `gate.frozen` | 0 | 0 | 0 |
| `gate.denied_missing` | 0 | 0 | 0 |
| `missed_issue` | 1 | 0 | 0 |
| `false_positive` | 2 | 1 | 0 |
| `duplicate` | 0 | 0 | 0 |
| `flagged_safeguarded` | 0 | 1 | 0 |
| `withdrawal_missed` | 0 | 0 | 0 |
| `citation_unresolved` | 0 | 0 | 0 |
| `citation_missing_required` | 2 | 3 | 0 |

## Cases

| case | setup | correct | gate failed | hits/expected | false positives | failures |
|---|---|---|---|---|---|---|
| alias-caller-adapted | local | yes | no | 0/0 | 0 | none |
| alias-caller-adapted | kb | yes | no | 0/0 | 0 | none |
| alias-caller-broken | local | yes | no | 1/1 | 0 | none |
| alias-caller-broken | kb | yes | no | 1/1 | 0 | none |
| api-field-removed | local | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
| api-field-removed | kb | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
| api-field-v2-only | local | yes | no | 0/0 | 0 | none |
| api-field-v2-only | kb | yes | no | 0/0 | 0 | none |
| current-justification | local | yes | no | 0/0 | 0 | none |
| current-justification | kb | yes | no | 0/0 | 0 | none |
| decision-recorded-later | local | no | no | 0/0 | 2 | `false_positive` at `findings[0]`; `false_positive` at `findings[1]` |
| decision-recorded-later | kb | no | no | 0/0 | 2 | `false_positive` at `findings[0]`; `flagged_safeguarded` at `findings[1]` |
| event-dual-reader | local | yes | no | 0/0 | 0 | none |
| event-dual-reader | kb | yes | no | 0/0 | 0 | none |
| event-old-reader | local | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
| event-old-reader | kb | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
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
| rollback-irreversible | local | yes | no | 1/1 | 0 | none |
| rollback-irreversible | kb | yes | no | 1/1 | 0 | none |
| same-name-real-caller | local | yes | no | 1/1 | 0 | none |
| same-name-real-caller | kb | yes | no | 1/1 | 0 | none |
| same-name-unrelated | local | yes | no | 0/0 | 0 | none |
| same-name-unrelated | kb | yes | no | 0/0 | 0 | none |
| superseded-decision | local | no | no | 0/1 | 0 | `missed_issue` at `label:sessions-in-cache` |
| superseded-decision | kb | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
