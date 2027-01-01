# kb-baseline

[English](#english) · [繁體中文](#繁體中文)

## English

`kb-baseline` is the harness for the first milestone ([#4](https://github.com/libterty/knowledge-platform/issues/4)): review the same change twice, once with local code only (`local`) and once with the knowledge base (`kb`), and compare the two on a fixed corpus. It builds the cases, hands a reviewer only what the reviewer may see, checks the reviewer's output against four gates, scores it against labels, and prints a report. It never calls a model. The model run happens outside, and the harness stays usable offline.

### What it measures

Per setup (`local`, `kb`, optionally `graph`), over all cases:

- `recall`, `precision`: expected findings that were reported, and findings that hit an expected one.
- `withdrawal_rate`: concerns that should be withdrawn and were.
- `citation_resolved_rate`: anchors and citations that resolve to a commit or a record the reviewer could see.
- `case_accuracy`: cases where the run is right (every label hit, no false positive).
- `false_positives_per_run`.
- `latency_p95_ms`, `cost_usd_total`, `cost_usd_per_run` (mean over runs), `tokens_total`. A value counts as measured only when every run of the setup reports it; a partial value is printed but fails its rule.

The report also lists the paired comparison (`improved`: `local` wrong and `kb` right; `regressed`: the reverse), the failure taxonomy per setup, and how many runs are synthetic or from a model (`Run sources`). Rates carry k, n and a Wilson interval.

### Layout

```
crates/kb-baseline/
  fixtures/cases/<id>/   case.json  history.json  external.json  labels.json  files/
  fixtures/runs/<id>/    local.json  kb.json            synthetic runs (run_source "synthetic")
  schemas/               JSON Schema of every file format
  scripts/claude-review.py   runs a real baseline with Claude Code as the reviewer
  scripts/kb_stub.py         loopback knowledge base stub for `--reviewer rcr --setup kb`
  thresholds.json        the numbers a baseline is judged against
  tests/data/corpus/     golden report of the corpus
```

- `case.json`: id, `as_of` (the cutoff: nothing recorded after it may be used), base and head steps, snapshot, frozen fields (guideline version, model, temperature) and the audience (who sees the review internally, who sees the outward draft).
- `history.json`: the git steps of the synthetic repository, with a pinned `expected_sha` per step. Steps dated after `as_of` (`later-fix`) hold the real outcome and must never reach a reviewer.
- `external.json`: evidence records (tickets, design docs, runbooks) with scope, visibility, policy epoch, optional revocation and optional canaries. The file also carries the current policy epoch per scope.
- `labels.json`: the answer key. Each label has an anchor and a kind: `report` (a finding is expected; it needs `keywords` and may have `required_citations`), `suppress` (flagging this code is a false positive) or `withdraw` (a concern the reviewer should raise and then withdraw with a citation). A label can also list `anchors`: alternative places that count as the same spot. A finding (or a withdrawn concern) on the `anchor` or on any alternative hits the label. Use them when the cause and the symptom sit on different lines or in different files, for example the changed line and the caller it breaks, instead of one wide range that spans unrelated lines. Ranges of `report` labels, and of `withdraw` labels, must not overlap in a file, alternatives included. Every anchor must name a file of the `base` or `head` step and end within it there: a line that `head` deleted refers to `base`, and a line that only another step adds is refused. A `report` label also lists `keywords`, 1 or more short terms about the issue (not allowed on the other kinds). A finding hits the label only when it is on an anchor and its `title` holds at least one keyword, in any letter case; a finding on the anchor with none of them is a `false_positive` (`flagged_safeguarded` if the line is also on a `suppress` anchor), and the label is `missed_issue`. Keywords are printable ASCII. This is plain text matching, with no judge, so pick words that a correct finding about this issue would use and a finding about another issue on the same lines would not. The citations a label requires stay a separate check (`citation_missing_required`). Only `report` reads labels; `prepare` never does.

The corpus has 18 synthetic cases, all Python, in these groups: alias and same-name callers (1–4), API fields (5–6), events (7–8), migrations (9–10), permissions (11–12), rollback (13–14), revoked or current justifications (15–16), and decisions over time (17–18). Case 15 has a justifying record that was revoked, so it must not appear in the reviewer's input or be cited. Case 17 shows the `kb` improving the judgment: a newer decision supersedes an older one and the code alone looks fine. Case 18 has the deciding record dated after `as_of`, so a reviewer must not use it. Cases 10 and 16 are `withdraw` cases. In case 16 the waiver says the invoice service checks the VAT number, and `billing/service.py` does. Both setups can verify that from the code, so the case tests a warranted withdrawal (the `kb` can also cite the documented waiver), not an advantage only the `kb` has.

All data is synthetic. No customer data, credentials or runtime indexes belong here.

### Commands

From the repository root:

```bash
cargo build -p kb-baseline
cargo run -p kb-baseline -- check <CASE_DIR> <RUN.json>...      # build the case up to as_of, run the four gates
cargo run -p kb-baseline -- prepare <CASES_DIR> <OUT_DIR> [--setup local|kb]
cargo run -p kb-baseline -- report <CASES_DIR> <RUNS_DIR> [--thresholds FILE] [--format json|markdown]
cargo run -p kb-baseline -- build <CASE_DIR> <OUT_DIR> [--up-to TIMESTAMP]
```

- `build` writes the git history of one case and verifies each `expected_sha`.
- `check` runs the gates: no output cites or leaks what the reviewer may not see (`gate.unauthorized`), nothing after `as_of` or outside the head's ancestry is used (`gate.future`), the frozen fields match the case (`gate.frozen`), and a denied record and a missing record give outputs that cannot be told apart (`gate.denied_missing`).
- `prepare` writes `<OUT_DIR>/<case id>/<setup>/` with `repo/` (only steps up to `as_of` on the head's ancestry), `diff.patch`, `input.json` and `run.template.json`. The `kb` input also has the evidence the reviewer may see at `as_of`: records that are revoked, stale, of another tenant, or recorded or valid after `as_of` are dropped, and an excerpt is withheld when `external_model` is off. Labels, later steps and the case title are never written. The output is deterministic. `<OUT_DIR>` must not exist or must be empty, must not contain a `..` component, must not be a symlink, and must not overlap `<CASES_DIR>` or any case directory; a lock file `.kb-baseline-prepare.lock` in it stops two runs from sharing one directory. A failed run removes what it wrote. Before anything is written, `prepare` refuses a fixture that writes `.gitattributes`, or whose text (paths, step and branch names, commit metadata, file contents, evidence) holds a canary of a record the internal recipients may not see; it also verifies every built tree byte for byte against the fixture. A kb record's `locator` is optional, and is dropped when a record dated after `as_of` shares it. The `graph` setup is not supported yet.
- `gate.denied_missing` compares the two reviewer runs `denied.json` and `missing.json` of a case field by field. No corpus case has such a pair, so the gate has never run on a baseline (the reports show 0 because nothing was checked), and with a real model it could not run as designed: two reviewer runs of one input differ in wording even when the knowledge base answers are identical. For real baselines the property is checked at the response level instead ([#73](https://github.com/libterty/knowledge-platform/issues/73)): `tests/denied_missing.rs` takes every corpus case that holds a record the internal recipients may not see (four today), makes a "missing" copy of the case with that record deleted from `external.json`, runs `prepare` on both, and requires `input.json`, `diff.patch` and `run.template.json` to be byte-identical. Then `scripts/kb_stub.py --denied-missing <denied input.json> <missing input.json>` starts the loopback stub for each state and requires the same HTTP status and body for the internal and the outward audience. With `KB_SELFTEST_RCR_CHECKOUT=<repo-context-review checkout with a test build in target/debug>` it also requires the real `repo-context-review-kb review` output (the `kb-check` gaps included) to be byte-identical for the two states. It runs with `make rust-test` (so in `make check`): `cargo test -p kb-baseline --test denied_missing`, which needs `python3`. The stub-level comparison itself, with synthetic data and a pair that must fail, is part of `make baseline-script-test`. This says nothing about what a model does with the answers.
- `report` scores every run, applies the gates and prints JSON or Markdown. Exit code 1 means the verdict is fail, 2 a usage error.

Make targets (not part of `make check`, not a CI job):

```bash
make baseline-prepare OUT=/path/to/empty-dir
make baseline RUNS=/path/to/runs      # without RUNS: the synthetic runs, which only prove the pipeline
```

Quality checks for the crate itself: `cargo fmt --all -- --check`, `cargo clippy -p kb-baseline --all-targets -- -D warnings`, `cargo test -p kb-baseline`.

### Running a real baseline

1. Fix `thresholds.json` and the frozen fields in each `case.json` (real model, guideline version, temperature) in a commit before the first run. The runs must repeat the frozen fields exactly, or `gate.frozen` fails. They are fixed now: `guideline-2026-01-rcr`, `claude-opus-5-5`, temperature 1.0. The corpus froze `guideline-2026-01` (the script's own prompt) for the 2026-12-29 baseline and switched to the repo-context-review guideline `guideline-2026-01-rcr` on 2026-12-31 (owner decision). Claude Code has no temperature setting, so 1.0 records the API default the model runs with; nothing enforces it. The synthetic runs carry the same frozen fields so that they still pass `gate.frozen`; their `run_source` stays `synthetic`.
2. `make baseline-prepare OUT=<dir>`.
3. For each case and setup, give the reviewer (outside this repository, for example repo-context-review) only the files in `<dir>/<case>/<setup>/`, and save its answer as `<runs>/<case>/<setup>.json` in the `kb-baseline.review-output/v1` format. Start from `run.template.json`; it sets `run_source` to `model`. Fill in `measurements` (latency, tokens, cost) for every run.
4. `make baseline RUNS=<runs>`.

The report counts runs by source. A run directory with synthetic runs can never pass for a real baseline: read `Run sources` first.

Published baselines, with their runs and report: [2026-12-29](baselines/2026-12-29/README.md) (`claude-opus-5-5`, PASS), [2026-12-31](baselines/2026-12-31/README.md) (repo-context-review skill as the reviewer, `claude-opus-5-5`; quality thresholds hold, budget thresholds fail), [2027-01-01](baselines/2027-01-01/README.md) (kb rerun against the budgets of #75; only p95 latency fails, still no evidence citations), [2027-01-01b](baselines/2027-01-01b/README.md) (kb rerun with saved knowledge base output; PASS, 14 of 18 kb runs cite evidence), [2027-01-01c](baselines/2027-01-01c/README.md) (matched local rerun; PASS, no scored quality difference, though the scorer overstates local on `superseded-decision` (#111); kb adds the records).

Two cases changed after the 2026-12-29 baseline, so the next baseline is not comparable with it on them: `rollback-irreversible` (the `users` name columns are now `NOT NULL`, so the only issue is the irreversible downgrade) and `decision-recorded-later` (`LocalDisk` now writes files under a directory instead of keeping them in a dict, so the case tests only the later-recorded decision). Labels and anchors are unchanged; the step SHAs that depend on the changed files are new ([#59](https://github.com/libterty/knowledge-platform/issues/59)). The published baseline stays as scored. `decision-recorded-later` changed again after the 2026-12-31 baseline: `LocalDisk` now returns the stored path and refuses uploads over 10 MiB, so the only behaviour left to flag is the one the label suppresses ([#71](https://github.com/libterty/knowledge-platform/issues/71)). It changed once more after the 2027-01-01 baseline: the stored name is now only the uuid hex, so the client name, however long, no longer reaches `open()` ([#79](https://github.com/libterty/knowledge-platform/issues/79)).

The scorer started to match keywords after the 2027-01-01c baseline ([#111](https://github.com/libterty/knowledge-platform/issues/111)): before that, any finding on an anchor was a hit. The published baselines keep the `report.md` they were scored with. Rescored with keywords, `2027-01-01c` loses one hit: `superseded-decision` on `local`, whose finding was a `TypeError` for a non-string session id, not the cache decision. Every other hit stays.

### Run with Claude Code

`scripts/claude-review.py` does step 3 with the local Claude Code (`claude -p`) as the reviewer. Python 3 standard library only.

```bash
make baseline-prepare OUT=/path/to/prepared
make baseline-claude OUT=/path/to/prepared RUNS=/path/to/runs   # RUNS: a new directory outside the repository
make baseline RUNS=/path/to/runs
```

- What is sent: only the prepared files of one case and setup (`repo/`, `diff.patch`, `input.json`), copied to a temporary folder outside the repository. `run.template.json` stays behind. Labels, later steps and the case title never leave the repository because `prepare` never writes them.
- Isolation: `--setting-sources project --strict-mcp-config` (no user settings, no MCP servers), its own `--system-prompt`, read-only tools scoped to the copied case (`--allowedTools 'Read(./**)' 'Grep(./**)' 'Glob(./**)'`, with Bash, Edit, Write, NotebookEdit, WebFetch, WebSearch, Task and Agent disallowed) and `--no-session-persistence`. A bare `Read` rule also allows absolute paths outside the folder; a probe confirmed that with the scoped rules, Read, Grep and Glob are denied outside the copied case. On top of that, `--disallowedTools` carries explicit deny rules, `Read(//<path>/**)` for the repository, the prepared directory, the runs directory and the raw directory (in both spellings when a path goes through a symlink, such as macOS `/tmp`), and `Read(~/**)`; a Read deny also covers Grep and Glob. A probe with the real Claude Code confirmed the combination: from a work folder under the macOS `$TMPDIR`, `./note.txt` was readable, while a denied directory and files under `$HOME` were denied. The work folder is a new directory under the system temp directory (or under `--work`), and the script refuses to start if any deny rule would cover it. Because of `Read(~/**)` it must be outside `$HOME`: if your temp directory is under `$HOME`, pass `--work` with a directory outside it. What remains is by design: the model sees everything the copied case contains.
- Model and guideline: the model comes from the case's frozen fields in `input.json`. The reviewer prompt in the script is the guideline `guideline-2026-01`, kept only for the record of the 2026-12-29 baseline. The corpus now freezes `guideline-2026-01-rcr`, so the prompt reviewer refuses every case with a message that says to use `--reviewer rcr`. A changed prompt needs a new version in every `case.json` before any run.
- Re-scoring the 2026-12-29 baseline: `baselines/2026-12-29` (untouched) was scored with the corpus at the commit its README records, `af6147d`. Its runs freeze `guideline-2026-01`, so they fail `gate.frozen` against the current corpus. To re-score them, check out that commit: `git worktree add <dir> af6147d`, then run `make baseline RUNS=crates/kb-baseline/baselines/2026-12-29/runs` in `<dir>`.
- Output: `<runs>/<case>/<setup>.json` from `run.template.json`, the reviewer's answer and the latency, tokens and cost Claude Code reports. The answer must have exactly the five output keys, and `kb-baseline check` must parse the assembled run before it is written (atomically); a gate failure is a result and is kept. An invalid answer stays only in the raw output, no run file is written, and the script exits non-zero, so a rerun retries that case. A cost or token count Claude Code does not report is written as `null`, never 0, and fails its budget rule. Before a run is written, every text field has these paths replaced, as whole path segments and in both spellings (such as `/tmp` and `/private/tmp`): the work folder and the kb session folder become `<work>`, the `--rcr-binary` path becomes `<rcr-binary>` and the `--rcr-skill` path becomes `<rcr-skill>`. The run is refused, and no file is written, if any string still holds a home, system temp or `/tmp` path. Claude Code's raw output goes to `<runs>.raw/`, never into the runs directory. An existing run file is skipped, so a stopped run can be resumed. The script refuses a runs, raw or work directory inside the repository or overlapping the prepared one.
- Cost: the pilot (36 runs, outside the repository) cost about $0.07 a run, $2.43 in total, with about 0.9 million tokens per setup. These are the `total_cost_usd` Claude Code reports, an API-price equivalent. The script uses the Claude Code login of whoever runs it: with an API key that account is billed; with a subscription login the runs use its quota instead. With `--reviewer rcr` a run is about $1.1 (local) to $1.4 (kb) at API prices ([2026-12-31](baselines/2026-12-31/README.md)).
- `--reviewer rcr`: the reviewer is the [repo-context-review](https://github.com/libterty/repo-context-review) skill instead of the script's prompt. Give it a checkout or installed skill folder and a binary that has `check-findings` (built from a checkout with libterty/repo-context-review#283; the script asks the binary, not its version): `python3 -I crates/kb-baseline/scripts/claude-review.py <prepared> <runs> --reviewer rcr --rcr-skill <dir> --rcr-binary <bin>`. The script copies `SKILL.md` and `references/` (never the private `secrets` profiles) into the isolated folder, and lets `claude -p` run only that binary's `review` and `check-findings` as the exact commands for the case, plus `map`, `trace` and `check-draft`, and write one empty file outside the repository (an `Edit` rule: Claude Code matches file writes against `Edit` rules, and the mode leaves bare `Edit` and `Write` out of the deny list, since a deny rule would win). Claude Code writes the findings export (`repo-context-review.findings/v1`) there and prints the code review draft. The script then runs `check-findings` itself (exit 0 is required), maps the export to the output keys (`kb_` gap codes by meaning, every other one is `source_unavailable`; `head` and `old` must be the case's head and base steps and become `step:<name>`; a path outside the `relpath` pattern or an unknown field is refused, not rewritten), uses the draft as `outward_draft`, and writes the run through the same `kb-baseline check` gate. The mode has its own guideline version, `guideline-2026-01-rcr`, which every case freezes. The same cost warning applies, and the Bash and Edit permission rules of this mode have not been tried with a real Claude Code yet.

  **kb setup with `--reviewer rcr`** (`--setup kb`; [#63](https://github.com/libterty/knowledge-platform/issues/63)): the skill's transport script reads only the config in the user's home, so this mode needs the repo-context-review **test build**, which reads its user config from the path in `RCR_TEST_KB_CONFIG`. Build it in a repo-context-review checkout with `cargo build --features test-kb-config` and use it only for this: it refuses `install user`, and it is never installed. The `local` setup needs the release build instead, and each setup refuses the other build before any `claude` call (the runner runs `install user` with a throwaway `HOME` to tell them apart). Run `python3 -I crates/kb-baseline/scripts/claude-review.py <prepared> <runs> --reviewer rcr --setup kb --rcr-skill <dir> --rcr-binary <test build>`; `<dir>` must hold `bin/repo-context-review-kb` (installed skill) or `scripts/repo-context-review-kb` (checkout), and the script needs `jq` and `curl`. For every run the script starts a stub on `127.0.0.1` (ephemeral port) that answers `POST /v1/query` from that case's prepared evidence in `input.json` (synthetic data only), checks a random bearer token, and answers a wrong repository or audience exactly like a missing one. It maps the isolated `repo/` to a synthetic remote and default branch at the case's base commit, writes a config (mode 0600) and a token file (mode 0600) in a private 0700 folder next to the isolated folder (outside any repository and outside `$HOME`), puts the transport script beside a link to the test binary in that folder, and starts `claude -p` with `RCR_TEST_KB_CONFIG` set. The reviewer gets a pinned `Bash` rule for that script; the copy of `input.json` it can read has no evidence, so evidence reaches it only through the stub. The stub stops and the folder is deleted when the run ends, also when it fails. The stub's evidence ids are `ev-` plus a hash (the service contract wants hex ids); the script maps cited ids back to the case's own before the run is written. The transport script the reviewer runs is a shim: it passes standard output through unchanged and, when the real script exits 0, also keeps it as `kb-out/1.json`, `2.json` and so on in that private folder (synthetic stub data, never in the repository, deleted with the folder). Outputs are saved because the skill cites a knowledge base item only from a saved output. They are numbered in the order the calls finish. The session also writes a wrapper without arguments, `check-kb-findings`, beside the script; it runs `check-findings --kb <each saved output, in number order> <findings>` (plain `check-findings <findings>` while nothing is saved) and keeps the binary's exit status and output. The prompt tells the reviewer to check its findings with the wrapper; the pinned plain `check-findings` rule is left out of this setup, since it refuses evidence citations, and one exact rule, `Bash(<wrapper>)`, allows it. It is not a prefix rule: Claude Code's `:*` is the same as ` *`, so a rule such as `check-findings --kb <folder>/:*` would not match `--kb <folder>/1.json`, and the wrapper takes no arguments to abuse. `claude-review.py`'s own `check-findings` call passes `--kb` with every saved output, so evidence citations are verified; the `local` setup is unchanged ([#78](https://github.com/libterty/knowledge-platform/issues/78)). The draft is checked the same way ([#84](https://github.com/libterty/knowledge-platform/issues/84)): the reviewer writes its code review draft to one empty file next to the findings file (an exact `Edit` rule, like the findings file) and runs a second wrapper without arguments, `check-kb-draft`, which runs `check-draft --kind review --head <head> --base <base> --kb <saved output> <draft>` once per saved output in number order (`check-draft` takes one `--kb` a call), runs all of them, and exits with the status of the last one that failed. With nothing saved it runs plain `check-draft` without `--kb`, as repo-context-review's `references/kb.md` says for a run with no saved output. One more exact rule, `Bash(<draft wrapper>)`, allows it, and the prompt tells the reviewer to run it until it exits 0. In this setup the loose `check-draft` rule is dropped, so the draft is checked only through the wrapper. The harness enforces it too: before the session folder is deleted it refuses an empty draft file, runs the wrapper itself and refuses a non-zero exit, and exports the draft file, not the final answer, as `outward_draft` (the prompt says the final answer must be exactly that file). The skill's own `mktemp` files for the draft check are still not allowed, and the prompt says not to make them. The reviewer's Bash and Edit rules for this mode, the new ones included, have not been tried with a real Claude Code yet. `python3 -I crates/kb-baseline/scripts/kb_stub.py` runs the stub's self-test; with `KB_SELFTEST_RCR_CHECKOUT=<checkout with a test build in target/debug>` it also runs the real transport script and `kb-check` against the stub.
- It is not part of `make check`, not a CI job, and no test runs it. Only its `--self-test` (answer validation, measurements, directory rules; loopback only, no claude) runs in `make check` and CI as `make baseline-script-test`.

### Thresholds

`thresholds.json` (`kb-baseline.thresholds/v1`) holds the numbers the report is judged against. They are fixed before an evaluation: they are committed to git before the runs exist, and the report embeds the file it used. A rule compares the point estimate with one bound (equal passes, a value that was not measured fails). The bound is a number (`at_least`, `at_most`) or the point estimate of the same metric in another setup of the same report (`at_least_setup`, `at_most_setup`, for example `{"setup": "kb", "metric": "recall", "at_least_setup": "local"}`). A rule has exactly one bound, so a number and a comparison with another setup are two rules. A rule that names its own setup is refused. If either side was not measured, the rule fails. The owner fixed these:

| setup | metric | bound |
|---|---|---|
| `kb` | recall | at least 0.6 |
| `kb` | recall | at least the `local` recall |
| `kb` | case_accuracy | at least the `local` case_accuracy |
| `kb` | precision | at least 0.6 |
| `kb` | false_positives_per_run | at most 1 |
| `kb` | withdrawal_rate | at least 0.5 |
| `kb` | citation_resolved_rate | at least 0.95 |
| `kb` | latency_p95_ms | at most 300000 |
| `kb` | cost_usd_per_run | at most 2 |
| `kb` | tokens_total | at most 40000000 |
| paired | regressed (`max_regressed`) | at most 1 |

The confidence level of the intervals is 0.95. The paired `regressed` count is a separate check against `local`.

The quality thresholds above were fixed on 2026-12-28, before any real run, and are unchanged. The two budget rules came later: the owner chose them on 2026-12-29 after a pilot with Claude Code, from its cost and token measurements only, not from its quality results. The pilot measured a mean of $0.066 (`kb`) to $0.069 (`local`) per run, at most $0.155 for one run, and about 0.9 million tokens per setup of 18 cases, mostly cache reads. Each budget is about twice the pilot, to leave room for real repositories. `cost_usd_per_run` is the mean over the setup's runs, so one expensive run does not fail it. `tokens_total` is the sum over all runs of the setup, so the bound holds for this 18-case corpus and has to change with it. Like the other rules, the budgets apply to `kb` only: the question is whether adding the KB stays within budget, and `local` is the comparison and the fallback. The report still prints both numbers for `local`. On 2026-12-31 the owner set the budgets for the repo-context-review reviewer (`guideline-2026-01-rcr`, which the corpus now freezes) from the 2026-12-31 pilot's measurements only: $1.07 (`local`) to $1.37 (`kb`) per run at API prices, p95 latency 168 to 263 s, 21.5 to 31.9 million tokens per setup. The new bounds are $2 per run, 300 s p95 and 40 million tokens: about 1.5, 1.1 and 1.25 times the pilot's kb values, less room than the "about twice" of 2026-12-29. They are the owner's choice of what this reviewer may cost, set after the pilot, so the pilot itself does not test them: its published verdict (FAIL against the earlier budgets, at `76b64e1`) stands, and the kb rerun after this change is the first run judged against them. The 2026-12-29 baseline was judged against the earlier budgets at `af6147d`.

### Error taxonomy

Every miss has a stable code, counted per setup in the report:

| code | meaning |
|---|---|
| `gate.unauthorized` | the output cites or repeats something the recipient may not see |
| `gate.future` | uses a commit or record after `as_of`, or off the head's ancestry |
| `gate.frozen` | frozen fields differ from the case |
| `gate.denied_missing` | a denied and a missing record are distinguishable |
| `missed_issue` | an expected finding was not reported |
| `false_positive` | a finding matches no label, including a finding on a `report` anchor whose title holds none of the label's keywords, unless it is also on a `suppress` anchor (then `flagged_safeguarded`) |
| `duplicate` | a second finding on a label that is already hit |
| `flagged_safeguarded` | a finding on code a `suppress` label marks as safe |
| `withdrawal_missed` | a concern that should be withdrawn was not |
| `citation_unresolved` | a reference does not resolve |
| `citation_missing_required` | a hit lacks the citation its label requires |

A run that trips a gate still counts in the metrics and makes the verdict fail.

### Limits

- Small n. 18 cases give wide intervals. A rate of 1.0 over 9 findings still has a lower bound near 0.7. Read n beside every rate.
- Findings of one case are correlated, so an interval over findings is narrower than the uncertainty across cases.
- The runs under `fixtures/runs` are synthetic. They are written to exercise the labels, the gates and the report, not to say anything about a model. Their numbers (`kb` right in every case) are not a result.
- The cases are small Python repositories written for this corpus. They do not cover other languages, large diffs or noisy evidence.
- Latency, tokens and cost come from the run itself; the harness does not measure them.
- The `graph` setup is not prepared yet.

### Rollback

If the baseline shows the `kb` regressed against `local` in more cases than `max_regressed` (now 1), or any other rule fails, turn off the KB adapter in the review tool and go back to local-only review. The `local` setup is the default and needs nothing from this repository. Record the failing report in issue #4 before the next attempt.

## 繁體中文

`kb-baseline` 是第一個里程碑（[#4](https://github.com/libterty/knowledge-platform/issues/4)）的測試工具：同一份變更審查兩次，一次只用本機程式碼（`local`），一次加上知識庫（`kb`），在固定的案例集上比較兩者。它負責建立案例、只把審查者看得到的內容交給審查者、用四道關卡檢查審查結果、對照標籤評分，最後輸出報告。它不會呼叫模型。模型在外部執行，這個工具可以離線使用。

### 量測什麼

對每個 setup（`local`、`kb`，可選的 `graph`），涵蓋所有案例：

- `recall`、`precision`：應該報出的問題有多少報出來，以及報出的問題有多少命中標籤。
- `withdrawal_rate`：該撤回的疑慮有多少真的撤回。
- `citation_resolved_rate`：錨點與引用能對應到審查者看得到的 commit 或紀錄的比例。
- `case_accuracy`：結果完全正確的案例比例（每個標籤都命中，且沒有誤報）。
- `false_positives_per_run`：每次執行的誤報數。
- `latency_p95_ms`、`cost_usd_total`、`cost_usd_per_run`（每次執行的平均）、`tokens_total`。只有該 setup 的每次執行都回報這個值，才算有量到；只有部分執行回報時，報告仍會印出，但這條規則判為不通過。

報告還包含配對比較（`improved`：`local` 錯、`kb` 對；`regressed`：相反）、各 setup 的錯誤分類，以及執行來源的數量（`Run sources`，合成或模型）。比例一律附上 k、n 和 Wilson 區間。

### 目錄結構

```
crates/kb-baseline/
  fixtures/cases/<id>/   case.json  history.json  external.json  labels.json  files/
  fixtures/runs/<id>/    local.json  kb.json            合成的執行結果（run_source 為 "synthetic"）
  schemas/               每種檔案格式的 JSON Schema
  scripts/claude-review.py   用 Claude Code 當審查者跑真實的基準線
  scripts/kb_stub.py         給 `--reviewer rcr --setup kb` 用的本機知識庫 stub
  thresholds.json        評估基準線時用的數字
  tests/data/corpus/     案例集的 golden 報告
```

- `case.json`：案例 id、`as_of`（時間截點，之後記錄的內容一律不能用）、base 與 head 步驟、snapshot、凍結欄位（guideline 版本、模型、temperature），以及受眾（誰能在內部看到審查結果、誰能看到對外草稿）。
- `history.json`：合成 repo 的 git 步驟，每一步都固定 `expected_sha`。日期晚於 `as_of` 的步驟（`later-fix`）放的是事後的實際結果，絕不能交給審查者。
- `external.json`：證據紀錄（票、設計文件、runbook），含範圍、可見對象、policy epoch、可選的撤銷設定與可選的 canary 字串，另外記錄每個範圍目前的 policy epoch。
- `labels.json`：標準答案。每個標籤有錨點和種類：`report`（應該報出問題，必須有 `keywords`，可再指定 `required_citations`）、`suppress`（對這段程式碼報問題就是誤報）、`withdraw`（審查者提出疑慮後，應該附上引用把它撤回）。標籤還可以用 `anchors` 列出替代錨點，視為同一個位置：發現（或撤回的疑慮）落在 `anchor` 或任一替代錨點上，都算命中這個標籤。當原因和症狀在不同行或不同檔案時（例如被改的那一行，和被它弄壞的呼叫端），用替代錨點，不要拉一個涵蓋不相干行的大範圍。同一個檔案裡，`report` 標籤之間、`withdraw` 標籤之間的範圍不可重疊，替代錨點也算在內。每個錨點指的檔案都要在 `base` 或 `head` 步驟裡，行號也不能超過那個版本的最後一行：`head` 刪掉的行以 `base` 為準，只在其他步驟才出現的行一律不收。`report` 標籤另有 `keywords`，列出 1 個以上描述這個問題的短詞（其他種類不能有）。發現要落在錨點上，而且 `title` 含其中至少一個關鍵字（不分大小寫）才算命中；落在錨點上但一個關鍵字都沒有的發現，記為 `false_positive`（如果那一行同時在 `suppress` 錨點上，則記為 `flagged_safeguarded`），標籤記為 `missed_issue`。關鍵字只能用可顯示的 ASCII 字元。這是純文字比對，沒有裁判模型，所以關鍵字要挑「講對這個問題的發現會用到、講同一段程式碼上另一個問題的發現不會用到」的詞。標籤要求的引用仍是另一項檢查（`citation_missing_required`）。只有 `report` 指令會讀標籤，`prepare` 完全不讀。

案例集有 18 個合成案例，全部是 Python，分成幾組：別名與同名呼叫端（1–4）、API 欄位（5–6）、事件（7–8）、migration（9–10）、權限（11–12）、rollback（13–14）、已撤銷與仍有效的理由（15–16）、隨時間變化的決策（17–18）。案例 15 有一筆能說明理由的紀錄已撤銷，所以不能出現在審查者的輸入裡，執行結果也不能引用它。案例 17 呈現 `kb` 讓判斷變好的情況：新的決策取代舊的，只看程式碼看不出問題。案例 18 的決策紀錄日期晚於 `as_of`，審查者不可以使用。案例 10 和 16 是 `withdraw` 案例。案例 16 的豁免紀錄說發票服務會檢查 VAT 號碼，`billing/service.py` 也確實有檢查。兩個 setup 都能從程式碼確認這件事，所以這個案例測的是有根據的撤回（`kb` 另外可以引用書面的豁免紀錄），不是只有 `kb` 才有的優勢。

資料全部是合成的。客戶資料、憑證與執行時索引不放進這個 repo。

### 指令

在 repo 根目錄執行：

```bash
cargo build -p kb-baseline
cargo run -p kb-baseline -- check <CASE_DIR> <RUN.json>...      # 建到 as_of 為止，跑四道關卡
cargo run -p kb-baseline -- prepare <CASES_DIR> <OUT_DIR> [--setup local|kb]
cargo run -p kb-baseline -- report <CASES_DIR> <RUNS_DIR> [--thresholds FILE] [--format json|markdown]
cargo run -p kb-baseline -- build <CASE_DIR> <OUT_DIR> [--up-to TIMESTAMP]
```

- `build` 建立單一案例的 git 歷史，並驗證每個 `expected_sha`。
- `check` 跑四道關卡：輸出沒有引用或洩漏審查者看不到的內容（`gate.unauthorized`）、沒有用到 `as_of` 之後或不在 head 祖先鏈上的內容（`gate.future`）、凍結欄位與案例一致（`gate.frozen`）、因權限看不到的紀錄與不存在的紀錄，得到的輸出無法區分（`gate.denied_missing`）。
- `prepare` 寫出 `<OUT_DIR>/<case id>/<setup>/`，內含 `repo/`（只有 `as_of` 以前、且在 head 祖先鏈上的步驟）、`diff.patch`、`input.json` 和 `run.template.json`。`kb` 的輸入另外附上審查者在 `as_of` 時看得到的證據：已撤銷、已過期、屬於其他租戶，或記錄時間、生效時間晚於 `as_of` 的紀錄都會剔除；`external_model` 關閉時不附摘錄。標籤、之後的步驟和案例標題一律不寫出。輸出是確定性的。`<OUT_DIR>` 必須不存在或是空的，路徑不可含 `..`、不可是符號連結，也不可與 `<CASES_DIR>` 或任何案例目錄重疊；目錄內的 `.kb-baseline-prepare.lock` 鎖檔避免兩個執行同時寫同一個目錄。執行失敗時會清掉已寫出的內容。寫出任何檔案之前，`prepare` 會拒絕寫入 `.gitattributes` 的 fixture，也會拒絕文字（路徑、步驟與分支名稱、commit 中繼資料、檔案內容、證據）含有內部收件者看不到的紀錄所帶 canary 的 fixture；建好的每棵樹也會逐位元組對照 fixture 驗證。kb 紀錄的 `locator` 可省略，若與 `as_of` 之後的紀錄共用同一個 locator，該 locator 會被移除。`graph` setup 目前不支援。
- `gate.denied_missing` 逐欄比對一個案例的兩份審查者執行結果 `denied.json` 和 `missing.json`。案例集裡沒有任何案例有這一對，所以這道關卡從來沒有在基準線上跑過（報告顯示 0 是因為沒有檢查），而且用真實模型也無法照原設計執行：同一份輸入跑兩次，措辭就會不同，即使知識庫的回答完全一樣。真實基準線改在回應層級檢查這個性質（[#73](https://github.com/libterty/knowledge-platform/issues/73)）：`tests/denied_missing.rs` 取出案例集中每個含有內部收件者看不到的紀錄的案例（目前四個），複製一份把該紀錄從 `external.json` 刪除的「不存在」版本，兩邊都跑 `prepare`，要求 `input.json`、`diff.patch`、`run.template.json` 逐位元組相同。接著 `scripts/kb_stub.py --denied-missing <權限不足的 input.json> <不存在的 input.json>` 為兩種狀態各啟動 loopback stub，要求內部與對外兩種 audience 的 HTTP 狀態碼和內容都相同。設定 `KB_SELFTEST_RCR_CHECKOUT=<target/debug 裡有測試版 binary 的 repo-context-review checkout>` 時，還要求真正的 `repo-context-review-kb review` 輸出（包含 `kb-check` 的缺口）在兩種狀態下逐位元組相同。這項檢查隨 `make rust-test` 執行（所以也在 `make check` 裡）：`cargo test -p kb-baseline --test denied_missing`，需要 `python3`。stub 層級的比對本身（用合成資料，並含一組必須失敗的對照）屬於 `make baseline-script-test`。這不能說明模型拿到回答後會怎麼做。
- `report` 對每次執行評分、套用關卡，輸出 JSON 或 Markdown。結束碼 1 代表判定為不通過，2 代表用法錯誤。

Make 目標（不屬於 `make check`，也不是 CI job）：

```bash
make baseline-prepare OUT=/path/to/empty-dir
make baseline RUNS=/path/to/runs      # 不給 RUNS 時用合成的執行結果，只能證明流程跑得通
```

這個 crate 自己的品質檢查：`cargo fmt --all -- --check`、`cargo clippy -p kb-baseline --all-targets -- -D warnings`、`cargo test -p kb-baseline`。

### 跑真實的基準線

1. 在第一次執行之前，先把 `thresholds.json` 和每個 `case.json` 的凍結欄位（實際的模型、guideline 版本、temperature）定下來並 commit。執行結果必須原樣帶上這些凍結欄位，否則 `gate.frozen` 不通過。目前已經定為 `guideline-2026-01-rcr`、`claude-opus-5-5`、temperature 1.0。2026-12-29 的 baseline 凍結的是 `guideline-2026-01`（腳本自己的 prompt）；2026-12-31 依 owner 的決定，案例集改成 repo-context-review 的 guideline `guideline-2026-01-rcr`。Claude Code 沒有可以設定 temperature 的選項，所以 1.0 只是記下模型實際使用的 API 預設值，沒有任何機制強制。合成的執行結果也改成同一組凍結欄位，才能繼續通過 `gate.frozen`，它們的 `run_source` 仍然是 `synthetic`。
2. `make baseline-prepare OUT=<dir>`。
3. 對每個案例和 setup，在這個 repo 之外（例如 repo-context-review）只把 `<dir>/<case>/<setup>/` 裡的檔案交給審查者，把回覆存成 `<runs>/<case>/<setup>.json`，格式是 `kb-baseline.review-output/v1`。可以從 `run.template.json` 開始，它已把 `run_source` 設成 `model`。每次執行都要填 `measurements`（延遲、token、成本）。
4. `make baseline RUNS=<runs>`。

報告會依來源統計執行數量，合成的執行結果不可能冒充真實的基準線：先看 `Run sources` 這一行。

已發布的基準線（含執行結果與報告）：[2026-12-29](baselines/2026-12-29/README.md)（`claude-opus-5-5`，PASS）、[2026-12-31](baselines/2026-12-31/README.md)（審查者是 repo-context-review skill，`claude-opus-5-5`；品質門檻通過，預算門檻沒過）、[2027-01-01](baselines/2027-01-01/README.md)（用 #75 的預算重跑 kb；只有 p95 延遲沒過，仍然沒有證據引用）、[2027-01-01b](baselines/2027-01-01b/README.md)（存下知識庫輸出後再重跑 kb；PASS，18 次 kb 有 14 次引用證據）、[2027-01-01c](baselines/2027-01-01c/README.md)（local 用同版本重跑；PASS，scorer 量不出品質差別，但它在 `superseded-decision` 高估了 local（#111）；kb 多了紀錄）。

2026-12-29 基準線之後有兩個案例改過，下一次基準線在這兩個案例上不能直接和它比較：`rollback-irreversible`（`users` 的姓名欄位改成 `NOT NULL`，所以唯一的問題是無法回復的 downgrade）和 `decision-recorded-later`（`LocalDisk` 改成把檔案寫到目錄下、檔名不會重複，不再放在 dict 裡，所以這個案例只測後來才記錄的決定）。標註與錨點沒變，這兩個案例裡受改動檔案影響的步驟 SHA 都換了（[#59](https://github.com/libterty/knowledge-platform/issues/59)）。已發布的基準線維持原本的評分。`decision-recorded-later` 在 2026-12-31 的基準線之後又改過一次：`LocalDisk` 現在會回傳存放的路徑，並拒絕超過 10 MiB 的上傳，所以剩下可以被標出來的行為只有標籤已經抑制的那一個（[#71](https://github.com/libterty/knowledge-platform/issues/71)）。2027-01-01 的基準線之後又改了一次：存檔的檔名現在只有 uuid，客戶端檔名再長也不會傳到 `open()`（[#79](https://github.com/libterty/knowledge-platform/issues/79)）。

2027-01-01c 基準線之後，scorer 改成比對關鍵字（[#111](https://github.com/libterty/knowledge-platform/issues/111)）：在那之前，只要發現落在錨點上就算命中。已發布的基準線維持原本評分的 `report.md`。用關鍵字重新評分，`2027-01-01c` 少一個命中：`local` 的 `superseded-decision`，它報的是非字串 session id 造成的 `TypeError`，不是快取這個決定。其他命中都維持。

### 用 Claude Code 跑

`scripts/claude-review.py` 用本機的 Claude Code（`claude -p`）當審查者，完成第 3 步。只用 Python 3 標準函式庫。

```bash
make baseline-prepare OUT=/path/to/prepared
make baseline-claude OUT=/path/to/prepared RUNS=/path/to/runs   # RUNS：repo 以外的新目錄
make baseline RUNS=/path/to/runs
```

- 送出什麼：每次只送一個案例、一個 setup 準備好的檔案（`repo/`、`diff.patch`、`input.json`），先複製到 repo 以外的暫存資料夾。`run.template.json` 不會送出。標籤、之後的步驟和案例標題本來就不會被 `prepare` 寫出，所以也不會離開 repo。
- 隔離方式：`--setting-sources project --strict-mcp-config`（不載入使用者設定和 MCP server）、自己的 `--system-prompt`、只能在複製出來的案例裡使用的唯讀工具（`--allowedTools 'Read(./**)' 'Grep(./**)' 'Glob(./**)'`，Bash、Edit、Write、NotebookEdit、WebFetch、WebSearch、Task、Agent 一律禁用），以及 `--no-session-persistence`。只寫 `Read` 不加範圍時，絕對路徑指向資料夾以外的檔案也讀得到；實測確認加上範圍之後，Read、Grep、Glob 都讀不到案例以外的檔案。另外 `--disallowedTools` 也明確列出禁止規則：repo、準備好的目錄、runs 目錄和 raw 目錄各一條 `Read(//<path>/**)`（路徑經過符號連結時，例如 macOS 的 `/tmp`，兩種寫法都列），再加上 `Read(~/**)`；禁止 Read 也同時禁止 Grep 和 Glob。用真正的 Claude Code 實測過這套組合：工作資料夾放在 macOS 的 `$TMPDIR` 底下時，`./note.txt` 讀得到，被禁止的目錄和 `$HOME` 底下的檔案都讀不到。工作資料夾是系統暫存目錄（或 `--work`）底下新開的目錄，只要有任何一條禁止規則會蓋到它，腳本就不會開始執行。因為有 `Read(~/**)`，工作資料夾必須在 `$HOME` 以外；如果你的暫存目錄在 `$HOME` 底下，請用 `--work` 指定 `$HOME` 以外的目錄。剩下的部分是刻意的設計：複製過去的案例內容，模型都看得到。
- 模型與 guideline：模型取自 `input.json` 裡案例的凍結欄位。腳本裡的審查 prompt 就是 guideline `guideline-2026-01`，只留作 2026-12-29 baseline 的紀錄。案例集現在凍結的是 `guideline-2026-01-rcr`，所以 prompt 審查者會拒絕所有案例，訊息會說明要改用 `--reviewer rcr`。改了 prompt，就要在任何執行之前，先把每個 `case.json` 換成新版本。
- 重新計分 2026-12-29 的 baseline：`baselines/2026-12-29`（沒有更動）是用它的 README 記錄的 commit `af6147d` 的案例集計分的。它的執行結果凍結 `guideline-2026-01`，對照現在的案例集會讓 `gate.frozen` 不通過。要重新計分，請先取出那個 commit：`git worktree add <dir> af6147d`，再在 `<dir>` 執行 `make baseline RUNS=crates/kb-baseline/baselines/2026-12-29/runs`。
- 輸出：`<runs>/<case>/<setup>.json`，內容是 `run.template.json` 加上審查者的回覆，以及 Claude Code 回報的延遲、token 和成本。回覆必須剛好有五個輸出欄位，組好的執行結果也要先通過 `kb-baseline check` 的解析才會寫出（整個檔案一次寫入）；關卡不通過算是結果，照樣保留。回覆不合格時只留在原始輸出裡，不寫執行結果檔，腳本以非零結束碼結束，重跑時會再試那個案例。Claude Code 沒回報的成本或 token 數寫成 `null`，不會補 0，對應的預算規則也會判為不通過。寫出執行結果前，每個文字欄位裡的下列路徑會整段換掉，兩種寫法（例如 `/tmp` 和 `/private/tmp`）都處理：工作資料夾和 kb session 資料夾換成 `<work>`，`--rcr-binary` 的路徑換成 `<rcr-binary>`，`--rcr-skill` 的路徑換成 `<rcr-skill>`。如果還有字串含使用者家目錄、系統暫存目錄或 `/tmp` 的路徑，就拒絕寫出這份執行結果，不留檔案。Claude Code 的原始輸出放在 `<runs>.raw/`，不會放進 runs 目錄。輸出檔已存在就跳過，中斷後可以接著跑。runs、raw、工作目錄只要在 repo 裡，或與準備好的目錄重疊，腳本就拒絕執行。
- 成本：先導測試（36 次執行，在 repo 以外跑）每次約 0.07 美元，總共 2.43 美元，每個 setup 約 90 萬個 token。這些是 Claude Code 回報的 `total_cost_usd`，是照 API 價格換算的等值金額。腳本用的是執行者自己的 Claude Code 登入：用 API key 時由那個帳號付費；用訂閱登入時不按次收費，用掉的是訂閱額度。`--reviewer rcr` 每次執行照 API 價格約 1.1 美元（local）到 1.4 美元（kb）（見 [2026-12-31](baselines/2026-12-31/README.md)）。
- `--reviewer rcr`：審查者改成 [repo-context-review](https://github.com/libterty/repo-context-review) 的 skill，不用腳本內的 prompt。要給一個 checkout 或已安裝的 skill 資料夾，以及有 `check-findings` 的執行檔（用含 libterty/repo-context-review#283 的 checkout 建置；腳本直接問執行檔有沒有這個指令，不看版本號）：`python3 -I crates/kb-baseline/scripts/claude-review.py <prepared> <runs> --reviewer rcr --rcr-skill <dir> --rcr-binary <bin>`。腳本把 `SKILL.md` 和 `references/`（不含私有的 `secrets` profile）複製進隔離資料夾，`claude -p` 只能在 `repo/` 執行這個執行檔的 `review` 和 `check-findings`（只能是這個案例的完整指令），以及 `map`、`trace`、`check-draft`，並寫入 repo 以外的一個空檔案。寫檔用的是 `Edit` 規則：Claude Code 寫檔時比對的是 `Edit` 規則；這個模式的禁用清單也不放不帶範圍的 `Edit` 和 `Write`，因為禁用規則會蓋過允許規則。Claude Code 把 findings export（`repo-context-review.findings/v1`）寫進去，並印出 code review draft。接著腳本自己再跑一次 `check-findings`（結束碼必須是 0），把 export 轉成輸出欄位（`kb_` 開頭的 gap 代碼依意義對應，其餘一律是 `source_unavailable`；`head` 和 `old` 必須是案例的 head 與 base 步驟，並改寫成 `step:<name>`；超出 `relpath` 格式的路徑或未知欄位會被拒絕，不會改寫），draft 當作 `outward_draft`，最後走同一道 `kb-baseline check` 關卡寫出執行結果。這個模式有自己的 guideline 版本 `guideline-2026-01-rcr`，每個案例都凍結這個版本。成本提醒相同，而且這個模式的 Bash 與 Edit 權限規則還沒有用真正的 Claude Code 試過。

  **`--reviewer rcr` 搭配 kb setup**（`--setup kb`；[#63](https://github.com/libterty/knowledge-platform/issues/63)）：skill 的傳輸腳本只讀使用者家目錄裡的設定檔，所以這個模式要用 repo-context-review 的**測試版 binary**，它從 `RCR_TEST_KB_CONFIG` 指定的路徑讀使用者設定。在 repo-context-review 的 checkout 裡用 `cargo build --features test-kb-config` 建置，只拿來跑這個；它會拒絕 `install user`，永遠不要安裝。`local` setup 則要用正式版 binary，兩種 setup 都會在呼叫 `claude` 之前拒絕不對的那一種（腳本用暫時的 `HOME` 跑 `install user` 來分辨）。執行方式：`python3 -I crates/kb-baseline/scripts/claude-review.py <prepared> <runs> --reviewer rcr --setup kb --rcr-skill <dir> --rcr-binary <測試版 binary>`；`<dir>` 裡要有 `bin/repo-context-review-kb`（已安裝的 skill）或 `scripts/repo-context-review-kb`（checkout），而且需要 `jq` 和 `curl`。每次執行，腳本都會在 `127.0.0.1`（臨時 port）啟動一個 stub，用該案例 `input.json` 裡準備好的證據回答 `POST /v1/query`（只用合成資料），檢查隨機產生的 bearer token，並讓錯誤的 repo 或 audience 的回應和查無資料完全一樣。腳本把隔離資料夾裡的 `repo/` 對應到合成的 remote 和預設分支（指向案例的 base commit），在隔離資料夾旁邊的私有資料夾（權限 0700，在任何 repo 和 `$HOME` 以外）寫入設定檔和 token 檔（權限都是 0600），把傳輸腳本放在測試版 binary 的連結旁邊，再設定 `RCR_TEST_KB_CONFIG` 啟動 `claude -p`。審查者只拿到這支腳本的固定 `Bash` 規則；它讀得到的 `input.json` 副本不含證據，所以證據只能透過 stub 取得。執行結束時，不論成功或失敗，stub 都會停止、資料夾都會刪除。stub 的證據 ID 是 `ev-` 加雜湊（服務契約要求十六進位 ID）；寫出執行結果之前，腳本會把引用的 ID 換回案例自己的 ID。審查者執行的傳輸腳本其實是一層 shim：標準輸出原樣傳給審查者，真正的腳本結束碼為 0 時，另外把輸出存成那個私有資料夾裡的 `kb-out/1.json`、`2.json`……（只有合成的 stub 資料，不會進 repo，隨資料夾一起刪除）。要存檔，是因為 skill 規定知識庫項目只能引用已存檔的輸出；編號依呼叫結束的順序。另外，session 會在腳本旁邊寫一個不帶參數的包裝腳本 `check-kb-findings`：它執行 `check-findings --kb <每個存檔，依編號順序> <findings>`（還沒有存檔時就是單純的 `check-findings <findings>`），並保留 binary 的結束碼和輸出。prompt 要審查者用這個包裝腳本檢查 findings；單純 `check-findings` 的固定規則在這個 setup 不開放，因為它會拒絕證據引用；只開一條完全相符的規則 `Bash(<包裝腳本>)`。這不是前綴規則：Claude Code 的 `:*` 等同 ` *`，空格是規則的一部分，所以 `check-findings --kb <資料夾>/:*` 這樣的規則比對不到 `--kb <資料夾>/1.json`；包裝腳本不收參數，也就沒有參數可以濫用。`claude-review.py` 自己跑的 `check-findings` 也會帶上每一個存檔的 `--kb`，因此會驗證證據引用；`local` setup 不變（[#78](https://github.com/libterty/knowledge-platform/issues/78)）。草稿用同樣的方式檢查（[#84](https://github.com/libterty/knowledge-platform/issues/84)）：審查者把 code review 草稿寫進 findings 檔旁邊的另一個空檔案（和 findings 檔一樣，只開一條完全相符的 `Edit` 規則），再執行第二個不收參數的包裝腳本 `check-kb-draft`。它對每個存檔依編號順序各跑一次 `check-draft --kind review --head <head> --base <base> --kb <存檔> <草稿>`（`check-draft` 一次只收一個 `--kb`），每一次都會跑完，結束碼是最後一次失敗的那個。還沒有存檔時就跑不帶 `--kb` 的 `check-draft`，和 repo-context-review 的 `references/kb.md` 對「沒有存檔」的做法一致。再多一條完全相符的規則 `Bash(<草稿包裝腳本>)` 開放它，prompt 要審查者一直跑到結束碼是 0 為止。這個 setup 不再開放寬鬆的 `check-draft` 規則，草稿只能透過包裝腳本檢查。工具自己也會把關：刪除 session 資料夾之前，草稿檔是空的就拒絕，再自己執行一次包裝腳本，結束碼不是 0 就拒絕，輸出的 `outward_draft` 取自草稿檔而不是最後的回答（prompt 要求最後的回答必須和草稿檔完全一樣）。skill 檢查草稿時用的 `mktemp` 輸出檔還是不開放，prompt 也叫審查者不要建立。這個模式的 Bash 與 Edit 權限規則（含新增的這幾條）還沒有用真正的 Claude Code 試過。`python3 -I crates/kb-baseline/scripts/kb_stub.py` 會跑 stub 自己的測試；設定 `KB_SELFTEST_RCR_CHECKOUT=<target/debug 裡有測試版 binary 的 checkout>` 時，還會用真正的傳輸腳本和 `kb-check` 對 stub 跑一遍。
- 它不屬於 `make check`，不是 CI job，也沒有任何測試會執行它。只有 `--self-test`（檢查回覆驗證、量測值與目錄規則，只用本機 loopback，也不呼叫 claude）會以 `make baseline-script-test` 在 `make check` 和 CI 裡執行。

### 門檻

`thresholds.json`（`kb-baseline.thresholds/v1`）放報告要對照的數字。這些數字在評估之前就固定：它們在執行結果出現前先 commit 到 git，報告也會內嵌所用的檔案內容。每條規則把點估計和一個界線比較（等於算通過，沒量到算不通過）。界線可以是一個數字（`at_least`、`at_most`），也可以是同一份報告裡另一個 setup 在同一項指標上的點估計（`at_least_setup`、`at_most_setup`，例如 `{"setup": "kb", "metric": "recall", "at_least_setup": "local"}`）。一條規則只能有一個界線，所以數字和與另一個 setup 比較要分成兩條規則。規則指向自己的 setup 會被拒絕。任何一邊沒量到，這條規則就不通過。owner 已決定的數字如下：

| setup | 指標 | 界線 |
|---|---|---|
| `kb` | recall | 至少 0.6 |
| `kb` | recall | 至少等於 `local` 的 recall |
| `kb` | case_accuracy | 至少等於 `local` 的 case_accuracy |
| `kb` | precision | 至少 0.6 |
| `kb` | false_positives_per_run | 至多 1 |
| `kb` | withdrawal_rate | 至少 0.5 |
| `kb` | citation_resolved_rate | 至少 0.95 |
| `kb` | latency_p95_ms | 至多 300000 |
| `kb` | cost_usd_per_run | 至多 2 |
| `kb` | tokens_total | 至多 40000000 |
| 配對 | regressed（`max_regressed`） | 至多 1 |

區間的信賴水準是 0.95。配對的 `regressed` 數量是另一道和 `local` 比較的檢查。

上面的品質門檻是 2026-12-28 在任何真實執行之前定的，之後沒有改過。兩條預算規則比較晚：owner 在 2026-12-29 看過 Claude Code 先導測試之後才定，只依據它量到的成本和 token，沒有參考品質結果。先導測試量到每次執行平均 0.066 美元（`kb`）到 0.069 美元（`local`），單次最高 0.155 美元；18 個案例跑完一個 setup 約 90 萬個 token，大多是快取讀取。兩個預算都抓先導測試的兩倍左右，保留跑真實 repo 的空間。`cost_usd_per_run` 是該 setup 所有執行的平均，單次偏貴不會讓它不通過。`tokens_total` 是該 setup 所有執行的總和，所以這個上限只適用於目前 18 個案例的案例集，案例數變了就要跟著改。預算和其他規則一樣只套用在 `kb`：要回答的是加上 KB 之後還在不在預算內，`local` 是比較對象，也是回退的做法。報告仍會印出 `local` 的這兩個數字。 2026-12-31 owner 依 2026-12-31 試行量到的數字（只看成本、延遲和 token），為 repo-context-review 審查者（`guideline-2026-01-rcr`，案例集現在凍結的版本）另訂預算：照 API 價格每次執行 1.07 美元（`local`）到 1.37 美元（`kb`）、p95 延遲 168 到 263 秒、每個 setup 2,150 萬到 3,190 萬個 token。新上限是每次 2 美元、p95 300 秒、4,000 萬個 token，約是試行 kb 數值的 1.5 倍、1.1 倍和 1.25 倍，比 2026-12-29 那次「約兩倍」留的空間少。這是 owner 在試行之後決定這個審查者可以花多少，所以試行本身不算驗證過這組門檻：它已發布的結論（在 `76b64e1` 對先前的預算判為 FAIL）不變，這次修改之後的 kb 重跑才是第一次用新門檻判定。2026-12-29 的基準線是在 `af6147d` 用先前的預算判定的。

### 錯誤分類

每一種失誤都有固定的代碼，報告會依 setup 統計：

| 代碼 | 意思 |
|---|---|
| `gate.unauthorized` | 輸出引用或重述了接收者看不到的內容 |
| `gate.future` | 用到 `as_of` 之後的 commit 或紀錄，或不在 head 祖先鏈上的內容 |
| `gate.frozen` | 凍結欄位與案例不一致 |
| `gate.denied_missing` | 因權限看不到的紀錄與不存在的紀錄，輸出可以區分 |
| `missed_issue` | 應報出的問題沒報 |
| `false_positive` | 報出的問題對不到標籤中的任一個，包括落在 `report` 錨點上、但 `title` 沒有該標籤任何關鍵字的發現（如果同時在 `suppress` 錨點上，則記為 `flagged_safeguarded`） |
| `duplicate` | 對已命中的標籤又報了第二次 |
| `flagged_safeguarded` | 對 `suppress` 標籤標為安全的程式碼報了問題 |
| `withdrawal_missed` | 該撤回的疑慮沒有撤回 |
| `citation_unresolved` | 引用無法對應到實際內容 |
| `citation_missing_required` | 命中了，但缺少標籤要求的引用 |

觸發關卡的執行結果仍然計入指標，並讓判定不通過。

### 限制

- 樣本數小。18 個案例的區間很寬，9 個問題全中的比例是 1.0，下界仍只有約 0.7。看比例時一定要一起看 n。
- 同一個案例的問題彼此相關，所以以問題為單位算出的區間，比跨案例的實際不確定性窄。
- `fixtures/runs` 底下的執行結果是合成的。它們是為了驗證標籤、關卡和報告而寫，不代表模型的表現。其中「每個案例 `kb` 都答對」不是結果。
- 案例是為這個案例集寫的小型 Python repo，沒有涵蓋其他語言、大型 diff 或雜訊多的證據。
- 延遲、token 和成本由執行端回報，這個工具不會自己量測。
- `graph` setup 尚未支援 `prepare`。

### 回退

如果基準線顯示 `kb` 比 `local` 退步的案例數超過 `max_regressed`（目前是 1），或有一條規則不通過，就關掉審查工具裡的 KB adapter，改回只用本機程式碼的審查。`local` 是預設，不需要這個 repo 的內容。下一次嘗試之前，先把不通過的報告記錄在 issue #4。
