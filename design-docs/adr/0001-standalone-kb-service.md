# ADR 0001: A standalone knowledge base service on PostgreSQL

[English](#english) · [繁體中文](#繁體中文) · [Design index](../README.md) · [Issue #2](https://github.com/libterty/knowledge-platform/issues/2)

## English

**Status:** Accepted · **Date:** 2026-12-28 · **Implemented in:** #47, #49, #50, #51

### Context

repo-context-review needs evidence that a local diff cannot give it: who reads a field, which decision changed it, what an issue said at the time. Documentation search and onboarding will need the same evidence later, without knowing anything about pull requests. The review tool is a self-contained Rust binary that must keep working offline. A service that it depends on at install time, or that only it can call, would block both goals.

Each repository's knowledge has its own owner, sources and permissions, and one organization may serve several customers. Mixing repositories is the most serious failure this project can have.

### Decision

1. **The knowledge base is its own service, released from this repository.** It owns sources, sync, permissions, indexing and queries. The review repository owns local analysis, choosing the query scope and interpreting the results. Review output, PR scoring and model choice stay with the client. A client talks to the service only through the versioned contract ([ADR 0002](0002-versioned-contract.md)). repo-context-review vendors the JSON Schemas and has no build or install dependency on this repository ([contracts/README.md](../../contracts/README.md#reading-these-contracts-from-repo-context-review)).
2. **Every record belongs to one repository, and every repository to one tenant.** The scope is `{tenant, org, provider_instance, repository}`. Every table carries `repository_id` (a connector's row in `api_clients` names its binding instead); derived tables point at their evidence with the pair `(evidence_id, repository_id)`, so a derived row cannot name another repository. Each query function takes a `TenantScope` first, except the outbox claim and state functions and `purge_evidence`, which take their scope from the job's repository. A client is bound to one repository (reader, policy) or one binding (connector), and its tenant comes from its client row, never from the request.
3. **Three processes, one relational database.** `kb-api` serves HTTP, `kb-worker` processes the outbox, and `kb-migrate` applies the schema. Each connects as its own PostgreSQL role: `kb_api`, `kb_worker` and `kb_owner`. Grants follow least privilege, and nothing is granted to `PUBLIC` ([data flow](../data-flow.md)).
4. **PostgreSQL holds everything for now.** Evidence, permission checks, the revocation ledger, graph edges (`relations`, as indexed rows) and the full-text index (`evidence_search`, a `tsvector` column) all live in one database. Work that follows a write goes through a transactional outbox (`outbox`), written in the same transaction as the evidence, so a worker resumes after a crash without losing a job. Another index or store is added only when the [baseline](../01-foundations.md#baseline) shows a measurable gain.
5. **Both deployment models run the same artifacts.** The same three binaries and one PostgreSQL database serve a shared installation and a customer-hosted one. Which model a customer gets is not decided here: the security owner approves the deployment region ([Decisions before the pilot](../README.md#decisions-before-the-pilot)).

| | Shared installation | Customer-hosted installation |
|---|---|---|
| Data flow | Source content, credentials and logs leave the customer's network for the platform's region. Tenants share one database and are kept apart by `tenant_key` and repository scope. | Storage, processing, credentials and logs stay inside the customer's network. One installation per customer. |
| Operating cost | One upgrade, one migration run, one backup schedule and one recovery drill for every tenant. | Each installation is upgraded, migrated, backed up and drilled on its own. |
| Isolation | A defect in tenant scoping can expose another customer. | A defect in tenant scoping stays inside one customer. |

No operating cost has been measured. [#17](https://github.com/libterty/knowledge-platform/issues/17) measures cost and recovery time during the GitHub pilot.

### Consequences

- The review tool works with the service off, and a second client (onboarding, search) needs no knowledge of pull requests. #49 shows one evidence record read by a review-shaped and an onboarding-shaped query.
- Every new table needs `repository_id` and a tenant check on every read. A table without it is a review blocker.
- The connector, reader and policy clients all reach the database as `kb_api`. The database separates the API from the worker and the owner; the service code separates the client kinds ([data flow](../data-flow.md#who-calls-what)).
- Graph traversal and text search are limited to what PostgreSQL rows, indexes and `tsvector` can do. That is enough for exact lookup and one-hop neighbours. Anything more needs baseline evidence first.
- One database makes backup simple and makes revocation harder: a restore brings back whatever the backup held ([operations](../operations.md#backup-and-restore)).
- A customer-hosted installation multiplies upgrade and recovery work. That cost is accepted in exchange for keeping data in the customer's network, and it is decided per customer.

## 繁體中文

**狀態：** 已採用 · **日期：** 2026-12-28 · **實作：** #47、#49、#50、#51

### 背景

repo-context-review 需要的證據，光看本機 diff 拿不到：哪些程式在讀這個欄位、當初是哪個決策改了它、Issue 在當時寫了什麼。之後的文件搜尋和新人導覽也要用同一批證據，而且不該需要懂 PR。審查工具是單一執行檔的 Rust CLI，離線也要能用。如果安裝時就要裝這個服務，或服務只有審查工具能呼叫，兩個目標都會卡住。

每個 repo 的知識有自己的負責人、資料來源和權限，同一個組織也可能同時服務好幾個客戶。不同 repo 的資料混在一起，是這個專案最嚴重的一類問題。

### 決策

1. **知識庫是獨立的服務，從這個 repo 發布。** 資料來源、同步、權限、索引和查詢都歸服務管。審查工具的 repo 只負責本機分析、決定查詢範圍、解讀結果。審查輸出、PR 評分和模型選擇留在使用端。使用端只透過有版本的契約和服務溝通（[ADR 0002](0002-versioned-contract.md#繁體中文)）。repo-context-review 把 JSON Schema 複製到自己的 repo，建置和安裝都不依賴這個 repo（[contracts/README.md](../../contracts/README.md#reading-these-contracts-from-repo-context-review)）。
2. **每筆紀錄屬於一個 repo，每個 repo 屬於一個租戶。** 範圍是 `{tenant, org, provider_instance, repository}`。每張資料表都有 `repository_id`（`api_clients` 裡 connector 的那一列改記它的 binding）。衍生資料表用 `(evidence_id, repository_id)` 這一對欄位指回證據，所以衍生資料不可能指到別的 repo。每個查詢函式的第一個參數都是 `TenantScope`；例外是 outbox 的領取與狀態函式和 `purge_evidence`，它們從工作所屬的 repo 取得範圍。每個用戶端只綁一個 repo（reader、policy）或一個 binding（connector），租戶從它的 client 紀錄讀出來，不看請求內容。
3. **三個程式，一個關聯式資料庫。** `kb-api` 提供 HTTP，`kb-worker` 處理 outbox，`kb-migrate` 套用 schema。三者各用一個 PostgreSQL 角色連線：`kb_api`、`kb_worker`、`kb_owner`。權限只給必要的部分，`PUBLIC` 什麼都沒有（[資料流](../data-flow.md#繁體中文)）。
4. **目前所有資料都放 PostgreSQL。** 證據、權限檢查、撤權紀錄、程式碼關係圖的邊（`relations`，存成有索引的資料列）和全文索引（`evidence_search`，`tsvector` 欄位）都在同一個資料庫。寫入後續要做的工作走 transactional outbox（`outbox`），和證據在同一個交易裡寫入，worker 當掉重啟後能接著做，工作不會遺失。要加其他索引或儲存，得先由[基準評估](../01-foundations.md#baseline)證明有可量測的效益。
5. **兩種部署方式用同一套程式。** 共用安裝和客戶自架都是同樣三個執行檔加一個 PostgreSQL。哪個客戶用哪一種，這份 ADR 不決定，由資安負責人核准部署區域（[試行前的決策](../README.md#decisions-before-the-pilot)）。

| | 共用安裝 | 客戶自架 |
|---|---|---|
| 資料流 | 來源內容、憑證和紀錄檔離開客戶網路，送到平台所在區域。租戶共用一個資料庫，靠 `tenant_key` 和 repo 範圍隔開。 | 儲存、處理、憑證和紀錄檔都留在客戶網路內。每個客戶一套。 |
| 維運成本 | 所有租戶共用一次升級、一次 migration、一套備份排程、一次復原演練。 | 每一套都要各自升級、跑 migration、備份和演練。 |
| 隔離 | 租戶範圍的程式錯誤可能讓別的客戶看到資料。 | 同樣的錯誤只影響一個客戶。 |

維運成本還沒有實際量過。[#17](https://github.com/libterty/knowledge-platform/issues/17) 會在 GitHub 試行期間量測成本和復原時間。

### 影響

- 服務關掉時審查工具照常可用，第二個使用端（新人導覽、搜尋）也不必懂 PR。#49 示範了同一筆證據可以用審查型和新人導覽型兩種查詢讀到。
- 新資料表都要有 `repository_id`，每次讀取都要檢查租戶。少了這兩點，審查時就要擋下來。
- connector、reader、policy 三種用戶端連資料庫時都是 `kb_api`。資料庫層區分的是 API、worker 和 owner，三種用戶端之間由服務程式區分（[資料流](../data-flow.md#誰呼叫什麼)）。
- 關係圖走訪和文字搜尋，做得到的範圍就是 PostgreSQL 資料列、索引和 `tsvector` 的能力。精確查找和一層鄰居夠用，要更多得先有基準評估的結果。
- 只有一個資料庫，備份很單純，撤權反而變難：還原會把備份裡的東西全部帶回來（[維運](../operations.md#備份與還原)）。
- 客戶自架會讓升級和復原的工作量跟著客戶數成長。為了讓資料留在客戶網路內，這個成本可以接受，並且逐一客戶決定。
