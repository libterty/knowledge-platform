# Baseline 2027-01-01b: kb rerun with saved knowledge base output

[English](#english) · [繁體中文](#繁體中文)

## English

The second kb rerun of the repo-context-review pilot on 2027-01-01, after the harness learned to save the knowledge base output (#83) and to check the reviewer's draft against it (#85). 18 new kb runs, scored with the same 18 local runs as [2027-01-01](../2027-01-01/README.md) against the budgets of #75. Verdict: **PASS**. Every threshold holds, and for the first time the kb exports cite knowledge base evidence: 14 of the 18 kb runs cite one item each, and all of them resolve.

### How it ran

- Corpus and runner at `a27d3f4` (#85). The thresholds are unchanged since #76.
- repo-context-review skill and test-only binary at libterty/repo-context-review@05e64e0. The binary was rebuilt with `--features test-kb-config` from that commit and never installed. Same loopback stub of synthetic evidence as before.
- `make baseline-prepare OUT=<dir>`, then `python3 -I crates/kb-baseline/scripts/claude-review.py <dir> <runs> --reviewer rcr --rcr-skill <skill checkout> --rcr-binary <bin> --setup kb`, then copy each archived `runs/<case>/local.json` of this folder into `<runs>/<case>/`, then `make baseline RUNS=<runs>`. Prepare and review at `a27d3f4`; score at `829ed36` (the report is the same at either). Reviewer: `claude-opus-5-5` through Claude Code 2.1.329 (`claude -p`), on the owner's subscription login. No run was repeated.
- New in the harness since 2027-01-01: each successful transport call is saved, the reviewer checks its export with a `check-kb-findings` wrapper (`check-findings --kb` over every saved output), and its draft with a `check-kb-draft` wrapper (`check-draft --kb` once per saved output). The harness runs both checks itself and scores the checked draft file.
- `runs/<case>/local.json` are the 2026-12-31 local runs, byte for byte (owner decision: rerun kb only). No run file held a local path, so nothing was redacted. `report.md` is `make baseline RUNS=crates/kb-baseline/baselines/2027-01-01b/runs` at `829ed36`.

### Results

| metric | local (reused) | kb, 2027-01-01 | kb, this run | threshold (kb) |
|---|---|---|---|---|
| recall | 0.889 (8/9) | 1.000 (9/9) | 1.000 (9/9) | ≥ 0.6 and ≥ local |
| precision | 0.800 (8/10) | 0.900 (9/10) | 1.000 (9/9) | ≥ 0.6 |
| case accuracy | 0.889 (16/18) | 0.944 (17/18) | 1.000 (18/18) | ≥ local |
| false positives per run | 0.111 | 0.056 | 0.000 | ≤ 1 |
| withdrawal rate | 1.000 (3/3) | 1.000 (3/3) | 1.000 (3/3) | ≥ 0.5 |
| citation resolved rate | 1.000 (86/86) | 1.000 (77/77) | 1.000 (88/88) | ≥ 0.95 |
| p95 latency | 167.9 s | 366.7 s | 136.4 s | ≤ 300 s |
| cost per run (mean, API-equivalent) | $1.07 | $1.45 | $1.10 | ≤ $2 |
| tokens, 18 runs | 21,539,000 | 34,022,329 | 22,824,594 | ≤ 40,000,000 |

Cost is the `total_cost_usd` Claude Code reports, an API-price equivalent. The runs used a subscription login, so nothing was billed per run.

Paired: the report lists two improved cases and no regression. Only `superseded-decision` is a fair comparison. `decision-recorded-later` is not: the reused local run reviewed the helper as it was before #72 and #82, while the kb run reviewed the current helper, where nothing is left to flag. Without that case (17 cases reviewed at the same code), local is 16/17 correct with recall 8/9 and precision 8/8, and kb is 17/17 with recall 9/9 and precision 9/9; `report.md` itself still counts the stale pair. The kb-to-kb gains over 2027-01-01 in precision, case accuracy and false positives also come from `decision-recorded-later` alone, which changed in #82 after that run.

### What the rerun shows

- **Evidence citations now reach the export.** 14 kb runs cite one knowledge base item each, and every citation resolves. The three labels that require a record (`api-field-removed`, `event-old-reader`, `superseded-decision`) no longer score `citation_missing_required` in kb; in local two of them still do. The four kb runs without a citation are the three add-only cases, whose exports record a `source_unavailable` gap, as in the earlier runs, where the transport script answered `kb_nothing_to_query`, and `same-name-real-caller`, where the finding rests on code alone.
- **Drafts still hold no knowledge base IDs.** The harness checked every draft with `check-draft --kb` and scored the checked file; no draft contains an evidence ID.
- **Faster and cheaper than the earlier kb runs.** p95 latency fell from 366.7 s to 136.4 s and tokens from 34.0 to 22.8 million. Several changes could explain it: the reviewer no longer tries workarounds for saving output (89 denied Bash calls in Claude Code's raw output, not published, against 138 on 2027-01-01); the harness and its shim changed in #83 and #85; `decision-recorded-later` changed in #82; and the skill moved from e622612 and the binary from 151a5b3, both to 05e64e0. This run cannot tell them apart.
- **The permission rules of #83 and #85 work with a real Claude Code.** No run failed on them; the remaining denials are the isolation rules (Git commands, `cd` outside `repo/`), as intended.

### Limits

- One run per case and setup; a single different answer moves a rate by 1/9 or 1/18.
- The local runs were not repeated: they are a day older than the kb runs, use an older skill, and for `decision-recorded-later` reviewed different code. A fresh local half would make the pairing clean; it needs owner approval.
- Small synthetic Python repositories; findings within a case are correlated. The kb setup reads prepared records from a stub, not a running knowledge base service.
- The saved knowledge base outputs (`kb-out/N.json`) are not published: they lived in each run's private session folder, which the harness deletes when the run ends. The stub served the case's own prepared evidence, so every cited `evidence_id` is checked by the scorer against the case's `external.json`, which is published.
- PASS covers review quality and budgets on these 18 cases. Access boundaries are covered only by the hard gates on synthetic audiences (`gate.unauthorized` 0) and, for denied and missing records, by the separate check below; no restricted-ticket run with a live service took place.
- `gate.denied_missing` is zero because no run here belongs to a denied and missing pair; that check runs in `cargo test` and, with `KB_SELFTEST_RCR_CHECKOUT` set, against the real test build.

## 繁體中文

2027-01-01 對 repo-context-review 試行做的第二次 kb 重跑。這次 harness 已經能存下知識庫輸出（#83），也會拿這些輸出檢查審查者的草稿（#85）。共 18 次新的 kb 執行，搭配跟 [2027-01-01](../2027-01-01/README.md) 相同的 18 次 local 結果，用 #75 的預算判定。結論：**PASS**。每一條門檻都通過，而且 kb 匯出第一次引用了知識庫證據：18 次 kb 執行裡有 14 次各引用一個項目，全部可以解析。

### 怎麼跑的

- 案例集和執行器以 `a27d3f4`（#85）為準。門檻從 #76 之後沒改過。
- repo-context-review 的 skill 和測試專用 binary 用 libterty/repo-context-review@05e64e0。binary 是從這個 commit 用 `--features test-kb-config` 重新建置的，沒有安裝。stub 跟之前一樣，提供合成證據。
- 先 `make baseline-prepare OUT=<dir>`，再 `python3 -I crates/kb-baseline/scripts/claude-review.py <dir> <runs> --reviewer rcr --rcr-skill <skill checkout> --rcr-binary <bin> --setup kb`，再把這個資料夾的 `runs/<case>/local.json` 逐一複製到 `<runs>/<case>/`，最後 `make baseline RUNS=<runs>`。準備和審查用 `a27d3f4`，評分用 `829ed36`（兩者產生的報告相同）。審查者：透過 Claude Code 2.1.329（`claude -p`）呼叫 `claude-opus-5-5`，用 owner 的訂閱登入。每個執行都只跑一次，沒有重來。
- harness 跟 2027-01-01 相比多了這些：每次成功的傳輸呼叫都會存檔；審查者用包裝腳本 `check-kb-findings` 檢查匯出（對全部存檔跑 `check-findings --kb`），用 `check-kb-draft` 檢查草稿（每個存檔各跑一次 `check-draft --kb`）。harness 自己也會再跑這兩項檢查，計分用的是檢查過的草稿檔。
- `runs/<case>/local.json` 跟 2026-12-31 的 local 結果逐位元組相同（owner 決定只重跑 kb）。run 檔裡沒有本機路徑，所以沒有遮蔽任何內容。`report.md` 是在 `829ed36` 執行 `make baseline RUNS=crates/kb-baseline/baselines/2027-01-01b/runs` 的結果。

### 結果

| 指標 | local（沿用） | kb，2027-01-01 | kb，這次 | 門檻（kb） |
|---|---|---|---|---|
| recall | 0.889（8/9） | 1.000（9/9） | 1.000（9/9） | ≥ 0.6 且 ≥ local |
| precision | 0.800（8/10） | 0.900（9/10） | 1.000（9/9） | ≥ 0.6 |
| 案例正確率 | 0.889（16/18） | 0.944（17/18） | 1.000（18/18） | ≥ local |
| 每次執行的誤報數 | 0.111 | 0.056 | 0.000 | ≤ 1 |
| 撤回率 | 1.000（3/3） | 1.000（3/3） | 1.000（3/3） | ≥ 0.5 |
| 引用可解析率 | 1.000（86/86） | 1.000（77/77） | 1.000（88/88） | ≥ 0.95 |
| p95 延遲 | 167.9 秒 | 366.7 秒 | 136.4 秒 | ≤ 300 秒 |
| 每次執行成本（平均，API 計價等值） | $1.07 | $1.45 | $1.10 | ≤ $2 |
| 18 次執行的 tokens | 21,539,000 | 34,022,329 | 22,824,594 | ≤ 40,000,000 |

成本是 Claude Code 回報的 `total_cost_usd`，照 API 價格換算的等值金額。這次用訂閱登入，不按次收費。

配對比較：報告列出兩個變好的案例，沒有變差的。能公平比較的只有 `superseded-decision`。`decision-recorded-later` 不行：沿用的 local 審的是 #72 和 #82 之前的 helper，kb 審的是現在的 helper，已經沒有可以標出來的問題。拿掉這個案例（剩下 17 個兩邊審同一份程式碼的案例），local 對 16/17、recall 8/9、precision 8/8，kb 對 17/17、recall 9/9、precision 9/9；`report.md` 本身仍然把這一對算進去。kb 跟 2027-01-01 的 kb 相比，precision、案例正確率和誤報數的進步也全都來自 `decision-recorded-later`，這個案例在那次之後被 #82 改過。

### 這次重跑看到什麼

- **證據引用終於進到匯出。** 14 次 kb 執行各引用一個知識庫項目，每一筆都能解析。三個要求引用紀錄的標籤（`api-field-removed`、`event-old-reader`、`superseded-decision`）在 kb 不再是 `citation_missing_required`；local 裡還有兩個是。沒有引用的 4 次 kb 執行，是三個只新增檔案的案例（匯出記的缺口是 `source_unavailable`，跟前幾次一樣，傳輸腳本回的是 `kb_nothing_to_query`），加上 `same-name-real-caller`，它的問題只靠程式碼就能判斷。
- **草稿裡還是沒有知識庫 ID。** harness 用 `check-draft --kb` 檢查每一份草稿，計分用的是檢查過的檔案；沒有一份草稿出現證據 ID。
- **比前兩次 kb 執行更快、更省。** p95 延遲從 366.7 秒降到 136.4 秒，tokens 從 3,400 萬降到 2,280 萬。可能的原因有好幾個：審查者不用再想辦法繞過限制去存輸出（Claude Code 的原始輸出沒有發布，裡面記錄 Claude Code 拒絕的 Bash 呼叫是 89 次，2027-01-01 是 138 次）；harness 和 shim 在 #83、#85 改過；`decision-recorded-later` 在 #82 改過；skill 從 e622612、binary 從 151a5b3，都換到 05e64e0。這次執行分不出是哪一個。
- **#83 和 #85 的權限規則在真的 Claude Code 上可以用。** 沒有執行因為這些規則失敗；剩下擋掉的都是隔離規則（Git 指令、`cd` 到 `repo/` 以外），本來就該擋。

### 限制

- 每個案例和 setup 只跑一次，答案差一個，比率就差 1/9 或 1/18。
- local 沒有重跑：比 kb 早一天、用的 skill 比較舊，`decision-recorded-later` 審的程式碼也不同。重跑一次 local，配對才會乾淨；這需要 owner 同意。
- 都是小型合成 Python repo，同一個案例裡的問題彼此相關。kb setup 讀的是 stub 提供的準備好的紀錄，不是運作中的知識庫服務。
- 存下的知識庫輸出（`kb-out/N.json`）沒有發布：它們放在每次執行的私有 session 資料夾，執行結束時 harness 會把資料夾刪掉。stub 提供的是案例自己準備好的證據，所以評分時每一個引用的 `evidence_id` 都會拿已發布的 `external.json` 來核對。
- PASS 涵蓋的是這 18 個案例的審查品質和預算。存取邊界只靠合成 audience 上的硬性關卡（`gate.unauthorized` 是 0），以及下面那項 denied 和 missing 的另外檢查；沒有對運作中的服務跑受限 ticket 的案例。
- `gate.denied_missing` 是 0，是因為這裡沒有屬於 denied 和 missing 成對資料的執行；那項檢查在 `cargo test` 裡跑，設定 `KB_SELFTEST_RCR_CHECKOUT` 時也會對真的測試版 binary 跑。
