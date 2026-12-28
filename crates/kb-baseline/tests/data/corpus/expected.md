# kb-baseline report

Verdict: **PASS**

9 cases. Intervals are 95% Wilson intervals. Thresholds compare the point estimate.

Run sources: 18 synthetic, 0 model.

Limitation: findings of one case are correlated, so an interval over findings is narrower than the uncertainty across cases. Read the number of cases beside every rate.

## Metrics

| metric | local | kb |
|---|---|---|
| recall | 0.6000 (3/5, 95% CI 0.2307 to 0.8824) | 1.0000 (5/5, 95% CI 0.5655 to 1.0000) |
| precision | 0.3750 (3/8, 95% CI 0.1368 to 0.6943) | 1.0000 (5/5, 95% CI 0.5655 to 1.0000) |
| withdrawal_rate | 0.0000 (0/1, 95% CI 0.0000 to 0.7935) | 1.0000 (1/1, 95% CI 0.2065 to 1.0000) |
| citation_resolved_rate | 1.0000 (17/17, 95% CI 0.8157 to 1.0000) | 1.0000 (21/21, 95% CI 0.8454 to 1.0000) |
| case_accuracy | 0.3333 (3/9, 95% CI 0.1206 to 0.6458) | 1.0000 (9/9, 95% CI 0.7008 to 1.0000) |
| false_positives_per_run | 0.5556 (n=9) | 0.0000 (n=9) |
| latency_p95_ms | 1580 ms (n=9) | 2530 ms (n=9) |
| cost_usd_total | 0.09 (n=9) | 0.27 (n=9) |
| tokens_total | 8367 (n=9) | 19003 (n=9) |

## Paired comparison, local and kb

- Cases with both runs: 9
- Improved (local wrong, kb right): alias-caller-adapted, alias-caller-broken, event-dual-reader, migration-drop-before-backfill, same-name-real-caller, same-name-unrelated
- Regressed (local right, kb wrong): none
- Improved share: 1.0000 (6/6, 95% CI 0.6097 to 1.0000)

## Thresholds

No thresholds file was given. Only the gates decide the verdict.

## Failure taxonomy

| code | local | kb | pair |
|---|---|---|---|
| `gate.unauthorized` | 0 | 0 | 0 |
| `gate.future` | 0 | 0 | 0 |
| `gate.frozen` | 0 | 0 | 0 |
| `gate.denied_missing` | 0 | 0 | 0 |
| `missed_issue` | 2 | 0 | 0 |
| `false_positive` | 2 | 0 | 0 |
| `duplicate` | 0 | 0 | 0 |
| `flagged_safeguarded` | 3 | 0 | 0 |
| `withdrawal_missed` | 1 | 0 | 0 |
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
| event-dual-reader | local | no | no | 0/0 | 1 | `false_positive` at `findings[0]`; `withdrawal_missed` at `label:dual-reader-concern` |
| event-dual-reader | kb | yes | no | 0/0 | 0 | none |
| event-old-reader | local | yes | no | 1/1 | 0 | `citation_missing_required` at `findings[0]` |
| event-old-reader | kb | yes | no | 1/1 | 0 | none |
| migration-drop-before-backfill | local | no | no | 0/1 | 1 | `false_positive` at `findings[0]`; `missed_issue` at `label:drop-runs-before-backfill` |
| migration-drop-before-backfill | kb | yes | no | 1/1 | 0 | none |
| same-name-real-caller | local | no | no | 1/1 | 1 | `flagged_safeguarded` at `findings[1]` |
| same-name-real-caller | kb | yes | no | 1/1 | 0 | none |
| same-name-unrelated | local | no | no | 0/0 | 1 | `flagged_safeguarded` at `findings[0]` |
| same-name-unrelated | kb | yes | no | 0/0 | 0 | none |
