# External sources · 外部資料整合

[Design index · 設計索引](README.md) · [Roadmap · 計畫總覽](https://github.com/libterty/knowledge-platform/issues/1)

## Bindings

**來源綁定** · [#11](https://github.com/libterty/knowledge-platform/issues/11) · P2

A binding grants a connector a narrow read scope. It does not grant readers access. Start with one ticket system and one specification. Each connector declares its support for backfill, revisions, deletion, permission checks and reconciliation. Reuse the [synchronization protocol](02-github.md#synchronization).

每份綁定只授予介接程式必要的讀取權。讀者權限另行判定。試點先選一套工單系統和一份規格。介接程式須宣告可回補的範圍、版本、刪除通知、權限查核與對帳能力，沿用共用同步流程。

```json
{
  "binding": "tracker-east",
  "scope": ["tenant-a", "org-a", "git-a", "repo-17"],
  "source": {"instance": "east", "project": "12", "component": "orders"},
  "paths": ["services/orders/"],
  "owner": "orders-maintainers",
  "purposes": ["review"],
  "retention_days": 30,
  "raw_storage": false,
  "external_model": false
}
```

This is a synthetic configuration. Resolve an explicit repo ID, verified PR link or approved component map. Quarantine ambiguous matches. A keyword only suggests candidates. A reviewer may split a record across approved scopes with independent grants. Keep revision-specific citations for each decision. Preserve disagreement until the owner resolves it.

以上是合成設定。優先採用明確 repo ID、已驗證的 PR 連結或核准的元件對照。關鍵字只供提名，歸屬不明先隔離。若同一份文件涉及多個 repo，由負責人拆分並逐一授權。每項結論引用確切版本，來源有歧異時保留雙方說法，等負責人裁決。

## Jira

**需求與驗收** · [#12](https://github.com/libterty/knowledge-platform/issues/12) · P2

Use [Jira Cloud search](https://developer.atlassian.com/cloud/jira/platform/rest/v3/api-group-issue-search/) within the approved site, project and component. Map the acceptance field by ID. Persist site and immutable issue ID across key changes. Re-read after notifications, overlap update windows and reconcile access separately. Check restricted comments independently and skip attachment bodies.

依站台、專案和元件限定查詢範圍，以欄位 ID 對應驗收條件。工單改編號仍沿用站台與固定 ID。通知後重新讀取，查詢時間窗保留重疊，另排權限對帳。受限留言獨立驗權，第一版不取附件內文。

Replay a requirement edited after the PR. Use only the earlier revision. Without reliable history, mark the field current-only and exclude it from historical answers.

驗收時在 PR 之後修改需求。回查當時只可引用舊版，缺少歷程就標成僅適用現況，排除在歷史回答之外。

## Azure DevOps

**客戶環境** · [#13](https://github.com/libterty/knowledge-platform/issues/13) · P2

Separate each customer's connection, secrets and execution region. Confirm Services or Server capabilities before enabling a binding. Select approved project and Area Path through WIQL. Read [work item revisions](https://learn.microsoft.com/en-us/rest/api/azure/devops/wit/revisions/list?view=azure-devops-rest-7.1) by instance and ID. Reconcile revisions after service hooks or poll overlapping windows. Exclude Wiki, pipelines and repositories unless approved separately.

每位客戶使用獨立連線、密鑰與執行區域。先確認 Services 或 Server 的能力，以 WIQL 限定專案與 Area Path，按來源實例和 ID 讀取工作項目版本。收到通知後重新核對版本，無通知時以重疊時間窗輪詢。Wiki、Pipeline 與程式庫須另外核准。

Test an item moving outside the approved area and a customer ending access. Block derived answers immediately. In local-only mode, verify that central telemetry, logs and models receive no names, links or payloads.

驗收工作項目移出核准區域及客戶終止授權兩種情境。立即停用衍生答案。在地部署時確認中央監控、日誌和模型都收不到客戶名稱、連結或內文。

## Confluence

**架構文件** · [#14](https://github.com/libterty/knowledge-platform/issues/14) · P2

Scope [Confluence Cloud pages](https://developer.atlassian.com/cloud/confluence/rest/v2/api-group-page/) by site, space and approved parent. Key each citation by page ID, revision and section digest. Recheck permissions after moves, including inherited restrictions. Do not expand embedded pages, macros or attachments without separate approval.

依站台、空間與核准的父頁限定範圍。每段引用記錄頁面 ID、版本與段落摘要值。頁面搬移後重新檢查繼承權限。嵌入頁、巨集和附件未另行核准就不展開。

Move a page to a restricted space, then rename a heading. Old citations must disappear for former readers. Authorized readers should still distinguish an approved specification from an implementation that has yet to change.

把頁面移入受限空間再修改標題。失去權限的讀者不能再看到舊引用。有權閱讀的人仍能分辨已核准的規格和尚未更新的實作。
