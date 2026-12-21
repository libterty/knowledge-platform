# GitHub ingestion · 初建與同步

[Design index · 設計索引](README.md) · [Roadmap · 計畫總覽](https://github.com/libterty/knowledge-platform/issues/1)

## Inventory

**組織盤點** · [#5](https://github.com/libterty/knowledge-platform/issues/5) · P1

Page through the [GitHub App installation inventory](https://docs.github.com/en/rest/apps/installations#list-repositories-accessible-to-the-app-installation) in metadata-only mode. Upsert by stable ID. Show the authorized subset and estimates for history depth, excluded paths and bytes. The owner approves the customer boundary, region, retention, cost cap and source list. Leave forks, archives and newly discovered repos pending. A rename updates display fields. A transfer suspends the binding and requires fresh approval.

先用 GitHub App 分頁盤點授權範圍，只讀取中繼資料。依固定 ID 更新清單，列出歷史深度、排除路徑與預估用量。負責人逐一核准客戶歸屬、區域、保存期限、預算和來源。新發現的 repo、fork 和封存庫預設不匯入。更名只更新顯示資訊，跨組織轉移則先停用再重新核准。

```mermaid
flowchart TD
    P[Pending] -->|Approved| B[Backfill]
    B --> C[Catch up]
    C -->|Reconciled| R[Ready]
    C -->|Gap| H[Reconcile]
    H --> C
    R -->|Access lost| S[Suspended]
    S -->|Approved again| B
    S -->|Offboard| X[Purge]
```

Suspension can interrupt any active state. Give each repository a work queue and bounded concurrency. Resume failed pages from the last checkpoint. Test a stalled monorepo beside a small repository that must reach Ready independently.

初建中也能撤權。各 repo 分開排程並限制並行數，失敗後從最後成功的分頁續跑。用一個中途停滯的大型 repo 驗證小型 repo 仍可獨立完成。

## Synchronization

**同步與對帳** · [#6](https://github.com/libterty/knowledge-platform/issues/6) · P1

1. Verify notifications and durably enqueue the minimum allowed event before acknowledging. Capture a watermark **before** paging through history. Without a reliable cursor, overlap time windows and deduplicate by object and revision.
2. Backfill a staging generation. Replay later events per binding. Key operations by binding, object, revision and operation. Refetch the authoritative object if revisions cannot be ordered.
3. Commit the revision, derived-work outbox and checkpoint together. Retrying a page after a crash must produce the same state. A checkpoint records ingestion progress only.
4. Reconcile inventory, permissions and missing events on a schedule. Validate derived indexes against the same generation, then atomically publish its manifest. A query pins one manifest throughout.
5. Prioritize revocations. Fence the old generation immediately and retain a minimal deletion marker. Only a verified new grant and a fresh read can restore access.

先驗證通知，必要事件寫入持久佇列後才確認收件。初建前記下起點，分頁回填後重播期間的異動。若來源沒有可靠游標，使用重疊時間窗和版本去重。無法判斷先後順序時，回查來源的最新狀態。

每個綁定獨立更新。來源版本、待處理工作與進度在同一筆交易提交。同步進度不代表可查詢，必須等權限、物件清單和衍生索引都核對完成，才能一次切換快照。查詢全程使用同一份快照。撤權優先阻擋舊版，保留最少刪除標記。重新授權後仍須重新讀取，舊事件不能讓資料復活。

[Failed GitHub deliveries](https://docs.github.com/en/webhooks/using-webhooks/handling-failed-webhook-deliveries) require active repair. Simulate a missed push, duplicate delivery and a worker crash. Compare the final manifest with a clean build. Mark unrecoverable intervals as gaps.

定期比對 GitHub 的實際狀態，主動補查漏送事件。模擬漏送、重送與程序中斷，結果應與重新初建一致。無法補回的區間要明列缺口。

## Code graph

**程式關係圖** · [#7](https://github.com/libterty/knowledge-platform/issues/7) · P1

Pin a commit. Cache parsed files by scope, blob, language, parser version and build configuration. Each edge records the two symbols, relationship, path, lines, revision and resolution method. Classify links as resolved, inferred or unknown. Text matches are candidates. Start with Python syntax and textual references without executing project code.

固定 commit，依資料範圍、檔案內容、語言、解析器版本與建置設定快取。每條關係記錄兩端符號、類型、路徑、行號、版本和判斷方式。先支援 Python 語法與文字線索，區分已解析、推測和未知的關係。不得執行待審程式。

For a diff, remove obsolete edges, parse changed paths and revisit reverse references to changed exports. Rebuild the affected module or repository after ambiguous renames, configuration changes or missing history. PR overlays are private to the repo, base, head and PR. Discard on close. Only an authorized branch update can advance the published graph.

修改後移除舊關係，重算變更檔與引用受影響介面的使用端。更名不明、設定異動或歷史不足時，改為重建模組或整個 repo。PR 暫存索引依 repo、base、head 和 PR 隔離，關閉就清除。正式關係圖只隨核准的分支更新。

## Decisions

**決策與事件** · [#8](https://github.com/libterty/knowledge-platform/issues/8) · P1

Build module summaries from code, tests, decisions, issues, merges and reverts. Record separate claims for observed behavior, approved intent and unresolved hypotheses. Link a claim to the exact evidence versions and superseding decision. Use both validity time and recording time. Rebuild only dependent sections after a change.

從程式、測試、架構紀錄、工單、合併與回退建立模組導覽。把實際行為、已核准的設計意圖及待確認的推論分開保存。記錄依據版本、取代關係、生效時間與取得時間。來源變動只重建受影響的段落。

A decision authorizes a new field, but the migration is reverted. Keep the decision and show the old field as the observed behavior at the reverted revision. Without a linked explanation, leave the reason unknown.

例如規格已核准新欄位，但程式碼後來回退。查詢回退後的版本時，保留規格並指出程式仍使用舊欄位。沒有紀錄就不推測回退原因。
