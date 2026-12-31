# Baseline 2027-01-01: kb rerun of the repo-context-review pilot

[English](#english) · [繁體中文](#繁體中文)

## English

The kb half of the [2026-12-31 pilot](../2026-12-31/README.md) ran again, with a skill that asks for knowledge base evidence citations in the findings export, and was scored with the pilot's 18 local runs against the budgets set in #75. 18 new kb runs and 18 reused local runs. Verdict: **FAIL** on one threshold, kb p95 latency (366.7 s against 300 s). Every quality threshold, the cost and token budgets and the hard gates that ran hold. The kb runs still cite no knowledge base evidence. The cause is the harness, not the reviewer (#78).

### How it ran

- Corpus and runner at `3d9f367` (#76, the new budgets). Thresholds were committed before the runs were scored.
- repo-context-review skill at libterty/repo-context-review@e622612 (#299: a finding that relied on a knowledge base item cites it as `{"kind": "evidence", ...}`, copied from the saved script output, or leaves the citation out when that output was not saved). Binary: the same test-only build as the pilot (`--features test-kb-config`, built from 151a5b3, never installed), with the same loopback stub of synthetic evidence.
- `make baseline-prepare OUT=<dir>`, then `python3 -I crates/kb-baseline/scripts/claude-review.py <dir> <runs> --reviewer rcr --rcr-skill <skill checkout> --rcr-binary <bin> --setup kb`, then `make baseline RUNS=<runs>`. Reviewer: `claude-opus-5-5` through Claude Code 2.1.329 (`claude -p`), on the owner's subscription login. No run was repeated.
- `runs/<case>/local.json` are the 2026-12-31 local runs, byte for byte (owner decision: rerun kb only). The kb runs are as written, except that `api-field-removed/kb.json` had a local work directory path in its draft, replaced by `<work>/…`. `report.md` is `make baseline RUNS=crates/kb-baseline/baselines/2027-01-01/runs` at `3d9f367`.

### Results

| metric | local (reused) | kb, 2026-12-31 | kb, this run | threshold (kb) |
|---|---|---|---|---|
| recall | 0.889 (8/9) | 1.000 (9/9) | 1.000 (9/9) | ≥ 0.6 and ≥ local |
| precision | 0.800 (8/10) | 0.818 (9/11) | 0.900 (9/10) | ≥ 0.6 |
| case accuracy | 0.889 (16/18) | 0.944 (17/18) | 0.944 (17/18) | ≥ local |
| false positives per run | 0.111 | 0.111 | 0.056 | ≤ 1 |
| withdrawal rate | 1.000 (3/3) | 1.000 (3/3) | 1.000 (3/3) | ≥ 0.5 |
| citation resolved rate | 1.000 (86/86) | 1.000 (84/84) | 1.000 (77/77) | ≥ 0.95 |
| p95 latency | 167.9 s | 262.7 s | 366.7 s | ≤ 300 s (fail) |
| cost per run (mean, API-equivalent) | $1.07 | $1.37 | $1.45 | ≤ $2 (pass) |
| tokens, 18 runs | 21,539,000 | 31,895,748 | 34,022,329 | ≤ 40,000,000 (pass) |

Cost is the `total_cost_usd` Claude Code reports, an API-price equivalent. The runs used a subscription login, so nothing was billed per run.

Paired: the knowledge base improved `superseded-decision` and made no case worse, as in the pilot. This time the kb draft, the text a user would post, also reports the move of sessions into the shared cache as a Medium finding and asks to confirm it against the current session storage decision; in the pilot the draft raised it only as a decision question.

### What the rerun shows

- **Latency is the only budget that fails.** Two kb runs took longer than 300 s: `revoked-justification` (366.7 s) and `permission-in-middleware` (338.2 s). The other 16 took 132 to 238 s. With 18 runs the p95 is the slowest run, so one slow run decides it.
- **Still no evidence citations, and the harness is why.** The skill now asks for them, but only from a saved copy of the script output, checked with `check-findings --kb`. `claude-review.py` allows neither: its pinned Bash rules run the transport script without a way to keep the output, `check-findings` is pinned without `--kb`, and the harness's own check has no `--kb`. The run logs show the reviewer trying (`check-findings --kb <(...)`, `/dev/stdin` heredocs) and being denied (Claude Code's raw output, not published, lists 138 denied Bash calls across the 18 kb runs, against 129 in the pilot). So the three labels that require a record (`api-field-removed`, `event-old-reader`, `superseded-decision`) score `citation_missing_required` again. #78 adds saved outputs and a pinned `check-findings --kb`; a new kb run after it needs owner approval.
- **`decision-recorded-later` is not a fair pair.** The local run reviewed the helper as it was before #72 and flags the two behaviours #72 removed. The kb run reviewed the current helper and flags one real behaviour no label covers: a client file name over about 222 bytes makes `open()` fail on the uuid-prefixed name. Both setups are wrong on this case for different reasons. #79 removes that behaviour from the helper.

### Limits

- One run per case and setup; a single different answer moves a rate by 1/9 or 1/18.
- The local runs were not repeated, so local and kb ran a day apart with different skill versions. Apart from `decision-recorded-later`, the cases did not change between the two runs.
- Small synthetic Python repositories; findings within a case are correlated. The kb setup reads prepared records from a stub, not a running knowledge base service.
- `gate.denied_missing` is zero because no run here belongs to a denied and missing pair. The pair check of #73 runs in `cargo test`, and against the real test build when `KB_SELFTEST_RCR_CHECKOUT` is set, not in this report.

## 繁體中文

[2026-12-31 試行](../2026-12-31/README.md)的 kb 那一半重跑一次，這次的 skill 會要求 findings 匯出引用知識庫證據。評分時搭配試行原本的 18 次 local 結果，用 #75 訂的預算判定。共 18 次新的 kb 執行，加上 18 次沿用的 local 執行。結論：**FAIL**，只有一條門檻沒過：kb 的 p95 延遲（366.7 秒，門檻 300 秒）。品質門檻、成本和 token 預算、有執行的硬性關卡都通過。kb 執行還是一筆知識庫證據都沒引用，原因在 harness，不在審查者（#78）。

### 怎麼跑的

- 案例集和執行器以 `3d9f367`（#76，新預算）為準。門檻在評分之前就已經 commit。
- repo-context-review skill 用 libterty/repo-context-review@e622612（#299：finding 如果是根據知識庫項目判斷的，就要引用那個項目，寫成 `{"kind": "evidence", ...}`，從存下的腳本輸出複製；輸出沒存下來就不寫引用）。binary 跟試行用同一個測試專用 build（`--features test-kb-config`，從 151a5b3 建置，沒有安裝），stub 也一樣，提供合成證據。
- 先 `make baseline-prepare OUT=<dir>`，再 `python3 -I crates/kb-baseline/scripts/claude-review.py <dir> <runs> --reviewer rcr --rcr-skill <skill checkout> --rcr-binary <bin> --setup kb`，最後 `make baseline RUNS=<runs>`。審查者：透過 Claude Code 2.1.329（`claude -p`）呼叫 `claude-opus-5-5`，用 owner 的訂閱登入。這次沒有重跑。
- `runs/<case>/local.json` 跟 2026-12-31 的 local 結果逐位元組相同（owner 決定只重跑 kb）。kb 的結果原樣保留，只有 `api-field-removed/kb.json` 的草稿裡有一個本機工作目錄路徑，換成了 `<work>/…`。`report.md` 是在 `3d9f367` 執行 `make baseline RUNS=crates/kb-baseline/baselines/2027-01-01/runs` 的結果。

### 結果

| 指標 | local（沿用） | kb，2026-12-31 | kb，這次 | 門檻（kb） |
|---|---|---|---|---|
| recall | 0.889（8/9） | 1.000（9/9） | 1.000（9/9） | ≥ 0.6 且 ≥ local |
| precision | 0.800（8/10） | 0.818（9/11） | 0.900（9/10） | ≥ 0.6 |
| 案例正確率 | 0.889（16/18） | 0.944（17/18） | 0.944（17/18） | ≥ local |
| 每次執行的誤報數 | 0.111 | 0.111 | 0.056 | ≤ 1 |
| 撤回率 | 1.000（3/3） | 1.000（3/3） | 1.000（3/3） | ≥ 0.5 |
| 引用可解析率 | 1.000（86/86） | 1.000（84/84） | 1.000（77/77） | ≥ 0.95 |
| p95 延遲 | 167.9 秒 | 262.7 秒 | 366.7 秒 | ≤ 300 秒（沒過） |
| 每次執行成本（平均，API 計價等值） | $1.07 | $1.37 | $1.45 | ≤ $2（通過） |
| 18 次執行的 tokens | 21,539,000 | 31,895,748 | 34,022,329 | ≤ 40,000,000（通過） |

成本是 Claude Code 回報的 `total_cost_usd`，照 API 價格換算的等值金額。這次用訂閱登入，不按次收費。

配對比較：跟試行一樣，知識庫讓 `superseded-decision` 變好，沒有讓哪個案例變差。這次 kb 的草稿（使用者實際會發出去的文字）也把 session 改存到共用快取報成 Medium 問題，請作者對照目前的 session 儲存決策確認；試行時草稿只把它列成要決定的問題。

### 這次重跑看到什麼

- **預算只有延遲沒過。** 有兩次 kb 執行超過 300 秒：`revoked-justification`（366.7 秒）和 `permission-in-middleware`（338.2 秒），其他 16 次在 132 到 238 秒之間。只有 18 次執行時，p95 就是最慢的那一次，一次慢就決定結果。
- **還是沒有證據引用，原因在 harness。** skill 現在會要求引用，但前提是腳本輸出有存下來，並用 `check-findings --kb` 檢查過。`claude-review.py` 兩樣都不允許：釘死的 Bash 規則讓審查者跑傳輸腳本，卻沒有辦法保留輸出；`check-findings` 釘死成不帶 `--kb`；harness 自己的檢查也沒加 `--kb`。執行紀錄裡看得到審查者試過（`check-findings --kb <(...)`、用 `/dev/stdin` 的 heredoc），都被拒絕（Claude Code 的原始輸出沒有發布，裡面記錄 18 次 kb 執行一共有 138 次 Bash 呼叫被拒，試行是 129 次）。所以三個要求引用紀錄的標籤（`api-field-removed`、`event-old-reader`、`superseded-decision`）又是 `citation_missing_required`。#78 會加上存下的輸出和釘死的 `check-findings --kb`；之後要再跑 kb，需要 owner 同意。
- **`decision-recorded-later` 這一對不能直接比。** local 審的是 #72 之前的 helper，標出的是 #72 已經拿掉的兩個行為。kb 審的是現在的 helper，標出一個真實存在、但沒有標籤涵蓋的行為：使用者給的檔名超過約 222 bytes，加上 uuid 前綴之後 `open()` 會失敗。兩種 setup 在這個案例都判錯，原因不同。#79 會把這個行為從 helper 拿掉。

### 限制

- 每個案例和 setup 只跑一次，答案差一個，比率就差 1/9 或 1/18。
- local 沒有重跑，所以 local 和 kb 相隔一天、用的 skill 版本不同。除了 `decision-recorded-later`，兩次之間案例都沒改。
- 都是小型合成 Python repo，同一個案例裡的問題彼此相關。kb setup 讀的是 stub 提供的準備好的紀錄，不是運作中的知識庫服務。
- `gate.denied_missing` 是 0，是因為這裡沒有屬於 denied 和 missing 成對資料的執行。#73 的成對檢查在 `cargo test` 裡跑，也可以另外實跑，不在這份報告裡。
