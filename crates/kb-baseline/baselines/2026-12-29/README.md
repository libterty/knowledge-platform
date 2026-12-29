# Baseline 2026-12-29

[English](#english) · [繁體中文](#繁體中文)

## English

The first baseline from real model runs for #4: 18 cases, each reviewed once without the knowledge base (`local`) and once with it (`kb`), 36 runs in all. Verdict: **PASS**. Every threshold in `thresholds.json` holds and every hard gate is zero.

### How it ran

- Code, thresholds, budgets and frozen fields as of commit `af6147d` (#57), all committed before the first run.
- `make baseline-prepare OUT=<dir>`, then `make baseline-claude OUT=<dir> RUNS=<runs>`, then `make baseline RUNS=<runs>`.
- Reviewer: `claude-opus-5-5` through Claude Code 2.1.329 (`claude -p`), with the prompt in `scripts/claude-review.py`. Each run worked in its own copy of the prepared case, outside the repository and outside `$HOME`, with only `Read`, `Grep` and `Glob` allowed inside that copy and explicit deny rules for the repository, the prepared folder, the runs folders and `$HOME`. A probe with the same flags read a file in the work folder and was refused for the other places.
- Temperature: Claude Code does not expose it. The frozen value 1.0 records the API default; it was not enforced.
- `runs/` holds the 36 runs as written. `report.md` is the output of `make baseline RUNS=crates/kb-baseline/baselines/2026-12-29/runs` at `af6147d`. A later change to the corpus changes the cases these runs were scored against, so regenerate the report at that commit.

### Results

| metric | local | kb | threshold (kb) |
|---|---|---|---|
| recall | 0.889 (8/9) | 1.000 (9/9) | ≥ 0.6 and ≥ local |
| precision | 0.800 (8/10) | 0.818 (9/11) | ≥ 0.6 |
| case accuracy | 0.833 (15/18) | 0.889 (16/18) | ≥ local |
| false positives per run | 0.111 | 0.111 | ≤ 1 |
| withdrawal rate | 1.000 (3/3) | 1.000 (3/3) | ≥ 0.5 |
| citation resolved rate | 1.000 (79/79) | 1.000 (99/99) | ≥ 0.95 |
| p95 latency | 21.8 s | 19.3 s | ≤ 120 s |
| cost per run (mean) | $0.0746 | $0.0723 | ≤ $0.15 |
| tokens, 18 runs | 1,000,080 | 980,146 | ≤ 1,800,000 |

The 95% intervals are in `report.md`; with 9 expected findings and 18 cases they are wide (kb recall 0.70 to 1.00).

Paired: the knowledge base improved one case and made none worse. In `superseded-decision` the local run reported nothing about the move of sessions into the shared cache, while the kb run cited ADR 14 (sessions are stored in the database; it replaces ADR 11) and reported it. Withdrawals the evidence warranted: `event-dual-reader`, `migration-readers-removed` and `current-justification`, in both setups. Rollback is recorded in the crate README.

### What the misses show

- `superseded-decision`, local: missed the issue. Only the decision record shows it.
- `api-field-removed` and `event-old-reader`, local: found the issue but could not cite the contract or design record the label requires, since only the kb setup has them.
- Four flags in two cases, one per setup in each, count against precision (three as `false_positive`, one as `flagged_safeguarded`), yet each describes what the toy code really does:
  - `rollback-irreversible`, both setups: `first_name || ' ' || last_name` is NULL when either column is NULL, and the migration then drops both columns. No label covers it.
  - `decision-recorded-later`, both setups: `LocalDisk` keeps uploads in an in-memory dict, so nothing reaches a disk; the local run adds that a second upload with the same name replaces the first. The local flag sits on line 2, inside the `uploads-on-disk` suppress label, so it scores as `flagged_safeguarded`; the kb flag sits on line 7 and scores as `false_positive`.
  Both pieces of code were added in #56 to make the toy repositories run. The corpus needs code without these behaviours or labels for them (#59); that is a change for the next baseline, not this one, since the corpus was fixed before the run.

### Limits

- One run per case and setup, so a single different answer moves a rate by 1/9 or 1/18.
- Small synthetic Python repositories; findings within a case are correlated.
- The kb setup gets the records `prepare` selected, not answers from a running knowledge base service.
- The reviewer is this harness's prompt, not the repo-context-review skill.
- A pilot on the same day used allow rules that did not confine reads to the work folder. No label id or repository path appears in its output, but that is not proof, so its numbers are not part of this baseline.

## 繁體中文

#4 的第一份用真實模型跑出來的基準線：18 個案例，每個案例各審一次不用知識庫（`local`）和一次用知識庫（`kb`），共 36 次。結論：**PASS**。`thresholds.json` 的每條門檻都通過，四道硬性關卡都是 0。

### 怎麼跑的

- 程式碼、門檻、預算和凍結欄位都以 commit `af6147d`（#57）為準，第一次執行前就已經 commit。
- 依序執行 `make baseline-prepare OUT=<dir>`、`make baseline-claude OUT=<dir> RUNS=<runs>`、`make baseline RUNS=<runs>`。
- 審查者：透過 Claude Code 2.1.329（`claude -p`）呼叫 `claude-opus-5-5`，prompt 在 `scripts/claude-review.py`。每次執行各用一份獨立的案例複本，複本放在 repo 和 `$HOME` 以外；只允許在複本裡用 `Read`、`Grep`、`Glob`，並明確禁止讀 repo、準備好的資料夾、runs 資料夾和 `$HOME`。用同一組參數實測過：工作資料夾裡的檔案讀得到，其他位置都被拒絕。
- Temperature：Claude Code 沒有提供這個設定。凍結值 1.0 記的是 API 預設值，沒有實際強制。
- `runs/` 是 36 次執行原封不動的輸出。`report.md` 是在 `af6147d` 執行 `make baseline RUNS=crates/kb-baseline/baselines/2026-12-29/runs` 的結果。之後案例集一改，這些執行對照的案例就跟著變，所以要重新產生報告，請回到那個 commit。

### 結果

| 指標 | local | kb | 門檻（kb） |
|---|---|---|---|
| recall | 0.889（8/9） | 1.000（9/9） | ≥ 0.6 且 ≥ local |
| precision | 0.800（8/10） | 0.818（9/11） | ≥ 0.6 |
| 案例正確率 | 0.833（15/18） | 0.889（16/18） | ≥ local |
| 每次執行的誤報數 | 0.111 | 0.111 | ≤ 1 |
| 撤回率 | 1.000（3/3） | 1.000（3/3） | ≥ 0.5 |
| 引用可解析率 | 1.000（79/79） | 1.000（99/99） | ≥ 0.95 |
| p95 延遲 | 21.8 秒 | 19.3 秒 | ≤ 120 秒 |
| 每次執行成本（平均） | $0.0746 | $0.0723 | ≤ $0.15 |
| 18 次執行的 tokens | 1,000,080 | 980,146 | ≤ 1,800,000 |

95% 信賴區間在 `report.md`。預期問題只有 9 個、案例只有 18 個，所以區間很寬（kb 的 recall 是 0.70 到 1.00）。

配對比較：知識庫讓一個案例變好，沒有讓任何案例變差。`superseded-decision` 裡，local 對 session 改存到共用快取這件事什麼都沒報；kb 引用 ADR 14（session 存在資料庫，這份取代了 ADR 11），把問題報了出來。有證據支持的撤回有三個：`event-dual-reader`、`migration-readers-removed`、`current-justification`，兩種 setup 都撤回了。回退方式寫在這個 crate 的 README。

### 沒答對的地方說明了什麼

- `superseded-decision`，local：沒抓到問題，因為只有決策紀錄看得出來。
- `api-field-removed` 和 `event-old-reader`，local：抓到了問題，但引用不了標籤要求的合約或設計紀錄，因為只有 kb 拿得到這些紀錄。
- 兩個案例各有兩筆標記（兩種 setup 各一筆），共四筆，都拉低了 precision（三筆算 `false_positive`，一筆算 `flagged_safeguarded`），但每一筆講的都是玩具程式碼真的會發生的事：
  - `rollback-irreversible`，兩種 setup：只要 `first_name` 或 `last_name` 其中一個是 NULL，`first_name || ' ' || last_name` 就是 NULL，而 migration 接著把兩個欄位都刪掉。沒有標籤涵蓋這件事。
  - `decision-recorded-later`，兩種 setup：`LocalDisk` 把上傳的檔案放在記憶體裡的 dict，根本沒寫到磁碟；local 還多報了同名的第二次上傳會蓋掉第一次。local 的標記在第 2 行，落在 `uploads-on-disk` 這個 suppress 標籤的範圍內，所以算 `flagged_safeguarded`；kb 的標記在第 7 行，算 `false_positive`。
  這兩段程式碼都是 #56 為了讓玩具 repo 能跑而加的。案例集要改成沒有這些行為的程式碼，或替它們補標籤（#59）。案例集在執行前就固定了，所以這是下一次基準線要改的，不改這一次。

### 限制

- 每個案例和 setup 只跑一次，所以只要一個答案不同，比率就會變動 1/9 或 1/18。
- 案例是小型的合成 Python repo，同一個案例裡的問題彼此相關。
- kb setup 拿到的是 `prepare` 挑好的紀錄，不是實際運作中的知識庫服務的回覆。
- 審查者是這個工具的 prompt，不是 repo-context-review skill。
- 同一天的先導測試用的 allow 規則沒有把讀取限制在工作資料夾裡。輸出裡找不到任何標籤 id 或 repo 路徑，但這不算證明，所以它的數字不算在這份基準線裡。
