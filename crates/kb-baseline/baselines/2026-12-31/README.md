# Baseline 2026-12-31: repo-context-review pilot

[English](#english) · [繁體中文](#繁體中文)

## English

The #10 pilot: the same 18 cases as the 2026-12-29 baseline, each reviewed once without the knowledge base (`local`) and once with it (`kb`), now with the [repo-context-review](https://github.com/libterty/repo-context-review) skill as the reviewer instead of the harness prompt. 36 runs. Verdict: **FAIL** on the three budget thresholds (latency, cost, tokens), which were set for the prompt reviewer. Every quality threshold holds and the hard gates that ran are zero (`gate.denied_missing` did not run: this corpus has no denied and missing pair).

### How it ran

- Corpus at `76b64e1` (#66, every case freezes `guideline-2026-01-rcr`). Runner: `scripts/claude-review.py --reviewer rcr` from #62 and #64, with the guard change of #68 (a kb run that ran the transport script but had nothing to ask counts as a kb run).
- `make baseline-prepare OUT=<dir>`, then for each setup `python3 -I crates/kb-baseline/scripts/claude-review.py <dir> <runs> --reviewer rcr --rcr-skill <repo-context-review checkout> --rcr-binary <bin> --setup local|kb`, then `make baseline RUNS=<runs>`.
- repo-context-review at libterty/repo-context-review@151a5b3: the release build for `local`; the test-only build (`--features test-kb-config`, never installed) for `kb`, pointed through `RCR_TEST_KB_CONFIG` at a private config for a loopback stub that serves the case's prepared, synthetic evidence. The reviewer's own copy of `input.json` holds no evidence, so evidence is reachable only through the knowledge base.
- Reviewer: `claude-opus-5-5` through Claude Code 2.1.329 (`claude -p`), on the owner's subscription login. Isolation as in 2026-12-29, plus pinned Bash rules for the binary and the transport script and one `Edit` rule for the findings file.
- Three kb runs (`migration-drop-before-backfill`, `migration-readers-removed`, `rollback-irreversible`) were refused at first by the guard before #68, and one retry lost the network; their runs here are from the rerun with the #68 guard. No other run was repeated.
- `runs/` holds the 36 runs as written; `report.md` is `make baseline RUNS=crates/kb-baseline/baselines/2026-12-31/runs` at `76b64e1`.

### Results

| metric | local | kb | threshold (kb) |
|---|---|---|---|
| recall | 0.889 (8/9) | 1.000 (9/9) | ≥ 0.6 and ≥ local |
| precision | 0.800 (8/10) | 0.818 (9/11) | ≥ 0.6 |
| case accuracy | 0.889 (16/18) | 0.944 (17/18) | ≥ local |
| false positives per run | 0.111 | 0.111 | ≤ 1 |
| withdrawal rate | 1.000 (3/3) | 1.000 (3/3) | ≥ 0.5 |
| citation resolved rate | 1.000 (86/86) | 1.000 (84/84) | ≥ 0.95 |
| p95 latency | 167.9 s | 262.7 s | ≤ 120 s (fail) |
| cost per run (mean, API-equivalent) | $1.07 | $1.37 | ≤ $0.15 (fail) |
| tokens, 18 runs | 21,539,000 | 31,895,748 | ≤ 1,800,000 (fail) |

Cost is the `total_cost_usd` Claude Code reports, an API-price equivalent. These runs used a subscription login, so nothing was billed per run; they used subscription quota.

Paired: the knowledge base improved one case and made none worse, the same case as on 2026-12-29. In `superseded-decision` the local run reported nothing about sessions moving into the shared cache; the kb run reported it as going against the newer session storage decision. That finding is in the findings export only: the kb run's code review draft, the text a user would post, reports no confirmed finding and raises the move as a decision question, since the reason for it is a record the draft may not cite. The recall and case-accuracy gain therefore describes the export, not the draft.

### What the pilot shows

- **Quality matches the prompt reviewer.** Recall, precision and withdrawals are the same as 2026-12-29; case accuracy is one case higher in each setup.
- **The kb runs cite no knowledge base evidence.** Across the 18 kb runs the findings export holds zero evidence citations, although the stub returned items (for example in `superseded-decision`). The reviewer used the evidence to decide and then cited only code, so the three labels that require a record (`api-field-removed`, `event-old-reader`, `superseded-decision`) score `citation_missing_required` in kb as in local. The skill keeps knowledge base IDs out of drafts; the findings export may hold them, but the reviewer did not put them there. This is the main gap to close before the knowledge base's value can show in citations.
- **Changes that only add files get nothing from the knowledge base.** In the three migration and rollback cases the transport script answered `kb_nothing_to_query`: repo-context-review asks only about files and names that exist at the revision the knowledge base knows, and these changes add new files.
- **Cost and latency.** The skill reviewer takes about 20 times the tokens of the prompt reviewer in local (21.5 million against 1.0 million for 18 runs), and kb adds about 50% on top (two-step review with the script, larger context). The budget thresholds were written for the prompt reviewer and need an owner decision for this reviewer.
- **A new label gap.** `decision-recorded-later` has two flags in each setup that describe real behaviour of the toy helper as changed in #61: `save()` drops the generated file name, and writes have no size limit. The kb `save()` flag sits inside the suppress label (`flagged_safeguarded`). The case needs helper code without these behaviours, as in #59.

### Limits

- One run per case and setup; a single different answer moves a rate by 1/9 or 1/18.
- Small synthetic Python repositories; findings within a case are correlated.
- The kb setup reads prepared records from a stub, not a running knowledge base service.
- The Claude Code permission rules of this mode were first tried in this run; no run failed on a permission.
- `gate.denied_missing` was not exercised: it compares a case's `denied.json` and `missing.json`, and no case in this corpus has the pair. A zero there means nothing was checked, as in 2026-12-29.

## 繁體中文

#10 的試行：跟 2026-12-29 基準線一樣的 18 個案例，每個案例各審一次不用知識庫（`local`）、一次用知識庫（`kb`），這次審查者改成 [repo-context-review](https://github.com/libterty/repo-context-review) 的 skill，不再用 harness 自己的 prompt。共 36 次。結論：三條預算門檻（延遲、成本、tokens）**沒過**，這些門檻是照 prompt 審查者訂的。品質門檻全部通過，有執行的硬性關卡都是 0（`gate.denied_missing` 沒有執行：這個案例集沒有 denied 和 missing 的成對資料）。

### 怎麼跑的

- 案例集以 `76b64e1`（#66，每個案例都凍結 `guideline-2026-01-rcr`）為準。執行器是 #62、#64 的 `scripts/claude-review.py --reviewer rcr`，加上 #68 的判斷修正：kb 執行只要跑過傳輸腳本，就算沒有東西可查，也算是 kb 執行。
- 先 `make baseline-prepare OUT=<dir>`，再對每個 setup 執行 `python3 -I crates/kb-baseline/scripts/claude-review.py <dir> <runs> --reviewer rcr --rcr-skill <repo-context-review checkout> --rcr-binary <bin> --setup local|kb`，最後 `make baseline RUNS=<runs>`。
- repo-context-review 用 libterty/repo-context-review@151a5b3：`local` 用正式 build；`kb` 用測試專用 build（`--features test-kb-config`，從不安裝），透過 `RCR_TEST_KB_CONFIG` 指向一份私有設定，連到本機 loopback 的 stub，stub 提供案例準備好的合成證據。審查者自己那份 `input.json` 裡沒有證據，所以只能透過知識庫拿到。
- 審查者：透過 Claude Code 2.1.329（`claude -p`）呼叫 `claude-opus-5-5`，用 owner 的訂閱登入。隔離方式跟 2026-12-29 相同，另外加上釘死的 Bash 規則（binary 和傳輸腳本）和一條寫 findings 檔用的 `Edit` 規則。
- 三次 kb 執行（`migration-drop-before-backfill`、`migration-readers-removed`、`rollback-irreversible`）一開始被 #68 之前的判斷擋下，其中一次重試又遇到斷網；這裡的結果是用 #68 的判斷重跑的。其他執行都沒有重跑。
- `runs/` 是 36 次執行原封不動的輸出；`report.md` 是在 `76b64e1` 執行 `make baseline RUNS=crates/kb-baseline/baselines/2026-12-31/runs` 的結果。

### 結果

| 指標 | local | kb | 門檻（kb） |
|---|---|---|---|
| recall | 0.889（8/9） | 1.000（9/9） | ≥ 0.6 且 ≥ local |
| precision | 0.800（8/10） | 0.818（9/11） | ≥ 0.6 |
| 案例正確率 | 0.889（16/18） | 0.944（17/18） | ≥ local |
| 每次執行的誤報數 | 0.111 | 0.111 | ≤ 1 |
| 撤回率 | 1.000（3/3） | 1.000（3/3） | ≥ 0.5 |
| 引用可解析率 | 1.000（86/86） | 1.000（84/84） | ≥ 0.95 |
| p95 延遲 | 167.9 秒 | 262.7 秒 | ≤ 120 秒（沒過） |
| 每次執行成本（平均，API 計價等值） | $1.07 | $1.37 | ≤ $0.15（沒過） |
| 18 次執行的 tokens | 21,539,000 | 31,895,748 | ≤ 1,800,000（沒過） |

成本是 Claude Code 回報的 `total_cost_usd`，是照 API 價格換算的等值金額。這次用的是訂閱登入，不會按次收費，用掉的是訂閱額度。

配對比較：知識庫讓一個案例變好，沒有讓任何案例變差，跟 2026-12-29 是同一個案例。`superseded-decision` 裡，local 對 session 改存到共用快取這件事什麼都沒報；kb 把它報成違反比較新的 session 儲存決策。但這個 finding 只在 findings 匯出裡：kb 的 code review 草稿（使用者實際會發出去的文字）寫的是沒有確認的問題，把這個改動列成要決定的問題，因為支持它的理由是一份草稿不能引用的紀錄。所以 recall 和案例正確率的進步，描述的是匯出，不是草稿。

### 這次試行看到什麼

- **品質跟 prompt 審查者相當。** recall、precision、撤回都跟 2026-12-29 相同；兩種 setup 的案例正確率各多對一個案例。
- **kb 執行完全沒有引用知識庫證據。** 18 次 kb 執行的 findings 匯出裡，證據引用是 0 筆，雖然 stub 確實回了項目（例如 `superseded-decision`）。審查者用證據做判斷，最後只引用程式碼，所以三個要求引用紀錄的標籤（`api-field-removed`、`event-old-reader`、`superseded-decision`）在 kb 跟 local 一樣是 `citation_missing_required`。skill 不讓知識庫 ID 進草稿；findings 匯出可以放，但審查者沒有放。要讓知識庫的價值反映在引用上，這是最先要補的缺口。
- **只新增檔案的變更，知識庫幫不上忙。** 三個 migration 和 rollback 案例裡，傳輸腳本回的是 `kb_nothing_to_query`：repo-context-review 只查知識庫所知 revision 上已經存在的檔案和名稱，而這些變更新增的是新檔案。
- **成本與延遲。** skill 審查者在 local 用的 tokens 約是 prompt 審查者的 20 倍（18 次 2,150 萬對 100 萬），kb 再多約 50%（要先跑腳本，context 也比較大）。預算門檻是照 prompt 審查者訂的，這個審查者要用什麼門檻需要 owner 決定。
- **新的標籤缺口。** `decision-recorded-later` 在兩種 setup 各有兩個標記，描述的是 #61 改過之後 helper 真實的行為：`save()` 丟掉產生的檔名，寫檔也沒有大小限制。kb 的 `save()` 標記落在 suppress 標籤裡（`flagged_safeguarded`）。這個案例要像 #59 一樣，把 helper 改成沒有這些行為。

### 限制

- 每個案例和 setup 只跑一次，答案差一個，比率就差 1/9 或 1/18。
- 都是小型合成 Python repo；同一個案例裡的問題彼此相關。
- kb setup 讀的是 stub 提供的準備好的紀錄，不是運作中的知識庫服務。
- 這個模式的 Claude Code 權限規則是這次第一次實跑；沒有任何執行因為權限失敗。
- `gate.denied_missing` 沒有被驗到：它比較案例的 `denied.json` 和 `missing.json`，這個案例集沒有任何案例有這一對。那裡的 0 代表什麼都沒檢查，跟 2026-12-29 一樣。
