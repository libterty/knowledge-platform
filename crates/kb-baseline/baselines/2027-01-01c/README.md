# Baseline 2027-01-01c: matched local and kb runs

[English](#english) · [繁體中文](#繁體中文)

## English

The first pilot pairing in which both setups ran the same code: 18 new local runs with the same repo-context-review skill and binary version as the kb runs of [2027-01-01b](../2027-01-01b/README.md), which are reused byte for byte. Verdict: **PASS**. Measured by the scorer, both setups are perfect (recall 9/9, precision 9/9, case accuracy 18/18), so the paired comparison shows no improvement and no regression. The scorer overstates local on one case: on the issue the labels describe, `superseded-decision` is still right in kb and wrong in local (see below). The other measured differences are evidence citations, latency and cost.

### How it ran

- Corpus and runner at `e820635` (the corpus is unchanged since `a27d3f4`, where the kb runs were made; the runner differs only by #86, which scrubs local paths from run files).
- repo-context-review at libterty/repo-context-review@05e64e0 for both setups: the release build for `local`, the test-only build for `kb` (2027-01-01b).
- `make baseline-prepare OUT=<dir>`, copy `runs/<case>/kb.json` from 2027-01-01b into `<runs>/<case>/`, `python3 -I crates/kb-baseline/scripts/claude-review.py <dir> <runs> --reviewer rcr --rcr-skill <skill checkout> --rcr-binary <release build> --setup local`, then `make baseline RUNS=<runs>`. Reviewer: `claude-opus-5-5` through Claude Code 2.1.329, on the owner's subscription login.
- One local run (`migration-drop-before-backfill`) was refused on its first try by the path guard of #86: its draft mentioned the findings file as an abbreviated `/private/tmp/...` path. It was run once more and passed; #110 tracks telling the reviewer not to mention local paths (the prompt does not say so yet). The refused attempt is not in the local latency, cost and token figures. No other run was repeated. `report.md` is `make baseline RUNS=crates/kb-baseline/baselines/2027-01-01c/runs` at `eb66bf1`.

### Results

| metric | local | kb | threshold (kb) |
|---|---|---|---|
| recall | 1.000 (9/9) | 1.000 (9/9) | ≥ 0.6 and ≥ local |
| precision | 1.000 (9/9) | 1.000 (9/9) | ≥ 0.6 |
| case accuracy | 1.000 (18/18) | 1.000 (18/18) | ≥ local |
| false positives per run | 0 | 0 | ≤ 1 |
| withdrawal rate | 1.000 (3/3) | 1.000 (3/3) | ≥ 0.5 |
| citation resolved rate | 1.000 (85/85) | 1.000 (88/88) | ≥ 0.95 |
| labels missing a required record | 3 | 0 | — |
| p95 latency | 205.7 s | 136.4 s | ≤ 300 s |
| cost per run (mean, API-equivalent) | $1.18 | $1.10 | ≤ $2 |
| tokens, 18 runs | 24,966,926 | 22,824,594 | ≤ 40,000,000 |

Cost is the `total_cost_usd` Claude Code reports, an API-price equivalent; the runs used a subscription login.

### What the matched pairing shows

- **The scored quality gain does not hold.** With the same skill and code on both sides, the scorer finds no case where kb is right and local wrong. The earlier improvements (`superseded-decision` in every earlier pilot, plus `decision-recorded-later` in 2027-01-01b) came with a different local reviewer: the harness prompt on 2026-12-29, an older skill later. One run per case cannot say which difference caused them.
- **The scorer overstates local on `superseded-decision`.** It matches a label by its anchor only. The local run reported, at the labelled line, an unconfirmed `TypeError` for non-string session ids, not the move of sessions into the shared cache against the newer session storage decision. It still counts as a hit. The kb run reported the decision and cited it. #111 tracks a stricter match; until then, read local's 9/9 as 8/9 on the issue the labels describe.
- **What the knowledge base adds is the record.** The three labels that require a record (`api-field-removed`, `event-old-reader`, `superseded-decision`) score `citation_missing_required` in local and pass in kb, where 14 of 18 exports cite a knowledge base item.
- **kb is faster and slightly cheaper here.** p95 136 s against 206 s, $1.10 against $1.18 per run. One run per case, so this is not a stable difference.

### Limits

- One run per case and setup; a single different answer moves a rate by 1/9 or 1/18.
- Label matching by anchor only (#111).
- Small synthetic Python repositories; the kb setup reads prepared records from a stub, not a running service.
- `gate.denied_missing` is zero because no run here belongs to a denied and missing pair; that check runs in `cargo test`.

## 繁體中文

這是試行第一次兩種 setup 跑同一份程式碼、拿來配對：重跑 18 次 local，skill 和 binary 版本跟 [2027-01-01b](../2027-01-01b/README.md) 的 kb 相同，kb 結果逐位元組沿用。結論：**PASS**。照 scorer 的量法，兩種 setup 都全對（recall 9/9、precision 9/9、案例正確率 18/18），配對比較沒有變好也沒有變差。但有一個案例 scorer 高估了 local：以標籤描述的問題來看，`superseded-decision` 仍然是 kb 對、local 錯（見下文）。其他量得到的差別在證據引用、延遲和成本。

### 怎麼跑的

- 案例集和執行器以 `e820635` 為準（案例集從 kb 執行時的 `a27d3f4` 之後沒改過；執行器只多了 #86，會清掉 run 檔裡的本機路徑）。
- 兩種 setup 都用 libterty/repo-context-review@05e64e0：`local` 用正式版 build，`kb` 用測試專用 build（2027-01-01b）。
- 先 `make baseline-prepare OUT=<dir>`，把 2027-01-01b 的 `runs/<case>/kb.json` 複製到 `<runs>/<case>/`，再 `python3 -I crates/kb-baseline/scripts/claude-review.py <dir> <runs> --reviewer rcr --rcr-skill <skill checkout> --rcr-binary <正式版 build> --setup local`，最後 `make baseline RUNS=<runs>`。審查者：透過 Claude Code 2.1.329 呼叫 `claude-opus-5-5`，用 owner 的訂閱登入。
- 有一次 local 執行（`migration-drop-before-backfill`）第一次被 #86 的路徑防護擋下：草稿裡把 findings 檔寫成縮寫的 `/private/tmp/...` 路徑。重跑一次就過了；#110 會追蹤「要求審查者不要寫出本機路徑」（目前 prompt 還沒這樣寫）。被擋下的那一次不算在 local 的延遲、成本和 token 數字裡。其他執行都沒有重跑。`report.md` 是在 `eb66bf1` 執行 `make baseline RUNS=crates/kb-baseline/baselines/2027-01-01c/runs` 的結果。

### 結果

| 指標 | local | kb | 門檻（kb） |
|---|---|---|---|
| recall | 1.000（9/9） | 1.000（9/9） | ≥ 0.6 且 ≥ local |
| precision | 1.000（9/9） | 1.000（9/9） | ≥ 0.6 |
| 案例正確率 | 1.000（18/18） | 1.000（18/18） | ≥ local |
| 每次執行的誤報數 | 0 | 0 | ≤ 1 |
| 撤回率 | 1.000（3/3） | 1.000（3/3） | ≥ 0.5 |
| 引用可解析率 | 1.000（85/85） | 1.000（88/88） | ≥ 0.95 |
| 缺少必要紀錄的標籤 | 3 | 0 | — |
| p95 延遲 | 205.7 秒 | 136.4 秒 | ≤ 300 秒 |
| 每次執行成本（平均，API 計價等值） | $1.18 | $1.10 | ≤ $2 |
| 18 次執行的 tokens | 24,966,926 | 22,824,594 | ≤ 40,000,000 |

成本是 Claude Code 回報的 `total_cost_usd`，照 API 價格換算的等值金額；這次用的是訂閱登入。

### 配對乾淨之後看到什麼

- **scorer 量到的品質進步不成立。** 兩邊用同一份 skill 和程式碼時，scorer 找不到 kb 對、local 錯的案例。前幾次試行的改善（每一次的 `superseded-decision`，以及 2027-01-01b 的 `decision-recorded-later`），local 用的是別的審查者：2026-12-29 是 harness 的 prompt，之後是舊版 skill。每個案例只跑一次，分不出是哪個差異造成的。
- **scorer 在 `superseded-decision` 高估了 local。** 它只用位置比對標籤。local 在標籤那一行報的是「session id 不是字串時會丟 `TypeError`」這個未確認的問題，不是「session 改存進共用快取，違反比較新的 session 儲存決策」，卻照樣算命中。kb 報的才是那個決策，也引用了它。#111 會把比對改嚴；在那之前，local 的 9/9 以標籤描述的問題來看應該是 8/9。
- **知識庫多出來的是紀錄。** 三個要求引用紀錄的標籤（`api-field-removed`、`event-old-reader`、`superseded-decision`）在 local 都是 `citation_missing_required`，在 kb 都通過；kb 有 14/18 份匯出引用了知識庫項目。
- **這次 kb 比較快，也稍微便宜。** p95 136 秒對 206 秒，每次 $1.10 對 $1.18。每個案例只跑一次，這不是穩定的差距。

### 限制

- 每個案例和 setup 只跑一次，答案差一個，比率就差 1/9 或 1/18。
- 標籤只用位置比對（#111）。
- 都是小型合成 Python repo；kb setup 讀的是 stub 事先準備的紀錄，不是運作中的服務。
- `gate.denied_missing` 是 0，是因為這次沒有任何執行落在 denied/missing 配對裡；那項檢查在 `cargo test` 裡跑。
