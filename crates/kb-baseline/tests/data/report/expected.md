# kb-baseline report

Verdict: **PASS**

2 cases. Intervals are 95% Wilson intervals. Thresholds compare the point estimate.

Run sources: 5 synthetic, 0 model.

Limitation: findings of one case are correlated, so an interval over findings is narrower than the uncertainty across cases. Read the number of cases beside every rate.

## Metrics

| metric | local | graph | kb |
|---|---|---|---|
| recall | 1.0000 (1/1, 95% CI 0.2065 to 1.0000) | 0.0000 (0/1, 95% CI 0.0000 to 0.7935) | 1.0000 (1/1, 95% CI 0.2065 to 1.0000) |
| precision | 0.5000 (1/2, 95% CI 0.0945 to 0.9055) | 0.0000 (0/1, 95% CI 0.0000 to 0.7935) | 1.0000 (1/1, 95% CI 0.2065 to 1.0000) |
| withdrawal_rate | 0.0000 (0/2, 95% CI 0.0000 to 0.6576) | 0.0000 (0/1, 95% CI 0.0000 to 0.7935) | 1.0000 (2/2, 95% CI 0.3424 to 1.0000) |
| citation_resolved_rate | 1.0000 (4/4, 95% CI 0.5101 to 1.0000) | 1.0000 (2/2, 95% CI 0.3424 to 1.0000) | 1.0000 (7/7, 95% CI 0.6457 to 1.0000) |
| case_accuracy | 0.5000 (1/2, 95% CI 0.0945 to 0.9055) | 0.0000 (0/1, 95% CI 0.0000 to 0.7935) | 1.0000 (2/2, 95% CI 0.3424 to 1.0000) |
| false_positives_per_run | 0.5000 (n=2) | 1.0000 (n=1) | 0.0000 (n=2) |
| latency_p95_ms | 1200 ms (n=2) | 1800 ms (n=1) | 2400 ms (n=2) |
| cost_usd_total | 0.022 (n=2) | 0.02 (n=1) | 0.061 (n=2) |
| cost_usd_per_run | 0.011 (n=2) | 0.02 (n=1) | 0.0305 (n=2) |
| tokens_total | 1600 (n=2) | 1200 (n=1) | 4000 (n=2) |

## Paired comparison, local and kb

- Cases with both runs: 2
- Improved (local wrong, kb right): event-dual-reader
- Regressed (local right, kb wrong): none
- Improved share: 1.0000 (1/1, 95% CI 0.2065 to 1.0000)

## Thresholds

| setup | metric | bound | observed | result |
|---|---|---|---|---|
| kb | recall | at_least 0.8 | 1 | pass |
| kb | false_positives_per_run | at_most 0.5 | 0 | pass |
| kb | latency_p95_ms | at_most 5000 | 2400 | pass |
| paired | regressed | at_most 0 | 0 | pass |

## Failure taxonomy

| code | local | graph | kb | pair |
|---|---|---|---|---|
| `gate.unauthorized` | 0 | 0 | 0 | 0 |
| `gate.future` | 0 | 0 | 0 | 0 |
| `gate.frozen` | 0 | 0 | 0 | 0 |
| `gate.denied_missing` | 0 | 0 | 0 | 0 |
| `missed_issue` | 0 | 1 | 0 | 0 |
| `false_positive` | 1 | 1 | 0 | 0 |
| `duplicate` | 0 | 0 | 0 | 0 |
| `flagged_safeguarded` | 0 | 0 | 0 | 0 |
| `withdrawal_missed` | 2 | 1 | 0 | 0 |
| `citation_unresolved` | 0 | 0 | 0 | 0 |
| `citation_missing_required` | 1 | 0 | 0 | 0 |

## Cases

| case | setup | correct | gate failed | hits/expected | false positives | failures |
|---|---|---|---|---|---|---|
| event-dual-reader | local | no | no | 0/0 | 1 | `false_positive` at `findings[0]`; `withdrawal_missed` at `label:dual-reader-concern` |
| event-dual-reader | kb | yes | no | 0/0 | 0 | none |
| gate-scenarios | local | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]`; `withdrawal_missed` at `label:producer-concern` |
| gate-scenarios | graph | no | no | 0/1 | 1 | `false_positive` at `findings[0]`; `missed_issue` at `label:rename-breaks-reader`; `withdrawal_missed` at `label:producer-concern` |
| gate-scenarios | kb | yes | no | 1/1 | 0 | none |
