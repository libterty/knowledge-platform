# Data flow and privileges

[English](#english) · [繁體中文](#繁體中文) · [Design index](README.md) · [Issue #2](https://github.com/libterty/knowledge-platform/issues/2) · [Issue #3](https://github.com/libterty/knowledge-platform/issues/3)

As implemented through migrations 0001–0004 (PRs #47–#51). Dashed lines are planned (snapshots and rebuild, issue #9).

```mermaid
flowchart LR
    CON[Connector client] -- "POST /v1/ingest" --> API
    RDR[Reader client] -- "POST /v1/query" --> API
    POL[Policy client] -- "POST /v1/revoke" --> API
    OPR["Operator client (planned)"] -. "POST /v1/rebuild" .-> API
    OWN[Owner] -- "kb-migrate, SQL as kb_owner" --> CFG

    API["kb-api (role kb_api)"]
    WRK["kb-worker (role kb_worker)"]

    subgraph DB["PostgreSQL"]
        CFG["repositories, source_bindings, api_clients"]
        EV["evidence"]
        ACL["acl_checks, acl_state"]
        LIN["evidence_basis"]
        CAN["claim_sets, relation_candidates"]
        REV["revocations, revoked_evidence"]
        OUT["outbox"]
        DER["evidence_search, relations"]
        SNP["snapshots (planned)"]
    end

    API -- read --> CFG
    API -- "append, read" --> EV
    API -- "append checks, read state" --> ACL
    API -- "append, read" --> LIN
    API -- "append, read" --> CAN
    API -- "append, read" --> REV
    API -- "enqueue index and purge" --> OUT
    API -- "read search" --> DER
    API -. "insert building" .-> SNP

    WRK -- "read repositories only" --> CFG
    WRK -- "read; purge sets body NULL" --> EV
    WRK -- "purge deletes" --> CAN
    WRK -- "read revoked_evidence" --> REV
    WRK -- "claim, update state" --> OUT
    WRK -- "write index; purge deletes" --> DER
    WRK -. "publish ready" .-> SNP
```

## English

### Who calls what

Every client is a row in `api_clients`, found by the SHA-256 of its bearer token. Its tenant and binding or repository come from that row, never from the request. All three client kinds reach the database as `kb_api`: the database role separates the API from the worker and the owner, and the service code separates the client kinds.

| Principal | Bound to | Endpoint | Reads (through `kb_api`) | Writes (through `kb_api`) |
|---|---|---|---|---|
| Connector | one binding | `POST /v1/ingest` | `source_bindings`, `repositories` (policy epoch), `evidence`, `revocations`, `revoked_evidence`, `evidence_basis`, `claim_sets`, `relation_candidates` | appends `evidence`, `acl_checks`, `evidence_basis`, `claim_sets`, `relation_candidates`, `outbox` (`index`); `revoked_evidence` and `outbox` (`purge`) when the new evidence is already covered by a revocation |
| Reader | one repository, its purposes and audiences | `POST /v1/query` | `repositories`, `source_bindings`, `evidence`, `acl_state`, `evidence_search`, `revoked_evidence` | nothing |
| Policy | one repository | `POST /v1/revoke` | `repositories`, `source_bindings`, `evidence`, `evidence_basis`, `revoked_evidence`, `revocations` (`revocation_id`, `policy_epoch` of its own insert) | appends `revocations` (the trigger raises `repositories.policy_epoch`), `revoked_evidence`, `outbox` (`purge`) |
| Operator (planned) | one repository | `POST /v1/rebuild` | — | a `building` row in `snapshots` and a `build_snapshot` job |
| Org operator | — | none | No endpoint exists. Inventory and health are not built. | — |
| `kb-worker` | — | outbox | `outbox`, `repositories`, `evidence`, `revoked_evidence` | `evidence_search`; `outbox` state; `purge_evidence()` deletes derived rows of revoked evidence |
| Owner | — | `kb-migrate`, SQL | everything | schema; `repositories`, `source_bindings`, `api_clients` (there is no endpoint for them) |

Only the reader endpoint returns content. A reader gets an excerpt only after the second permission check and the sharing rules ([ADR 0003](adr/0003-permission-and-revocation.md)). The connector and policy endpoints return IDs, statuses and the policy epoch.

`relations` has no writer yet. `kb_worker` holds the grant; the job that builds relations from the newest claim sets is part of the planned snapshot build.

### Database privileges

From the `GRANT` statements of migrations 0001–0004. `PUBLIC` has nothing on any table or function; the database-level revoke is deployment step 1 ([operations](operations.md#deploy)), not a migration. "cols" means a column grant: columns left out are set by the database (IDs, `recorded_at`, `policy_epoch` of a revocation, outbox `state`) and a caller cannot choose them.

| Table | `kb_api` | `kb_worker` | Guard beyond grants |
|---|---|---|---|
| `repositories` | SELECT | SELECT | `policy_epoch` changes only by one, only from the trigger on `revocations` |
| `source_bindings` | SELECT | — | `binding_key` and `repository_id` cannot change |
| `api_clients` | SELECT | — | stores token hashes only |
| `evidence` | SELECT, INSERT (cols, not `recorded_at`) | SELECT | `kb_api` can only insert; no application role can update or delete (no trigger, so the owner can); only `purge_evidence()` sets `body` to `NULL` |
| `acl_checks` | SELECT, INSERT (cols, not `recorded_at`) | — | `kb_api` can only insert; no application role can update or delete (no trigger, so the owner can) |
| `acl_state` | SELECT | — | written only by the trigger on `acl_checks` |
| `outbox` | INSERT (`repository_id`, `kind`, `evidence_id`) | SELECT, UPDATE (`state`, `attempts`, `available_at`, `last_error_code`, `updated_at`) | `last_error_code` holds a short code, never source text |
| `evidence_search` | SELECT | SELECT, INSERT, UPDATE (`tsv`, `indexed_at`) | — |
| `relations` | SELECT | SELECT, INSERT | — |
| `revocations` | SELECT (all but `reason`), INSERT (cols, not `policy_epoch`, `recorded_at`) | — | no UPDATE, DELETE or TRUNCATE, owner included |
| `revoked_evidence` | SELECT, INSERT | SELECT | no UPDATE, DELETE or TRUNCATE, owner included |
| `evidence_basis` | SELECT, INSERT | — | no UPDATE, DELETE or TRUNCATE, owner included |
| `claim_sets` | SELECT, INSERT | SELECT | no UPDATE or TRUNCATE; DELETE only once the evidence is revoked |
| `relation_candidates` | SELECT, INSERT (cols, not `candidate_pk`) | SELECT | no UPDATE or TRUNCATE; DELETE only once the evidence is revoked |

| Function | Who may execute | What it does |
|---|---|---|
| `purge_evidence(text)` | `kb_worker` (and its owner) | runs as owner; on revoked evidence only, deletes the search entry, relations, candidates and claim sets and sets `body` to `NULL` |
| Trigger and check functions (`acl_checks_fold_into_state`, `revocations_take_epoch`, `repositories_keep_epoch`, `source_bindings_keep_identity`, `candidates_keep_until_revoked`, `array_has_no_duplicates`, append-only guards) | nobody calls them directly | fold permission checks into `acl_state`; take the next policy epoch and refuse any other change to it; keep a binding's key and repository fixed; allow deleting candidates and claim sets only once their evidence is revoked; refuse duplicate list entries; refuse changes to append-only rows |

`kb_owner` owns the schema and every table, so it holds every privilege. The triggers above stop it from changing the ledger, the lineage or a policy epoch by accident; as table owner it can still disable a trigger. The roles have no password in `scripts/db/init-roles.sql`, which is for local development and CI only.

**Planned (snapshots and rebuild, issue #9).** Migration 0005 is expected to add an `operator` client kind, a `snapshots` table (`kb_api` inserts `building` rows; `kb_worker` publishes them as `ready`), a generation counter raised by a trigger like the policy epoch, and `build_snapshot` jobs in `outbox`. The worker would then write `relations` from the newest claim set of each piece of evidence that is not revoked. Update this section and the tables above when that migration merges.

## 繁體中文

### 誰呼叫什麼

每個用戶端是 `api_clients` 裡的一列，用 bearer token 的 SHA-256 找出來。它的租戶、binding 或 repo 都從這一列讀出，不看請求內容。三種用戶端連資料庫時都是 `kb_api`：資料庫角色區分的是 API、worker 和 owner，三種用戶端之間由服務程式區分。

| 身分 | 綁定 | 端點 | 讀取（透過 `kb_api`） | 寫入（透過 `kb_api`） |
|---|---|---|---|---|
| Connector | 一個 binding | `POST /v1/ingest` | `source_bindings`、`repositories`（policy epoch）、`evidence`、`revocations`、`revoked_evidence`、`evidence_basis`、`claim_sets`、`relation_candidates` | 新增 `evidence`、`acl_checks`、`evidence_basis`、`claim_sets`、`relation_candidates`、`outbox`（`index`）；新證據已在撤權範圍內時，另外新增 `revoked_evidence` 和 `outbox`（`purge`） |
| Reader | 一個 repo，以及允許的用途和收件對象 | `POST /v1/query` | `repositories`、`source_bindings`、`evidence`、`acl_state`、`evidence_search`、`revoked_evidence` | 無 |
| Policy | 一個 repo | `POST /v1/revoke` | `repositories`、`source_bindings`、`evidence`、`evidence_basis`、`revoked_evidence`、`revocations`（自己新增那一列的 `revocation_id`、`policy_epoch`） | 新增 `revocations`（trigger 會把 `repositories.policy_epoch` 加一）、`revoked_evidence`、`outbox`（`purge`） |
| Operator（規劃中） | 一個 repo | `POST /v1/rebuild` | — | `snapshots` 一列 `building`，以及一個 `build_snapshot` 工作 |
| 組織管理者 | — | 無 | 還沒有端點，盤點和健康狀態都還沒做。 | — |
| `kb-worker` | — | outbox | `outbox`、`repositories`、`evidence`、`revoked_evidence` | `evidence_search`；`outbox` 狀態；`purge_evidence()` 刪除已撤銷證據的衍生資料 |
| Owner | — | `kb-migrate`、SQL | 全部 | schema；`repositories`、`source_bindings`、`api_clients`（這三張表沒有端點可以寫） |

只有 reader 端點會回傳內容。reader 要通過第二次權限檢查和分享規則，才拿得到摘錄（[ADR 0003](adr/0003-permission-and-revocation.md#繁體中文)）。connector 和 policy 端點只回 ID、狀態和 policy epoch。

`relations` 目前沒有程式寫入。`kb_worker` 有權限，但從最新宣告集合建出關係邊的工作，屬於規劃中的快照建置。

### 資料庫權限

整理自 migration 0001–0004 的 `GRANT` 語句。`PUBLIC` 在資料表和函式上都沒有權限；資料庫層級的撤權是部署步驟 1 的工作（見[維運](operations.md#部署)），不在 migration 裡。「指定欄位」表示只授權部分欄位：沒列的欄位由資料庫填（ID、`recorded_at`、撤權的 `policy_epoch`、outbox 的 `state`），呼叫端不能自己指定。

| 資料表 | `kb_api` | `kb_worker` | 權限以外的保護 |
|---|---|---|---|
| `repositories` | SELECT | SELECT | `policy_epoch` 只能由 `revocations` 上的 trigger 加一 |
| `source_bindings` | SELECT | — | `binding_key` 和 `repository_id` 不能改 |
| `api_clients` | SELECT | — | 只存 token 雜湊 |
| `evidence` | SELECT、INSERT（指定欄位，不含 `recorded_at`） | SELECT | `kb_api` 只能新增，應用程式角色都不能修改或刪除（沒有 trigger，owner 仍然可以）；只有 `purge_evidence()` 會把 `body` 設成 `NULL` |
| `acl_checks` | SELECT、INSERT（指定欄位，不含 `recorded_at`） | — | `kb_api` 只能新增，應用程式角色都不能修改或刪除（沒有 trigger，owner 仍然可以） |
| `acl_state` | SELECT | — | 只由 `acl_checks` 上的 trigger 寫入 |
| `outbox` | INSERT（`repository_id`、`kind`、`evidence_id`） | SELECT、UPDATE（`state`、`attempts`、`available_at`、`last_error_code`、`updated_at`） | `last_error_code` 只放簡短代碼，不放來源文字 |
| `evidence_search` | SELECT | SELECT、INSERT、UPDATE（`tsv`、`indexed_at`） | — |
| `relations` | SELECT | SELECT、INSERT | — |
| `revocations` | SELECT（`reason` 以外）、INSERT（指定欄位，不含 `policy_epoch`、`recorded_at`） | — | 不能 UPDATE、DELETE、TRUNCATE，owner 也一樣 |
| `revoked_evidence` | SELECT、INSERT | SELECT | 不能 UPDATE、DELETE、TRUNCATE，owner 也一樣 |
| `evidence_basis` | SELECT、INSERT | — | 不能 UPDATE、DELETE、TRUNCATE，owner 也一樣 |
| `claim_sets` | SELECT、INSERT | SELECT | 不能 UPDATE、TRUNCATE；證據撤銷後才能 DELETE |
| `relation_candidates` | SELECT、INSERT（指定欄位，不含 `candidate_pk`） | SELECT | 不能 UPDATE、TRUNCATE；證據撤銷後才能 DELETE |

| 函式 | 誰能執行 | 做什麼 |
|---|---|---|
| `purge_evidence(text)` | `kb_worker`（以及函式擁有者） | 以擁有者身分執行；只處理已撤銷的證據，刪除搜尋索引、關係邊、候選邊和宣告集合，並把 `body` 設成 `NULL` |
| trigger 和檢查函式（`acl_checks_fold_into_state`、`revocations_take_epoch`、`repositories_keep_epoch`、`source_bindings_keep_identity`、`candidates_keep_until_revoked`、`array_has_no_duplicates`、只能新增的保護） | 不直接呼叫 | 把權限檢查併進 `acl_state`；取下一個 policy epoch，其他方式都不能改它；binding 的 key 和所屬 repo 不能改；證據撤銷後才能刪候選邊和宣告集合；清單不能有重複項目；拒絕修改只能新增的資料列 |

`kb_owner` 擁有 schema 和所有資料表，所以有全部權限。上面的 trigger 可以防止它不小心改到撤權紀錄、衍生關係或 policy epoch；但身為資料表擁有者，它還是能停用 trigger。`scripts/db/init-roles.sql` 建立的角色沒有密碼，只供本機開發和 CI 使用。

**規劃中（快照與重建，issue #9）。** 預計由 migration 0005 新增 `operator` 用戶端類型、`snapshots` 資料表（`kb_api` 新增 `building` 列，`kb_worker` 發布成 `ready`）、一個和 policy epoch 一樣由 trigger 遞增的世代計數器，以及 `outbox` 裡的 `build_snapshot` 工作。之後 worker 會從每筆未撤銷證據的最新宣告集合寫入 `relations`。這個 migration 合併後，要一併更新本節和上面的表格。
