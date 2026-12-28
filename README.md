# Knowledge Platform

[English](#english) · [繁體中文](#繁體中文) · [Roadmap](https://github.com/libterty/knowledge-platform/issues/1) · [Design docs](design-docs/README.md)

Knowledge Platform is a proposed service for building a separate, versioned knowledge base for each repository. Its first client is [repo-context-review](https://github.com/libterty/repo-context-review).

每個 repo 都有自己的知識庫，讓工程師能從程式碼追到相依關係、需求和設計決策。以下是規劃中的架構，目前還沒有可部署的服務。

```mermaid
flowchart TD
    GH[GitHub] --> ING
    J["Jira / Azure DevOps"] --> ING
    C[Confluence] --> ING
    S["Slack / LINE"] --> ING

    subgraph KB["Independent Knowledge Platform"]
        ING[Knowledge Ingestion] --> SYNC[Incremental Sync]
        SYNC --> GOV[Knowledge Governance]
        GOV --> A[(Repo A KB)]
        GOV --> B[(Repo B KB)]
        GOV --> D[(Repo C KB)]
        A --> API[Knowledge API]
        B --> API
        D --> API
        ACL[Authorization] --> API
    end

    API --> R["repo-context-review"]
    API --> AG[AI Coding Agents]
    API --> ON[Onboarding]
    API --> QA[Internal Knowledge Search]
```

## English

When an event field changes from `orderId` to `order_id`, which readers still expect the old name? The platform should trace the relevant code at the requested revision, find the decision behind the change and return evidence the reader can open. If a consumer accepts both names, the reviewer can dismiss the warning.

### How it works

1. **Connect a repository.** An owner selects the repository and approved sources. Start with GitHub code, pull requests, issues and architecture decisions.
2. **Keep evidence current.** Each connection has its own sync position. Reconcile missed updates where possible, mark gaps and invalidate derived material when access changes.
3. **Decide what applies.** Preserve source revisions and distinguish verified decisions from suggestions. Keep every repository isolated. Sharing a versioned contract requires explicit permission.
4. **Answer a scoped question.** Check access before retrieval and again before sharing. Return citations, freshness and gaps. The same API can later support coding agents, onboarding and internal search.

Authorization applies throughout the pipeline. The three stores illustrate logical isolation. This repository holds the platform design and will house code, contracts and synthetic fixtures. Keep customer content, credentials and runtime indexes in their approved environments.

The first milestone is a GitHub-only comparison of local and KB-assisted review. The review tool stays usable offline. Jira, Azure DevOps, Confluence and selected Slack or LINE discussions come later.

Decisions already made are recorded as ADRs: the [standalone service](design-docs/adr/0001-standalone-kb-service.md), the [versioned contract](design-docs/adr/0002-versioned-contract.md) and [permission checks and revocation](design-docs/adr/0003-permission-and-revocation.md). The [data flow](design-docs/data-flow.md) shows who reads and writes which data. [Operations](design-docs/operations.md) covers deployment, migrations, rollback and backup.

### Snapshots

An operator asks for a rebuild (`POST /v1/rebuild`, with a repository and a code revision). The service numbers a new generation of the repository's relation graph and a worker builds it from the claims stored up to that moment, so a query can later repeat against the same generation. A reader pins a generation with `snapshot` or `revision`; a pinned query never reads past the generation's cutoff, still checks current permissions, and a revoked item disappears from it at once. A generation that is still building, missing, or for another revision answers with a gap, and a fenced or purged one answers with `snapshot_fenced` and no content. A query with objects also returns the evidence one hop away in the graph, marked with the reason `relation`.

## 繁體中文

假設訂單事件把 `orderId` 改成 `order_id`，哪些程式還在讀舊欄位？平台會依指定版本找出相關程式碼和當初的設計決策，附上讀者有權查看的出處。如果接收端已經支援兩種欄位名稱，審查時就能排除這個疑慮。

### 運作方式

1. **選擇資料來源。** 由負責人逐一核准 repo 和可讀取的資料。第一版先從 GitHub 的程式碼、PR、Issue 和架構決策紀錄開始。
2. **同步異動。** 每個來源各自記錄進度，定期比對漏掉的異動。無法補回的資料要標示缺口，撤權後一併停用相關摘要與索引。
3. **整理知識。** 保留來源版本，區分討論中的建議和已確認的決策。各 repo 預設隔離，跨 repo 分享特定版本的契約需另行核准。
4. **提供查詢。** 檢索前和分享前都要確認權限。回覆附上出處、更新時間與查證限制。未來可透過同一個 API 支援程式開發助手、新人導覽和內部搜尋。

圖中的三個 KB 代表邏輯上隔離的資料範圍。從匯入到輸出，每個步驟都要檢查權限。這個 repo 用來維護平台設計、程式、契約和合成測試資料。客戶資料、憑證與執行時的索引只留在核准的環境。

第一個里程碑是以同一份 GitHub 變更，比較純本機審查與使用 KB 的結果。審查工具仍可離線使用。後續才會接入 Jira、Azure DevOps、Confluence，以及經核准的 Slack 討論串和 LINE 訊息。

已經拍板的決策寫在 ADR 裡：[獨立服務](design-docs/adr/0001-standalone-kb-service.md#繁體中文)、[有版本的契約](design-docs/adr/0002-versioned-contract.md#繁體中文)、[權限檢查與撤權](design-docs/adr/0003-permission-and-revocation.md#繁體中文)。誰能讀寫哪些資料，見[資料流](design-docs/data-flow.md#繁體中文)；部署、migration、回退和備份，見[維運](design-docs/operations.md#繁體中文)。

### 快照

維運人員可以要求重建（`POST /v1/rebuild`，帶上 repo 和程式碼版本）。服務會替該 repo 的關聯圖編下一個世代，由背景 worker 依當時已存的宣告建出來，之後查詢就能對同一個世代重跑。讀取端用 `snapshot` 或 `revision` 指定世代：指定後的查詢不會讀到世代截止時間之後的資料，仍然套用當下的權限，被撤權的項目會立刻從結果消失。世代還在建置中、不存在，或對應的是別的版本時，回覆會帶缺口；已封存或已清除的世代回 `snapshot_fenced`，不含任何內容。查詢指定物件時，也會附上關聯圖中相隔一步的出處，理由標為 `relation`。
